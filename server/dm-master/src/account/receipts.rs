//! Transient mail progress. Committed receipts remain authoritative on reconnect.
use super::{Accounts, Error, Result, valid_oid};
use axum::{
    extract::{Path, State},
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::stream;
use std::{
    collections::HashMap,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

#[derive(Clone, Debug, PartialEq)]
enum Progress {
    Receiving,
    Processing,
    Finished(bool, String),
}

impl Progress {
    fn event(&self) -> Event {
        let event = Event::default();
        match self {
            Self::Receiving => event.event("receiving").data("{}"),
            Self::Processing => event.event("processing").data("{}"),
            Self::Finished(ok, msg) => event
                .event(if *ok { "success" } else { "failed" })
                .data(serde_json::json!({"message": msg}).to_string()),
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Registry(Arc<Mutex<HashMap<String, (watch::Sender<Progress>, usize)>>>);

pub(super) struct Subscription {
    registry: Registry,
    id: String,
    rx: watch::Receiver<Progress>,
}

impl Registry {
    pub(super) fn track(&self, id: &str) -> Subscription {
        let mut map = self.0.lock().unwrap();
        let (tx, count) = map
            .entry(id.to_owned())
            .or_insert_with(|| (watch::Sender::new(Progress::Receiving), 0));
        *count += 1;
        Subscription {
            registry: self.clone(),
            id: id.into(),
            rx: tx.subscribe(),
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut map = self.registry.0.lock().unwrap();
        let count = &mut map.get_mut(&self.id).unwrap().1;
        *count -= 1;
        if *count == 0 {
            map.remove(&self.id);
        }
    }
}

impl Subscription {
    pub(super) fn processing(&self) {
        self.registry.0.lock().unwrap()[&self.id]
            .0
            .send_if_modified(|state| {
                if *state != Progress::Receiving {
                    return false;
                }
                *state = Progress::Processing;
                true
            });
    }

    pub(super) fn finish(&self, status: &str, msg: &str) {
        self.registry.0.lock().unwrap()[&self.id]
            .0
            .send_replace(Progress::Finished(status == "success", msg.into()));
    }
}

pub(super) async fn events(
    State(service): State<Accounts>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse> {
    let id = id.to_ascii_lowercase();
    if !valid_oid(&id) {
        return Err(Error::Invalid("回执ID格式错误"));
    }
    // Subscribe before querying so a commit during the SELECT cannot be missed.
    let sub = service.receipts.track(&id);
    let saved: Option<(String, String)> = sqlx::query_as(
        "SELECT status,msg FROM public.receipt WHERE receipt_id=$1 AND msg IS NOT NULL AND (expires_at IS NULL OR expires_at > now())"
    ).bind(&id).fetch_optional(&service.pool).await?;
    if let Some((status, msg)) = saved {
        sub.finish(&status, &msg);
    }
    let stream = stream::unfold(Some((sub, true)), |next| async move {
        let (mut sub, first) = next?;
        if !first {
            tokio::time::timeout(Duration::from_secs(300), sub.rx.changed())
                .await
                .ok()?
                .ok()?;
        }
        let state = sub.rx.borrow_and_update().clone();
        let next = (!matches!(state, Progress::Finished(..))).then_some((sub, false));
        Some((Ok::<_, Infallible>(state.event()), next))
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn snapshots_survive_reconnect_and_release_the_last_listener() {
        let registry = Registry::default();
        let mut first = registry.track("a");
        assert_eq!(*first.rx.borrow(), Progress::Receiving);
        let worker = registry.track("a");
        worker.processing();
        first.rx.changed().await.unwrap();
        drop(first);
        let mut second = registry.track("a");
        assert_eq!(*second.rx.borrow(), Progress::Processing);
        worker.finish("failed", "昵称被占用");
        drop(worker);
        second.rx.changed().await.unwrap();
        assert_eq!(
            *second.rx.borrow(),
            Progress::Finished(false, "昵称被占用".into())
        );
        drop(second);
        assert!(registry.0.lock().unwrap().is_empty());
    }
}
