use super::{Body, Candidate, Method, Request, Transport, send};
use crate::client::{
    cache::{CachePaths, fs},
    transfer::Sample,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const TTL_MS: u64 = 24 * 60 * 60 * 1000;
const UPLOAD_BYTES: usize = 512 * 1024;
const REPORT_INTERVAL: Duration = Duration::from_secs(5 * 60);
static SPEED_CACHE: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameMetrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_ms: Option<u64>,
    pub max_memory_bytes: u64,
    pub cpu_cores: u32,
    pub registry_fingerprint: String,
}

impl GameMetrics {
    fn validate(&self) -> Result<()> {
        ensure!(self.max_memory_bytes > 0, "missing game heap limit");
        ensure!(
            (1..=4096).contains(&self.cpu_cores),
            "invalid game CPU count"
        );
        ensure!(
            self.startup_ms.is_none_or(|ms| ms <= 3_600_000),
            "invalid game startup time"
        );
        ensure!(
            self.registry_fingerprint.len() == 40
                && self
                    .registry_fingerprint
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "invalid registry fingerprint"
        );
        Ok(())
    }
}

#[derive(Debug)]
pub struct Report {
    pub metrics: Value,
    pub next_after: Duration,
    /// Optional measurements can fail without blocking the remaining report.
    pub warnings: Vec<anyhow::Error>,
}

pub struct Reporter {
    candidate: Candidate,
    paths: CachePaths,
    game: GameMetrics,
    download_bps: Option<u64>,
    // None until the first report; thereafter a failed probe is also remembered.
    upload_bps: Option<Option<u64>>,
}

impl Reporter {
    pub fn new(candidate: Candidate, paths: CachePaths, game: GameMetrics) -> Result<Self> {
        ensure!(
            paths.host() == candidate.host,
            "DM candidate does not match the cache"
        );
        game.validate()?;
        Ok(Self {
            candidate,
            paths,
            game,
            download_bps: None,
            upload_bps: None,
        })
    }

    /// Only actual cache transfers provide a download measurement.
    pub fn observe(&mut self, sample: &Sample) -> Result<()> {
        ensure!(
            sample.manifest.host == self.candidate.host,
            "DM sample belongs to another host"
        );
        if let Some(bps) = sample.download_bps {
            self.observe_download(bps);
        }
        Ok(())
    }

    pub fn observe_download(&mut self, bps: u64) {
        if bps > 0 {
            self.download_bps = Some(bps);
        }
    }

    pub fn report(
        &mut self,
        transport: &mut impl Transport,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Report> {
        check()?;
        let mut warnings = Vec::new();
        if self.upload_bps.is_none() {
            let speed = match upload_speed(&self.paths, transport, check, &mut warnings) {
                Ok(speed) => Some(speed),
                Err(error) => {
                    check()?;
                    warnings.push(error);
                    None
                }
            };
            self.upload_bps = Some(speed);
        }
        let mut metrics = serde_json::to_value(&self.game)?;
        if let Some(speed) = self.upload_bps.flatten() {
            metrics["uploadBps"] = speed.into();
        }
        if let Some(speed) = self.download_bps {
            metrics["downloadBps"] = speed.into();
        }
        match measure_rtt(transport, check) {
            Ok(ms) => metrics["rttMs"] = ms.into(),
            Err(error) => {
                check()?;
                warnings.push(error);
            }
        }
        let path = format!(
            "/hosts/{}/candidates/{}",
            self.candidate.host, self.candidate.id
        );
        send(
            transport,
            Request::new(Method::Put, path, Body::Json(&metrics)),
            check,
        )?;
        Ok(Report {
            metrics,
            next_after: REPORT_INTERVAL,
            warnings,
        })
    }
}

fn measure_rtt(transport: &mut impl Transport, check: &dyn Fn() -> Result<()>) -> Result<u64> {
    let mut shortest = Duration::MAX;
    for _ in 0..3 {
        let request = Request {
            method: Method::Get,
            path: "/info".into(),
            body: Body::Empty,
            timeout: Duration::from_secs(5),
            authenticated: false,
        };
        let start = Instant::now();
        send(transport, request, check)?;
        shortest = shortest.min(start.elapsed());
    }
    ensure!(
        shortest <= Duration::from_secs(60),
        "invalid DM round trip time"
    );
    Ok(shortest.as_millis() as u64)
}

fn upload_speed(
    paths: &CachePaths,
    transport: &mut impl Transport,
    check: &dyn Fn() -> Result<()>,
    warnings: &mut Vec<anyhow::Error>,
) -> Result<u64> {
    let environment = transport.environment().filter(|value| !value.is_empty());
    let path = environment
        .as_ref()
        .map(|_| cache_path(paths))
        .transpose()?;
    if let (Some(environment), Some(path)) = (&environment, &path) {
        match read_speed(path, environment, now()?) {
            Ok(Some(speed)) => return Ok(speed),
            Ok(None) => {}
            Err(error) => warnings.push(error),
        }
    }

    let request = Request {
        timeout: Duration::from_secs(60),
        ..Request::new(
            Method::Post,
            "/speedtest/upload".into(),
            Body::Probe(UPLOAD_BYTES),
        )
    };
    let start = Instant::now();
    let result = send(transport, request, check)?;
    let elapsed = start.elapsed();
    ensure!(
        result["bytes"].as_u64() == Some(UPLOAD_BYTES as u64),
        "DM upload probe size mismatch"
    );
    let speed = bytes_per_second(UPLOAD_BYTES as u64, elapsed)?;
    if let (Some(environment), Some(path)) = (environment, path)
        && Some(&environment) == transport.environment().as_ref()
    {
        let _guard = SPEED_CACHE
            .lock()
            .map_err(|_| anyhow::anyhow!("DM speed cache lock failed"))?;
        check()?;
        // A real upload can publish while the probe is in flight.
        if let Ok(Some(existing)) = read_speed(&path, &environment, now()?) {
            return Ok(existing);
        }
        if let Err(error) = write_speed(&path, &environment, speed, check) {
            check()?;
            warnings.push(error);
        }
    }
    Ok(speed)
}

fn bytes_per_second(bytes: u64, elapsed: Duration) -> Result<u64> {
    ensure!(!elapsed.is_zero(), "invalid DM upload duration");
    let speed = u128::from(bytes) * 1_000_000_000 / elapsed.as_nanos();
    Ok(u64::try_from(speed.max(1))?)
}

fn cache_path(paths: &CachePaths) -> Result<PathBuf> {
    // The first candidate report precedes prefetch on a new game directory.
    // Create only the checked DM parent, without acquiring the world locks.
    fs::checked_chain(paths.game()?, paths.dm(), true)?;
    Ok(paths
        .dm()
        .join(format!("upload-speed-{}.json", paths.account())))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Speed {
    environment: String,
    timestamp_ms: u64,
    bytes_per_second: u64,
}

fn now() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn read_speed(path: &std::path::Path, environment: &str, now: u64) -> Result<Option<u64>> {
    let bytes = match fs::read_bounded(path, 1, 4096)? {
        fs::Bounded::Missing => return Ok(None),
        fs::Bounded::InvalidSize => anyhow::bail!("invalid DM upload speed cache size"),
        fs::Bounded::Bytes(bytes) => bytes,
    };
    let record: Speed = serde_json::from_slice(&bytes).context("invalid DM upload speed cache")?;
    let valid = record.environment == environment
        && record.bytes_per_second > 0
        && (1..=now).contains(&record.timestamp_ms)
        && now - record.timestamp_ms < TTL_MS;
    Ok(valid.then_some(record.bytes_per_second))
}

fn write_speed(
    path: &std::path::Path,
    environment: &str,
    speed: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let record = Speed {
        environment: environment.to_owned(),
        timestamp_ms: now()?,
        bytes_per_second: speed,
    };
    fs::publish(path, &serde_json::to_vec(&record)?, check)
}

/// A large real upload supersedes a probe for the same account and transport.
pub fn record_upload(
    paths: &CachePaths,
    environment: &str,
    bytes: u64,
    elapsed: Duration,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    if environment.is_empty() || bytes < UPLOAD_BYTES as u64 || elapsed < Duration::from_millis(100)
    {
        return Ok(());
    }
    let speed = bytes_per_second(bytes, elapsed)?;
    let _guard = SPEED_CACHE
        .lock()
        .map_err(|_| anyhow::anyhow!("DM speed cache lock failed"))?;
    write_speed(&cache_path(paths)?, environment, speed, check)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upload_cache_rejects_stale_future_or_different_network_samples() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("speed.json");
        let record = Speed {
            timestamp_ms: 100,
            environment: "network".into(),
            bytes_per_second: 240_000,
        };
        std::fs::write(&path, serde_json::to_vec(&record)?)?;
        assert_eq!(read_speed(&path, "network", 100)?, Some(240_000));
        assert_eq!(read_speed(&path, "network", 99)?, None);
        assert_eq!(
            read_speed(&path, "network", 100 + TTL_MS - 1)?,
            Some(240_000)
        );
        assert_eq!(read_speed(&path, "network", 100 + TTL_MS)?, None);
        assert_eq!(read_speed(&path, "changed", 100)?, None);
        Ok(())
    }
}
