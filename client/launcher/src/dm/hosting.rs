//! The gateway and IPC share a single attachment and its one writer.
//! Callback workers hold no game/IPC lock while awaiting network events.
use super::{
    election::WaitingForOffline,
    identity::{Identity, LoginExpired},
    managed::Managed,
    tunnel::{HostTunnel, Registration, Status},
};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use rdi_dm::{
    client::{
        remote::Session,
        tunnel::{RegistrationError, TerminalFailure},
    },
    wire::Version,
};
use serde_json::{Value, json};
use std::{
    num::NonZeroU16,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
};
use uuid::Uuid;

#[derive(Clone)]
struct Callbacks {
    worker: Weak<Mutex<Managed>>,
    identity: Identity,
    root: PathBuf,
    busy: Arc<tokio::sync::Mutex<()>>,
    stop: Cancellation,
}

impl Callbacks {
    async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Managed, &Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let permit = self.busy.clone().lock_owned().await;
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let worker = this.worker.upgrade().context("房间已关闭")?;
            let mut active = worker.lock().map_err(|_| anyhow::anyhow!("房间任务中断"))?;
            f(&mut active, &this)
        })
        .await?
    }
}

impl Registration for Callbacks {
    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        self.run(move |managed, ctx| {
            ctx.stop.check()?;
            managed.register(&ctx.identity, &ctx.root, host, Uuid::now_v7(), &ctx.stop)
        })
        .await
        .map_err(|error| {
            if error.is::<WaitingForOffline>() || super::transport::transient(&error) {
                RegistrationError::Retry(error)
            } else if error.is::<LoginExpired>() {
                RegistrationError::Terminal(TerminalFailure::LoginExpired)
            } else {
                tracing::warn!(error = %format!("{error:#}"), "网关注册基准查询失败");
                RegistrationError::Terminal(TerminalFailure::InvalidRegistration)
            }
        })
    }

    async fn ready(&self, session: Session, base: Version) -> Result<Version> {
        self.run(move |managed, ctx| {
            ctx.stop.check()?;
            managed.bind_ready(&ctx.identity, &ctx.root, session, base, &ctx.stop)
        })
        .await
    }

    async fn disconnected(&self, session: Session) -> Result<()> {
        self.run(move |managed, _| {
            managed.retire_gateway(session);
            Ok(())
        })
        .await
    }

    async fn drain(&self) -> Result<()> {
        self.stop.cancel();
        let _done = self.busy.lock().await;
        Ok(())
    }
}

pub(super) fn start(
    worker: &Arc<Mutex<Managed>>,
    identity: Identity,
    root: PathBuf,
    dm: Uuid,
    host: Uuid,
    claim: Option<Uuid>,
    port: NonZeroU16,
) -> Result<HostTunnel> {
    ensure!(
        identity.launcher_tunnel && identity.managed,
        "启动器隧道未启用"
    );
    let callbacks = Callbacks {
        worker: Arc::downgrade(worker),
        identity: identity.clone(),
        root,
        busy: Arc::default(),
        stop: Cancellation::default(),
    };
    let runtime = tokio::runtime::Handle::current();
    if let Some(gateway) = identity.tunnel_gateway.clone() {
        runtime.block_on(HostTunnel::start_routed(
            identity,
            dm,
            host,
            claim,
            port,
            Some(&gateway),
            callbacks,
        ))
    } else {
        runtime.block_on(HostTunnel::start(
            identity, dm, host, claim, port, callbacks,
        ))
    }
}

pub(super) fn status(
    tunnel: &HostTunnel,
    id: Uuid,
    host: Uuid,
    writer: &super::writer::Writer,
) -> Result<Value> {
    let state = tunnel.status().borrow().clone();
    Ok(match state {
        Status::Starting => json!({"state":"Starting"}),
        Status::Ready {
            dm_session_id,
            session,
            game_port,
            base: registered,
        } => {
            ensure!(dm_session_id == id && session.host == host, "房间已切换");
            if tunnel.is_current(id, session) {
                let base = writer.confirmed(session).context("写入会话已切换")?;
                ensure!(
                    base == registered || base.sequence > registered.sequence,
                    "存档早于网关注册基准"
                );
                json!({"state":"Ready","sessionId":session.session,"gamePort":game_port,"confirmed":base})
            } else {
                json!({"state":"Retry","reason":"网关会话已切换"})
            }
        }
        Status::Retry {
            attempt,
            reason,
            delay,
        } => json!({"state":"Retry","attempt":attempt,"reason":reason,"delayMs":delay.as_millis()}),
        Status::Terminal {
            reason,
            claim_refused,
        } => json!({"state":"Terminal","reason":reason,"claimRefused":claim_refused}),
        Status::Stopped => json!({"state":"Stopped"}),
    })
}
