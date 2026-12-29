use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

const COOLDOWN: Duration = Duration::from_secs(5 * 60);
const PROBE_COOLDOWN: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub(crate) struct MasterHealth(Mutex<State>);

#[derive(Default)]
struct State {
    generation: u64,
    retry_at: Option<Instant>,
    probing: bool,
}

impl MasterHealth {
    pub(crate) fn using_direct(&self) -> bool {
        self.0.lock().unwrap().retry_at.is_some()
    }

    pub(crate) fn attempt(self: &Arc<Self>, read: bool, now: Instant) -> Option<Attempt> {
        let mut state = self.0.lock().unwrap();
        if let Some(retry_at) = state.retry_at {
            if !read || state.probing || now < retry_at {
                return None;
            }
            state.probing = true;
        }
        Some(Attempt {
            health: self.clone(),
            generation: state.generation,
            probe: state.probing,
        })
    }
}

/// A delayed response from an earlier route cannot alter a newer decision.
pub(crate) struct Attempt {
    health: Arc<MasterHealth>,
    generation: u64,
    probe: bool,
}

impl Attempt {
    pub(crate) fn failed(&self, now: Instant) {
        let mut state = self.health.0.lock().unwrap();
        if state.generation == self.generation {
            state.generation += 1;
            state.retry_at = Some(now + if self.probe { PROBE_COOLDOWN } else { COOLDOWN });
            state.probing = false;
            tracing::warn!("DM加速线路不可用，切换直连");
        }
    }

    pub(crate) fn received(&self) {
        if self.probe {
            let mut state = self.health.0.lock().unwrap();
            if state.generation == self.generation {
                state.generation += 1;
                state.retry_at = None;
                state.probing = false;
                tracing::info!("DM加速线路已恢复");
            }
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if self.probe {
            let mut state = self.health.0.lock().unwrap();
            if state.generation == self.generation {
                // Cancellation and local errors leave the original deadline intact.
                state.probing = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_health_limits_probes_and_ignores_stale_failures() {
        let health = Arc::new(MasterHealth::default());
        let now = Instant::now();
        let first = health.attempt(false, now).unwrap();
        let stale = health.attempt(true, now).unwrap();
        first.failed(now);
        let due = now + COOLDOWN;
        assert!(health.attempt(true, due - Duration::from_secs(1)).is_none());
        assert!(health.attempt(false, due).is_none());
        let probe = health.attempt(true, due).unwrap();
        assert!(probe.probe);
        assert!(health.attempt(true, due).is_none());
        assert!(health.attempt(false, due).is_none());
        stale.failed(due);
        probe.failed(due);
        let next = due + PROBE_COOLDOWN;
        assert!(
            health
                .attempt(true, next - Duration::from_secs(1))
                .is_none()
        );
        let recovered = health.attempt(true, next).unwrap();
        probe.received();
        assert!(health.using_direct());
        drop(probe);
        assert!(health.attempt(true, next).is_none());
        recovered.received();
        assert!(!health.using_direct());
        stale.failed(next);
        recovered.failed(next);
        assert!(!health.attempt(false, next).unwrap().probe);
    }

    #[test]
    fn cancelled_probe_is_immediately_available_to_another_read() {
        let health = Arc::new(MasterHealth::default());
        let now = Instant::now();
        health.attempt(false, now).unwrap().failed(now);
        let due = now + COOLDOWN;
        drop(health.attempt(true, due).unwrap());
        assert!(health.attempt(false, due).is_none());
        assert!(health.attempt(true, due).unwrap().probe);
    }
}
