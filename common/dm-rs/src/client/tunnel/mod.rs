//! DMG2 host control connection and per-visitor TCP forwarding.
mod protocol;

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::copy_bidirectional;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

use crate::wire::Version;
use protocol::{ControlMessage, RegistrationReply};

const SETUP_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_SILENCE: Duration = Duration::from_secs(20);
const MAX_VISITORS: usize = 128;
const MAX_TICKET_REFUSALS: u8 = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayEndpoint {
    pub host: String,
    pub port: NonZeroU16,
}

#[derive(Clone, Debug)]
pub struct TunnelConfig {
    pub host_id: Uuid,
    pub claim_id: Option<Uuid>,
    /// Port of the running game server on IPv4 loopback.
    pub target_port: NonZeroU16,
    pub gateway: GatewayEndpoint,
    pub fallback: Option<GatewayEndpoint>,
}

pub enum RegistrationError {
    Retry(anyhow::Error),
    Terminal(TerminalFailure),
}

/// Supplies fresh inputs on every registration attempt. Pending requests are
/// cancelled by dropping their futures when the tunnel stops.
pub trait RegistrationSource: Send + Sync + 'static {
    fn ticket(
        &self,
        host_id: Uuid,
    ) -> impl Future<Output = Result<String, RegistrationError>> + Send;
    fn registration_base(
        &self,
        host_id: Uuid,
    ) -> impl Future<Output = Result<Version, RegistrationError>> + Send;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    pub session_id: Uuid,
    pub game_port: NonZeroU16,
    pub base: Version,
}

#[derive(Clone, Debug)]
pub enum RetryReason {
    Registration(Arc<anyhow::Error>),
    Transport(Arc<io::Error>),
    MasterUnavailable,
    TicketRefused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalFailure {
    Internal,
    InvalidRegistration,
    InvalidGatewayReply,
    HostNotFound,
    Busy,
    NoPort,
    ClaimRefused,
    TicketRefused,
    LoginExpired,
    VersionOutdated,
    NotOwner,
    TakenOver,
}

#[derive(Clone, Debug)]
pub enum TunnelStatus {
    Starting,
    Ready(Ready),
    Retry {
        attempt: u32,
        reason: RetryReason,
        delay: Duration,
    },
    Terminal(TerminalFailure),
    Stopped,
}

/// Owns the recovery loop. Dropping this handle requests cancellation.
pub struct Tunnel {
    stop: oneshot::Sender<()>,
    leaving: watch::Sender<bool>,
    task: JoinHandle<()>,
    status: watch::Receiver<TunnelStatus>,
}

impl Tunnel {
    /// Returns the latest status. A slow consumer may skip intermediate states.
    pub fn status(&self) -> watch::Receiver<TunnelStatus> {
        self.status.clone()
    }

    /// Check the current session when using a previously observed READY.
    pub fn is_ready(&self, session_id: Uuid) -> bool {
        self.status.has_changed().is_ok()
            && matches!(*self.status.borrow(), TunnelStatus::Ready(ready) if ready.session_id == session_id)
    }

    /// Begin final save. Keep the current gateway session and existing visitors,
    /// reject new OPEN requests and stop retrying if the session is lost.
    pub fn stop_accepting_visitors(&self) {
        self.leaving.send_replace(true);
    }

    /// Stops registration and forwarding and waits for every visitor socket to close.
    pub async fn shutdown(self) -> Result<(), JoinError> {
        drop(self.stop);
        self.task.await
    }
}

/// Starts a tunnel on the caller's Tokio runtime.
pub fn spawn(config: TunnelConfig, source: impl RegistrationSource) -> Tunnel {
    let (stop, cancelled) = oneshot::channel();
    let (leaving, departure) = watch::channel(false);
    let (state, status) = watch::channel(TunnelStatus::Starting);
    let task = tokio::spawn(supervise(config, source, cancelled, departure, state));
    Tunnel {
        stop,
        leaving,
        task,
        status,
    }
}

enum AttemptFailure {
    Retry(RetryReason),
    Terminal(TerminalFailure),
}

impl From<io::Error> for AttemptFailure {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::InvalidData {
            Self::Terminal(TerminalFailure::InvalidGatewayReply)
        } else {
            Self::Retry(RetryReason::Transport(Arc::new(error)))
        }
    }
}

impl From<RegistrationError> for AttemptFailure {
    fn from(error: RegistrationError) -> Self {
        match error {
            RegistrationError::Retry(error) => {
                Self::Retry(RetryReason::Registration(Arc::new(error)))
            }
            RegistrationError::Terminal(reason) => Self::Terminal(reason),
        }
    }
}

async fn supervise(
    config: TunnelConfig,
    source: impl RegistrationSource,
    mut cancelled: oneshot::Receiver<()>,
    mut leaving: watch::Receiver<bool>,
    status: watch::Sender<TunnelStatus>,
) {
    let mut route = &config.gateway;
    let mut claim_id = config.claim_id;
    let mut was_ready = false;
    let mut retry = 0u32;
    let mut ticket_refusals = 0u8;

    loop {
        let mut visitors = JoinSet::new();
        let registration = tokio::select! {
            biased;
            _ = &mut cancelled => None,
            _ = leaving.wait_for(|&value| value) => None,
            result = register(&config, &source, route, claim_id) => Some(result),
        };
        let failure = match registration {
            None => None,
            Some(Err(error)) => Some(Err(error)),
            Some(Ok((control, peer, ready))) => {
                if *leaving.borrow() {
                    status.send_replace(TunnelStatus::Stopped);
                    return;
                }
                claim_id = None;
                was_ready = true;
                retry = 0;
                ticket_refusals = 0;
                status.send_replace(TunnelStatus::Ready(ready));
                tokio::select! {
                    biased;
                    _ = &mut cancelled => None,
                    result = forward(control, peer, ready.session_id, config.target_port, &mut visitors, &leaving) => Some(result),
                }
            }
        };

        let next_status = match failure {
            None => TunnelStatus::Stopped,
            Some(_) if *leaving.borrow() => TunnelStatus::Stopped,
            Some(Ok(())) => TunnelStatus::Terminal(TerminalFailure::Internal),
            Some(Err(AttemptFailure::Terminal(reason))) => {
                TunnelStatus::Terminal(after_refusal(reason, was_ready))
            }
            Some(Err(AttemptFailure::Retry(reason))) => {
                if matches!(reason, RetryReason::TicketRefused) {
                    ticket_refusals += 1;
                }
                if ticket_refusals >= MAX_TICKET_REFUSALS {
                    TunnelStatus::Terminal(TerminalFailure::TicketRefused)
                } else {
                    if !matches!(reason, RetryReason::Registration(_))
                        && let Some(fallback) = &config.fallback
                    {
                        route = if route == &config.gateway {
                            fallback
                        } else {
                            &config.gateway
                        };
                    }
                    retry = retry.saturating_add(1);
                    TunnelStatus::Retry {
                        attempt: retry,
                        reason,
                        delay: reconnect_delay(retry, claim_id.is_some(), config.host_id),
                    }
                }
            }
        };
        let delay = match &next_status {
            TunnelStatus::Retry { delay, .. } => Some(*delay),
            _ => None,
        };
        status.send_replace(next_status);
        visitors.shutdown().await;
        let Some(delay) = delay else { return };
        tokio::select! {
            biased;
            _ = &mut cancelled => {
                status.send_replace(TunnelStatus::Stopped);
                return;
            }
            _ = leaving.wait_for(|&value| value) => {
                status.send_replace(TunnelStatus::Stopped);
                return;
            }
            _ = sleep(delay) => {}
        }
    }
}

async fn register(
    config: &TunnelConfig,
    source: &impl RegistrationSource,
    route: &GatewayEndpoint,
    claim_id: Option<Uuid>,
) -> Result<(TcpStream, SocketAddr, Ready), AttemptFailure> {
    let ticket = source.ticket(config.host_id).await?;
    let base = source.registration_base(config.host_id).await?;
    let frame = protocol::register_frame(config.host_id, claim_id, &ticket, &base)
        .map_err(|_| AttemptFailure::Terminal(TerminalFailure::InvalidRegistration))?;
    let mut stream = setup(TcpStream::connect((route.host.as_str(), route.port.get()))).await?;
    let peer = stream.peer_addr()?;
    stream.set_nodelay(true)?;
    setup(protocol::write(&mut stream, &frame)).await?;

    let ready = match setup(protocol::read_registration(&mut stream, base)).await? {
        RegistrationReply::Ready(ready) => ready,
        RegistrationReply::Refused(reason) => return Err(AttemptFailure::Terminal(reason)),
        RegistrationReply::MasterUnavailable => {
            return Err(AttemptFailure::Retry(RetryReason::MasterUnavailable));
        }
        RegistrationReply::TicketRefused => {
            return Err(AttemptFailure::Retry(RetryReason::TicketRefused));
        }
    };
    Ok((stream, peer, ready))
}

enum ControlWrite {
    Pong,
    Failed(u64),
}

async fn forward(
    mut control: TcpStream,
    gateway: SocketAddr,
    session_id: Uuid,
    target_port: NonZeroU16,
    visitors: &mut JoinSet<Option<u64>>,
    leaving: &watch::Receiver<bool>,
) -> Result<(), AttemptFailure> {
    let (mut reader, mut writer) = control.split();
    let (out, mut queue) = mpsc::channel(MAX_VISITORS);
    let receive = async {
        loop {
            let frame = timeout(CONTROL_SILENCE, protocol::read_control(&mut reader));
            tokio::pin!(frame);

            // Keep the frame future alive if a visitor finishes during a partial read.
            let message = loop {
                tokio::select! {
                    biased;
                    result = visitors.join_next(), if !visitors.is_empty() => {
                        match result.expect("a visitor task is present") {
                            Ok(Some(connection)) => enqueue(&out, ControlWrite::Failed(connection))?,
                            Ok(None) => {}
                            Err(_) => return Err::<(), _>(AttemptFailure::Terminal(TerminalFailure::Internal)),
                        }
                    }
                    result = &mut frame => {
                        break result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DM control connection idle"))??;
                    }
                }
            };
            match message {
                ControlMessage::Ping => enqueue(&out, ControlWrite::Pong)?,
                ControlMessage::Open(connection)
                    if *leaving.borrow() || visitors.len() >= MAX_VISITORS =>
                {
                    enqueue(&out, ControlWrite::Failed(connection))?;
                }
                ControlMessage::Open(connection) => {
                    visitors.spawn(bridge_visitor(gateway, target_port, session_id, connection));
                }
            }
        }
    };
    let send = async {
        while let Some(message) = queue.recv().await {
            match message {
                ControlWrite::Pong => setup(protocol::write_pong(&mut writer)).await?,
                ControlWrite::Failed(connection) => {
                    setup(protocol::write_failed(&mut writer, connection)).await?;
                }
            }
        }
        Ok::<(), AttemptFailure>(())
    };
    tokio::try_join!(receive, send)?;
    Ok(())
}

fn enqueue(out: &mpsc::Sender<ControlWrite>, message: ControlWrite) -> io::Result<()> {
    out.try_send(message)
        .map_err(|_| io::Error::other("DM control output queue unavailable"))
}

/// Failure before attachment needs a FAILED frame. Afterwards the gateway
/// observes the data socket closing and drops that visitor alone.
async fn bridge_visitor(
    gateway: SocketAddr,
    target_port: NonZeroU16,
    session: Uuid,
    connection: u64,
) -> Option<u64> {
    let pair = setup(async {
        let local = TcpStream::connect((Ipv4Addr::LOCALHOST, target_port.get())).await?;
        local.set_nodelay(true)?;
        let mut data = TcpStream::connect(gateway).await?;
        data.set_nodelay(true)?;
        protocol::write_attach(&mut data, session, connection).await?;
        Ok((local, data))
    })
    .await;
    let Ok((mut local, mut data)) = pair else {
        return Some(connection);
    };
    let _ = copy_bidirectional(&mut local, &mut data).await;
    None
}

async fn setup<T>(operation: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    timeout(SETUP_TIMEOUT, operation)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DM tunnel setup timed out"))?
}

fn after_refusal(failure: TerminalFailure, was_ready: bool) -> TerminalFailure {
    match (failure, was_ready) {
        (
            TerminalFailure::Busy | TerminalFailure::ClaimRefused | TerminalFailure::NotOwner,
            true,
        ) => TerminalFailure::TakenOver,
        _ => failure,
    }
}

fn reconnect_delay(attempt: u32, claiming: bool, host: Uuid) -> Duration {
    let cap = if claiming { 5_000 } else { 30_000 };
    // Spread reconnects across hosts without introducing a random number dependency.
    let jitter_percent = 90 + u64::from(host.as_bytes()[15]) * 20 / 255;
    let base_ms = 2_000 << attempt.saturating_sub(1).min(4);
    Duration::from_millis((base_ms * jitter_percent / 100).min(cap))
}

#[cfg(test)]
mod tests;
