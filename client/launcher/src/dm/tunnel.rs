//! Loopback gateway adapter for an explicitly selected managed DM game.
use super::{
    election::{Election, InvalidTunnelTicket},
    identity::{Identity, LoginExpired},
    session::check_id,
};
use anyhow::{Context, Result, ensure};
use rdi_dm::{
    client::{
        remote::Session,
        tunnel::{
            self, GatewayEndpoint, Ready, RegistrationError, RegistrationSource, RetryReason,
            TerminalFailure, Tunnel, TunnelConfig, TunnelStatus,
        },
    },
    wire::Version,
};
use serde::Deserialize;
use std::{
    future::Future,
    net::{IpAddr, SocketAddr},
    num::NonZeroU16,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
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
        claim_refused: bool,
    },
    Stopped,
}

struct Source<R> {
    election: Election,
    registration: Arc<R>,
    accepted: mpsc::UnboundedSender<(Ready, oneshot::Sender<()>)>,
    pending: Mutex<Option<oneshot::Receiver<()>>>,
}

impl<R: Registration> RegistrationSource for Source<R> {
    async fn ticket(&self, _host: Uuid) -> Result<String, RegistrationError> {
        self.election.tunnel_ticket().await.map_err(|error| {
            if error.is::<LoginExpired>() {
                RegistrationError::Terminal(TerminalFailure::LoginExpired)
            } else if error.is::<InvalidTunnelTicket>() {
                RegistrationError::Terminal(TerminalFailure::TicketRefused)
            } else {
                RegistrationError::Retry(error)
            }
        })
    }

    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        // A gateway can consume a claim and close its socket in one poll.
        // Finish that binding before looking up the next registration base.
        let previous = self.pending.lock().unwrap().take();
        if let Some(previous) = previous {
            previous
                .await
                .map_err(|_| RegistrationError::Terminal(TerminalFailure::InvalidRegistration))?;
        }
        self.registration.registration_base(host).await
    }

    fn registered(&self, ready: Ready) {
        let (bound, pending) = oneshot::channel();
        *self.pending.lock().unwrap() = Some(pending);
        let _ = self.accepted.send((ready, bound));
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

fn local_route(address: &str) -> Result<GatewayEndpoint> {
    let address: SocketAddr = address.parse().context("DM加速网关地址无效")?;
    ensure!(address.ip().is_loopback(), "DM网关试验仅限本机");
    Ok(GatewayEndpoint {
        host: address.ip().to_string(),
        port: address.port().try_into().context("DM加速网关端口无效")?,
    })
}

pub(crate) struct HostTunnel {
    tunnel: Arc<Mutex<Option<Tunnel>>>,
    status: watch::Receiver<Status>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<()>>,
}

/// Closing the gate must not wait for an in-flight writer operation.
#[derive(Clone)]
pub(super) struct Admission(Arc<Mutex<Option<Tunnel>>>);

impl Admission {
    pub(super) fn stop_accepting_visitors(&self) {
        if let Some(tunnel) = self.0.lock().unwrap().as_ref() {
            tunnel.stop_accepting_visitors();
        }
    }
}

impl HostTunnel {
    pub(crate) async fn start(
        identity: Identity,
        dm_session_id: Uuid,
        host_id: Uuid,
        claim_id: Option<Uuid>,
        target_port: NonZeroU16,
        registration: impl Registration,
    ) -> Result<Self> {
        Self::start_routed(
            identity,
            dm_session_id,
            host_id,
            claim_id,
            target_port,
            None,
            registration,
        )
        .await
    }

    pub(crate) async fn start_routed(
        mut identity: Identity,
        dm_session_id: Uuid,
        host_id: Uuid,
        claim_id: Option<Uuid>,
        target_port: NonZeroU16,
        accelerated: Option<&str>,
        registration: impl Registration,
    ) -> Result<Self> {
        ensure!(identity.managed, "当前游戏没有启用启动器托管");
        check_id(dm_session_id)?;
        check_id(host_id)?;
        if let Some(claim_id) = claim_id {
            check_id(claim_id)?;
        }
        let accelerated = accelerated.map(local_route).transpose()?;
        identity.configure_election(host_id)?;
        let direct = gateway(&identity).await?;
        let (gateway, fallback) = match accelerated {
            Some(route) if route != direct => (route, Some(direct)),
            _ => (direct, None),
        };
        let account = identity.account_id;
        let registration = Arc::new(registration);
        let (accepted, registrations) = mpsc::unbounded_channel();
        let source = Source {
            election: Election::new(identity, host_id)?,
            registration: registration.clone(),
            accepted,
            pending: Mutex::default(),
        };
        let tunnel = tunnel::spawn_gated(
            TunnelConfig {
                host_id,
                claim_id,
                target_port,
                gateway,
                fallback,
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
            registrations,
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

    /// Only the game acknowledgement for the currently bound writer may open the gate.
    pub(crate) fn accept_visitors(&self, dm_session_id: Uuid, session: Session) -> bool {
        self.is_current(dm_session_id, session)
            && self
                .tunnel
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|t| t.accept_visitors(session.session))
    }

    pub(super) fn admission(&self) -> Admission {
        Admission(self.tunnel.clone())
    }

    pub(crate) fn stop_accepting_visitors(&self) {
        self.admission().stop_accepting_visitors();
    }

    pub(crate) async fn shutdown(self) -> Result<()> {
        drop(self.stop);
        self.task.await?
    }
}

async fn supervise(
    tunnel: Arc<Mutex<Option<Tunnel>>>,
    mut events: watch::Receiver<TunnelStatus>,
    mut registrations: mpsc::UnboundedReceiver<(Ready, oneshot::Sender<()>)>,
    state: watch::Sender<Status>,
    mut cancelled: oneshot::Receiver<()>,
    registration: Arc<impl Registration>,
    dm_session_id: Uuid,
    host_id: Uuid,
    account: Uuid,
) -> Result<()> {
    let mut active = None;
    let end = loop {
        let (event, bound) = tokio::select! {
            biased;
            _ = &mut cancelled => break Status::Stopped,
            Some((ready, bound)) = registrations.recv() => (TunnelStatus::Ready(ready), Some(bound)),
            changed = events.changed() => {
                if changed.is_err() {
                    break Status::Terminal {
                        reason: "DM网关任务意外退出".into(),
                        claim_refused: false,
                    };
                }
                let event = events.borrow_and_update().clone();
                if matches!(event, TunnelStatus::Ready(_)) {
                    continue;
                }
                (event, None)
            }
        };
        if let Some(session) = active.take() {
            if let Err(error) = registration.disconnected(session).await {
                break Status::Terminal {
                    reason: format!("DM网关会话清理失败，{error}"),
                    claim_refused: false,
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
                let result = tokio::select! {
                    biased;
                    _ = &mut cancelled => break Status::Stopped,
                    result = registration.ready(session, ready.base) => result,
                };
                if let Some(bound) = bound {
                    let _ = bound.send(());
                }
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
                            claim_refused: false,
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
                    claim_refused: failure == TerminalFailure::ClaimRefused,
                };
            }
            TunnelStatus::Stopped => break Status::Stopped,
        }
    };
    state.send_replace(end);
    let tunnel = tunnel.lock().unwrap().take().context("DM隧道已关闭")?;
    let shutdown = tunnel.shutdown().await;
    let disconnect = match active {
        Some(session) => registration.disconnected(session).await,
        None => Ok(()),
    };
    let drain = registration.drain().await;
    shutdown?;
    disconnect?;
    drain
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
