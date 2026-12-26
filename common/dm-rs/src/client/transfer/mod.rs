//! Download and verify DM v3 caches. The caller owns the cache lock and decides
//! whether it may use the returned manifest for a takeover.
use super::{
    ObjectSource,
    cache::{Cancelled, ObjectCollision, WorldPool},
};
use crate::wire::{
    Cache, Entries, Envelope, Key, MAX_ENTRY, Manifest, Mode, Reply, StreamType, SyncRequest,
    read_manifest_body, read_patch_chain, read_world_staged,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fmt,
    io::{self, Read},
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_NEGOTIATIONS: usize = 8;
const MAX_ATTEMPTS: usize = 3;
const MAX_BATCH_ENTRIES: usize = 256;
const MIN_SAMPLE_BYTES: u64 = 32 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Sync,
    Entries,
}

impl Endpoint {
    pub fn path(self, host: Uuid) -> String {
        let endpoint = match self {
            Self::Sync => "sync",
            Self::Entries => "entries",
        };
        format!("/hosts/{host}/world-checkpoint/{endpoint}")
    }
}

/// A bounded and cancellable binary POST. The adapter handles authentication
/// and may return a streaming reader backed by a supervised network task.
pub trait Transport {
    type Body: Read;

    fn post(
        &mut self,
        host: Uuid,
        endpoint: Endpoint,
        data: &[u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Self::Body>;
}

/// The transport may attach an underlying error using `anyhow::Context`.
#[derive(Debug)]
pub enum Failure {
    Interrupted,
    Rejected {
        status: u16,
        reason: Option<String>,
        retry_after: Option<Duration>,
    },
}

impl fmt::Display for Failure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interrupted => out.write_str("DM download interrupted"),
            Self::Rejected {
                status,
                reason: Some(reason),
                ..
            } => write!(out, "DM download rejected (HTTP {status}, {reason})"),
            Self::Rejected { status, .. } => write!(out, "DM download rejected (HTTP {status})"),
        }
    }
}

impl std::error::Error for Failure {}

#[derive(Debug)]
pub struct Sample {
    pub manifest: Manifest,
    pub poll: Duration,
    pub received_bytes: u64,
    pub download_bps: Option<u64>,
    /// Cleanup may be retried after the current pointer has been committed.
    pub cleanup_error: Option<anyhow::Error>,
}

pub fn sync(
    pool: &WorldPool,
    transport: &mut impl Transport,
    candidate: Uuid,
    mode: Mode,
) -> Result<Sample> {
    let base = pool.current(mode == Mode::Takeover)?;
    let mut download = Download {
        pool,
        transport,
        mode,
        candidate,
        repair: base.is_none() && pool.repairing()?,
        base,
        received_bytes: 0,
        download_bps: None,
        cleanup_error: None,
    };
    let mut attempts = 0;
    for _ in 0..MAX_NEGOTIATIONS {
        match download.negotiate() {
            Ok(Some(poll)) => return download.finish(poll),
            Ok(None) => continue,
            Err(error) => {
                pool.active()?;
                if error.is::<ObjectCollision>() {
                    pool.invalidate()?;
                    pool.discard_target()?;
                    return Err(error);
                }
                if let Some(Failure::Rejected { status, reason, .. }) =
                    error.downcast_ref::<Failure>()
                {
                    if *status == 410 && reason.as_deref() == Some("TargetExpired") {
                        pool.discard_target()?;
                        download.repair = true;
                        continue;
                    }
                    if matches!(
                        reason.as_deref(),
                        Some("MembershipRevoked" | "NotMember" | "HostNotFound")
                    ) {
                        pool.discard_target()?;
                        return Err(error);
                    }
                }
                if mode == Mode::Takeover
                    && attempts + 1 < MAX_ATTEMPTS
                    && let Some(delay) = retry_delay(&error, attempts)
                {
                    attempts += 1;
                    wait(pool, delay)?;
                    continue;
                }
                if error.is::<PatchNotUsable>()
                    && !error.is::<LocalCacheError>()
                    && !error.is::<Failure>()
                    && !download.repair
                {
                    pool.discard_target()?;
                    download.repair = true;
                    continue;
                }
                return Err(error);
            }
        }
    }
    bail!("DM target changed too many times, retry later")
}

fn retry_delay(error: &anyhow::Error, attempts: usize) -> Option<Duration> {
    let default = Duration::from_millis((attempts as u64 + 1) * 500);
    match error.downcast_ref::<Failure>()? {
        Failure::Interrupted => Some(default),
        Failure::Rejected {
            status: 408 | 429 | 503,
            retry_after,
            ..
        } => retry_after
            .or(Some(default))
            .filter(|delay| *delay <= Duration::from_secs(30)),
        _ => None,
    }
}

fn wait(pool: &WorldPool, delay: Duration) -> Result<()> {
    let until = Instant::now() + delay;
    loop {
        pool.active()?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

struct Download<'a, T> {
    pool: &'a WorldPool,
    transport: &'a mut T,
    mode: Mode,
    candidate: Uuid,
    base: Option<Manifest>,
    repair: bool,
    received_bytes: u64,
    download_bps: Option<u64>,
    cleanup_error: Option<anyhow::Error>,
}

impl<T: Transport> Download<'_, T> {
    fn finish(self, poll: Duration) -> Result<Sample> {
        self.pool.active()?;
        let manifest = self.base.context("DM sync has no verified manifest")?;
        Ok(Sample {
            manifest,
            poll,
            received_bytes: self.received_bytes,
            download_bps: self.download_bps,
            cleanup_error: self.cleanup_error,
        })
    }

    fn negotiate(&mut self) -> Result<Option<Duration>> {
        self.resume()?;
        let cache = match &self.base {
            _ if self.repair => Cache::Repair,
            Some(base) => Cache::Ready(base.version()?),
            None => Cache::Empty,
        };
        let request = SyncRequest {
            mode: self.mode,
            cache,
            candidate: self.candidate,
        };
        let base = self.base.as_ref();
        let pool = self.pool;
        let mode = self.mode;
        let outcome = receive(
            self.transport,
            pool,
            Endpoint::Sync,
            &request.encode()?,
            |stream| sync_reply(stream, pool, request, base),
        );
        let (target, delay) = self.record(outcome)?;
        let poll = Duration::from_secs(u64::from(delay.clamp(30, 900)));
        if let Some(target) = target {
            let missing = pool.missing(&target)?;
            self.complete(target, missing)?;
            if mode == Mode::Takeover {
                // Recheck the latest version and eligibility after downloading a new target.
                return Ok(None);
            }
        } else if mode == Mode::Takeover {
            pool.check_space(
                self.base.as_ref().context("missing DM takeover base")?,
                mode,
            )?;
        }
        Ok(Some(poll))
    }

    fn resume(&mut self) -> Result<()> {
        let Some(staged) = self.pool.resume()? else {
            return Ok(());
        };
        if let Some(base) = &self.base {
            if staged.sequence < base.sequence || staged.version()? == base.version()? {
                self.cleanup_error = self.pool.finish_publication(base).err();
                return Ok(());
            }
        }

        let missing = self.pool.missing(&staged)?;
        if missing.is_empty() {
            // The final bytes of the earlier response may have been lost. Ask
            // for the authoritative manifest without requesting any objects again.
            self.repair = true;
        } else {
            self.pool.check_space(&staged, self.mode)?;
            self.complete(staged, missing)?;
        }
        Ok(())
    }

    fn complete(&mut self, target: Manifest, missing: Vec<u32>) -> Result<()> {
        let version = target.version()?;
        let sizes: Vec<_> = target
            .records
            .entries(None)
            .map(|(key, _)| key.1.size as usize)
            .collect();
        let mut start = 0;
        while start < missing.len() {
            let mut end = start;
            let mut total = 0;
            for &index in missing[start..].iter().take(MAX_BATCH_ENTRIES) {
                let size = sizes[index as usize];
                if total + size > MAX_ENTRY {
                    break;
                }
                total += size;
                end += 1;
            }
            ensure!(end > start, "DM entry exceeds batch byte limit");
            let request = Entries {
                target: version,
                indices: missing[start..end].to_vec(),
            };
            let outcome = receive(
                self.transport,
                self.pool,
                Endpoint::Entries,
                &request.encode()?,
                |stream| {
                    request.receive_frames(stream, &target, |key, raw, frame| {
                        self.pool.put(key, raw, frame)
                    })
                },
            );
            self.record(outcome)?;
            start = end;
        }
        self.pool.publish(&target)?;
        self.cleanup_error = self.pool.finish_publication(&target).err();
        self.base = Some(target);
        self.repair = false;
        Ok(())
    }

    fn record<R>(&mut self, outcome: Received<R>) -> Result<R> {
        self.received_bytes = self.received_bytes.saturating_add(outcome.bytes);
        if outcome.result.is_ok() && outcome.bytes >= MIN_SAMPLE_BYTES {
            let nanos = outcome.elapsed.as_nanos().max(1);
            self.download_bps = Some(
                u64::try_from(u128::from(outcome.bytes) * 1_000_000_000 / nanos)
                    .unwrap_or(u64::MAX),
            );
        }
        outcome.result
    }
}

fn sync_reply(
    stream: &mut impl Read,
    pool: &WorldPool,
    request: SyncRequest,
    base: Option<&Manifest>,
) -> Result<(Option<Manifest>, u16)> {
    let (reply, poll) = Reply::read(stream)?;
    let prepare = |target: &Manifest, staged: bool| {
        ensure!(
            target.host == pool.paths().host(),
            "DM sync response has the wrong host"
        );
        ensure!(
            base.is_none_or(|base| target.sequence >= base.sequence),
            "DM sync response moved backwards"
        );
        pool.check_space(target, request.mode)
            .context(LocalCacheError)?;
        if staged {
            pool.stage(target).context(LocalCacheError)?;
        }
        Ok(())
    };
    let target = match reply {
        Reply::Current => {
            ensure!(
                matches!(request.cache, Cache::Ready(_)),
                "DM sync has no current base"
            );
            return Ok((None, poll));
        }
        Reply::Manifest(version) => {
            let manifest = read_manifest_body(stream, version)?;
            prepare(&manifest, true)?;
            manifest
        }
        Reply::World(version) => read_world_staged(
            stream,
            version,
            |manifest| prepare(manifest, true),
            |key, raw| pool.put(key, raw, None),
        )?,
        Reply::Patch(version, count) => {
            ensure!(
                matches!(request.cache, Cache::Ready(_)),
                "DM patch has no current base"
            );
            let base = base.context("DM patch has no cached manifest")?;
            read_patch_chain(stream, version, count, base.clone(), |before, segment| {
                let mut after = None;
                Envelope::decode_frames_checked(
                    segment,
                    StreamType::Patch,
                    Some(before),
                    |key| dictionary(pool, key),
                    |header| {
                        let Envelope::Patch(delta) = header else {
                            bail!("expected a DM patch")
                        };
                        let manifest = delta.apply(before)?;
                        let next = manifest.version()?;
                        ensure!(
                            next.sequence > before.sequence && next.sequence <= version.sequence,
                            "DM patch is outside its target range"
                        );
                        prepare(&manifest, next == version)?;
                        after = Some(manifest);
                        Ok(())
                    },
                    |key, raw, frame| pool.put(key, raw, frame).context(LocalCacheError),
                )?;
                after.context("DM patch did not provide a target manifest")
            })
            .context(PatchNotUsable)?
        }
    };
    Ok((Some(target), poll))
}

fn dictionary(pool: &WorldPool, key: Key) -> Result<Vec<u8>> {
    match pool.get(key) {
        Ok(bytes) => Ok(bytes),
        Err(error) => {
            if pool.verify(key).context(LocalCacheError)? {
                return Err(error.context(LocalCacheError));
            }
            pool.invalidate().context(LocalCacheError)?;
            Err(error)
        }
    }
}

#[derive(Debug)]
struct PatchNotUsable;
impl fmt::Display for PatchNotUsable {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("DM patch could not be applied")
    }
}

#[derive(Debug)]
struct LocalCacheError;
impl fmt::Display for LocalCacheError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("DM local cache failure")
    }
}

struct Received<T> {
    result: Result<T>,
    bytes: u64,
    elapsed: Duration,
}

fn receive<T, R: Transport>(
    transport: &mut R,
    pool: &WorldPool,
    endpoint: Endpoint,
    request: &[u8],
    consume: impl FnOnce(&mut CheckedBody<'_, R::Body>) -> Result<T>,
) -> Received<T> {
    let started = Instant::now();
    let mut bytes = 0;
    let result = (|| {
        pool.active()?;
        let reader = transport.post(pool.paths().host(), endpoint, request, &|| pool.active())?;
        let mut body = CheckedBody {
            pool,
            reader,
            bytes: 0,
            read_error: false,
            eof: false,
        };
        let result = consume(&mut body);
        bytes = body.bytes;
        pool.active()?;
        match result {
            Err(error)
                if body.read_error
                    || (body.eof
                        && error
                            .downcast_ref::<io::Error>()
                            .is_some_and(|io| io.kind() == io::ErrorKind::UnexpectedEof)) =>
            {
                Err(error.context(Failure::Interrupted))
            }
            result => result,
        }
    })();
    Received {
        result,
        bytes,
        elapsed: started.elapsed(),
    }
}

struct CheckedBody<'a, R> {
    pool: &'a WorldPool,
    reader: R,
    bytes: u64,
    read_error: bool,
    eof: bool,
}

impl<R: Read> Read for CheckedBody<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.pool
            .active()
            .map_err(|_| io::Error::other(Cancelled))?;
        match self.reader.read(buffer) {
            Ok(n) => {
                self.eof |= n == 0 && !buffer.is_empty();
                self.bytes += n as u64;
                Ok(n)
            }
            Err(error) => {
                self.read_error |= error.kind() != io::ErrorKind::Interrupted;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests;
