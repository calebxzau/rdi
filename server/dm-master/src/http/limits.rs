use super::*;
use axum::extract::ConnectInfo;
use std::net::{IpAddr, SocketAddr};
use tokio::sync::OwnedSemaphorePermit;

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub(super) enum Key {
    Anonymous(IpAddr),
    Player(Uuid),
    Modpack(Uuid),
    Create(Uuid),
    Speed(Uuid),
    Download(Uuid),
    Session(Uuid),
    Control(Uuid),
}

impl Key {
    fn rate(self) -> (f64, f64) {
        match self {
            Self::Anonymous(_) => (30., 60.),
            Self::Player(_) | Self::Session(_) | Self::Control(_) => (20., 40.),
            Self::Download(_) => (30., 60.),
            Self::Modpack(_) => (80., 160.),
            Self::Create(_) => (5. / 60., 5.),
            Self::Speed(_) => (3. / 60., 3.),
        }
    }

    pub(super) fn player(id: Uuid, req: &Request) -> Self {
        match req.uri().path() {
            "/hosts" if req.method() == axum::http::Method::POST => Self::Create(id),
            path if path.starts_with("/modpacks/") || path == "/modpacks" => Self::Modpack(id),
            "/speedtest/upload" => Self::Speed(id),
            path if path.ends_with("/world-checkpoint/sync")
                || path.ends_with("/world-checkpoint/entries") =>
            {
                Self::Download(id)
            }
            path if path.contains("/takeover") => Self::Control(id),
            _ => Self::Player(id),
        }
    }
}

struct Bucket {
    at: Instant,
    remaining: f64,
}

#[derive(Default)]
struct Rates {
    buckets: HashMap<Key, Bucket>,
    swept: Option<Instant>,
}

impl Rates {
    fn admit(&mut self, key: Key, now: Instant) -> Result<(), u64> {
        if self
            .swept
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60))
        {
            self.buckets
                .retain(|_, b| now.duration_since(b.at) < Duration::from_secs(120));
            self.swept = Some(now);
        }
        let (rate, capacity) = key.rate();
        if self.buckets.len() >= 65536 && !self.buckets.contains_key(&key) {
            return Err(1);
        }
        let bucket = self.buckets.entry(key).or_insert(Bucket {
            at: now,
            remaining: capacity,
        });
        bucket.remaining =
            (bucket.remaining + now.duration_since(bucket.at).as_secs_f64() * rate).min(capacity);
        bucket.at = now;
        if bucket.remaining < 1. {
            return Err(((1. - bucket.remaining) / rate).ceil() as u64);
        }
        bucket.remaining -= 1.;
        Ok(())
    }
}

const DOWNLOAD_SLOTS: usize = 16;

pub(super) struct Limits {
    rates: StdMutex<Rates>,
    pub(super) cold: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
    accounts: StdMutex<HashMap<Uuid, std::sync::Weak<Semaphore>>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            rates: StdMutex::default(),
            cold: Arc::new(Semaphore::new(4)),
            downloads: Arc::new(Semaphore::new(DOWNLOAD_SLOTS)),
            accounts: StdMutex::default(),
        }
    }
}

pub(super) type Download = (OwnedSemaphorePermit, OwnedSemaphorePermit);

impl Limits {
    #[cfg(test)]
    pub(super) fn has_bucket(&self, key: Key) -> bool {
        self.rates.lock().unwrap().buckets.contains_key(&key)
    }

    pub(super) fn check(&self, key: Key) -> Result<(), HttpResponse> {
        self.rates
            .lock()
            .unwrap()
            .admit(key, Instant::now())
            .map_err(|seconds| {
                let mut response = reject(StatusCode::TOO_MANY_REQUESTS, "RateLimited");
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, seconds.into());
                response
            })
    }

    pub(super) fn anonymous(&self, req: &Request) -> Result<(), HttpResponse> {
        if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
            self.check(Key::Anonymous(addr.ip()))?;
        }
        Ok(())
    }

    pub(super) fn download(&self, account: Uuid) -> Option<Download> {
        let global = self.downloads.clone().try_acquire_owned().ok()?;
        let mut accounts = self.accounts.lock().unwrap();
        accounts.retain(|_, slot| slot.strong_count() > 0);
        let entry = accounts.entry(account).or_default();
        let local = entry.upgrade().unwrap_or_else(|| {
            let slots = Arc::new(Semaphore::new(4));
            *entry = Arc::downgrade(&slots);
            slots
        });
        Some((global, local.try_acquire_owned().ok()?))
    }
}

pub(super) fn reject(status: StatusCode, message: &str) -> HttpResponse {
    let mut res = error(message);
    *res.status_mut() = status;
    res
}

pub(super) async fn body(
    request: Request,
    limit: usize,
) -> Result<axum::body::Bytes, HttpResponse> {
    match tokio::time::timeout(
        Duration::from_secs(10),
        to_bytes(request.into_body(), limit),
    )
    .await
    {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(reject(StatusCode::PAYLOAD_TOO_LARGE, "BodyTooLarge")),
        Err(_) => Err(reject(StatusCode::REQUEST_TIMEOUT, "BodyTimeout")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_buckets_refill_expire_and_isolate_control_calls() {
        let mut rates = Rates::default();
        let now = Instant::now();
        let id = Uuid::now_v7();
        for _ in 0..5 {
            rates.admit(Key::Create(id), now).unwrap();
        }
        assert_eq!(rates.admit(Key::Create(id), now), Err(12));
        rates.admit(Key::Control(id), now).unwrap();
        rates
            .admit(Key::Create(id), now + Duration::from_secs(12))
            .unwrap();
        rates
            .admit(Key::Player(id), now + Duration::from_secs(140))
            .unwrap();
        assert_eq!(rates.buckets.len(), 1);
    }

    #[test]
    fn downloads_are_bounded_by_account_and_process() {
        let limits = Limits::default();
        let slots: Vec<_> = (0..DOWNLOAD_SLOTS / 4)
            .flat_map(|_| {
                let id = Uuid::now_v7();
                let held: Vec<_> = (0..4).map(|_| limits.download(id).unwrap()).collect();
                assert!(limits.download(id).is_none());
                held
            })
            .collect();
        assert!(limits.download(Uuid::now_v7()).is_none());
        drop(slots);
        assert!(limits.download(Uuid::now_v7()).is_some());
    }
}
