//! Local integration tests only. Register as the last host without a takeover claim.
use crate::dm::{
    election::{Election, WaitingForOffline},
    identity::Identity,
};
use anyhow::{Context, Result, ensure};
use rdi_dm::{
    client::{
        remote::Session,
        tunnel::{
            self, GatewayEndpoint, RegistrationError, RegistrationSource, TerminalFailure, Tunnel,
            TunnelConfig, TunnelStatus,
        },
    },
    wire::Version,
};
use std::{net::Ipv4Addr, num::NonZeroU16, time::Duration};
use tokio::{
    net::TcpListener,
    sync::oneshot,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(30);

/// Retain the listener for the lifetime of the tunnel. There is deliberately
/// no accept loop, and the tunnel refuses visitors as soon as READY arrives.
struct Source {
    identity: Identity,
    host: Uuid,
    base: Version,
    _game: TcpListener,
}

impl RegistrationSource for Source {
    async fn ticket(&self, host: Uuid) -> Result<String, RegistrationError> {
        if host != self.host {
            return Err(RegistrationError::Terminal(
                TerminalFailure::InvalidRegistration,
            ));
        }
        // Every attempt gets a separate room-bound ticket.
        let election =
            Election::new(self.identity.clone(), host).map_err(RegistrationError::Retry)?;
        election
            .tunnel_ticket()
            .await
            .map_err(RegistrationError::Retry)
    }

    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        if host != self.host {
            return Err(RegistrationError::Terminal(
                TerminalFailure::InvalidRegistration,
            ));
        }
        match owner_version(self.identity.clone(), host).await {
            Ok(version) if version == self.base => Ok(version),
            Ok(_) => Err(RegistrationError::Terminal(
                TerminalFailure::VersionOutdated,
            )),
            Err(error) if error.is::<WaitingForOffline>() => Err(RegistrationError::Retry(error)),
            Err(error) => {
                tracing::warn!(%error, "本机房间登记前核对失败");
                Err(RegistrationError::Terminal(
                    TerminalFailure::InvalidRegistration,
                ))
            }
        }
    }
}

async fn owner_version(identity: Identity, host: Uuid) -> Result<Version> {
    let (stopped, active) = oneshot::channel::<()>();
    let result = tokio::task::spawn_blocking(move || {
        let mut election = Election::new(identity, host)?;
        election.owner_version(&|| {
            ensure!(!stopped.is_closed(), "本机房间核对已取消");
            Ok(())
        })
    })
    .await?;
    drop(active);
    result
}

pub(super) async fn offline(identity: Identity, host: Uuid, expected: Version) -> Result<()> {
    let expires = Instant::now() + WAIT;
    loop {
        match timeout(
            expires.saturating_duration_since(Instant::now()),
            owner_version(identity.clone(), host),
        )
        .await
        .context("等待本机房间离线超时")?
        {
            Ok(version) => {
                ensure!(
                    version == expected,
                    "本机房间版本已变化，预期{expected:?}，实际{version:?}"
                );
                return Ok(());
            }
            Err(error) if error.is::<WaitingForOffline>() => {
                ensure!(Instant::now() < expires, "等待本机房间离线超时");
                sleep(Duration::from_millis(250)).await;
            }
            Err(error) => return Err(error.context("本机房间离线核对失败")),
        }
    }
}

pub(super) async fn register(
    identity: Identity,
    host: Uuid,
    gateway: u16,
    base: Version,
) -> Result<(Tunnel, Session)> {
    let gateway = NonZeroU16::new(gateway).context("本机网关端口无效")?;
    offline(identity.clone(), host, base).await?;
    let game = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let target_port = NonZeroU16::new(game.local_addr()?.port()).context("本机游戏端口无效")?;
    let account = identity.account_id;
    let tunnel = tunnel::spawn(
        TunnelConfig {
            host_id: host,
            claim_id: None,
            target_port,
            gateway: GatewayEndpoint {
                host: Ipv4Addr::LOCALHOST.to_string(),
                port: gateway,
            },
            fallback: None,
        },
        Source {
            identity,
            host,
            base,
            _game: game,
        },
    );
    let mut status = tunnel.status();
    let ready = timeout(WAIT, async {
        loop {
            let current = status.borrow_and_update().clone();
            match current {
                TunnelStatus::Ready(ready) => {
                    tunnel.stop_accepting_visitors();
                    ensure!(
                        ready.base == base && tunnel.is_ready(ready.session_id),
                        "本机网关会话或版本已变化"
                    );
                    let session = Session {
                        host,
                        session: ready.session_id,
                        account,
                    };
                    session.validate()?;
                    return Ok(session);
                }
                TunnelStatus::Terminal(reason) => anyhow::bail!("本机网关登记被拒绝，{reason:?}"),
                TunnelStatus::Stopped => anyhow::bail!("本机网关登记已停止"),
                TunnelStatus::Starting | TunnelStatus::Retry { .. } => {}
            }
            status.changed().await.context("本机网关状态通道已关闭")?;
        }
    })
    .await;
    let result = ready
        .with_context(|| format!("本机网关登记超时，最后状态{:?}", status.borrow()))
        .and_then(|result| result);
    match result {
        Ok(session) => Ok((tunnel, session)),
        Err(error) => {
            tunnel.shutdown().await?;
            Err(error)
        }
    }
}
