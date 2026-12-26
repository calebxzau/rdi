//! Loopback gateway adapter for an explicitly selected managed DM game.
use super::{
    election::WaitingForOffline,
    identity::{Identity, LoginExpired},
    session::check_id,
    writer::Writer,
};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rdi_dm::{
    client::{
        remote::Session,
        tunnel::{
            self, GatewayEndpoint, RegistrationError, RegistrationSource, RetryReason,
            TerminalFailure, Tunnel, TunnelConfig, TunnelStatus,
        },
    },
    wire::Version,
};
use serde::Deserialize;
use std::{
    future::Future,
    net::IpAddr,
    num::NonZeroU16,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch},
    task::JoinHandle,
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// One registration provider belongs to one DM attachment. The writer must
/// serialize disk work across registration, readiness and disconnection.
pub(crate) trait Registration: Send + Sync + 'static {
    fn registration_base(
        &self,
        host: Uuid,
    ) -> impl Future<Output = Result<Version, RegistrationError>> + Send;
    fn ready(
        &self,
        session: Session,
        base: Version,
    ) -> impl Future<Output = Result<Version>> + Send;
    fn disconnected(&self, session: Session) -> impl Future<Output = Result<()>> + Send;

    /// Dropping an in-flight registration cancels the caller's future.
    /// Implementations that use blocking workers must also wait for their exit.
    fn drain(&self) -> impl Future<Output = Result<()>> + Send {
        std::future::ready(Ok(()))
    }
}

#[derive(Clone)]
pub(crate) struct WriterRegistration {
    identity: Identity,
    root: PathBuf,
    writer: Arc<Mutex<Writer>>,
    worker: Arc<tokio::sync::Mutex<()>>,
    stop: Cancellation,
}

impl WriterRegistration {
    pub(crate) fn new(
        identity: Identity,
        root: PathBuf,
        writer: Arc<Mutex<Writer>>,
        stop: Cancellation,
    ) -> Self {
        Self {
            identity,
            root,
            writer,
            worker: Arc::default(),
            stop,
        }
    }

    async fn run<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Writer, &Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let worker = self.worker.clone().lock_owned().await;
        let binding = self.clone();
        tokio::task::spawn_blocking(move || {
            let _worker = worker;
            let mut writer = binding
                .writer
                .lock()
                .map_err(|_| anyhow::anyhow!("DM写入任务异常退出"))?;
            operation(&mut writer, &binding)
        })
        .await?
    }
}

impl Registration for WriterRegistration {
    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        self.run(move |writer, binding| {
            binding.stop.check()?;
            writer.registration(&binding.identity, &binding.root, host, &binding.stop)
        })
        .await
        .map_err(|error| {
            if error.is::<WaitingForOffline>() || error.is::<reqwest::Error>() {
                RegistrationError::Retry(error)
            } else if error.is::<LoginExpired>() {
                RegistrationError::Terminal(TerminalFailure::LoginExpired)
            } else {
                tracing::warn!(%error, "DM注册基准查询失败");
                RegistrationError::Terminal(TerminalFailure::InvalidRegistration)
            }
        })
    }

    async fn ready(&self, session: Session, _base: Version) -> Result<Version> {
        self.run(move |writer, binding| {
            binding.stop.check()?;
            writer.ready(&binding.identity, &binding.root, session, &binding.stop)
        })
        .await
    }

    async fn disconnected(&self, session: Session) -> Result<()> {
        self.run(move |writer, _| {
            writer.disconnected(session);
            Ok(())
        })
        .await
    }

    async fn drain(&self) -> Result<()> {
        let _worker = self.worker.lock().await;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Status {
    Starting,
    Ready {
        dm_session_id: Uuid,
        session: Session,
        game_port: NonZeroU16,
        base: Version,
    },
    Retry {
        attempt: u32,
        reason: String,
        delay: Duration,
    },
    Terminal {
        reason: String,
    },
    Stopped,
}

struct Source<R> {
    identity: Identity,
    registration: Arc<R>,
}

impl<R: Registration> RegistrationSource for Source<R> {
    async fn ticket(&self, host: Uuid) -> Result<String, RegistrationError> {
        let ticket = self.identity.tunnel_ticket(host).await.map_err(|error| {
            if error.is::<LoginExpired>() {
                RegistrationError::Terminal(TerminalFailure::LoginExpired)
            } else {
                RegistrationError::Retry(error)
            }
        })?;
        // The gateway verifies the signature. Check the binding locally before
        // sending any ticket issued for another player or host.
        let valid = ticket.split_once('.').is_some_and(|(claims, signature)| {
            !signature.is_empty()
                && !signature.contains('.')
                && URL_SAFE_NO_PAD
                    .decode(claims)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_some_and(|payload| {
                        payload["aud"] == "tunnel"
                            && payload["sub"] == self.identity.account_id.to_string()
                            && payload["room"] == host.to_string()
                    })
        });
        if !valid {
            return Err(RegistrationError::Terminal(TerminalFailure::TicketRefused));
        }
        Ok(ticket)
    }

    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        self.registration.registration_base(host).await
    }
}

async fn gateway(identity: &Identity) -> Result<GatewayEndpoint> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Info {
        public_host: Option<String>,
        tunnel_port: NonZeroU16,
        world_checkpoint_api_version: u32,
    }
    #[derive(Deserialize)]
    struct Reply {
        code: i32,
        data: Option<Info>,
    }
    let origin = reqwest::Url::parse(&identity.origin)?;
    let url = origin.join("/info")?;
    let mut response = identity
        .server
        .http
        .get(url.clone())
        .timeout(Duration::from_secs(10))
        .send()
        .await?
        .error_for_status()?;
    ensure!(
        response.url() == &url && !response.status().is_redirection(),
        "DM网关地址查询被重定向"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= 64 * 1024 - bytes.len(), "DM网关地址响应过大");
        bytes.extend_from_slice(&chunk);
    }
    let reply: Reply = serde_json::from_slice(&bytes)?;
    ensure!(reply.code == 0, "无法获取DM网关地址");
    let info = reply.data.context("DM网关地址为空")?;
    ensure!(info.world_checkpoint_api_version == 3, "DM存档协议版本不符");
    let address = info
        .public_host
        .as_deref()
        .or_else(|| origin.host_str())
        .context("DM网关主机为空")?;
    let address = address
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(address);
    let ip: IpAddr = address.parse().context("DM网关必须使用本机地址")?;
    ensure!(ip.is_loopback(), "DM网关试验仅限本机");
    Ok(GatewayEndpoint {
        host: ip.to_string(),
        port: info.tunnel_port,
    })
}

pub(crate) struct HostTunnel {
    tunnel: Arc<Mutex<Option<Tunnel>>>,
    status: watch::Receiver<Status>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<()>>,
}

impl HostTunnel {
    pub(crate) async fn start(
        mut identity: Identity,
        dm_session_id: Uuid,
        host_id: Uuid,
        claim_id: Option<Uuid>,
        target_port: NonZeroU16,
        registration: impl Registration,
    ) -> Result<Self> {
        ensure!(identity.managed, "当前游戏没有启用启动器托管");
        check_id(dm_session_id)?;
        check_id(host_id)?;
        if let Some(claim_id) = claim_id {
            check_id(claim_id)?;
        }
        identity.configure_election(host_id)?;
        let gateway = gateway(&identity).await?;
        let account = identity.account_id;
        let registration = Arc::new(registration);
        let source = Source {
            identity,
            registration: registration.clone(),
        };
        let tunnel = tunnel::spawn(
            TunnelConfig {
                host_id,
                claim_id,
                target_port,
                gateway,
                fallback: None,
            },
            source,
        );
        let events = tunnel.status();
        let tunnel = Arc::new(Mutex::new(Some(tunnel)));
        let (state, status) = watch::channel(Status::Starting);
        let (stop, cancelled) = oneshot::channel();
        let task = tokio::spawn(supervise(
            tunnel.clone(),
            events,
            state,
            cancelled,
            registration,
            dm_session_id,
            host_id,
            account,
        ));
        Ok(Self {
            tunnel,
            status,
            stop,
            task,
        })
    }

    pub(crate) fn status(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    pub(crate) fn is_current(&self, dm_session_id: Uuid, session: Session) -> bool {
        matches!(*self.status.borrow(), Status::Ready { dm_session_id: id, session: current, .. }
            if id == dm_session_id && current == session)
            && self
                .tunnel
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|t| t.is_ready(session.session))
    }

    pub(crate) fn stop_accepting_visitors(&self) {
        if let Some(tunnel) = self.tunnel.lock().unwrap().as_ref() {
            tunnel.stop_accepting_visitors();
        }
    }

    pub(crate) async fn shutdown(self) -> Result<()> {
        drop(self.stop);
        self.task.await?
    }
}

async fn supervise(
    tunnel: Arc<Mutex<Option<Tunnel>>>,
    mut events: watch::Receiver<TunnelStatus>,
    state: watch::Sender<Status>,
    mut cancelled: oneshot::Receiver<()>,
    registration: Arc<impl Registration>,
    dm_session_id: Uuid,
    host_id: Uuid,
    account: Uuid,
) -> Result<()> {
    let mut active = None;
    let end = loop {
        tokio::select! {
            biased;
            _ = &mut cancelled => break Status::Stopped,
            changed = events.changed() => if changed.is_err() {
                break Status::Terminal { reason: "DM网关任务意外退出".into() };
            }
        }
        let event = events.borrow_and_update().clone();
        if let Some(session) = active.take() {
            if let Err(error) = registration.disconnected(session).await {
                break Status::Terminal {
                    reason: format!("DM网关会话清理失败，{error}"),
                };
            }
        }
        match event {
            TunnelStatus::Starting => {}
            TunnelStatus::Ready(ready) => {
                let session = Session {
                    host: host_id,
                    account,
                    session: ready.session_id,
                };
                active = Some(session);
                let result = registration.ready(session, ready.base).await;
                // Registration may have completed after the control connection
                // ended. Never publish an obsolete session to the game.
                if !tunnel
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|t| t.is_ready(session.session))
                {
                    continue;
                }
                let base = match result {
                    Ok(version) => version,
                    Err(error) => {
                        break Status::Terminal {
                            reason: format!("DM网关会话绑定失败，{error}"),
                        };
                    }
                };
                if !matches!(
                    cancelled.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ) {
                    break Status::Stopped;
                }
                state.send_replace(Status::Ready {
                    dm_session_id,
                    session,
                    game_port: ready.game_port,
                    base,
                });
            }
            TunnelStatus::Retry {
                attempt,
                reason,
                delay,
            } => {
                let reason = match reason {
                    RetryReason::MasterUnavailable => "DM主服务暂时不可用",
                    RetryReason::TicketRefused => "DM网关拒绝票据",
                    RetryReason::Registration(_) => "暂时无法验证账号或查询存档",
                    RetryReason::Transport(_) => "DM网关连接中断",
                };
                state.send_replace(Status::Retry {
                    attempt,
                    reason: reason.into(),
                    delay,
                });
            }
            TunnelStatus::Terminal(failure) => {
                break Status::Terminal {
                    reason: terminal_message(failure).into(),
                };
            }
            TunnelStatus::Stopped => break Status::Stopped,
        }
    };
    state.send_replace(end);
    let tunnel = tunnel.lock().unwrap().take().context("DM隧道已关闭")?;
    let shutdown = tunnel.shutdown().await;
    if let Some(session) = active {
        registration.disconnected(session).await?;
    }
    registration.drain().await?;
    shutdown?;
    Ok(())
}

fn terminal_message(failure: TerminalFailure) -> &'static str {
    match failure {
        TerminalFailure::Internal => "无法重新连接房间，请重新打开房间",
        TerminalFailure::InvalidRegistration => "房间注册参数无效",
        TerminalFailure::InvalidGatewayReply => "DM网关响应无效",
        TerminalFailure::HostNotFound => "房间不存在",
        TerminalFailure::Busy => "房间正在使用",
        TerminalFailure::NoPort => "当前开放的房间太多，请稍后再试",
        TerminalFailure::ClaimRefused => "接管资格已失效，或其他玩家正在接管这个房间",
        TerminalFailure::TicketRefused => "账号验证失败，请重新登录RDI启动器后再试",
        TerminalFailure::LoginExpired => "登录已过期，请重新登录RDI启动器后再试",
        TerminalFailure::VersionOutdated => "房间存档已更新，请退出后重新打开房间",
        TerminalFailure::NotOwner => "房间已由其他玩家接管，请通过「加入房间」进入",
        TerminalFailure::TakenOver => {
            "房间已由其他玩家接管，你断线后的改动不会进入房间。请保存并退出，再通过「加入房间」进入"
        }
    }
}
