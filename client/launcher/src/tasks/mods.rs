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

struct State {
    start: Instant,
    total: usize,
    done: usize,
    active: BTreeMap<usize, File>,
    rate: Rate,
    received: u64,
    last: String,
}

#[derive(Clone)]
pub(crate) struct Batch(Arc<Mutex<State>>);

// Every file future is scoped independently, including when several are polled
// by the same materialize task. Range workers are polled inside that future.
tokio::task_local! { static CURRENT: (Batch, usize); }

fn update(f: impl FnOnce(&mut File)) {
    let _ = CURRENT.try_with(|(batch, index)| {
        if let Some(file) = batch.0.lock().unwrap().active.get_mut(index) {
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
        if let Some(file) = state.active.get_mut(index) {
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
        let result = CURRENT.scope((self.clone(), index), work).await;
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

    pub(crate) fn show(&self, ctx: &Context, complete: bool) {
        let now = Instant::now();
        let s = self.0.lock().unwrap();
        let mut fraction = s.done as f32;
        let mut rows = Vec::new();
        for (index, f) in &s.active {
            let ratio = f
                .total
                .filter(|&t| t > 0)
                .map(|t| (f.bytes as f32 / t as f32).min(1.));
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
