use crate::model::{HeartbeatData, PresenceState, SessionRequest};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

const HEARTBEAT_EXPIRY: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Presence {
    state: Arc<Mutex<State>>,
}

struct State {
    gateway_healthy: bool,
    sync_required: bool,
    last_heartbeat: Option<Instant>,
    gateway_instance: Option<Uuid>,
    sessions: HashMap<Uuid, SessionRequest>,
    /// Sessions whose host announced it is shutting down: still connected so its final checkpoint
    /// can upload, but no longer joinable or open to takeover.
    leaving: HashMap<Uuid, Uuid>,
}

impl Default for Presence {
    fn default() -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                gateway_healthy: false,
                sync_required: true,
                last_heartbeat: None,
                gateway_instance: None,
                sessions: HashMap::new(),
                leaving: HashMap::new(),
            })),
        }
    }
}

impl State {
    fn check_active_instance(&self, instance: Uuid) -> Result<(), String> {
        if self.gateway_instance != Some(instance) {
            return Err("stale gateway instance".into());
        }
        Ok(())
    }
}

impl Presence {
    #[cfg(test)]
    pub async fn heartbeat(&self, instance: Uuid, previous: Option<Uuid>) -> Result<bool, Uuid> {
        self.heartbeat_status(instance, previous)
            .await
            .map(|status| status.sync_required)
    }

    /// A replacement must have observed the instance it is replacing. A delayed
    /// first heartbeat cannot displace a running gateway, even after clock rollback.
    pub async fn heartbeat_status(
        &self,
        instance: Uuid,
        previous: Option<Uuid>,
    ) -> Result<HeartbeatData, Uuid> {
        let mut state = self.state.lock().await;
        if let Some(active) = state.gateway_instance
            && active != instance
            && previous != Some(active)
        {
            return Err(active);
        }
        if state.gateway_instance != Some(instance) {
            state.gateway_instance = Some(instance);
            state.sync_required = true;
        }
        expire(&mut state);
        state.gateway_healthy = true;
        state.last_heartbeat = Some(Instant::now());
        Ok(HeartbeatData {
            sync_required: state.sync_required,
            leaving_count: state.leaving.len(),
        })
    }

    pub async fn sync(&self, instance: Uuid, sessions: Vec<SessionRequest>) -> Result<(), String> {
        let mut state = self.state.lock().await;
        state.check_active_instance(instance)?;
        expire(&mut state);
        if !state.gateway_healthy {
            return Err("gateway heartbeat has not been received".into());
        }
        state.sessions = sessions
            .into_iter()
            .map(|session| (session.host_id, session))
            .collect();
        let State {
            sessions, leaving, ..
        } = &mut *state;
        leaving
            .retain(|host, session| sessions.get(host).is_some_and(|s| s.session_id == *session));
        state.sync_required = false;
        Ok(())
    }

    pub async fn online(
        &self,
        instance: Uuid,
        host_id: Uuid,
        session: SessionRequest,
    ) -> Result<(), String> {
        let mut state = self.state.lock().await;
        state.check_active_instance(instance)?;
        expire(&mut state);
        if !state.gateway_healthy || state.sync_required {
            return Err("gateway synchronization is required".into());
        }
        if state.leaving.get(&host_id) != Some(&session.session_id) {
            state.leaving.remove(&host_id);
        }
        state.sessions.insert(host_id, session);
        Ok(())
    }

    /// Marks the host's current session as shutting down; false when `session_id` is not current.
    pub async fn leaving(&self, host_id: Uuid, session_id: Uuid) -> bool {
        let mut state = self.state.lock().await;
        expire(&mut state);
        let current = state.gateway_healthy
            && !state.sync_required
            && state
                .sessions
                .get(&host_id)
                .is_some_and(|session| session.session_id == session_id);
        if current {
            state.leaving.insert(host_id, session_id);
        }
        current
    }

    pub async fn offline(
        &self,
        instance: Uuid,
        host_id: Uuid,
        session_id: Uuid,
    ) -> Result<(), String> {
        let mut state = self.state.lock().await;
        state.check_active_instance(instance)?;
        if state
            .sessions
            .get(&host_id)
            .is_some_and(|session| session.session_id == session_id)
        {
            state.sessions.remove(&host_id);
            state.leaving.remove(&host_id);
        }
        Ok(())
    }

    pub async fn is_instance_accepted(&self, instance: Uuid) -> bool {
        let state = self.state.lock().await;
        state.check_active_instance(instance).is_ok()
    }

    pub async fn state_for(&self, host_id: Uuid) -> (PresenceState, Option<u16>) {
        let mut state = self.state.lock().await;
        expire(&mut state);
        if !state.gateway_healthy || state.sync_required {
            return (PresenceState::Unavailable, None);
        }
        match state.sessions.get(&host_id) {
            Some(session) if state.leaving.get(&host_id) == Some(&session.session_id) => {
                (PresenceState::Leaving, None)
            }
            Some(session) => (PresenceState::Online, Some(session.game_port)),
            None => (PresenceState::Offline, None),
        }
    }

    pub async fn is_healthy(&self) -> bool {
        let mut state = self.state.lock().await;
        expire(&mut state);
        state.gateway_healthy
    }

    pub async fn has_active_session(&self, host_id: Uuid, session_id: Uuid) -> bool {
        let mut state = self.state.lock().await;
        expire(&mut state);
        state.gateway_healthy
            && !state.sync_required
            && state
                .sessions
                .get(&host_id)
                .is_some_and(|session| session.session_id == session_id)
    }
}

fn expire(state: &mut State) {
    expire_at(state, Instant::now());
}

fn expire_at(state: &mut State, now: Instant) {
    if state
        .last_heartbeat
        .is_some_and(|last| now.duration_since(last) > HEARTBEAT_EXPIRY)
    {
        state.gateway_healthy = false;
        state.sync_required = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GW: Uuid = Uuid::from_u128(0x019aa000000070008000000000000001);

    fn session(host_id: Uuid, session_id: Uuid) -> SessionRequest {
        SessionRequest {
            host_id,
            session_id,
            game_port: 26000,
        }
    }

    #[tokio::test]
    async fn a_leaving_session_keeps_uploading_until_it_goes_offline() {
        let presence = Presence::default();
        let host_id = Uuid::now_v7();
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        presence.heartbeat(GW, None).await.unwrap();
        presence.sync(GW, vec![]).await.unwrap();
        presence
            .online(GW, host_id, session(host_id, first))
            .await
            .unwrap();
        assert!(!presence.leaving(host_id, second).await);
        assert!(presence.leaving(host_id, first).await);
        assert!(matches!(
            presence.state_for(host_id).await,
            (PresenceState::Leaving, None)
        ));
        assert!(presence.has_active_session(host_id, first).await);
        assert_eq!(
            presence
                .heartbeat_status(GW, None)
                .await
                .unwrap()
                .leaving_count,
            1
        );
        // A gateway resync that still lists the session keeps the mark.
        presence
            .sync(GW, vec![session(host_id, first)])
            .await
            .unwrap();
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Leaving
        ));
        presence.offline(GW, host_id, first).await.unwrap();
        assert_eq!(
            presence
                .heartbeat_status(GW, None)
                .await
                .unwrap()
                .leaving_count,
            0
        );
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Offline
        ));

        presence
            .online(GW, host_id, session(host_id, first))
            .await
            .unwrap();
        assert!(presence.leaving(host_id, first).await);
        // The next host's session is online, not leaving.
        presence
            .online(GW, host_id, session(host_id, second))
            .await
            .unwrap();
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Online
        ));
    }

    #[tokio::test]
    async fn requires_sync_and_ignores_stale_offline() {
        let presence = Presence::default();
        let host_id = Uuid::now_v7();
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        assert!(presence.heartbeat(GW, None).await.unwrap());
        presence.sync(GW, vec![]).await.unwrap();
        presence
            .online(GW, host_id, session(host_id, first))
            .await
            .unwrap();
        presence
            .online(GW, host_id, session(host_id, second))
            .await
            .unwrap();
        presence.offline(GW, host_id, first).await.unwrap();
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Online
        ));
        presence.offline(GW, host_id, second).await.unwrap();
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Offline
        ));
    }

    #[tokio::test]
    async fn heartbeat_expiry_is_strict() {
        let presence = Presence::default();
        presence.heartbeat(GW, None).await.unwrap();
        presence.sync(GW, vec![]).await.unwrap();
        let mut state = presence.state.lock().await;
        let deadline = state.last_heartbeat.unwrap() + HEARTBEAT_EXPIRY;
        expire_at(&mut state, deadline - Duration::from_nanos(1));
        assert!(!state.sync_required);
        expire_at(&mut state, deadline);
        assert!(!state.sync_required);
        expire_at(&mut state, deadline + Duration::from_nanos(1));
        assert!(state.sync_required);
    }

    #[tokio::test]
    async fn heartbeat_after_expiry_requires_full_sync() {
        let presence = Presence::default();
        let host_id = Uuid::now_v7();
        presence.heartbeat(GW, None).await.unwrap();
        presence.sync(GW, vec![]).await.unwrap();
        presence
            .online(GW, host_id, session(host_id, Uuid::now_v7()))
            .await
            .unwrap();
        {
            let mut state = presence.state.lock().await;
            state.last_heartbeat = Some(Instant::now() - HEARTBEAT_EXPIRY - Duration::from_secs(1));
        }
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Unavailable
        ));
        assert!(presence.heartbeat(GW, None).await.unwrap());
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Unavailable
        ));
        presence.sync(GW, vec![]).await.unwrap();
        assert!(matches!(
            presence.state_for(host_id).await.0,
            PresenceState::Offline
        ));
    }

    #[tokio::test]
    async fn gateway_instance_switch_forces_sync_and_fences_stale_requests() {
        let presence = Presence::default();
        let host_a = Uuid::now_v7();
        let host_b = Uuid::now_v7();
        let s1 = Uuid::now_v7();
        let s2 = Uuid::now_v7();
        let g1 = Uuid::now_v7();
        let g2 = Uuid::now_v7();

        // G1 boots, syncs, registers host_a/s1.
        assert!(presence.heartbeat(g1, None).await.unwrap());
        presence.sync(g1, vec![]).await.unwrap();
        presence
            .online(g1, host_a, session(host_a, s1))
            .await
            .unwrap();
        assert!(matches!(
            presence.state_for(host_a).await,
            (PresenceState::Online, Some(26000))
        ));

        // G2 restarts immediately (<1s later): master detects new instance and requires sync!
        assert_eq!(presence.heartbeat(g2, None).await, Err(g1));
        assert!(presence.heartbeat(g2, Some(g1)).await.unwrap());
        assert_eq!(presence.heartbeat(Uuid::now_v7(), Some(g1)).await, Err(g2));
        assert!(matches!(
            presence.state_for(host_a).await,
            (PresenceState::Unavailable, None)
        ));

        // Stale requests from retired G1 are rejected (cannot resurrect or wipe!).
        assert!(presence.heartbeat(g1, None).await.is_err());
        assert!(presence.sync(g1, vec![session(host_a, s1)]).await.is_err());
        assert!(
            presence
                .online(g1, host_a, session(host_a, s1))
                .await
                .is_err()
        );
        assert!(!presence.is_instance_accepted(g1).await);
        assert!(presence.is_instance_accepted(g2).await);

        // G2 finishes empty snapshot -> host_a is Offline, host_b comes Online on G2.
        presence.sync(g2, vec![]).await.unwrap();
        assert!(matches!(
            presence.state_for(host_a).await,
            (PresenceState::Offline, None)
        ));
        presence
            .online(g2, host_b, session(host_b, s2))
            .await
            .unwrap();

        // Late DELETE from G1 or for old session s1 cannot touch host_b/s2.
        assert!(presence.offline(g1, host_b, s2).await.is_err());
        presence.offline(g2, host_b, s1).await.unwrap();
        assert!(matches!(
            presence.state_for(host_b).await,
            (PresenceState::Online, Some(26000))
        ));
    }
}
