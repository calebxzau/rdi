//! FileDownloader contract: invocation-owned partials, ordered sources, validated range queue.
use crate::{
    download_policy,
    tasks::{Cancellation, mods},
};
use anyhow::{Context, Result, ensure};
use reqwest::{
    Client, Response,
    header::{CONTENT_RANGE, ETAG, HeaderMap, LAST_MODIFIED},
};
use std::ops::{Deref, DerefMut};
use std::{
    collections::HashMap,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
const PIECE: u64 = 1024 * 1024;
static TRANSFERS: Semaphore = Semaphore::const_new(64);
#[derive(Debug)]
struct FatalError;
impl std::fmt::Display for FatalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("下载额度不足，请稍后再试")
    }
}
impl std::error::Error for FatalError {}

#[derive(Debug)]
struct RetryAfter(u64);
impl std::fmt::Display for RetryAfter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("下载请求过于频繁")
    }
}
impl std::error::Error for RetryAfter {}
#[derive(Debug)]
struct ValidationFailure(String);
impl std::fmt::Display for ValidationFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ValidationFailure {}
#[derive(Clone, Default)]
pub struct Source {
    pub url: String,
    pub headers: HeaderMap,
    pub server: Option<crate::api::server::ServerApi>,
}
#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub bytes: u64,
    pub total: Option<u64>,
    pub speed: f64,
}
#[derive(Clone)]
pub struct Downloader {
    pub http: Client,
}
const THRESHOLD: u64 = 4 * PIECE;
enum Probe {
    Range(usize),
    Full(usize, LimitedResponse),
    Throttled(usize, u64),
    Unavailable,
}
type Probes = tokio::task::JoinSet<Result<Probe>>;

fn supports_probe(source: &Source) -> bool {
    !source.url.contains("://bmclapi2.bangbang93.com/")
}

#[derive(Default)]
struct Resume {
    url: String,
    identity: Option<String>,
    total: Option<u64>,
}
static TARGETS: OnceLock<Mutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> = OnceLock::new();
static HOSTS: OnceLock<Mutex<HashMap<String, Arc<Semaphore>>>> = OnceLock::new();
fn target_lock(path: &Path) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = TARGETS.get_or_init(Default::default).lock().unwrap();
    map.retain(|_, v| v.strong_count() > 0);
    if let Some(lock) = map.get(path).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    map.insert(path.into(), Arc::downgrade(&lock));
    lock
}
fn host_limit(url: &str) -> Arc<Semaphore> {
    let host = reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    let n = if host == "bmclapi2.bangbang93.com" {
        8
    } else {
        24
    };
    HOSTS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .entry(host)
        .or_insert_with(|| Arc::new(Semaphore::new(n)))
        .clone()
}
pub async fn cancellable<T>(
    cancel: &Cancellation,
    future: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    tokio::pin!(future);
    loop {
        cancel.check()?;
        tokio::select! {value=&mut future=>return value, _=tokio::time::sleep(Duration::from_millis(25))=>{}}
    }
}
fn identity(r: &Response) -> Option<String> {
    r.headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.starts_with("W/") && !v.is_empty())
        .or_else(|| r.headers().get(LAST_MODIFIED).and_then(|v| v.to_str().ok()))
        .map(str::to_owned)
}
/// Kotlin `contentType.match(ContentType.Application.Json)`: only `application/json`, with any
/// parameters. CurseForge's CDN labels some zips `application/x-amz-json-1.0`; those are files.
pub fn json_response(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|raw| {
        raw.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
    })
}
pub fn content_range(raw: &str) -> Option<(u64, u64, u64)> {
    let (unit, rest) = raw.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let (a, b, total) = (a.parse().ok()?, b.parse().ok()?, total.parse().ok()?);
    (a <= b && b < total).then_some((a, b, total))
}
fn response_range(r: &Response) -> Option<(u64, u64, u64)> {
    content_range(r.headers().get(CONTENT_RANGE)?.to_str().ok()?)
}
fn remove_temp(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error,"清理下载临时文件失败");
    }
}
struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        remove_temp(&self.0);
    }
}
struct LimitedResponse {
    response: Response,
    _permit: tokio::sync::OwnedSemaphorePermit,
    _global: tokio::sync::SemaphorePermit<'static>,
}
impl Deref for LimitedResponse {
    type Target = Response;
    fn deref(&self) -> &Response {
        &self.response
    }
}
impl DerefMut for LimitedResponse {
    fn deref_mut(&mut self) -> &mut Response {
        &mut self.response
    }
}
impl Downloader {
    async fn send(
        &self,
        source: &Source,
        method: reqwest::Method,
        range: Option<(u64, Option<u64>)>,
        if_range: Option<&str>,
        timeout: Duration,
    ) -> Result<LimitedResponse> {
        let _global = TRANSFERS.acquire().await?;
        let _permit = host_limit(&source.url).acquire_owned().await?;
        let http = source.server.as_ref().map_or_else(|| self.http.clone(), |server| server.clients.api());
        let mut request = http
            .request(method, &source.url)
            .headers(source.headers.clone())
            .header("Accept-Encoding", "identity")
            .timeout(timeout);
        if let Some((a, b)) = range {
            request = request.header(
                "Range",
                format!("bytes={a}-{}", b.map(|v| v.to_string()).unwrap_or_default()),
            );
        }
        if let Some(v) = if_range {
            request = request.header("If-Range", v);
        }
        let jwt = if let Some(server) = &source.server {
            let jwt = server.download_jwt(&source.url).await?;
            if let Some(jwt) = &jwt {
                request = request.bearer_auth(jwt);
            }
            jwt
        } else {
            None
        };
        let response = request.send().await.map_err(|_| {
            download_policy::failure(&source.url, true, None);
            std::io::Error::other("下载连接失败")
        })?;
        if let (Some(server), Some(jwt)) = (&source.server, jwt) {
            anyhow::ensure!(!response.status().is_redirection(), "服务器拒绝重定向");
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                server.renew_after_401(&jwt).await?;
                anyhow::bail!("登录已恢复，请重试下载");
            }
        }
        if response.status() == 403
            && response
                .headers()
                .get("X-RDI-Error-Code")
                .is_some_and(|v| v == "DOWNLOAD_QUOTA_EXCEEDED")
        {
            return Err(FatalError.into());
        }
        if response.status() == 429 {
            let delay = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(1)
                .saturating_mul(1000);
            download_policy::failure(&source.url, true, Some(delay));
            return Err(RetryAfter(delay).into());
        }
        Ok(LimitedResponse {
            response,
            _permit,
            _global,
        })
    }
    fn probes(
        &self,
        sources: &[&Source],
        total: u64,
        skip: Option<usize>,
        timeout: Duration,
    ) -> Probes {
        let mut probes = Probes::new();
        for (index, &source) in sources.iter().enumerate() {
            if Some(index) == skip || !supports_probe(source) {
                continue;
            }
            let downloader = self.clone();
            let source = source.clone();
            probes.spawn(async move {
                // Bound only time to headers. A server ignoring Range may send a usable full body.
                let request = downloader.send(
                    &source,
                    reqwest::Method::GET,
                    Some((0, Some(0))),
                    None,
                    timeout,
                );
                match tokio::time::timeout(Duration::from_secs(5), request).await {
                    Ok(Ok(r)) if r.status() == 206 && response_range(&r) == Some((0, 0, total)) => {
                        Ok(Probe::Range(index))
                    }
                    Ok(Ok(r))
                        if skip.is_none()
                            && r.status() == 200
                            && r.content_length() == Some(total) =>
                    {
                        Ok(Probe::Full(index, r))
                    }
                    Ok(Err(error)) if error.is::<FatalError>() => Err(error),
                    Ok(Err(error)) => match error.downcast_ref::<RetryAfter>() {
                        Some(retry) => Ok(Probe::Throttled(index, retry.0)),
                        None => Ok(Probe::Unavailable),
                    },
                    _ => Ok(Probe::Unavailable),
                }
            });
        }
        probes
    }
    /// One ordinary GET into caller-owned staging. No Range probe, resume or retry.
    pub(crate) async fn stream_once(
        &self,
        source: &Source,
        size: u64,
        path: &Path,
        cancel: &Cancellation,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<()> {
        cancellable(cancel, self.stream(
            source, Some(size), None, path, &mut Resume::default(), cancel, progress,
            Duration::from_secs(600),
        )).await
    }

    async fn stream(
        &self,
        source: &Source,
        known: Option<u64>,
        mut first: Option<LimitedResponse>,
        path: &Path,
        resume: &mut Resume,
        cancel: &Cancellation,
        progress: &(dyn Fn(Progress) + Sync),
        timeout: Duration,
    ) -> Result<()> {
        let existing = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let mut offset = if existing > 0
            && first.is_none()
            && supports_probe(source)
            && resume.url == source.url
            && resume.identity.is_some()
            && resume
                .total
                .is_some_and(|n| existing < n && known.is_none_or(|k| k == n))
        {
            existing
        } else {
            0
        };
        for clean in 0..2 {
            mods::begin(known, 0, offset);
            let initial_request = first.is_some();
            let mut response = match first.take() {
                Some(r) => r,
                None => {
                    self.send(
                        source,
                        reqwest::Method::GET,
                        (offset > 0).then_some((offset, None)),
                        if offset > 0 {
                            resume.identity.as_deref()
                        } else {
                            None
                        },
                        timeout,
                    )
                    .await?
                }
            };
            let response_id = identity(&response);
            if offset > 0 && response.status() == 200 {
                // A failed If-Range already returns the replacement file.
                offset = 0;
            } else if offset > 0
                && (response.status() != 206
                    || response_range(&response) != resume.total.map(|n| (offset, n - 1, n))
                    || response_id != resume.identity)
            {
                ensure!(clean == 0, "下载续传内容已变化");
                offset = 0;
                remove_temp(path);
                *resume = Resume::default();
                continue;
            }
            if !response.status().is_success()
                || (offset == 0 && response.status() == 206 && !initial_request)
            {
                let status = response.status().as_u16();
                let host_failure = status >= 500;
                download_policy::failure(&source.url, host_failure, None);
                return Err(
                    std::io::Error::other(format!("下载服务器返回错误状态{status}")).into(),
                );
            }
            ensure!(
                !json_response(
                    response
                        .headers()
                        .get("content-type")
                        .and_then(|h| h.to_str().ok())
                ),
                "下载地址返回了JSON"
            );
            let total = if offset > 0 {
                resume.total
            } else if response.status() == 206 {
                let (a, b, n) = response_range(&response).context("下载分段响应无效")?;
                ensure!(a == 0 && b + 1 == n && n <= THRESHOLD, "下载分段不完整");
                Some(n)
            } else {
                response.content_length().or(known)
            };
            ensure!(known.is_none() || known == total, "下载源文件大小不匹配");
            mods::begin(total, 0, offset);
            mods::source(response.url());
            *resume = Resume {
                url: source.url.clone(),
                identity: response_id,
                total,
            };
            let mut output = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(offset == 0)
                .open(path)?;
            output.seek(SeekFrom::Start(offset))?;
            let start = Instant::now();
            let initial = offset;
            while let Some(bytes) = response
                .chunk()
                .await
                .map_err(|_| anyhow::anyhow!("下载连接中断"))?
            {
                cancel.check()?;
                mods::received(bytes.len());
                offset += bytes.len() as u64;
                ensure!(total.is_none_or(|n| offset <= n), "下载内容超过预期大小");
                output.write_all(&bytes)?;
                progress(Progress {
                    bytes: offset,
                    total,
                    speed: (offset - initial) as f64 / start.elapsed().as_secs_f64().max(0.001),
                });
            }
            output.sync_all()?;
            ensure!(total.is_none_or(|n| n == offset), "下载文件不完整");
            progress(Progress {
                bytes: offset,
                total,
                speed: 0.,
            });
            return Ok(());
        }
        anyhow::bail!("下载续传失败")
    }
    async fn ranges(
        &self,
        sources: &[&Source],
        ready: usize,
        mut probes: Probes,
        mut prefix: Option<LimitedResponse>,
        path: &Path,
        total: u64,
        cancel: &Cancellation,
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<()> {
        let prefix_len = if prefix.is_some() { THRESHOLD } else { 0 };
        let pieces = u64::from(prefix.is_some()) + (total - prefix_len).div_ceil(PIECE);
        mods::begin(Some(total), pieces, 0);
        let file = Mutex::new(std::fs::File::create(path)?);
        file.lock().unwrap().set_len(total)?;
        let next = std::sync::atomic::AtomicU64::new(prefix_len);
        let completed = std::sync::atomic::AtomicU64::new(0);
        let start = Instant::now();
        let scheduler = download_policy::Scheduler::new(sources.iter().map(|s| s.url.clone()));
        scheduler.enable(ready);
        if prefix.is_some() {
            scheduler.started(ready);
        }
        let mut workers = Vec::new();
        for _ in 0..16 {
            let (file, next, completed, scheduler) = (&file, &next, &completed, &scheduler);
            let mut first = prefix.take();
            workers.push(async move {
                loop {
                    cancel.check()?;
                    let (a, length) = if first.is_some() {
                        (0, THRESHOLD)
                    } else {
                        (
                            next.fetch_add(PIECE, std::sync::atomic::Ordering::Relaxed),
                            PIECE,
                        )
                    };
                    if a >= total {
                        break;
                    }
                    let b = (a + length).min(total) - 1;
                    let mut success = false;
                    let mut excluded = std::collections::BTreeSet::new();
                    let attempts = 5.max(sources.len());
                    for attempt in 0..attempts {
                        let selected = if first.is_some() {
                            ready
                        } else {
                            scheduler.acquire(&excluded)
                        };
                        excluded.insert(selected);
                        let source = sources[selected];
                        let started = Instant::now();
                        let result = async {
                            let mut r = match first.take() {
                                Some(r) => r,
                                None => {
                                    self.send(
                                        source,
                                        reqwest::Method::GET,
                                        Some((a, Some(b))),
                                        None,
                                        Duration::from_secs(
                                            (60. * 1.5_f64.powi(attempt as i32)).min(180.) as u64,
                                        ),
                                    )
                                    .await?
                                }
                            };
                            ensure!(
                                r.status() == 206 && response_range(&r) == Some((a, b, total)),
                                "服务器分段响应无效"
                            );
                            mods::source(r.url());
                            let mut bytes = Vec::new();
                            while let Some(chunk) = r
                                .chunk()
                                .await
                                .map_err(|_| anyhow::anyhow!("下载分段连接中断"))?
                            {
                                cancel.check()?;
                                ensure!(
                                    bytes.len() + chunk.len() <= (b - a + 1) as usize,
                                    "下载分段过大"
                                );
                                mods::received(chunk.len());
                                bytes.extend_from_slice(&chunk);
                            }
                            ensure!(bytes.len() as u64 == b - a + 1, "下载分段不完整");
                            let mut out = file.lock().unwrap();
                            out.seek(SeekFrom::Start(a))?;
                            out.write_all(&bytes)?;
                            Ok::<_, anyhow::Error>(())
                        }
                        .await;
                        match result {
                            Ok(()) => {
                                scheduler.success(selected, b - a + 1, started.elapsed());
                                success = true;
                                break;
                            }
                            Err(error) if error.is::<FatalError>() => return Err(error),
                            Err(error) => {
                                cancel.check()?;
                                scheduler.failure(
                                    selected,
                                    error.downcast_ref::<std::io::Error>().is_some()
                                        || error.downcast_ref::<RetryAfter>().is_some(),
                                    error.downcast_ref::<RetryAfter>().map(|e| e.0),
                                );
                                mods::retry("分段重试");
                                tracing::debug!(%error,"下载分段重试");
                                if excluded.len() >= sources.len() {
                                    excluded.clear();
                                }
                                if attempt + 1 < attempts
                                    && (error.downcast_ref::<RetryAfter>().is_some()
                                        || (attempt + 1) % sources.len() == 0)
                                {
                                    let delay = error
                                        .downcast_ref::<RetryAfter>()
                                        .map(|e| e.0)
                                        .unwrap_or((500u64 << attempt.min(5)).min(10000));
                                    tokio::time::sleep(Duration::from_millis(delay)).await;
                                }
                            }
                        }
                    }
                    ensure!(success, "下载分段失败");
                    mods::piece(b - a + 1);
                    let bytes =
                        completed.fetch_add(b - a + 1, std::sync::atomic::Ordering::Relaxed) + b
                            - a
                            + 1;
                    progress(Progress {
                        bytes,
                        total: Some(total),
                        speed: bytes as f64 / start.elapsed().as_secs_f64().max(0.001),
                    });
                }
                Ok::<_, anyhow::Error>(())
            });
        }
        // Workers share a queue. Only the initial bounded GET may exceed one piece.
        // Join without spawning: futures borrow the file, cancellation and callback.
        let mut pending: Vec<_> = workers.into_iter().map(Box::pin).collect();
        std::future::poll_fn(|cx| {
            while let std::task::Poll::Ready(Some(result)) = probes.poll_join_next(cx) {
                if let Probe::Range(index) = result?? {
                    scheduler.enable(index);
                }
            }
            let mut i = 0;
            while i < pending.len() {
                use std::future::Future;
                match pending[i].as_mut().poll(cx) {
                    std::task::Poll::Ready(Ok(())) => {
                        drop(pending.swap_remove(i));
                    }
                    std::task::Poll::Ready(Err(e)) => return std::task::Poll::Ready(Err(e)),
                    std::task::Poll::Pending => i += 1,
                }
            }
            if pending.is_empty() {
                std::task::Poll::Ready(Ok(()))
            } else {
                std::task::Poll::Pending
            }
        })
        .await?;
        file.lock().unwrap().sync_all()?;
        Ok(())
    }
    pub async fn download(
        &self,
        sources: &[Source],
        path: &Path,
        known: Option<u64>,
        cancel: &Cancellation,
        validate: &(dyn Fn(&Path) -> Result<()> + Sync),
        progress: &(dyn Fn(Progress) + Sync),
    ) -> Result<()> {
        let absolute = std::path::absolute(path)?;
        let lock = target_lock(&absolute);
        let _guard = cancellable(cancel, async { Ok(lock.lock().await) }).await?;
        std::fs::create_dir_all(absolute.parent().context("无法确定下载目录")?)?;
        let temp = Temp(absolute.with_file_name(format!(
            "{}.downloading",
            absolute.file_name().unwrap().to_string_lossy()
        )));
        remove_temp(&temp.0);
        ensure!(!sources.is_empty(), "下载链接为空");
        let mut resume = Resume::default();
        let mut disable_ranges = false;
        let mut last = anyhow::anyhow!("下载失败");
        for attempt in 0..5 {
            cancel.check()?;
            let timeout = Duration::from_secs((60. * 1.5_f64.powi(attempt)).min(180.) as u64);
            let result = cancellable(cancel, async {
                let partial = std::fs::metadata(&temp.0).map(|m| m.len()).unwrap_or(0);
                let mut available: Vec<_> = sources
                    .iter()
                    .filter(|s| !download_policy::cooling(&s.url))
                    .collect();
                if available.is_empty() {
                    available.extend(sources);
                }
                available.sort_by_cached_key(|s| {
                    (
                        s.url != resume.url,
                        std::cmp::Reverse(
                            download_policy::speed(&s.url).unwrap_or(1024. * 1024.) as u64
                        ),
                    )
                });
                let mut errors = vec![];
                let mut retry_after = None;
                let mut validation_failed = false;
                let mut throttled = std::collections::BTreeSet::new();
                for i in 0..available.len() {
                    let mut source = available[i];
                    if i > 0 {
                        mods::retry("切换下载源");
                    }
                    let started = Instant::now();
                    let mut first = None;
                    let mut ranged = None;
                    if !disable_ranges && partial == 0 {
                        if let Some(total) = known.filter(|n| *n >= THRESHOLD) {
                            mods::probe(&source.url);
                            let mut probes = self.probes(&available, total, None, timeout);
                            while let Some(result) = probes.join_next().await {
                                match result?? {
                                    Probe::Range(index) => {
                                        ranged = Some((total, index, probes));
                                        break;
                                    }
                                    Probe::Full(index, r) => {
                                        available.swap(i, index);
                                        source = available[i];
                                        first = Some(r);
                                        break;
                                    }
                                    Probe::Throttled(index, delay) => {
                                        throttled.insert(available[index].url.clone());
                                        retry_after = Some(delay);
                                    }
                                    Probe::Unavailable => {}
                                }
                            }
                            disable_ranges = true;
                        } else if known.is_none() && supports_probe(source) {
                            // Keep the first response even when the server ignores Range.
                            mods::begin(None, 0, 0);
                            match self
                                .send(
                                    source,
                                    reqwest::Method::GET,
                                    Some((0, Some(THRESHOLD - 1))),
                                    None,
                                    timeout,
                                )
                                .await
                            {
                                Ok(r) => {
                                    if r.status() == 206
                                        && let Some((0, end, total)) = response_range(&r)
                                        && end == THRESHOLD - 1
                                        && total > THRESHOLD
                                    {
                                        ranged = Some((
                                            total,
                                            i,
                                            self.probes(&available, total, Some(i), timeout),
                                        ));
                                    }
                                    first = Some(r);
                                }
                                Err(e) if e.is::<FatalError>() => return Err(e),
                                Err(e) => {
                                    if let Some(retry) = e.downcast_ref::<RetryAfter>() {
                                        retry_after = Some(retry.0);
                                    }
                                    errors.push(e.to_string());
                                    continue;
                                }
                            }
                        }
                    }
                    if let Some((total, index, probes)) = ranged {
                        match self
                            .ranges(
                                &available,
                                index,
                                probes,
                                first.take(),
                                &temp.0,
                                total,
                                cancel,
                                progress,
                            )
                            .await
                            .and_then(|()| validate(&temp.0))
                        {
                            Ok(()) => return Ok(()),
                            Err(error) if error.is::<FatalError>() => return Err(error),
                            Err(error) => {
                                cancel.check()?;
                                tracing::warn!(%error,"分段下载失败，回退单连接");
                                mods::retry("回退单连接");
                                disable_ranges = true;
                                remove_temp(&temp.0);
                                resume = Resume::default();
                            }
                        }
                    }
                    if throttled.contains(source.url.as_str()) {
                        continue;
                    }
                    match self
                        .stream(
                            source,
                            known,
                            first,
                            &temp.0,
                            &mut resume,
                            cancel,
                            progress,
                            timeout,
                        )
                        .await
                    {
                        Ok(()) => match validate(&temp.0) {
                            Ok(()) => {
                                download_policy::success(
                                    &source.url,
                                    std::fs::metadata(&temp.0)?.len(),
                                    started.elapsed(),
                                );
                                return Ok(());
                            }
                            Err(e) => {
                                validation_failed = true;
                                download_policy::failure(&source.url, false, None);
                                remove_temp(&temp.0);
                                resume = Resume::default();
                                errors.push(e.to_string());
                            }
                        },
                        Err(e) if e.is::<FatalError>() => return Err(e),
                        Err(e) => {
                            cancel.check()?;
                            // A host may reject bounded GETs but accept plain GETs.
                            if known.is_none() {
                                disable_ranges = true;
                            }
                            if available.len() > 1 || resume.identity.is_none() {
                                remove_temp(&temp.0);
                                resume = Resume::default();
                            }
                            if let Some(retry) = e.downcast_ref::<RetryAfter>() {
                                retry_after = Some(retry.0);
                            }
                            errors.push(e.to_string());
                        }
                    }
                }
                if let Some(delay) = retry_after {
                    return Err(RetryAfter(delay).into());
                }
                if validation_failed {
                    return Err(ValidationFailure(errors.join("；")).into());
                }
                anyhow::bail!("{}", errors.join("；"))
            })
            .await;
            match result {
                Ok(()) => {
                    std::fs::rename(&temp.0, &absolute)?;
                    return Ok(());
                }
                Err(error) if error.is::<FatalError>() => return Err(error),
                Err(error) => {
                    cancel.check()?;
                    if error.downcast_ref::<ValidationFailure>().is_some() {
                        return Err(error);
                    }
                    last = error;
                }
            }
            if attempt < 4 {
                mods::retry("等待重试");
                cancellable(cancel, async {
                    let jitter = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)?
                        .subsec_nanos() as u64
                        % 251;
                    let delay = last
                        .downcast_ref::<RetryAfter>()
                        .map(|r| r.0)
                        .unwrap_or((500 * (1 << attempt)).min(10000) + jitter);
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    Ok(())
                })
                .await?;
            }
        }
        Err(last)
    }
}
