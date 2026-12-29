//! One managed game session owns one election and at most one recovery prompt.
mod lease;

use super::{election::Election, identity::Identity, prefetch::Download};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, bail, ensure};
use lease::Guard;
use rdi_dm::{
    client::{
        cache::{CachePaths, WorldPool},
        layout::WorldLayout,
        session::{self, Choice, Decision, Recovery},
        takeover::{Candidate, Decision as ElectionResult, GameMetrics, Next, Reporter},
        transfer,
    },
    wire::{Mode, Version},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) struct Takeover {
    layout: WorldLayout,
    reporter: Option<(Uuid, Uuid, Reporter)>,
    sample: Option<(Uuid, Uuid, u64)>,
    active: Option<Active>,
}

struct Active {
    paths: CachePaths,
    lease: Guard,
    http: Election,
    version: Version,
    state: State,
}

enum State {
    Choosing(Recovery),
    Ready,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metrics {
    candidate_id: Uuid,
    #[serde(default)]
    manual: bool,
    startup_ms: Option<u64>,
    max_memory_bytes: u64,
    cpu_cores: u32,
    registry_fingerprint: String,
    download_bps: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    candidate_id: Uuid,
    manual: bool,
}

impl Takeover {
    pub(super) fn new(layout: WorldLayout) -> Self {
        Self {
            layout,
            reporter: None,
            sample: None,
            active: None,
        }
    }

    pub(crate) fn observe_download(&mut self, host: Uuid, candidate: Uuid, bps: u64) {
        if bps > 0 {
            self.sample = Some((host, candidate, bps));
        }
    }

    pub(crate) fn run(
        &mut self,
        identity: &Identity,
        root: &Path,
        host: Uuid,
        method: &str,
        body: &Value,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(
            identity.managed && identity.prefetch_host.is_none(),
            "当前游戏未启用启动器接管"
        );
        let paths = CachePaths::new(root, &identity.origin, identity.account_id, host)?;
        if let Some(active) = &self.active {
            ensure!(active.paths == paths, "接管房间或账号已切换");
        }
        if method == "dm.takeover.release" {
            self.release()?;
            return Ok(json!({"state":"Released"}));
        }
        stop.check()?;
        match method {
            "dm.candidate" => {
                self.report(identity, paths, serde_json::from_value(body.clone())?, stop)
            }
            "dm.takeover" => {
                self.prepare(identity, paths, serde_json::from_value(body.clone())?, stop)
            }
            "dm.takeover.confirm" => self.confirm(body, stop),
            "dm.takeover.verify" => {
                let claim = serde_json::from_value(body["claimId"].clone())?;
                let version = self.verify(claim, stop)?;
                Ok(ready(host, claim, version))
            }
            _ => bail!("未知接管操作"),
        }
    }

    fn report(
        &mut self,
        identity: &Identity,
        paths: CachePaths,
        metrics: Metrics,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(self.active.is_none(), "房间已进入接管流程");
        let host = paths.host();
        let id = metrics.candidate_id;
        let candidate = Candidate::from_id(host, id)?;
        if self
            .reporter
            .as_ref()
            .is_none_or(|(h, c, _)| (*h, *c) != (host, id))
        {
            let game = GameMetrics {
                startup_ms: metrics.startup_ms,
                max_memory_bytes: metrics.max_memory_bytes,
                cpu_cores: metrics.cpu_cores,
                registry_fingerprint: metrics.registry_fingerprint,
            };
            self.reporter = Some((host, id, Reporter::new(candidate, paths, game)?));
        }
        let (_, _, reporter) = self.reporter.as_mut().context("缺少候选人信息")?;
        if let Some(bps) = self
            .sample
            .filter(|&(h, c, _)| (h, c) == (host, id))
            .map(|(_, _, speed)| speed)
            .or(metrics.download_bps)
        {
            reporter.observe_download(bps);
        }
        let mut http = Election::new(identity.clone(), host)?;
        let check = || stop.check();
        let report = if metrics.manual {
            reporter.report_cached(&mut http, &check)?
        } else {
            reporter.report(&mut http, &check)?
        };
        for warning in report.warnings {
            tracing::warn!(%warning, "本机房间候选人测速失败");
        }
        Ok(json!({"metrics": report.metrics, "nextAfterMs": report.next_after.as_millis()}))
    }

    fn prepare(
        &mut self,
        identity: &Identity,
        paths: CachePaths,
        request: Request,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(self.active.is_none(), "房间已进入接管流程");
        let host = paths.host();
        let candidate = Candidate::from_id(host, request.candidate_id)?;
        let mut http = Election::new(identity.clone(), host)?;
        let completed = {
            let pool = open(paths.clone(), stop, None)?;
            pool.current(false)?
                .map(|manifest| manifest.version())
                .transpose()?
        };
        let lease = match elect(&mut http, candidate, request.manual, completed, stop)? {
            ElectionResult::Reconnect => return Ok(json!({"state":"Reconnect"})),
            ElectionResult::Incompatible => return Ok(json!({"state":"Incompatible"})),
            ElectionResult::Granted(lease) => lease,
            _ => bail!("房间选举未完成"),
        };
        let guard = Guard::start(lease, Election::new(identity.clone(), host)?);
        let result = prepare_world(
            self.layout,
            identity,
            &paths,
            candidate,
            &guard,
            &mut http,
            stop,
        );
        match result {
            Ok((version, state, reply)) => {
                self.active = Some(Active {
                    paths,
                    lease: guard,
                    http,
                    version,
                    state,
                });
                Ok(reply)
            }
            Err(error) => {
                if let Err(release) = guard.finish(false) {
                    tracing::warn!(%release, "接管失败后释放租约失败");
                }
                Err(error)
            }
        }
    }

    fn confirm(&mut self, body: &Value, stop: &Cancellation) -> Result<Value> {
        let version: Version = serde_json::from_value(body["confirmed"].clone())?;
        let decision = match body["decision"].as_str() {
            Some("Cancel") => Decision::Cancel,
            Some("RestoreUpload") => Decision::RestoreUpload,
            Some("RescueLocal") => Decision::RescueLocal,
            Some("UseHost") => Decision::UseHost,
            _ => bail!("存档恢复选择无效"),
        };
        let current = self.active.as_ref().context("没有待确认的接管操作")?;
        ensure!(
            matches!(current.state, State::Choosing(_)),
            "没有待确认的存档"
        );
        ensure!(version == current.version, "玩家选择的存档版本已变化");
        let mut active = self.active.take().context("没有待确认的接管操作")?;
        let result = (|| {
            let State::Choosing(recovery) = std::mem::replace(&mut active.state, State::Ready)
            else {
                bail!("没有待确认的存档")
            };
            if decision == Decision::Cancel {
                return Ok(json!({"state":"Cancelled"}));
            }
            let pool = open(active.paths.clone(), stop, Some(&active.lease))?;
            install(
                self.layout,
                &pool,
                recovery,
                decision,
                &active.lease,
                &mut active.http,
                stop,
            )?;
            Ok(ready(active.paths.host(), active.lease.id, version))
        })();
        if result.is_ok() && decision != Decision::Cancel {
            self.active = Some(active);
        } else if let Err(error) = active.lease.finish(false) {
            tracing::warn!(%error, "存档选择后释放租约失败");
        }
        result
    }

    pub(crate) fn verify(&mut self, claim_id: Uuid, stop: &Cancellation) -> Result<Version> {
        let active = self.active.as_mut().context("接管资格已失效")?;
        ensure!(
            active.lease.id == claim_id && matches!(active.state, State::Ready),
            "接管租约或存档状态不符"
        );
        let actual = refresh(&active.lease, &mut active.http, stop)?;
        ensure!(actual == active.version, "房间存档版本已变化");
        Ok(actual)
    }

    pub(crate) fn registered(&mut self) -> Result<()> {
        if let Some(active) = self.active.take() {
            active.lease.finish(true)?;
        }
        Ok(())
    }

    pub(crate) fn release(&mut self) -> Result<()> {
        if let Some(active) = self.active.take() {
            active.lease.finish(false)?;
        }
        Ok(())
    }
}

fn ready(host: Uuid, claim: Uuid, version: Version) -> Value {
    json!({"state":"Ready", "claimId":claim, "confirmed":version, "world":format!("rdi/dm/hosting/{host}/world")})
}

fn open(paths: CachePaths, stop: &Cancellation, guard: Option<&Guard>) -> Result<WorldPool> {
    let stop = stop.clone();
    let lost = guard.map(|lease| lease.lost.clone());
    WorldPool::open(paths, move || {
        stop.cancelled() || lost.as_ref().is_some_and(Cancellation::cancelled)
    })
}

fn refresh(lease: &Guard, http: &mut Election, stop: &Cancellation) -> Result<Version> {
    lease.verify(stop)?;
    http.offline_version(&|| {
        stop.check()?;
        lease.active()
    })
}

fn install(
    layout: WorldLayout,
    pool: &WorldPool,
    recovery: Recovery,
    decision: Decision,
    lease: &Guard,
    http: &mut Election,
    stop: &Cancellation,
) -> Result<()> {
    let version = refresh(lease, http, stop)?;
    let plan = recovery.confirm(pool, version, decision)?;
    let world = plan.install(layout, || refresh(lease, http, stop))?;
    ensure!(
        world == pool.paths().hosting().join("world"),
        "接管存档目录不符"
    );
    Ok(())
}

fn prepare_world(
    layout: WorldLayout,
    identity: &Identity,
    paths: &CachePaths,
    candidate: Candidate,
    lease: &Guard,
    http: &mut Election,
    stop: &Cancellation,
) -> Result<(Version, State, Value)> {
    let pool = open(paths.clone(), stop, Some(lease))?;
    let mut download = Download::for_takeover(
        identity.clone(),
        paths.host(),
        stop.clone(),
        Some(lease.lost.clone()),
    )?;
    let sample = transfer::sync(&pool, &mut download, candidate.id(), Mode::Takeover)?;
    if let Some(error) = sample.cleanup_error {
        tracing::warn!(%error, "房间缓存已确认，清理待重试");
    }
    let version = sample.manifest.version()?;
    ensure!(version == refresh(lease, http, stop)?, "下载期间房间已更新");
    if session::resume_install(&pool, || refresh(lease, http, stop))?.is_some() {
        return Ok((
            version,
            State::Ready,
            ready(paths.host(), lease.id, version),
        ));
    }
    let recovery = session::inspect(&pool, version)?;
    let choice = match recovery.choice() {
        Choice::Current => {
            install(
                layout,
                &pool,
                recovery,
                Decision::UseHost,
                lease,
                http,
                stop,
            )?;
            return Ok((
                version,
                State::Ready,
                ready(paths.host(), lease.id, version),
            ));
        }
        Choice::CompleteUpload => "CompleteUpload",
        Choice::DamagedWorld => "DamagedWorld",
        Choice::PreserveLocal => "PreserveLocal",
    };
    Ok((
        version,
        State::Choosing(recovery),
        json!({"state":"RecoveryChoice", "choice":choice, "confirmed":version}),
    ))
}

fn pause(stop: &Cancellation, duration: Duration) -> Result<()> {
    let until = Instant::now() + duration;
    loop {
        stop.check()?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

fn online_port(info: &Value) -> bool {
    info["state"] == "Online"
        && info["gamePort"]
            .as_u64()
            .is_some_and(|port| (1..=65535).contains(&port))
}

fn elect(
    http: &mut Election,
    candidate: Candidate,
    manual: bool,
    completed: Option<Version>,
    stop: &Cancellation,
) -> Result<ElectionResult> {
    let check = || stop.check();
    let start = Instant::now();
    if !manual {
        loop {
            let info = http.host_info(&check)?;
            match info["state"].as_str() {
                Some("Offline") => break,
                Some("Online")
                    if start.elapsed() >= Duration::from_secs(30) && online_port(&info) =>
                {
                    return Ok(ElectionResult::Reconnect);
                }
                Some("Online" | "Unavailable" | "Leaving") => pause(stop, Duration::from_secs(1))?,
                _ => bail!("房间状态无效"),
            }
            ensure!(
                start.elapsed() < Duration::from_secs(60),
                "无法确认房主已离线"
            );
        }
    }
    loop {
        ensure!(start.elapsed() < Duration::from_secs(300), "等待接管超时");
        let wait = match candidate.claim(http, completed, &check)? {
            ElectionResult::Pending(delay) => {
                pause(stop, delay)?;
                continue;
            }
            ElectionResult::WaitForHost(wait) => wait,
            // A host can register between the offline read and claim. Check
            // its port before reconnecting, just as for a losing candidate.
            ElectionResult::Reconnect => candidate.wait_for_host(),
            result => return Ok(result),
        };
        loop {
            match wait.poll(http, &check)? {
                Next::PollAfter(delay) => pause(stop, delay)?,
                Next::ClaimAgain => break,
                Next::Reconnect => return Ok(ElectionResult::Reconnect),
            }
        }
    }
}

#[cfg(test)]
mod tests;
