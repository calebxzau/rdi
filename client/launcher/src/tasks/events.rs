//! Task updates for MCP. Read the history and subscribe under the same manager lock.
use super::{Context, Manager};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use tokio::sync::watch;

pub(super) struct Events {
    signal: watch::Sender<u64>,
    history: VecDeque<(u64, String)>,
    expired_through: u64,
    transfer: Option<Transfer>,
    details: Option<Value>,
}
impl Default for Events {
    fn default() -> Self {
        Self {
            signal: watch::channel(0).0,
            history: VecDeque::new(),
            expired_through: 0,
            transfer: None,
            details: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn wait_replays_missed_events_and_wakes_early() {
        let tasks = Manager::default();
        let ctx = tasks.begin("task".into(), "task".into()).unwrap();
        let wait = tasks.wait_snapshot(&ctx.id, 0, Duration::from_secs(25));
        let produce = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            ctx.progress("loading", Some(0.5));
            ctx.event("Dialog detected");
        };
        let (snapshot, ()) = tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(wait, produce) })
            .await
            .unwrap();
        assert_eq!(snapshot.unwrap()["events"], json!(["Dialog detected"]));
        ctx.event("Recovered");
        let next = tasks.wait_snapshot(&ctx.id, 1, Duration::ZERO).await.unwrap();
        assert_eq!(next["events"], json!(["Recovered"]));
        assert_eq!(next["event_id"], 2);
        let empty = tasks.wait_snapshot(&ctx.id, 2, Duration::from_millis(1)).await.unwrap();
        assert_eq!(empty["events"], json!([]));
        ctx.complete(Ok(()));
        assert_eq!(tasks.wait_snapshot(&ctx.id, 3, Duration::from_secs(1)).await.unwrap()["status"], 2);
    }

    #[tokio::test]
    async fn progress_updates_do_not_expire_step_history_or_replace_terminal_status() {
        let tasks = Manager::default();
        let ctx = tasks.begin("download".into(), "download".into()).unwrap();
        ctx.event("Started");
        for _ in 0..80 {
            ctx.report_progress("Waiting", None);
        }
        let snapshot = tasks.wait_snapshot(ctx.id(), 0, Duration::ZERO).await.unwrap();
        assert_eq!(snapshot["events"], json!(["Started"]));
        assert_eq!(snapshot["event_id"], 81);
        for index in 0..32 {
            ctx.event(format!("Event {index}"));
        }
        let expired = tasks.wait_snapshot(ctx.id(), 0, Duration::ZERO).await.unwrap();
        assert!(expired["events"][0].as_str().unwrap().contains("expired"));
        let retained = tasks.wait_snapshot(ctx.id(), 1, Duration::ZERO).await.unwrap();
        assert_eq!(retained["events"][0], "Event 0");
        ctx.complete(Err(anyhow::anyhow!("failed")));
        ctx.report_progress("late", Some(0.5));
        let terminal = tasks.wait_snapshot(ctx.id(), 114, Duration::ZERO).await.unwrap();
        assert_eq!(terminal["event_id"], 114);
        assert_eq!(terminal["status"], 3);
        assert_eq!(terminal["message"], "任务失败");
    }

    #[tokio::test]
    async fn acknowledged_bytes_and_recovery() {
        let tasks = Manager::default();
        let ctx = tasks.begin("upload".into(), "upload".into()).unwrap();
        ctx.upload_start(500, 1000);
        ctx.upload_progress(650);
        ctx.upload_progress(550);
        let mut guard = tasks.0.lock().unwrap();
        let e = &mut guard[0].events;
        let t = e.transfer.as_mut().unwrap();
        let time = t.start + Duration::from_secs(10);
        let progress = t.snapshot(time);
        assert_eq!(progress["completed"], 650);
        assert_eq!(progress["average"], 15.0);
        assert_eq!(progress["speed"], 15.0);
        assert_eq!(progress["eta"], 24);
        assert_eq!(t.snapshot(time + Duration::from_secs(7))["eta"], Value::Null);
        t.last -= Duration::from_secs(61);
        drop(guard);
        let stale = tasks.wait_snapshot(&ctx.id, 1, Duration::ZERO).await.unwrap();
        assert!(stale["events"][0].as_str().unwrap().contains("60 seconds"));
        ctx.upload_retry();
        ctx.upload_retry();
        ctx.upload_progress(800);
        let recovered = tasks.wait_snapshot(&ctx.id, 2, Duration::ZERO).await.unwrap();
        assert_eq!(recovered["transfer"]["retries"], 2);
        assert_eq!(recovered["events"][1], "Upload progress resumed.");
    }
}
impl Events {
    pub(super) fn record(&mut self, message: String) {
        self.notify(Some(message));
    }
    pub(super) fn notify(&mut self, message: Option<String>) {
        let id = *self.signal.borrow() + 1;
        // Progress changes the current snapshot. Only replayable messages need history.
        if let Some(message) = message {
            if self.history.len() == 32 {
                self.expired_through = self.history.pop_front().unwrap().0;
            }
            self.history.push_back((id, message));
        }
        self.signal.send_replace(id);
    }
    pub(super) fn step(&mut self, index: usize) {
        self.transfer = None;
        self.record(format!("Started step {}.", index + 1));
    }
    fn check_idle(&mut self, now: Instant) -> Option<Instant> {
        let t = self.transfer.as_mut()?;
        if t.idle || t.done == t.total {
            return None;
        }
        let deadline = t.last + Duration::from_secs(60);
        if now < deadline {
            return Some(deadline);
        }
        t.idle = true;
        self.record("No upload part has been acknowledged for 60 seconds. A slow connection may still be sending data.".into());
        None
    }
}

struct Transfer {
    start: Instant,
    last: Instant,
    initial: u64,
    done: u64,
    total: u64,
    retries: u64,
    consecutive: u64,
    idle: bool,
    samples: VecDeque<(Instant, u64)>,
}

impl Transfer {
    fn snapshot(&self, now: Instant) -> Value {
        let now = if self.done == self.total { self.last } else { now };
        let seconds = now.duration_since(self.start).as_secs_f64().max(0.001);
        let recent: u64 = self
            .samples
            .iter()
            .filter(|(at, _)| now.duration_since(*at) < Duration::from_secs(15))
            .map(|(_, n)| n)
            .sum();
        let speed = recent as f64 / seconds.min(15.);
        let average = (self.done - self.initial) as f64 / seconds;
        let eta = (speed > 0.).then(|| ((self.total - self.done) as f64 / speed).ceil() as u64);
        json!({"completed":self.done,"total":self.total,"speed":speed,"average":average,"eta":eta,
               "idle":now.duration_since(self.last).as_secs(),"retries":self.retries})
    }
}
impl Context {
    fn update_events(&self, f: impl FnOnce(&mut Events)) {
        if let Some(entry) = self.manager.0.lock().unwrap().iter_mut().find(|e| e.id == self.id && e.status < 2) {
            f(&mut entry.events);
        }
    }
    pub fn event(&self, message: impl Into<String>) {
        self.update_events(|e| e.record(message.into()));
    }
    pub(crate) fn details(&self, details: Value) {
        self.manager.update_details(&self.id, details);
    }
    pub fn upload_start(&self, initial: u64, total: u64) {
        let now = Instant::now();
        self.update_events(|e| {
            e.transfer = Some(Transfer {
                start: now,
                last: now,
                initial,
                done: initial,
                total,
                retries: 0,
                consecutive: 0,
                idle: false,
                samples: VecDeque::new(),
            });
            e.record("Started uploading the archive.".into());
        });
    }
    pub fn upload_retry(&self) {
        self.update_events(|e| {
            if let Some(t) = &mut e.transfer {
                t.retries += 1;
                t.consecutive += 1;
                if t.consecutive == 2 {
                    e.record("Repeated upload failures. Retrying.".into());
                }
            }
        });
    }
    pub fn upload_progress(&self, done: u64) {
        self.update_events(|e| {
            let now = Instant::now();
            e.check_idle(now);
            let Some(t) = &mut e.transfer else { return };
            let done = done.min(t.total);
            if done <= t.done {
                return;
            }
            let recovered = t.idle || t.consecutive >= 2;
            t.idle = false;
            t.consecutive = 0;
            t.last = now;
            let delta = done - t.done;
            t.done = done;
            while t
                .samples
                .front()
                .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(15))
            {
                t.samples.pop_front();
            }
            if let Some((at, n)) = t.samples.back_mut()
                && now.duration_since(*at) < Duration::from_millis(250)
            {
                *n += delta;
            } else {
                t.samples.push_back((now, delta));
            }
            if recovered {
                e.record("Upload progress resumed.".into());
            }
        })
    }
}
impl Manager {
    pub(crate) fn update_details(&self, id: &str, details: Value) {
        let mut entries = self.0.lock().unwrap();
        if let Some(entry) = entries.iter_mut().find(|e| e.id == id)
            && entry.events.details.as_ref() != Some(&details)
        {
            entry.events.details = Some(details);
            entry.events.notify(None);
        }
    }

    pub async fn wait_snapshot(&self, id: &str, after: u64, wait: Duration) -> Result<Value> {
        let until = Instant::now() + wait;
        loop {
            let (mut signal, deadline) = {
                let mut entries = self.0.lock().unwrap();
                let entry = entries
                    .iter_mut()
                    .find(|e| e.id == id)
                    .with_context(|| format!("找不到这个任务：{id}"))?;
                let now = Instant::now();
                let idle = if entry.status < 2 { entry.events.check_idle(now) } else { None };
                let events = &entry.events;
                let current = *events.signal.borrow();
                ensure!(after <= current, "The event number exceeds the last event for this task.");
                if current > after || entry.status >= 2 || now >= until {
                    let mut value = entry.snapshot();
                    value["event_id"] = json!(current);
                    let mut messages = Vec::new();
                    if after < events.expired_through {
                        messages.push("Earlier events expired. Showing the most recent updates.");
                    }
                    messages.extend(events.history.iter().filter(|(id, _)| *id > after).map(|(_, text)| text.as_str()));
                    value["events"] = json!(messages);
                    if let Some(details) = &events.details {
                        value["details"] = details.clone();
                        value["cancel_requested"] = json!(entry.cancel.cancelled());
                    }
                    if let Some(t) = &events.transfer
                        && entry.status < 2
                    {
                        value["transfer"] = t.snapshot(now);
                    }
                    return Ok(value);
                }
                (events.signal.subscribe(), idle.unwrap_or(until).min(until))
            };
            let _ = tokio::time::timeout_at(deadline.into(), signal.changed()).await;
        }
    }
}
