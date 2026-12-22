//! Positive and negative TTL entries, LRU eviction and one in-flight loader per key.
use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use super::CatalogError;
use tokio::time::{Instant as Deadline, timeout_at};

// Display intentionally omits Retry-After. Preserve it for all concurrent callers.
#[derive(Clone)]
enum LoadError {
    Catalog(CatalogError),
    Other(String),
}
type Flight<V> = Arc<tokio::sync::Mutex<Option<Result<Option<V>, LoadError>>>>;
struct Entry<V> {
    value: Option<V>,
    expires: Instant,
    used: u64,
}
pub struct MemoryCache<K, V> {
    values: Mutex<(HashMap<K, Entry<V>>, u64)>,
    loads: Mutex<HashMap<K, Flight<V>>>,
    positive: Duration,
    negative: Duration,
    max: usize,
}
impl<K: Clone + Eq + Hash, V: Clone> MemoryCache<K, V> {
    pub fn new(positive: Duration, negative: Duration, max: usize) -> Self {
        Self {
            values: Mutex::new((HashMap::new(), 0)),
            loads: Mutex::new(HashMap::new()),
            positive,
            negative,
            max,
        }
    }
    pub fn get(&self, key: &K) -> Option<Option<V>> {
        self.get_at(key, Instant::now())
    }
    fn get_at(&self, key: &K, now: Instant) -> Option<Option<V>> {
        let mut state = self.values.lock().unwrap();
        state.1 += 1;
        let tick = state.1;
        if let Some(e) = state.0.get_mut(key)
            && e.expires > now
        {
            e.used = tick;
            return Some(e.value.clone());
        }
        state.0.remove(key);
        None
    }
    pub fn put(&self, key: K, value: Option<V>) {
        let mut state = self.values.lock().unwrap();
        state.1 += 1;
        let tick = state.1;
        let ttl = if value.is_some() {
            self.positive
        } else {
            self.negative
        };
        state.0.insert(
            key,
            Entry {
                value,
                expires: Instant::now() + ttl,
                used: tick,
            },
        );
        while state.0.len() > self.max {
            let old = state
                .0
                .iter()
                .min_by_key(|(_, v)| v.used)
                .map(|(k, _)| k.clone())
                .unwrap();
            state.0.remove(&old);
        }
    }
    pub async fn get_or_load(
        &self,
        key: K,
        load: impl std::future::Future<Output = anyhow::Result<Option<V>>>,
    ) -> anyhow::Result<Option<V>> {
        self.get_or_load_until(key, None, |_| true, load).await
    }

    pub async fn get_or_load_until(
        &self,
        key: K,
        deadline: Option<Deadline>,
        cacheable: impl FnOnce(&V) -> bool,
        load: impl std::future::Future<Output = anyhow::Result<Option<V>>>,
    ) -> anyhow::Result<Option<V>> {
        if let Some(v) = self.get(&key) {
            return Ok(v);
        }
        let lock = {
            let mut loads = self.loads.lock().unwrap();
            loads.retain(|_, v| Arc::strong_count(v) > 1);
            loads
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
                .clone()
        };
        let mut guard = match deadline {
            Some(end) => timeout_at(end, lock.lock()).await.map_err(|_| CatalogError::Timeout)?,
            None => lock.lock().await,
        };
        if let Some(result) = &*guard {
            return result.clone().map_err(|error| match error {
                LoadError::Catalog(e) => e.into(),
                LoadError::Other(s) => anyhow::Error::msg(s),
            });
        }
        if let Some(v) = self.get(&key) {
            return Ok(v);
        }
        // A leader timeout completes the flight, even when waiters have time left.
        let result = match deadline {
            Some(end) if Deadline::now() >= end => Err(CatalogError::Timeout.into()),
            Some(end) => timeout_at(end, load).await.unwrap_or_else(|_| Err(CatalogError::Timeout.into())),
            None => load.await,
        };
        match result {
            Ok(v) => {
                if v.as_ref().map_or(!self.negative.is_zero(), cacheable) {
                    self.put(key, v.clone());
                }
                *guard = Some(Ok(v.clone()));
                Ok(v)
            }
            Err(error) => {
                *guard = Some(Err(match error.downcast_ref::<CatalogError>() {
                    Some(e) => LoadError::Catalog(e.clone()),
                    None => LoadError::Other(error.to_string()),
                }));
                Err(error)
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn leader_timeout_is_shared_but_does_not_poison_a_retry() {
        let c = MemoryCache::new(Duration::from_secs(60), Duration::ZERO, 4);
        let end = Deadline::now() + Duration::from_millis(50);
        let leader = c.get_or_load_until("key", Some(end), |_| true, std::future::pending());
        let waiter = c.get_or_load_until("key", Some(end + Duration::from_secs(1)), |_| true, async {
            panic!("a waiter must not restart the timed-out load")
        });
        let (first, second) = tokio::join!(biased; leader, waiter);
        for result in [first, second] {
            assert!(matches!(result.unwrap_err().downcast_ref::<CatalogError>(), Some(CatalogError::Timeout)));
        }
        assert_eq!(c.get_or_load("key", async { Ok(Some(7)) }).await.unwrap(), Some(7));
    }

    #[tokio::test]
    async fn positive_negative_expiry_failure_and_lru() {
        let c = MemoryCache::new(Duration::from_secs(600), Duration::from_secs(30), 2);
        c.put("a", Some(1));
        c.put("b", None);
        assert_eq!(c.get(&"a"), Some(Some(1)));
        c.put("c", Some(3));
        assert_eq!(c.get(&"b"), None);
        assert_eq!(
            c.get_at(&"a", Instant::now() + Duration::from_secs(601)),
            None
        );
        assert!(
            c.get_or_load("x", async { anyhow::bail!("failed") })
                .await
                .is_err()
        );
        assert_eq!(
            c.get_or_load("x", async { Ok(Some(7)) }).await.unwrap(),
            Some(7)
        );
    }
    #[tokio::test]
    async fn concurrent_load_is_single_flight() {
        let c = MemoryCache::new(Duration::from_secs(600), Duration::from_secs(30), 64);
        let n = std::sync::atomic::AtomicUsize::new(0);
        let load = || async {
            n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::task::yield_now().await;
            Ok(Some(4))
        };
        let (a, b) = tokio::join!(c.get_or_load("k", load()), c.get_or_load("k", load()));
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(n.load(std::sync::atomic::Ordering::Relaxed), 1);
    }
}
