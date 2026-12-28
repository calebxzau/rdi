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
const MAX_WAITING_OPENS: usize = 8;
const OPEN_WAIT: Duration = Duration::from_secs(2);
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

    /// Called once per accepted registration, even if a subsequent disconnect
    /// would coalesce the Ready event in the status watch.
    fn registered(&self, _ready: Ready) {}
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    Automatic,
    Gated(Option<Uuid>),
    Finalizing,
    Stopping,
}

impl Admission {
    fn allows(self, session_id: Uuid) -> bool {
        self == Self::Automatic || self == Self::Gated(Some(session_id))
    }

    fn waiting(self, session_id: Uuid) -> bool {
        matches!(self, Self::Gated(_)) && !self.allows(session_id)
    }
}

/// Owns the recovery loop. Dropping this handle requests cancellation.
pub struct Tunnel {
    stop: oneshot::Sender<()>,
    admission: watch::Sender<Admission>,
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

    /// Open a gated tunnel for the current session after the game is ready.
    /// A delayed acknowledgement cannot open a replacement session or undo departure.
    pub fn accept_visitors(&self, session_id: Uuid) -> bool {
        let current = self.status.borrow();
        if !matches!(*current, TunnelStatus::Ready(ready) if ready.session_id == session_id) {
            return false;
        }
        self.admission.send_if_modified(|mode| {
            if matches!(mode, Admission::Gated(_)) {
                *mode = Admission::Gated(Some(session_id));
                true
            } else {
                false
            }
        })
    }

    /// Keep existing visitors, reject new OPEN requests and retain the current
    /// gateway session. Gated tunnels may reconnect for final settlement until shutdown.
    pub fn stop_accepting_visitors(&self) {
        self.admission.send_modify(|mode| {
            *mode = match *mode {
                Admission::Automatic | Admission::Stopping => Admission::Stopping,
                Admission::Gated(_) | Admission::Finalizing => Admission::Finalizing,
            };
        });
    }

    /// Stops registration and forwarding and waits for every visitor socket to close.
    pub async fn shutdown(self) -> Result<(), JoinError> {
        drop(self.stop);
        self.task.await
    }
}

/// Starts a tunnel on the caller's Tokio runtime.
pub fn spawn(config: TunnelConfig, source: impl RegistrationSource) -> Tunnel {
    spawn_with_admission(config, source, Admission::Automatic)
}

/// Require an explicit game acknowledgement for every gateway session.
/// The caller owns the final save deadline and shuts the tunnel down after settlement.
pub fn spawn_gated(config: TunnelConfig, source: impl RegistrationSource) -> Tunnel {
    spawn_with_admission(config, source, Admission::Gated(None))
}

fn spawn_with_admission(
    config: TunnelConfig,
    source: impl RegistrationSource,
    initial: Admission,
) -> Tunnel {
    let (stop, cancelled) = oneshot::channel();
    let (admission, gate) = watch::channel(initial);
    let (state, status) = watch::channel(TunnelStatus::Starting);
    let task = tokio::spawn(supervise(config, source, cancelled, gate, state));
    Tunnel {
        stop,
        admission,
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
    mut admission: watch::Receiver<Admission>,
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
            _ = admission.wait_for(|&mode| mode == Admission::Stopping) => None,
            result = register(&config, &source, route, claim_id) => Some(result),
        };
        let failure = match registration {
            None => None,
            Some(Err(error)) => Some(Err(error)),
            Some(Ok((control, peer, ready))) => {
                if *admission.borrow() == Admission::Stopping {
                    status.send_replace(TunnelStatus::Stopped);
                    return;
                }
                claim_id = None;
                was_ready = true;
                retry = 0;
                ticket_refusals = 0;
                status.send_replace(TunnelStatus::Ready(ready));
                source.registered(ready);
                tokio::select! {
                    biased;
                    _ = &mut cancelled => None,
                    result = forward(control, peer, ready.session_id, config.target_port, &mut visitors, &admission) => Some(result),
                }
            }
        };

        let next_status = match failure {
            None => TunnelStatus::Stopped,
            Some(_) if *admission.borrow() == Admission::Stopping => TunnelStatus::Stopped,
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
            _ = admission.wait_for(|&mode| mode == Admission::Stopping) => {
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
    admission: &watch::Receiver<Admission>,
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
                ControlMessage::Open(connection) => {
                    let mode = *admission.borrow();
                    // Early OPENs have no sockets yet. Bound them separately from
                    // the relay limit and keep the control reader free for PING.
                    let limit = if mode.waiting(session_id) {
                        MAX_WAITING_OPENS
                    } else {
                        MAX_VISITORS
                    };
                    if visitors.len() >= limit
                        || (!mode.allows(session_id) && !mode.waiting(session_id))
                    {
                        enqueue(&out, ControlWrite::Failed(connection))?;
                    } else {
                        visitors.spawn(bridge_visitor(
                            gateway,
                            target_port,
                            session_id,
                            connection,
                            admission.clone(),
                        ));
                    }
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
    // A dropped FAILED expires at the gateway's pairing deadline. Keep
    // heartbeat capacity available even while visitor admission is closed.
    if matches!(message, ControlWrite::Failed(_)) && out.capacity() <= 4 && !out.is_closed() {
        return Ok(());
    }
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
    mut admission: watch::Receiver<Admission>,
) -> Option<u64> {
    // The gateway can send OPEN before the game's next status poll. Each
    // waiting task belongs to this control connection's JoinSet.
    let allowed = timeout(OPEN_WAIT, admission.wait_for(|mode| !mode.waiting(session)))
        .await
        .is_ok_and(|result| result.is_ok_and(|mode| mode.allows(session)));
    if !allowed {
        return Some(connection);
    }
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
