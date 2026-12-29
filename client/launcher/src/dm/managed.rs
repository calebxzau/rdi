//! Per-attachment state for the explicitly selected local launcher writer.
//! Only the supervisor enters this object, in the order requests were accepted.
use super::{chunks::Chunks, identity::Identity, prefetch, takeover::Takeover, writer::Writer};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, bail, ensure};
use rdi_dm::{
    client::{
        builder::Input,
        cache::{CachePaths, WorldPool},
        layout::WorldLayout,
        remote::Session,
        staging::Capture,
    },
    wire::{Upload, Version},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

struct Frozen {
    id: Uuid,
    session: Option<Session>,
    capture: Capture,
}

pub(super) type AdmissionSlot = Arc<Mutex<Option<(Uuid, super::tunnel::Admission)>>>;

pub(super) struct Managed {
    host: Option<Uuid>,
    claim: Option<Uuid>,
    attempt: Option<(Uuid, Version)>,
    pub(super) tunnel: Option<super::tunnel::HostTunnel>,
    pub(super) admission: AdmissionSlot,
    pub(super) final_result: Option<Version>,
    attempts: HashSet<Uuid>,
    ready: Option<Session>,
    may_host: bool,
    finalizing: Option<(Identity, PathBuf, Uuid)>,
    frozen: Option<Frozen>,
    writer: Writer,
    takeover: Takeover,
    chunks: Chunks,
}

fn field<T: DeserializeOwned>(body: &Value, key: &str) -> Result<T> {
    serde_json::from_value(body[key].clone()).with_context(|| format!("房间参数无效 {key}"))
}

fn pool(identity: &Identity, root: &Path, host: Uuid, stop: &Cancellation) -> Result<WorldPool> {
    let paths = CachePaths::new(root, &identity.origin, identity.account_id, host)?;
    let stop = stop.clone();
    WorldPool::open(paths, move || stop.cancelled())
}

fn budget(body: &Value, accepted: Instant) -> Result<Option<Duration>> {
    let Some(ms) = field::<Option<u64>>(body, "remainingMs")? else {
        return Ok(None);
    };
    Ok(Some(
        Duration::from_millis(ms.min(20_000)).saturating_sub(accepted.elapsed()),
    ))
}

impl Managed {
    pub fn new(host: Option<Uuid>, layout: WorldLayout) -> Self {
        Self {
            host,
            claim: None,
            attempt: None,
            tunnel: None,
            admission: Arc::default(),
            final_result: None,
            attempts: HashSet::new(),
            ready: None,
            may_host: false,
            finalizing: None,
            frozen: None,
            writer: Writer::default(),
            takeover: Takeover::new(layout),
            chunks: Chunks::default(),
        }
    }

    pub fn finish(&mut self) -> Result<bool> {
        self.frozen = None;
        let release = self.takeover.release();
        if let Some((identity, root, host)) = self.finalizing.take() {
            // The game entered shutdown but never acknowledged a complete
            // capture. Keep any already staged final packet intact.
            self.writer
                .save_failed(&identity, &root, host, &Cancellation::default())?;
        }
        release?;
        Ok(self.writer.uncertain())
    }

    pub(super) fn retire_gateway(&mut self, session: Session) {
        if self.ready == Some(session) {
            self.disconnect();
        }
    }

    pub(super) fn start_tunnel(
        &mut self,
        identity: &Identity,
        root: &Path,
        worker: &std::sync::Arc<std::sync::Mutex<Self>>,
        body: &Value,
    ) -> Result<Value> {
        let host = field(body, "hostId")?;
        ensure!(
            self.host == Some(host) && self.may_host && self.finalizing.is_none(),
            "当前游戏不能托管房间"
        );
        ensure!(self.claim == field(body, "claimId")?, "接管凭据不匹配");
        ensure!(
            self.tunnel.is_none() && self.ready.is_none(),
            "已有活动隧道"
        );
        let tunnel = super::hosting::start(
            worker,
            identity.clone(),
            root.to_owned(),
            field(body, "dmSessionId")?,
            host,
            self.claim,
            field(body, "targetPort")?,
        )?;
        *self.admission.lock().unwrap() = Some((host, tunnel.admission()));
        self.tunnel = Some(tunnel);
        Ok(json!({}))
    }

    pub(super) fn tunnel_status(&self, id: Uuid, host: Uuid) -> Result<Value> {
        ensure!(self.host == Some(host), "房间已切换");
        if let Some(version) = self.final_result {
            return Ok(json!({"state":"Final","confirmed":version}));
        }
        let tunnel = self.tunnel.as_ref().context("没有活动隧道")?;
        super::hosting::status(tunnel, id, host, &self.writer)
    }

    pub(super) fn register(
        &mut self,
        identity: &Identity,
        root: &Path,
        host: Uuid,
        attempt: Uuid,
        stop: &Cancellation,
    ) -> Result<Version> {
        ensure!(
            self.may_host && self.host == Some(host),
            "当前游戏不能注册为房主"
        );
        super::session::check_id(attempt)?;
        ensure!(self.attempts.insert(attempt), "注册尝试已过期");
        self.disconnect();
        let expected = self
            .claim
            .map(|id| self.takeover.verify(id, stop))
            .transpose()?;
        let base = self.writer.registration(identity, root, host, stop)?;
        if self.writer.final_confirmed() {
            self.complete_final(base);
            bail!("最终存档已确认");
        }
        ensure!(
            expected.is_none_or(|version| version == base),
            "接管期间存档已变更"
        );
        self.attempt = Some((attempt, base));
        Ok(base)
    }

    pub(super) fn bind_ready(
        &mut self,
        identity: &Identity,
        root: &Path,
        session: Session,
        base: Version,
        stop: &Cancellation,
    ) -> Result<Version> {
        ensure!(
            self.may_host
                && self.ready.is_none()
                && self.host == Some(session.host)
                && identity.account_id == session.account
                && self.attempt.is_some_and(|(_, v)| v == base),
            "网关注册已切换"
        );
        session.validate()?;
        if self.claim.take().is_some() {
            self.takeover.registered()?;
        }
        let confirmed = self
            .writer
            .ready_checked(identity, root, session, base, stop)?;
        self.ready = Some(session);
        if self.writer.final_confirmed() {
            self.complete_final(confirmed);
        } else if self.finalizing.is_some() {
            self.writer.leaving(identity, session, stop)?;
        }
        Ok(confirmed)
    }

    fn complete_final(&mut self, version: Version) {
        self.final_result = Some(version);
        self.finalizing = None;
        self.may_host = false;
        self.disconnect();
    }

    pub(super) fn take_released_tunnel(
        &mut self,
        host: Option<Uuid>,
    ) -> Option<super::tunnel::HostTunnel> {
        if self.host != host || self.may_host || self.ready.is_some() || self.finalizing.is_some() {
            return None;
        }
        self.admission.lock().unwrap().take();
        self.tunnel.take()
    }

    pub(super) fn waiting_for_final(&self) -> bool {
        self.writer.final_pending()
            && self.tunnel.as_ref().is_some_and(|t| {
                !matches!(
                    *t.status().borrow(),
                    super::tunnel::Status::Terminal { .. } | super::tunnel::Status::Stopped
                )
            })
    }

    fn disconnect(&mut self) {
        self.attempt = None;
        self.frozen = None;
        if let Some(session) = self.ready.take() {
            self.writer.disconnected(session);
        }
        self.chunks = Chunks::default();
    }

    fn gateway(&self, body: &Value) -> Result<Session> {
        let session = self.ready.context("房间尚未完成注册")?;
        ensure!(
            body["sessionId"] == session.session.to_string(),
            "网关会话已切换"
        );
        if let Some(tunnel) = &self.tunnel {
            ensure!(
                tunnel.is_current(field(body, "dmSessionId")?, session),
                "网关连接已中断"
            );
        }
        Ok(session)
    }

    fn created(&mut self, result: Value) -> Result<Value> {
        let host: Uuid = field(&result, "hostId")?;
        ensure!(!host.is_nil(), "建房回执无效");
        self.host = Some(host);
        Ok(result)
    }

    fn capture(&mut self, body: &Value) -> Result<&mut Frozen> {
        let capture = self.frozen.as_mut().context("没有进行中的存档采集")?;
        ensure!(
            body["captureId"] == capture.id.to_string(),
            "存档采集已切换"
        );
        Ok(capture)
    }

    pub fn run(
        &mut self,
        identity: &Identity,
        root: &Path,
        method: &str,
        body: &Value,
        accepted: Instant,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(identity.managed, "当前游戏没有启用启动器托管");
        let host = field::<Option<Uuid>>(body, "hostId")?;
        // The game can lose the create reply before learning the host ID.
        // Only the exact durable request can cross that transition.
        if method == "dm.create.resume" {
            let request = field(body, "requestId")?;
            ensure!(
                host.is_none()
                    && self.frozen.is_none()
                    && (self.host.is_none() || self.writer.awaiting_creation(request)),
                "建房请求已切换"
            );
            let result = self.writer.resume_creation(identity, root, request, stop)?;
            return self.created(result);
        }
        ensure!(host == self.host, "房间编号不符");
        match method {
            "dm.capture.begin" => {
                let id = field(body, "captureId")?;
                super::session::check_id(id)?;
                ensure!(self.frozen.is_none(), "上次采集尚未结束");
                let (session, base) = if let Some(host) = host {
                    let session = self.gateway(body)?;
                    let confirmed = self.writer.before_capture(identity, root, session, stop)?;
                    if confirmed != field::<Version>(body, "base")? {
                        return Ok(json!({"confirmed":confirmed}));
                    }
                    let pool = pool(identity, root, host, stop)?;
                    let base = pool.current(false)?.context("缺少已确认的房间存档")?;
                    ensure!(
                        base.version()? == field::<Version>(body, "base")?,
                        "存档基准已变化，请重新采集"
                    );
                    (Some(session), Some(base))
                } else {
                    ensure!(
                        body["base"].is_null() && body["sessionId"].is_null(),
                        "建房不能携带存档基准"
                    );
                    (None, None)
                };
                let capture = Capture::new(root, id, base.as_ref())?;
                let incoming = capture.incoming().to_owned();
                self.frozen = Some(Frozen {
                    id,
                    session,
                    capture,
                });
                return Ok(json!({"incoming":incoming}));
            }
            "dm.capture.batch" => {
                let sequence = field(body, "sequence")?;
                self.capture(body)?
                    .capture
                    .accept_ready(sequence, || stop.check())?;
                return Ok(json!({"sequence":sequence}));
            }
            "dm.capture.abort" => {
                self.capture(body)?;
                self.frozen = None;
                return Ok(json!({}));
            }
            "dm.capture.seal" => {
                self.capture(body)?;
                let Frozen {
                    capture, session, ..
                } = self.frozen.take().unwrap();
                let (seal, meta) = capture.seal_files(|| stop.check())?;
                let Some(session) = session else {
                    ensure!(
                        host.is_none() && body["remainingMs"].is_null(),
                        "无效的建房采集"
                    );
                    let sealed = capture.seal(&seal, Input::Initial { meta }, || stop.check())?;
                    let result = self.writer.create(identity, root, &sealed, stop)?;
                    return self.created(result);
                };
                ensure!(self.ready == Some(session), "网关会话已切换");
                let sealed = {
                    let pool = pool(identity, root, session.host, stop)?;
                    let base = pool.current(false)?.context("存档基准不存在")?;
                    let input = Input::Upload {
                        base: &base,
                        source: &pool,
                        info: Upload {
                            session: session.session,
                            player: session.account,
                            captured_at: field(body, "capturedAtMs")?,
                            mods: meta,
                        },
                    };
                    capture.seal_with_dictionary(&seal, input, self.writer.upload_dictionary(session), || {
                        stop.check()
                    })?
                };
                let confirmed = self.writer.checkpoint(
                    identity,
                    root,
                    session,
                    &sealed,
                    budget(body, accepted)?,
                    stop,
                )?;
                if !body["remainingMs"].is_null() {
                    self.complete_final(confirmed);
                }
                return Ok(json!({"hostId":session.host,"confirmed":confirmed}));
            }
            _ => {}
        }
        let host = host.context("房间编号缺失")?;
        match method {
            "dm.create.install" => {
                let result = self.writer.install_creation(
                    identity,
                    root,
                    field(body, "requestId")?,
                    host,
                    stop,
                )?;
                self.may_host = true;
                Ok(result)
            }
            "dm.tunnel.accept" => {
                ensure!(
                    identity.launcher_tunnel && self.finalizing.is_none(),
                    "房间不能接收访客"
                );
                let session = self.gateway(body)?;
                let tunnel = self.tunnel.as_ref().context("房间隧道未启动")?;
                ensure!(
                    tunnel.accept_visitors(field(body, "dmSessionId")?, session),
                    "网关会话已切换"
                );
                Ok(json!({}))
            }
            "dm.leaving" => {
                ensure!(self.may_host, "当前游戏没有托管此房间");
                if let Some(tunnel) = &self.tunnel {
                    tunnel.stop_accepting_visitors();
                }
                self.finalizing = Some((identity.clone(), root.to_owned(), host));
                let session = self.gateway(body)?;
                self.writer.leaving(identity, session, stop)?;
                Ok(json!({}))
            }
            "dm.saveFailed" => {
                ensure!(self.may_host, "当前游戏没有托管此房间");
                self.frozen = None;
                self.writer.save_failed(identity, root, host, stop)?;
                self.finalizing = None;
                Ok(json!({}))
            }
            "dm.registration" if !identity.launcher_tunnel => {
                ensure!(self.claim == field(body, "claimId")?, "接管凭据不匹配");
                let confirmed =
                    self.register(identity, root, host, field(body, "attemptId")?, stop)?;
                Ok(json!({"confirmed":confirmed}))
            }
            "dm.ready" if !identity.launcher_tunnel => {
                let (attempt, base) = self.attempt.context("缺少注册尝试")?;
                ensure!(
                    attempt == field::<Uuid>(body, "attemptId")?,
                    "网关注册已切换"
                );
                let session = Session {
                    host,
                    account: identity.account_id,
                    session: field(body, "sessionId")?,
                };
                let confirmed = self.bind_ready(identity, root, session, base, stop)?;
                Ok(json!({"confirmed":confirmed}))
            }
            "dm.disconnected" if !identity.launcher_tunnel => {
                let attempt: Uuid = field(body, "attemptId")?;
                if self.attempt.is_some_and(|(id, _)| id == attempt) {
                    self.disconnect();
                }
                Ok(json!({}))
            }
            "dm.chunks.get" | "dm.chunks.add" | "dm.chunks.remove" => {
                self.chunks
                    .run(identity, self.gateway(body)?, method, body, stop)
            }
            "dm.prefetch" => {
                ensure!(!self.may_host, "已开始托管");
                let request: prefetch::Request = serde_json::from_value(body.clone())?;
                super::session::check_id(request.candidate_id)?;
                let candidate = request.candidate_id;
                let result = prefetch::download(identity.clone(), root, request, stop.clone())?;
                if let Some(bps) = result["downloadBps"].as_u64() {
                    self.takeover.observe_download(host, candidate, bps);
                }
                Ok(result)
            }
            "dm.candidate"
            | "dm.takeover"
            | "dm.takeover.confirm"
            | "dm.takeover.verify"
            | "dm.takeover.release" => {
                ensure!(self.ready.is_none(), "房间已在托管");
                let outcome = self.takeover.run(identity, root, host, method, body, stop);
                if method == "dm.takeover.release" {
                    self.may_host = false;
                    self.claim = None;
                    self.disconnect();
                }
                let result = outcome?;
                if result["state"] == "Ready"
                    && matches!(method, "dm.takeover" | "dm.takeover.confirm")
                {
                    self.claim = Some(field(&result, "claimId")?);
                    self.may_host = true;
                    self.writer.set_takeover(host);
                }
                Ok(result)
            }
            _ => bail!("不支持的房间操作"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_cannot_register_and_abort_only_discards_the_matching_capture() -> Result<()> {
        let server =
            crate::api::server::ServerApi::with_token("http://127.0.0.1:65331", "test-token");
        let mut identity = Identity::new(&server)?;
        identity.managed = true;
        let root = crate::test_dir::TestDir::new("managed-dm-abort");
        let run = |managed: &mut Managed, method: &str, body: Value| {
            managed.run(
                &identity,
                &root,
                method,
                &body,
                Instant::now(),
                &Cancellation::default(),
            )
        };
        let host = Uuid::now_v7();
        let mut guest = Managed::new(Some(host), WorldLayout::Anvil1201);
        let attempt = json!({"hostId":host,"attemptId":Uuid::now_v7()});
        assert!(
            run(&mut guest, "dm.registration", attempt)
                .unwrap_err()
                .to_string()
                .contains("不能注册")
        );
        assert!(guest.attempts.is_empty());

        let mut creating = Managed::new(None, WorldLayout::Anvil1201);
        let capture = json!({"captureId":Uuid::now_v7()});
        let incoming = run(&mut creating, "dm.capture.begin", capture.clone())?;
        let path = Path::new(incoming["incoming"].as_str().unwrap());
        assert!(
            run(
                &mut creating,
                "dm.capture.abort",
                json!({"captureId":Uuid::now_v7()})
            )
            .is_err()
        );
        assert!(path.is_dir());
        run(&mut creating, "dm.capture.abort", capture)?;
        assert!(!path.exists());
        assert!(!creating.finish()?);
        Ok(())
    }

    #[test]
    fn final_budget_includes_queueing_and_sealing() -> Result<()> {
        let then = Instant::now() - Duration::from_secs(8);
        assert!(budget(&json!({}), then)?.is_none());
        assert_eq!(
            budget(&json!({"remainingMs":100}), then)?,
            Some(Duration::ZERO)
        );
        let remaining = budget(&json!({"remainingMs":60_000}), then)?.unwrap();
        assert!(remaining <= Duration::from_secs(12) && remaining > Duration::from_secs(10));
        Ok(())
    }

    #[test]
    fn old_gateway_cannot_submit_after_another_attempt_started() {
        let mut managed = Managed::new(None, WorldLayout::Anvil1211);
        let session = Session {
            host: Uuid::now_v7(),
            account: Uuid::now_v7(),
            session: Uuid::now_v7(),
        };

        managed.ready = Some(session);
        let body = json!({"sessionId":session.session});
        assert_eq!(managed.gateway(&body).unwrap(), session);
        managed.disconnect();
        assert!(managed.gateway(&body).is_err());
        managed.ready = Some(Session {
            session: Uuid::now_v7(),
            ..session
        });
        assert!(managed.gateway(&body).is_err());
    }
}
