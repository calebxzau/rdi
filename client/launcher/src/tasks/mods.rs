//! Live Mod downloads are separate from step history. Sample network payload only,
//! so cache hits and the store's final synthetic progress cannot inflate throughput.
use super::{Context, Duration, Instant};
use crate::{content_store::Request, packs::human_file_size as size, upload::publish::human_speed};
use anyhow::Result;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::Future,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct Rate(VecDeque<(Instant, u64)>);
impl Rate {
    fn add(&mut self, now: Instant, bytes: u64) {
        self.0
            .retain(|(at, _)| now.duration_since(*at) < Duration::from_secs(2));
        if let Some((at, n)) = self.0.back_mut()
            && now.duration_since(*at) < Duration::from_millis(200)
        {
            *n += bytes;
        } else {
            self.0.push_back((now, bytes));
        }
    }
    fn speed(&self, now: Instant, start: Instant) -> f64 {
        let bytes: u64 = self
            .0
            .iter()
            .filter(|(at, _)| now.duration_since(*at) < Duration::from_secs(2))
            .map(|(_, n)| n)
            .sum();
        bytes as f64 / now.duration_since(start).as_secs_f64().clamp(0.25, 2.)
    }
}

#[derive(Default)]
struct File {
    name: String,
    phase: String,
    sources: BTreeSet<String>,
    total: Option<u64>,
    bytes: u64,
    pieces: u64,
    finished: u64,
    retries: u32,
    rate: Rate,
    last: Option<Instant>,
}

impl File {
    fn fraction(&self) -> Option<f32> {
        self.total
            .filter(|&t| t > 0)
            .map(|t| (self.bytes as f32 / t as f32).min(1.))
    }
}

struct State {
    start: Instant,
    total: usize,
    done: usize,
    active: BTreeMap<usize, File>,
    rate: Rate,
    received: u64,
    last_received: Option<Instant>,
    phase: String,
    last: String,
}

#[derive(Clone)]
pub(crate) struct Batch(Arc<Mutex<State>>);

// Every file future is scoped independently, including when several are polled
// by the same materialize task. Range workers are polled inside that future.
tokio::task_local! { static CURRENT: (Batch, Option<usize>); }

/// Tokio task locals do not propagate through JoinSet::spawn on their own.
pub(crate) fn inherit<T>(work: impl Future<Output = T>) -> impl Future<Output = T> {
    let parent = CURRENT.try_with(Clone::clone).ok();
    async move {
        match parent {
            Some(scope) => CURRENT.scope(scope, work).await,
            None => work.await,
        }
    }
}

fn update(f: impl FnOnce(&mut File)) {
    let _ = CURRENT.try_with(|(batch, index)| {
        if let Some(index) = index
            && let Some(file) = batch.0.lock().unwrap().active.get_mut(index)
        {
            f(file);
        }
    });
}

pub(crate) fn probe(url: &str) {
    update(|file| {
        file.sources.clear();
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .unwrap_or_default();
        file.phase = format!("检查下载源 {host}");
        file.last = Some(Instant::now());
    });
}

pub(crate) fn begin(total: Option<u64>, pieces: u64, offset: u64) {
    update(|file| {
        file.phase = if pieces == 0 {
            "连接中"
        } else {
            "分段下载"
        }
        .into();
        file.sources.clear();
        file.total = total;
        file.pieces = pieces;
        file.bytes = offset;
        file.finished = 0;
        file.last = Some(Instant::now());
    });
}

pub(crate) fn source(url: &reqwest::Url) {
    update(|file| {
        if let Some(host) = url.host_str() {
            file.sources.insert(host.to_owned());
        }
        file.phase = "下载中".into();
    });
}

pub(crate) fn received(bytes: usize) {
    let _ = CURRENT.try_with(|(batch, index)| {
        let mut state = batch.0.lock().unwrap();
        let now = Instant::now();
        let n = bytes as u64;
        state.rate.add(now, n);
        state.received += n;
        state.last_received = Some(now);
        if let Some(index) = index
            && let Some(file) = state.active.get_mut(index)
        {
            file.rate.add(now, n);
            file.last = Some(now);
            if file.pieces == 0 {
                file.bytes += n;
            }
        }
    });
}

pub(crate) fn piece(bytes: u64) {
    update(|file| {
        file.finished += 1;
        file.bytes += bytes;
    });
}

pub(crate) fn retry(phase: &str) {
    update(|file| {
        file.retries += 1;
        file.phase = phase.into();
    });
}

pub(crate) fn verifying() {
    update(|file| file.phase = "校验中".into());
}

impl Batch {
    pub fn new(total: usize) -> Self {
        Self(Arc::new(Mutex::new(State {
            start: Instant::now(),
            total,
            done: 0,
            active: BTreeMap::new(),
            rate: Rate::default(),
            received: 0,
            last_received: None,
            phase: String::new(),
            last: String::new(),
        })))
    }

    pub async fn track<T>(
        &self,
        index: usize,
        request: &Request,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let name = request
            .relative_path
            .rsplitn(3, '_')
            .nth(2)
            .unwrap_or(&request.relative_path)
            .to_owned();
        self.0.lock().unwrap().active.insert(
            index,
            File {
                name,
                phase: "检查本地文件".into(),
                ..Default::default()
            },
        );
        let started = Instant::now();
        let result = CURRENT.scope((self.clone(), Some(index)), work).await;
        let mut state = self.0.lock().unwrap();
        let file = state.active.remove(&index).unwrap();
        if started.elapsed() >= Duration::from_secs(5) || file.retries > 0 {
            tracing::info!(name=%file.name,elapsed_ms=started.elapsed().as_millis() as u64,hosts=?file.sources,segments=file.pieces,completed=file.finished,bytes=file.bytes,retries=file.retries,phase=%file.phase,"Mod下载耗时");
        }
        if result.is_ok() {
            state.done += 1;
            let mode = if file.sources.is_empty() {
                "本地文件".into()
            } else if file.pieces == 0 {
                "单连接".into()
            } else {
                format!("{}段", file.pieces)
            };
            let hosts = file.sources.into_iter().collect::<Vec<_>>().join(" + ");
            state.last = format!("{} · {mode}", file.name);
            if !hosts.is_empty() {
                state.last.push_str(&format!(" · {hosts}"));
            }
        } else {
            tracing::warn!(name=%file.name,phase=%file.phase,hosts=?file.sources,retries=file.retries,"Mod下载未完成");
        }
        result
    }

    pub(crate) fn phase(&self, phase: impl Into<String>) {
        self.0.lock().unwrap().phase = phase.into();
    }

    pub(crate) fn file_ready(&self) {
        self.0.lock().unwrap().done += 1;
    }

    // Keep multi-step tasks compact. File progress includes verified local files,
    // while the network counters only include payload actually read from a socket.
    fn report(&self, ctx: &Context, previous: &mut (Instant, u64)) {
        let s = self.0.lock().unwrap();
        let now = Instant::now();
        let mut message = s.phase.clone();
        let fraction = (s.total > 0).then(|| {
            message.push_str(&format!(" {}/{}", s.done, s.total));
            let partial: f32 = s.active.values().filter_map(File::fraction).sum();
            if s.done == s.total {
                1.
            } else {
                ((s.done as f32 + partial) / s.total as f32).min(0.99)
            }
        });
        if s.received > 0 || !s.active.is_empty() {
            let idle = now
                .duration_since(s.last_received.unwrap_or(s.start))
                .as_secs();
            let seconds = now.duration_since(previous.0).as_secs_f64().max(0.001);
            let speed = (s.received - previous.1) as f64 / seconds;
            message.push_str(&format!(
                " · 已接收{} · {}",
                size(s.received),
                human_speed(speed)
            ));
            if idle >= 1 && s.received == previous.1 {
                message.push_str(&format!(" · {idle}秒未接收数据"));
            }
            let retries: u64 = s.active.values().map(|f| u64::from(f.retries)).sum();
            if retries > 0 {
                message.push_str(&format!(" · 当前重试{retries}次"));
            }
        } else {
            message.push_str(&format!(
                " · 已用{}秒",
                now.duration_since(s.start).as_secs()
            ));
        }
        *previous = (now, s.received);
        drop(s);
        ctx.report_progress(message, fraction);
    }

    /// Scope the timer to the work itself so a cancellation, error or transition
    /// can never leave a previous download updating the next step.
    pub(crate) async fn watch_files<T>(
        &self,
        ctx: &Context,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let period = Duration::from_secs(1);
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = (Instant::now(), 0);
        self.report(ctx, &mut previous);
        let work = CURRENT.scope((self.clone(), None), work);
        tokio::pin!(work);
        loop {
            tokio::select! {
                biased;
                _ = timer.tick() => self.report(ctx, &mut previous),
                result = &mut work => {
                    if result.is_ok() {
                        self.report(ctx, &mut previous);
                    }
                    return result;
                }
            }
        }
    }

    pub(crate) fn show(&self, ctx: &Context, complete: bool) {
        let now = Instant::now();
        let s = self.0.lock().unwrap();
        let mut fraction = s.done as f32;
        let mut rows = Vec::new();
        for (index, f) in &s.active {
            let ratio = f.fraction();
            fraction += ratio.unwrap_or_default();
            let mut parts = vec![];
            if !f.sources.is_empty() {
                parts.push(human_speed(f.rate.speed(now, s.start)));
                let mut amount = size(f.bytes);
                if let Some(total) = f.total {
                    amount.push_str(&format!("/{}", size(total)));
                }
                parts.push(amount);
                if f.pieces > 0 {
                    parts.push(format!("{}/{}段", f.finished, f.pieces));
                } else {
                    parts.push("单连接".into());
                }
                if f.phase != "下载中" {
                    parts.push(f.phase.clone());
                }
            } else {
                parts.push(f.phase.clone());
            }
            if f.retries > 0 {
                parts.push(format!("重试{}次", f.retries));
            }
            if let Some(last) = f.last
                && now.duration_since(last).as_secs() >= 5
            {
                parts.push(format!("{}秒无进展", now.duration_since(last).as_secs()));
            }
            let hosts = f.sources.iter().cloned().collect::<Vec<_>>().join(" + ");
            let title = if hosts.is_empty() {
                f.name.clone()
            } else {
                format!("{} · {hosts}", f.name)
            };
            rows.push(json!({"key":format!("mod-{index}"),"title":title,"detail":parts.join(" · "),"depth":1,"group":false,"expanded":true,"fraction":ratio.unwrap_or(-1.),"status":1}));
        }
        let message = if complete {
            format!("已完成{}/{}个Mod", s.done, s.total)
        } else {
            format!(
                "已完成{}/{}个Mod · {}",
                s.done,
                s.total,
                human_speed(s.rate.speed(now, s.start))
            )
        };
        let progress = if complete {
            1.
        } else {
            (fraction / s.total.max(1) as f32).min(0.99)
        };
        drop(s);
        ctx.progress(message, Some(progress));
        let mut entries = ctx.manager.0.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == ctx.id) {
            e.mod_rows = rows;
        }
    }

    fn finish(&self, ctx: &Context) {
        let s = self.0.lock().unwrap();
        let average = human_speed(s.received as f64 / s.start.elapsed().as_secs_f64().max(0.001));
        let message = format!("{}个Mod已下载 · 平均{average}", s.total);
        let summary = format!("最后完成 {} · 共接收{}", s.last, size(s.received));
        drop(s);
        let mut entries = ctx.manager.0.lock().unwrap();
        if let Some(e) = entries
            .iter_mut()
            .find(|e| e.id == ctx.id && e.rows.len() == 1)
        {
            e.done_message = Some(message);
            e.mod_summary = Some(summary);
        }
    }

    pub async fn watch(&self, ctx: &Context, work: impl Future<Output = Result<()>>) -> Result<()> {
        let mut timer = tokio::time::interval(Duration::from_millis(250));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(work);
        loop {
            tokio::select! {
                result = &mut work => {
                    self.show(ctx, result.is_ok());
                    if result.is_ok() { self.finish(ctx); }
                    return result;
                }
                _ = timer.tick() => self.show(ctx, false),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::Manager;

    fn request(name: &str) -> Request {
        Request {
            id: name.into(),
            relative_path: format!("{name}_cf_42.jar"),
            size: None,
            digests: vec![],
            sources: vec![],
        }
    }

    #[test]
    fn idle_speed_decays_and_does_not_count_cached_bytes() {
        let mut rate = Rate::default();
        let start = Instant::now();
        rate.add(start, 512);
        rate.add(start + Duration::from_millis(100), 512);
        assert_eq!(rate.speed(start + Duration::from_secs(1), start), 1024.);
        assert_eq!(rate.speed(start + Duration::from_secs(3), start), 0.);
    }

    #[tokio::test]
    async fn cancelled_download_stops_reporting_and_keeps_partial_ranges_distinct() -> Result<()> {
        let tasks = Manager::default();
        let ctx = tasks.begin("下载".into(), "cancel".into()).unwrap();
        let batch = Batch::new(1);
        batch.phase("下载平台文件");
        let work = async {
            batch
                .track(0, &request("partial"), async {
                    begin(Some(8 << 20), 8, 0);
                    received(1 << 20);
                    piece(1 << 20);
                    received(1 << 19);
                    retry("等待重试");
                    batch.report(&ctx, &mut (Instant::now(), 0));
                    let v = tasks.snapshot(ctx.id()).unwrap();
                    assert_eq!(v["fraction"], 0.125);
                    let line = v["message"].as_str().unwrap();
                    assert!(line.contains("1.5MB") && line.contains("重试1次"), "{line}");
                    ctx.cancel.cancel();
                    ctx.cancel.check()
                })
                .await
        };
        assert!(batch.watch_files(&ctx, work).await.is_err());
        let snapshot = tasks
            .wait_snapshot(ctx.id(), 2, Duration::from_millis(1150))
            .await?;
        assert_eq!(snapshot["event_id"], 2);
        assert_eq!(snapshot["fraction"], 0.125);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_downloads_are_scoped_and_cleanup_keeps_summary() -> Result<()> {
        let tasks = Manager::default();
        let ctx = tasks.begin("下载3个Mod".into(), "m".into()).unwrap();
        let batch = Batch::new(3);
        batch
            .watch(&ctx, async {
                batch.track(0, &request("cached"), async { Ok(()) }).await?;
                let a = request("my_mod");
                let b = request("other");
                let gate = tokio::sync::Barrier::new(2);
                let one = batch.track(1, &a, async {
                    begin(Some(6 << 20), 6, 0);
                    source(&"https://a.example/file?secret=test".parse()?);
                    source(&"https://b.example/file".parse()?);
                    received(1 << 20);
                    piece(1 << 20);
                    gate.wait().await;
                    gate.wait().await;
                    Ok(())
                });
                let two = batch.track(2, &b, async {
                    retry("等待重试");
                    begin(Some(4096), 0, 0);
                    source(&"https://c.example/file".parse()?);
                    received(512);
                    gate.wait().await;
                    batch.show(&ctx, false);
                    let v = tasks.snapshot(&ctx.id).unwrap();
                    assert!(v["message"].as_str().unwrap().contains("1/3个Mod"));
                    assert!(!v.to_string().contains("secret"));
                    let rows = v["rows"].as_array().unwrap();
                    assert_eq!(rows.len(), 2);
                    assert_eq!(rows[0]["title"], "my_mod · a.example + b.example");
                    assert!(rows[0]["detail"].as_str().unwrap().contains("1/6段"));
                    assert_eq!(rows[1]["title"], "other · c.example");
                    let detail = rows[1]["detail"].as_str().unwrap();
                    assert!(
                        detail.contains("单连接")
                            && detail.contains("重试1次")
                            && detail.contains("/s")
                    );
                    assert_eq!(rows[1]["fraction"], 0.125);
                    gate.wait().await;
                    Ok(())
                });
                tokio::try_join!(one, two)?;
                Ok(())
            })
            .await?;
        ctx.complete(Ok(()));
        let v = tasks.snapshot(&ctx.id).unwrap();
        assert_eq!(v["rows"].as_array().unwrap().len(), 1);
        assert!(v["message"].as_str().unwrap().contains("平均"));
        assert_eq!(batch.0.lock().unwrap().received, (1 << 20) + 512);
        Ok(())
    }
}
