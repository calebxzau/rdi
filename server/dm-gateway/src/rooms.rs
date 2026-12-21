use std::{
    collections::{HashMap, HashSet},
    net::SocketAddr,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, split},
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    task::JoinSet,
    time::{self, timeout},
};
use uuid::Uuid;

use crate::{
    protocol::{self, HostMessage, TunnelHandshake},
    relay,
};

const EVENT_CAPACITY: usize = 128;
const CONTROL_CAPACITY: usize = 128;
const MAX_CONNECTIONS: usize = 128;
const PAIRING_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// A host that silently lost its network is dropped 15-20s later, so guests can take over sooner;
/// the host's own control timeout (`DmHostTunnel`) must stay above the ping interval.
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PONG_TIMEOUT: Duration = Duration::from_secs(20);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);
const SYNC_RETRY_INTERVAL: Duration = Duration::from_secs(2);
const GATEWAY_INSTANCE_HEADER: &str = "x-dm-gateway-instance";

const AUTH_CAPACITY: usize = 64;
type PendingAuth = Arc<StdMutex<HashSet<Uuid>>>;

// Hold the reservation until the main loop consumes the result, even if the
// event channel stalls. Task cancellation also releases it.
struct Authorization {
    host: Uuid,
    pending: PendingAuth,
    synced: watch::Receiver<bool>,
}
impl Authorization {
    fn begin(host: Uuid, pending: &PendingAuth, mut synced: watch::Receiver<bool>) -> Option<Self> {
        let mut hosts = pending.lock().unwrap();
        if !*synced.borrow_and_update() || hosts.len() >= AUTH_CAPACITY || !hosts.insert(host) {
            return None;
        }
        Some(Self {
            host,
            pending: pending.clone(),
            synced,
        })
    }
    fn current(&self) -> bool {
        matches!(self.synced.has_changed(), Ok(false))
    }
}
impl Drop for Authorization {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.host);
    }
}

enum GatewayEvent {
    Authorized {
        authorization: Authorization,
        claim: Option<Uuid>,
        stream: TcpStream,
        result: Result<Registration>,
    },
    Register {
        host: Uuid,
        claim: Option<Uuid>,
        ticket: String,
        base: serde_json::Value,
        stream: TcpStream,
    },
    Attach {
        session: Uuid,
        connection: u64,
        stream: TcpStream,
    },
    Guest {
        port: u16,
        handshake: Vec<u8>,
        stream: TcpStream,
    },
    SessionEnded {
        host: Uuid,
        session: Uuid,
    },
}

struct Room {
    session: Uuid,
    port: u16,
}

struct SessionHandle {
    tx: mpsc::Sender<SessionCommand>,
}

enum SessionCommand {
    Guest(TcpStream, Vec<u8>),
    Attach { connection: u64, stream: TcpStream },
    Control(HostMessage),
    IoClosed(String),
}

enum OutboundControl {
    Ready { session: Uuid, port: u16 },
    Open(u64),
    Ping,
}

#[derive(Clone)]
struct PresenceSession {
    host: Uuid,
    session: Uuid,
    game_port: u16,
}

enum PresenceCommand {
    Online(PresenceSession, oneshot::Sender<()>),
    Offline { host: Uuid, session: Uuid },
}

#[derive(Deserialize)]
struct ApiResponse<T> {
    code: i8,
    msg: String,
    data: Option<T>,
}

#[derive(Deserialize)]
struct HeartbeatData {
    #[serde(rename = "syncRequired")]
    sync_required: bool,
}

#[derive(Serialize)]
struct SessionReport {
    #[serde(rename = "hostId")]
    host_id: Uuid,
    #[serde(rename = "sessionId")]
    session_id: Uuid,
    #[serde(rename = "gamePort")]
    game_port: u16,
}

#[derive(Serialize)]
struct SessionChange {
    #[serde(rename = "sessionId")]
    session_id: Uuid,
    #[serde(rename = "gamePort", skip_serializing_if = "Option::is_none")]
    game_port: Option<u16>,
}

#[derive(Serialize)]
struct SnapshotRequest {
    sessions: Vec<SessionReport>,
}

enum GatewayWake {
    Shutdown(std::io::Result<()>),
    TunnelAccepted(std::io::Result<(TcpStream, SocketAddr)>),
    Event(Option<GatewayEvent>),
    ChildCompleted(Option<std::result::Result<(), tokio::task::JoinError>>),
}

// SessionEnded closes the registration gate immediately. Only an acknowledged
// DELETE or snapshot for that same session may reopen it.
type PendingOffline = Arc<StdMutex<HashMap<Uuid, Uuid>>>;

pub async fn run(config: crate::config::ServeConfig) -> Result<()> {
    let gateway_instance = Uuid::now_v7();
    let tunnel = TcpListener::bind(config.tunnel_listen)
        .await
        .context("bind tunnel listener")?;
    tracing::info!(
        address = %config.tunnel_listen,
        %gateway_instance,
        "DM gateway tunnel listener started"
    );
    let mut events = mpsc::channel(EVENT_CAPACITY);
    let (presence_tx, presence_rx) = mpsc::channel(EVENT_CAPACITY);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (synced_tx, synced_rx) = watch::channel(false);
    let pending_offline_hosts: PendingOffline = Arc::default();
    let pending_auth = PendingAuth::default();
    let handshake_slots = Arc::new(Semaphore::new(EVENT_CAPACITY));
    let mut tasks = JoinSet::new();
    let mut master_auth =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {}", config.master_token))
            .context("DM_GATEWAY_TOKEN is not a valid header value")?;
    master_auth.set_sensitive(true);
    let instance_header = reqwest::header::HeaderValue::from_str(&gateway_instance.to_string())
        .context("gateway instance UUID is not a valid header value")?;
    let mut default_headers = reqwest::header::HeaderMap::new();
    default_headers.insert(reqwest::header::AUTHORIZATION, master_auth);
    default_headers.insert(
        reqwest::header::HeaderName::from_static(GATEWAY_INSTANCE_HEADER),
        instance_header,
    );
    let http = Client::builder()
        .default_headers(default_headers)
        .timeout(Duration::from_secs(5))
        .build()
        .context("build master HTTP client")?;
    tasks.spawn(presence_reporter(
        config.master_url.clone(),
        http.clone(),
        presence_rx,
        shutdown_rx.clone(),
        synced_tx,
        pending_offline_hosts.clone(),
    ));
    let mut rooms: HashMap<Uuid, Room> = HashMap::new();
    let mut sessions: HashMap<Uuid, SessionHandle> = HashMap::new();
    let mut routes = HashMap::new();
    let mut next_port = 1;
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let terminate = async {
        #[cfg(unix)]
        terminate.recv().await;
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    };
    tokio::pin!(terminate);

    loop {
        let wake = tokio::select! {
            _ = &mut terminate => GatewayWake::Shutdown(Ok(())),
            signal = tokio::signal::ctrl_c() => GatewayWake::Shutdown(signal),
            accepted = tunnel.accept() => GatewayWake::TunnelAccepted(accepted),
            event = events.1.recv() => GatewayWake::Event(event),
            completed = tasks.join_next(), if !tasks.is_empty() => GatewayWake::ChildCompleted(completed),
        };
        match wake {
            GatewayWake::Shutdown(signal) => {
                if let Err(error) = signal {
                    tracing::warn!(%error, "failed to listen for Ctrl-C");
                }
                break;
            }
            GatewayWake::TunnelAccepted(accepted) => match accepted {
                Ok((stream, peer)) => {
                    let permit = match handshake_slots.clone().try_acquire_owned() {
                        Ok(permit) => permit,
                        Err(_) => {
                            tracing::warn!(%peer, "dropping tunnel connection because handshake capacity is full");
                            continue;
                        }
                    };
                    let tx = events.0.clone();
                    tasks.spawn(async move {
                        tunnel_handshake(stream, peer, tx, permit).await;
                    });
                }
                Err(error) => tracing::error!(%error, "accept tunnel connection failed"),
            },
            GatewayWake::Event(event) => {
                let Some(event) = event else {
                    break;
                };
                handle_event(
                    event,
                    &config,
                    &http,
                    &mut rooms,
                    &mut sessions,
                    &mut next_port,
                    &mut routes,
                    &mut tasks,
                    &events.0,
                    &presence_tx,
                    &shutdown_rx,
                    &synced_rx,
                    &pending_offline_hosts,
                    &pending_auth,
                );
            }
            GatewayWake::ChildCompleted(completed) => {
                if let Some(Err(error)) = completed {
                    tracing::debug!(%error, "gateway child task ended");
                }
            }
        }
    }
    tracing::info!("stopping DM gateway");
    let _ = shutdown_tx.send(true);
    if time::timeout(Duration::from_secs(2), async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    if *synced_rx.borrow() {
        let _ = time::timeout(
            Duration::from_secs(1),
            send_snapshot(&http, &config.master_url, Vec::new()),
        )
        .await;
    }
    Ok(())
}

async fn tunnel_handshake(
    mut stream: TcpStream,
    peer: SocketAddr,
    tx: mpsc::Sender<GatewayEvent>,
    _permit: OwnedSemaphorePermit,
) {
    let handshake = timeout(IO_TIMEOUT, async {
        let mut prefix = [0; 4];
        stream.read_exact(&mut prefix).await?;
        let mut input = prefix.as_slice().chain(&mut stream);
        let event = if &prefix == protocol::PREFACE {
            match protocol::read_tunnel_handshake(&mut input).await? {
                TunnelHandshake::Register {
                    host,
                    claim,
                    base,
                    ticket,
                } => GatewayEvent::Register {
                    host,
                    claim,
                    base,
                    ticket,
                    stream,
                },
                TunnelHandshake::Attach {
                    session,
                    connection,
                } => GatewayEvent::Attach {
                    session,
                    connection,
                    stream,
                },
            }
        } else {
            let raw = rdi_proxy_rs::read_frame(&mut input, 4096, IO_TIMEOUT).await?;
            let packet = rdi_proxy_rs::parse_handshake(raw)?;
            GatewayEvent::Guest {
                port: packet.port,
                handshake: packet.raw,
                stream,
            }
        };
        Ok::<_, anyhow::Error>(event)
    })
    .await;
    match handshake {
        Ok(Ok(event)) => {
            if tx.try_send(event).is_err() {
                tracing::warn!(%peer, "dropping handshake because gateway queue is full");
            }
        }
        Ok(Err(error)) => tracing::debug!(%peer, %error, "invalid gateway handshake"),
        Err(_) => tracing::debug!(%peer, "gateway handshake timed out"),
    }
}

fn handle_event(
    event: GatewayEvent,
    config: &crate::config::ServeConfig,
    http: &Client,
    rooms: &mut HashMap<Uuid, Room>,
    sessions: &mut HashMap<Uuid, SessionHandle>,
    next_port: &mut u16,
    routes: &mut HashMap<u16, Uuid>,
    tasks: &mut JoinSet<()>,
    gateway_tx: &mpsc::Sender<GatewayEvent>,
    presence_tx: &mpsc::Sender<PresenceCommand>,
    shutdown_rx: &watch::Receiver<bool>,
    synced_rx: &watch::Receiver<bool>,
    pending_offline_hosts: &PendingOffline,
    pending_auth: &PendingAuth,
) {
    match event {
        GatewayEvent::Register {
            host,
            claim,
            ticket,
            base,
            stream,
        } => {
            if !*synced_rx.borrow() {
                tracing::info!(%host, "deferring registration until initial master sync completes");
                send_status(tasks, stream, protocol::MASTER_UNAVAILABLE);
                return;
            }
            if pending_offline_hosts.lock().unwrap().contains_key(&host) {
                tracing::info!(%host, "deferring registration while prior offline report is pending");
                send_status(tasks, stream, protocol::MASTER_UNAVAILABLE);
                return;
            }
            if rooms.contains_key(&host) {
                tracing::info!(%host, "rejected registration for an active room");
                send_status(tasks, stream, protocol::BUSY);
                return;
            }
            let Some(authorization) = Authorization::begin(host, pending_auth, synced_rx.clone())
            else {
                send_status(tasks, stream, protocol::MASTER_UNAVAILABLE);
                return;
            };
            let http = http.clone();
            let master = config.master_url.clone();
            let tx = gateway_tx.clone();
            tasks.spawn(async move {
                let result =
                    authorize_registration(&http, &master, host, claim, &ticket, base).await;
                let _ = tx
                    .send(GatewayEvent::Authorized {
                        authorization,
                        claim,
                        stream,
                        result,
                    })
                    .await;
            });
        }
        GatewayEvent::Authorized {
            authorization,
            claim,
            stream,
            result,
        } => {
            let host = authorization.host;
            if !authorization.current()
                || rooms.contains_key(&host)
                || pending_offline_hosts.lock().unwrap().contains_key(&host)
            {
                send_status(tasks, stream, protocol::MASTER_UNAVAILABLE);
                return;
            }
            match result {
                Ok(Registration::Allowed) => {}
                Ok(Registration::HostNotFound) => {
                    tracing::info!(%host, "rejected registration for unknown host");
                    send_status(tasks, stream, protocol::HOST_NOT_FOUND);
                    return;
                }
                Ok(Registration::ClaimRefused) => {
                    tracing::info!(%host, ?claim, "rejected registration without a valid takeover claim");
                    send_status(tasks, stream, protocol::CLAIM_REFUSED);
                    return;
                }
                Ok(Registration::TicketRefused) => {
                    tracing::info!(%host, "rejected registration with an invalid ticket");
                    send_status(tasks, stream, protocol::TICKET_REFUSED);
                    return;
                }
                Ok(Registration::VersionOutdated) => {
                    send_status(tasks, stream, protocol::VERSION_OUTDATED);
                    return;
                }
                Ok(Registration::NotOwner) => {
                    tracing::info!(%host, "rejected registration from a player who is not the room's host");
                    send_status(tasks, stream, protocol::NOT_OWNER);
                    return;
                }
                Err(error) => {
                    tracing::warn!(%host, %error, "master unavailable while checking host");
                    send_status(tasks, stream, protocol::MASTER_UNAVAILABLE);
                    return;
                }
            }
            let Ok(online) = presence_tx.try_reserve() else {
                send_status(tasks, stream, protocol::MASTER_UNAVAILABLE);
                return;
            };
            let Some(port) = allocate_port(routes, next_port) else {
                send_status(tasks, stream, protocol::NO_PORT);
                return;
            };
            let session = Uuid::now_v7();
            let (tx, rx) = mpsc::channel(CONTROL_CAPACITY);
            let actor_tx = tx.clone();
            rooms.insert(host, Room { session, port });
            routes.insert(port, session);
            sessions.insert(session, SessionHandle { tx });
            tracing::info!(%host, %session, port, "host registered");
            let (ack, registered) = oneshot::channel();
            tasks.spawn(session_actor(
                registered,
                host,
                session,
                port,
                stream,
                rx,
                actor_tx,
                gateway_tx.clone(),
                shutdown_rx.clone(),
            ));
            online.send(PresenceCommand::Online(
                PresenceSession {
                    host,
                    session,
                    game_port: port,
                },
                ack,
            ));
        }
        GatewayEvent::Guest {
            port,
            handshake,
            stream,
        } => {
            let Some(&session) = routes.get(&port) else {
                tracing::debug!(port, "closing guest for offline room");
                return;
            };
            let Some(handle) = sessions.get(&session) else {
                return;
            };
            if handle.tx.capacity() <= 4
                || handle
                    .tx
                    .try_send(SessionCommand::Guest(stream, handshake))
                    .is_err()
            {
                tracing::warn!(port, %session, "dropping guest because host queue is full");
            }
        }
        GatewayEvent::Attach {
            session,
            connection,
            stream,
        } => {
            let Some(handle) = sessions.get(&session) else {
                tracing::debug!(%session, connection, "closing attach for unknown session");
                return;
            };
            if handle
                .tx
                .try_send(SessionCommand::Attach { connection, stream })
                .is_err()
            {
                tracing::warn!(%session, connection, "dropping attach because host queue is full");
            }
        }
        GatewayEvent::SessionEnded { host, session } => {
            sessions.remove(&session);
            if rooms.get(&host).map(|r| r.session) == Some(session) {
                if let Some(room) = rooms.remove(&host) {
                    routes.remove(&room.port);
                }
                pending_offline_hosts.lock().unwrap().insert(host, session);
                // The per-host gate above prevents a later Online overtaking this report.
                let tx = presence_tx.clone();
                tasks.spawn(async move {
                    if tx
                        .send(PresenceCommand::Offline { host, session })
                        .await
                        .is_err()
                    {
                        tracing::debug!(%host, %session, "presence reporter stopped");
                    }
                });
            }
            tracing::info!(%host, %session, "host session ended");
        }
    }
}

fn allocate_port(routes: &HashMap<u16, Uuid>, next: &mut u16) -> Option<u16> {
    for _ in 0..u16::MAX {
        let port = *next;
        *next = port.checked_add(1).unwrap_or(1);
        if !routes.contains_key(&port) {
            return Some(port);
        }
    }
    None
}

fn send_status(tasks: &mut JoinSet<()>, mut stream: TcpStream, status: u8) {
    tasks.spawn(async move {
        let result = timeout(IO_TIMEOUT, protocol::write_status(&mut stream, status)).await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::debug!(%error, "status response failed"),
            Err(error) => tracing::debug!(%error, "status response timed out"),
        }
    });
}

// Only the actor produces outbound messages. Leave space for heartbeats even
// while a burst of guest handshakes is queued.
fn queue_open(tx: &mpsc::Sender<OutboundControl>, connection: u64) -> Result<bool, ()> {
    if tx.is_closed() {
        return Err(());
    }
    if tx.capacity() <= 4 {
        return Ok(false);
    }
    match tx.try_send(OutboundControl::Open(connection)) {
        Ok(()) => Ok(true),
        Err(mpsc::error::TrySendError::Full(_)) => Ok(false),
        Err(mpsc::error::TrySendError::Closed(_)) => Err(()),
    }
}

async fn session_actor(
    registered: oneshot::Receiver<()>,
    host: Uuid,
    session: Uuid,
    port: u16,
    mut stream: TcpStream,
    mut commands: mpsc::Receiver<SessionCommand>,
    command_tx: mpsc::Sender<SessionCommand>,
    gateway_tx: mpsc::Sender<GatewayEvent>,
    mut shutdown: watch::Receiver<bool>,
) {
    // Only the session waits. Other hosts continue to be served while master commits presence.
    if !matches!(timeout(IO_TIMEOUT, registered).await, Ok(Ok(()))) {
        let _ = timeout(
            IO_TIMEOUT,
            protocol::write_status(&mut stream, protocol::MASTER_UNAVAILABLE),
        )
        .await;
        let _ = gateway_tx
            .send(GatewayEvent::SessionEnded { host, session })
            .await;
        return;
    }
    let (mut reader, mut writer) = split(stream);
    let (out_tx, mut out_rx) = mpsc::channel(CONTROL_CAPACITY);
    let mut io_tasks = JoinSet::new();
    let writer_signal = command_tx.clone();
    io_tasks.spawn(async move {
        while let Some(message) = out_rx.recv().await {
            match timeout(IO_TIMEOUT, write_outbound(&mut writer, message)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    let _ = writer_signal.try_send(SessionCommand::IoClosed(error.to_string()));
                    break;
                }
                Err(_) => {
                    let _ = writer_signal.try_send(SessionCommand::IoClosed(
                        "control write timed out".to_string(),
                    ));
                    break;
                }
            }
        }
    });
    let reader_io = command_tx;
    io_tasks.spawn(async move {
        loop {
            match protocol::read_host_message(&mut reader).await {
                Ok(message) => {
                    if reader_io
                        .send(SessionCommand::Control(message))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(error) => {
                    let _ = reader_io.try_send(SessionCommand::IoClosed(error.to_string()));
                    break;
                }
            }
        }
    });
    let _ = out_tx.try_send(OutboundControl::Ready { session, port });
    let mut pending: HashMap<u64, (TcpStream, Vec<u8>, Instant)> = HashMap::new();
    let mut relays: JoinSet<Result<(u64, u64)>> = JoinSet::new();
    let mut expiry = time::interval(Duration::from_secs(1));
    let mut ping = time::interval(PING_INTERVAL);
    let mut last_pong = Instant::now();
    let mut next_connection: u64 = 1;
    let mut reason = "control closed".to_string();
    'actor: loop {
        while let Some(result) = relays.try_join_next() {
            match result {
                Ok(Ok((to_host, to_guest))) => {
                    tracing::debug!(%host, %session, to_host, to_guest, "guest relay ended")
                }
                Ok(Err(error)) => {
                    tracing::warn!(%host, %session, %error, "guest relay ended with I/O error")
                }
                Err(error) => {
                    tracing::debug!(%host, %session, %error, "guest relay task cancelled")
                }
            }
        }
        tokio::select! {
            command = commands.recv() => match command {
                Some(SessionCommand::Guest(guest, handshake)) => {
                    if pending.len() + relays.len() >= MAX_CONNECTIONS {
                        tracing::warn!(%host, %session, "dropping guest because session capacity is full");
                    } else {
                        let connection = next_connection;
                        next_connection = next_connection.wrapping_add(1);
                        match queue_open(&out_tx, connection) {
                            Ok(true) => { pending.insert(connection, (guest, handshake, Instant::now() + PAIRING_TIMEOUT)); }
                            Ok(false) => tracing::debug!(%host, %session, "dropping new guest to preserve control capacity"),
                            Err(()) => { reason = "control writer closed".to_string(); break 'actor; }
                        }
                    }
                }
                Some(SessionCommand::Attach { connection, stream }) => {
                    let Some((guest, handshake, deadline)) = pending.remove(&connection) else {
                        tracing::debug!(%host, %session, connection, "dropping unknown or late attach");
                        continue;
                    };
                    if deadline <= Instant::now() {
                        tracing::debug!(%host, %session, connection, "dropping attach after pairing deadline");
                    } else if relays.len() >= MAX_CONNECTIONS {
                        tracing::warn!(%host, %session, connection, "dropping attach because relay capacity is full");
                    } else {
                        let label = relay::RelayLabel { host, session, connection };
                        relays.spawn(async move { relay::relay(guest, stream, handshake, label).await });
                    }
                }
                Some(SessionCommand::Control(message)) => match message {
                    HostMessage::Pong => last_pong = Instant::now(),
                    HostMessage::Failed(connection) => { pending.remove(&connection); tracing::debug!(%host, %session, connection, "host reported connection failure"); }
                },
                Some(SessionCommand::IoClosed(error)) => { reason = error; break 'actor; }
                None => break 'actor,
            },
            _ = expiry.tick() => {
                let now = Instant::now();
                if now.duration_since(last_pong) >= PONG_TIMEOUT {
                    reason = "host heartbeat timed out".to_string();
                    break 'actor;
                }
                pending.retain(|connection, (_, _, deadline)| {
                    if *deadline <= now { tracing::debug!(%host, %session, connection, "guest pairing timed out"); false } else { true }
                });
            }
            _ = ping.tick() => {
                if last_pong.elapsed() >= PONG_TIMEOUT { reason = "host heartbeat timed out".to_string(); break 'actor; }
                if let Err(mpsc::error::TrySendError::Closed(_)) = out_tx.try_send(OutboundControl::Ping) {
                    reason = "control writer closed".to_string();
                    break 'actor;
                }
            }
            io_result = io_tasks.join_next() => {
                if let Some(result) = io_result {
                    reason = match result {
                        Ok(()) => "control I/O task ended".to_string(),
                        Err(error) => format!("control I/O task failed: {error}"),
                    };
                    break 'actor;
                }
            }
            changed = shutdown.changed() => {
                if changed.is_ok() { reason = "gateway shutting down".to_string(); break 'actor; }
            }
        }
    }
    pending.clear();
    io_tasks.abort_all();
    relays.abort_all();
    while io_tasks.join_next().await.is_some() {}
    while relays.join_next().await.is_some() {}
    let ended = GatewayEvent::SessionEnded { host, session };
    let stopping = *shutdown.borrow();
    if !stopping {
        tokio::select! {
            result = gateway_tx.send(ended) => { if result.is_err() { tracing::debug!(%session, "gateway event loop already stopped"); } }
            changed = shutdown.changed() => { let _ = changed; }
        }
    }
    tracing::debug!(%host, %session, %reason, "session actor stopped");
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Registration {
    Allowed,
    HostNotFound,
    ClaimRefused,
    TicketRefused,
    NotOwner,
    VersionOutdated,
}

#[derive(Deserialize)]
struct RegistrationData {
    allowed: bool,
    #[serde(default)]
    refusal: Option<String>,
}

async fn authorize_registration(
    client: &Client,
    master_url: &str,
    host: Uuid,
    claim: Option<Uuid>,
    ticket: &str,
    base: serde_json::Value,
) -> Result<Registration> {
    let response = client
        .post(format!("{master_url}/gateway/hosts/{host}/registration"))
        .json(&serde_json::json!({ "claimId": claim, "ticket": ticket,"base":base }))
        .send()
        .await
        .context("ask master to authorize registration")?
        .error_for_status()
        .context("master returned an HTTP error")?;
    let body: ApiResponse<RegistrationData> = response
        .json()
        .await
        .context("decode master registration response")?;
    if body.code != 0 {
        tracing::debug!(%host, message = %body.msg, "master rejected registration lookup");
    }
    registration_outcome(body)
}

fn registration_outcome(body: ApiResponse<RegistrationData>) -> Result<Registration> {
    if body.code != 0 {
        return Ok(Registration::HostNotFound);
    }
    match body.data {
        Some(data) if data.allowed => Ok(Registration::Allowed),
        Some(data) => Ok(match data.refusal.as_deref() {
            Some("versionOutdated") => Registration::VersionOutdated,
            Some("ticket") => Registration::TicketRefused,
            Some("notOwner") => Registration::NotOwner,
            _ => Registration::ClaimRefused,
        }),
        // Fail closed: an answer without a decision must not start a session.
        None => Err(anyhow!("master registration response has no data")),
    }
}

async fn presence_reporter(
    master_url: String,
    client: Client,
    mut commands: mpsc::Receiver<PresenceCommand>,
    mut shutdown: watch::Receiver<bool>,
    synced_tx: watch::Sender<bool>,
    pending_offline_hosts: PendingOffline,
) {
    let mut desired: HashMap<Uuid, PresenceSession> = HashMap::new();
    let mut pending_offline: HashMap<Uuid, Uuid> = HashMap::new();
    let mut initial_sync_pending = true;
    let mut resync_pending = false;
    let mut next_tick = tokio::time::Instant::now();
    loop {
        if !pending_offline.is_empty() {
            next_tick = next_tick.min(tokio::time::Instant::now() + SYNC_RETRY_INTERVAL);
        }
        let timer = time::sleep_until(next_tick);
        tokio::pin!(timer);
        tokio::select! {
            command = commands.recv() => match command {
                Some(PresenceCommand::Online(session, ack)) => {
                    let host = session.host;
                    if !ack.is_closed() {
                        match send_online(&client, &master_url, &session).await {
                            Ok(()) if ack.send(()).is_ok() => {
                                desired.insert(host, session);
                                continue;
                            }
                            result => tracing::warn!(%host, ?result, "registration unconfirmed"),
                        }
                    }
                    // A lost PUT response can still mean the session was committed.
                    pending_offline_hosts.lock().unwrap().insert(host, session.session);
                    pending_offline.insert(host, session.session);
                    flush_offline(&client, &master_url, &mut pending_offline, &pending_offline_hosts).await;
                }
                Some(PresenceCommand::Offline { host, session }) => {
                    if desired.get(&host).is_some_and(|current| current.session == session) {
                        desired.remove(&host);
                        pending_offline.insert(host, session);
                        flush_offline(&client, &master_url, &mut pending_offline, &pending_offline_hosts).await;
                    } else if !pending_offline.contains_key(&host) {
                        // Failed registration was already withdrawn before SessionEnded.
                        offline_confirmed(&pending_offline_hosts, host, session);
                    }
                }
                None => break,
            },
            _ = &mut timer => {
                if !initial_sync_pending {
                    flush_offline(&client, &master_url, &mut pending_offline, &pending_offline_hosts).await;
                }
                match send_heartbeat(&client, &master_url, initial_sync_pending).await {
                    Ok(sync_required) if sync_required || initial_sync_pending || resync_pending => {
                        match send_snapshot(&client, &master_url, desired.values().cloned().collect()).await {
                            Ok(()) => {
                                if initial_sync_pending {
                                    tracing::info!(sessions = desired.len(), "completed initial DM gateway presence sync");
                                }
                                initial_sync_pending = false;
                                resync_pending = false;
                                let _ = synced_tx.send(true);
                                for (host, session) in pending_offline.drain() {
                                    offline_confirmed(&pending_offline_hosts, host, session);
                                }
                            }
                            Err(error) => {
                                synced_tx.send_replace(false);
                                resync_pending = true;
                                tracing::warn!(%error, "master presence snapshot failed; will retry");
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(%error, "master heartbeat failed");
                        synced_tx.send_replace(false);
                        resync_pending = true;
                    }
                }
                let delay = if initial_sync_pending || resync_pending || !pending_offline.is_empty() {
                    SYNC_RETRY_INTERVAL
                } else {
                    HEARTBEAT_INTERVAL
                };
                next_tick = tokio::time::Instant::now() + delay;
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
        }
    }
}

fn offline_confirmed(blocked: &PendingOffline, host: Uuid, session: Uuid) {
    let mut hosts = blocked.lock().unwrap();
    if hosts.get(&host) == Some(&session) {
        hosts.remove(&host);
    }
}

async fn flush_offline(
    client: &Client,
    master_url: &str,
    pending: &mut HashMap<Uuid, Uuid>,
    blocked: &PendingOffline,
) {
    let mut failed = HashMap::new();
    for (host, session) in pending.drain() {
        match send_offline(client, master_url, host, session).await {
            Ok(()) => offline_confirmed(blocked, host, session),
            Err(error) => {
                tracing::warn!(%host, %error, "master offline report failed");
                failed.insert(host, session);
            }
        }
    }
    *pending = failed;
}

async fn send_online(client: &Client, master_url: &str, session: &PresenceSession) -> Result<()> {
    let body = SessionChange {
        session_id: session.session,
        game_port: Some(session.game_port),
    };
    send_change(
        client
            .put(format!("{master_url}/gateway/hosts/{}", session.host))
            .json(&body),
    )
    .await
}

async fn send_offline(client: &Client, master_url: &str, host: Uuid, session: Uuid) -> Result<()> {
    let body = SessionChange {
        session_id: session,
        game_port: None,
    };
    send_change(
        client
            .delete(format!("{master_url}/gateway/hosts/{host}"))
            .json(&body),
    )
    .await
}

async fn send_change(request: reqwest::RequestBuilder) -> Result<()> {
    let response = request
        .send()
        .await
        .context("send master presence request")?
        .error_for_status()
        .context("master returned an HTTP error")?;
    let body: ApiResponse<serde_json::Value> = response
        .json()
        .await
        .context("decode master presence response")?;
    if body.code == 0 {
        Ok(())
    } else {
        Err(anyhow!("master rejected presence report: {}", body.msg))
    }
}

async fn send_heartbeat(client: &Client, master_url: &str, starting: bool) -> Result<bool> {
    let url = format!("{master_url}/gateway/heartbeat");
    let mut response = client
        .post(&url)
        .send()
        .await
        .context("send master heartbeat")?;
    // Only the newly bound listener may replace an existing instance. Never
    // let a superseded reporter reclaim ownership on a periodic heartbeat.
    if starting && response.status() == reqwest::StatusCode::CONFLICT {
        let previous: Uuid = response
            .json()
            .await
            .context("read previous gateway instance")?;
        response = client
            .post(&url)
            .header("x-dm-previous-instance", previous.to_string())
            .send()
            .await
            .context("confirm gateway replacement")?;
    }
    let response = response
        .error_for_status()
        .context("master returned an HTTP error")?;
    let body: ApiResponse<HeartbeatData> = response
        .json()
        .await
        .context("decode master heartbeat response")?;
    if body.code == 0 {
        Ok(body.data.context("missing heartbeat data")?.sync_required)
    } else {
        Err(anyhow!("master rejected heartbeat: {}", body.msg))
    }
}

async fn send_snapshot(
    client: &Client,
    master_url: &str,
    sessions: Vec<PresenceSession>,
) -> Result<()> {
    let body: Vec<SessionReport> = sessions
        .into_iter()
        .map(|session| SessionReport {
            host_id: session.host,
            session_id: session.session,
            game_port: session.game_port,
        })
        .collect();
    let response = client
        .put(format!("{master_url}/gateway/sessions"))
        .json(&SnapshotRequest { sessions: body })
        .send()
        .await
        .context("send master presence snapshot")?
        .error_for_status()
        .context("master returned an HTTP error")?;
    let body: ApiResponse<serde_json::Value> = response
        .json()
        .await
        .context("decode master snapshot response")?;
    if body.code == 0 {
        Ok(())
    } else {
        Err(anyhow!("master rejected presence snapshot: {}", body.msg))
    }
}

async fn write_outbound<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    message: OutboundControl,
) -> Result<()> {
    match message {
        OutboundControl::Ready { session, port } => {
            protocol::write_ready(writer, session, port).await
        }
        OutboundControl::Open(connection) => {
            protocol::write_connection_opcode(writer, protocol::OPEN, connection).await
        }
        OutboundControl::Ping => protocol::write_control_opcode(writer, protocol::PING).await,
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;

    #[tokio::test]
    async fn authorization_is_bounded_and_invalidated_by_resync() {
        let (tx, rx) = watch::channel(true);
        let pending = PendingAuth::default();
        let host = Uuid::now_v7();
        let auth = Authorization::begin(host, &pending, rx.clone()).unwrap();
        assert!(Authorization::begin(host, &pending, rx.clone()).is_none());
        let others: Vec<_> = (1..AUTH_CAPACITY)
            .map(|_| Authorization::begin(Uuid::now_v7(), &pending, rx.clone()).unwrap())
            .collect();
        assert!(Authorization::begin(Uuid::now_v7(), &pending, rx.clone()).is_none());
        assert!(auth.current());
        tx.send(false).unwrap();
        tx.send(true).unwrap();
        assert!(!auth.current());
        drop((auth, others));
        assert!(pending.lock().unwrap().is_empty());
        assert!(Authorization::begin(host, &pending, rx).unwrap().current());
    }

    #[test]
    fn guest_bursts_leave_room_for_heartbeat_and_recover_after_drain() {
        let (tx, mut rx) = mpsc::channel(CONTROL_CAPACITY);
        for id in 0..(CONTROL_CAPACITY - 4) as u64 {
            assert_eq!(queue_open(&tx, id), Ok(true));
        }
        assert_eq!(queue_open(&tx, 999), Ok(false));
        for _ in 0..4 {
            assert!(tx.try_send(OutboundControl::Ping).is_ok());
        }
        assert_eq!(queue_open(&tx, 999), Ok(false));
        while rx.try_recv().is_ok() {}
        assert_eq!(queue_open(&tx, 1000), Ok(true));
        drop(rx);
        assert_eq!(queue_open(&tx, 1001), Err(()));
    }

    #[tokio::test]
    async fn ready_requires_master_ack() {
        for accepted in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut peer = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (stream, _) = listener.accept().await.unwrap();
            let (ack, registered) = oneshot::channel();
            let (tx, rx) = mpsc::channel(4);
            let (events, mut ended) = mpsc::channel(4);
            let (_stop, shutdown) = watch::channel(false);
            let task = tokio::spawn(session_actor(
                registered,
                Uuid::now_v7(),
                Uuid::now_v7(),
                25565,
                stream,
                rx,
                tx,
                events,
                shutdown,
            ));
            assert!(
                timeout(Duration::from_millis(30), peer.read_u8())
                    .await
                    .is_err()
            );
            let expected = if accepted {
                ack.send(()).unwrap();
                protocol::READY
            } else {
                drop(ack);
                protocol::MASTER_UNAVAILABLE
            };
            assert_eq!(
                timeout(IO_TIMEOUT, peer.read_u8()).await.unwrap().unwrap(),
                expected
            );
            drop(peer);
            assert!(matches!(
                timeout(IO_TIMEOUT, ended.recv()).await.unwrap(),
                Some(GatewayEvent::SessionEnded { .. })
            ));
            task.await.unwrap();
        }
    }

    fn response(code: i8, data: Option<bool>) -> ApiResponse<RegistrationData> {
        ApiResponse {
            code,
            msg: String::new(),
            data: data.map(|allowed| RegistrationData {
                allowed,
                refusal: None,
            }),
        }
    }

    #[test]
    fn master_answers_decide_the_registration() {
        assert_eq!(
            registration_outcome(response(0, Some(true))).unwrap(),
            Registration::Allowed
        );
        assert_eq!(
            registration_outcome(response(0, Some(false))).unwrap(),
            Registration::ClaimRefused
        );
        assert_eq!(
            registration_outcome(response(-1, None)).unwrap(),
            Registration::HostNotFound
        );
    }

    #[test]
    fn the_reason_for_a_refusal_is_passed_on() {
        let refused = |refusal: &str| ApiResponse {
            code: 0,
            msg: String::new(),
            data: Some(RegistrationData {
                allowed: false,
                refusal: Some(refusal.to_owned()),
            }),
        };
        assert_eq!(
            registration_outcome(refused("ticket")).unwrap(),
            Registration::TicketRefused
        );
        assert_eq!(
            registration_outcome(refused("notOwner")).unwrap(),
            Registration::NotOwner
        );
        assert_eq!(
            registration_outcome(refused("claim")).unwrap(),
            Registration::ClaimRefused
        );
        assert_eq!(
            registration_outcome(refused("newer")).unwrap(),
            Registration::ClaimRefused
        );
    }

    #[test]
    fn an_answer_without_a_decision_does_not_start_a_session() {
        assert!(registration_outcome(response(0, None)).is_err());
    }

    #[test]
    fn late_offline_ack_does_not_unblock_a_newer_session() {
        let host = Uuid::now_v7();
        let current = Uuid::now_v7();
        let blocked = PendingOffline::default();
        blocked.lock().unwrap().insert(host, current);
        offline_confirmed(&blocked, host, Uuid::now_v7());
        assert!(blocked.lock().unwrap().contains_key(&host));
        offline_confirmed(&blocked, host, current);
        assert!(blocked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reporter_forces_initial_sync_retries_failures_and_gates_synced() {
        use std::sync::Mutex;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        #[derive(Default)]
        struct MockMaster {
            fail_first_heartbeats: usize,
            fail_first_snapshots: usize,
            heartbeats: usize,
            snapshots: usize,
            sessions: HashMap<Uuid, (Uuid, u16)>,
            instances_seen: Vec<String>,
        }

        let host = Uuid::now_v7();
        let old_session = Uuid::now_v7();
        let state = Arc::new(Mutex::new(MockMaster {
            fail_first_heartbeats: 1,
            fail_first_snapshots: 1,
            sessions: HashMap::from([(host, (old_session, 4))]),
            ..Default::default()
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_state = state.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let st = srv_state.clone();
                tokio::spawn(async move {
                    let (r, mut w) = sock.split();
                    let mut br = BufReader::new(r);
                    loop {
                        let mut req_line = String::new();
                        if br.read_line(&mut req_line).await.unwrap_or(0) == 0 {
                            break;
                        }
                        let mut content_len = 0usize;
                        let mut inst = None;
                        loop {
                            let mut h = String::new();
                            if br.read_line(&mut h).await.unwrap_or(0) == 0 || h == "\r\n" {
                                break;
                            }
                            if let Some((k, v)) = h.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                } else if k.eq_ignore_ascii_case(GATEWAY_INSTANCE_HEADER) {
                                    inst = Some(v.trim().to_string());
                                }
                            }
                        }
                        let mut body = vec![0u8; content_len];
                        if content_len > 0 && br.read_exact(&mut body).await.is_err() {
                            break;
                        }
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("");
                        let path = parts.next().unwrap_or("");
                        let (status_line, resp_body) = {
                            let mut s = st.lock().unwrap();
                            if let Some(i) = inst {
                                s.instances_seen.push(i);
                            }
                            match (method, path) {
                                ("POST", "/gateway/heartbeat") => {
                                    s.heartbeats += 1;
                                    if s.fail_first_heartbeats > 0 {
                                        s.fail_first_heartbeats -= 1;
                                        (
                                            "503 Service Unavailable",
                                            r#"{"code":-1,"msg":"busy"}"#.to_string(),
                                        )
                                    } else {
                                        // Initial sync is mandatory even if the heartbeat did not request it.
                                        (
                                            "200 OK",
                                            r#"{"code":0,"msg":"","data":{"syncRequired":false}}"#
                                                .to_string(),
                                        )
                                    }
                                }
                                ("PUT", "/gateway/sessions") => {
                                    s.snapshots += 1;
                                    if s.fail_first_snapshots > 0 {
                                        s.fail_first_snapshots -= 1;
                                        (
                                            "503 Service Unavailable",
                                            r#"{"code":-1,"msg":"transient"}"#.to_string(),
                                        )
                                    } else {
                                        s.sessions.clear();
                                        ("200 OK", r#"{"code":0,"msg":""}"#.to_string())
                                    }
                                }
                                _ => ("200 OK", r#"{"code":0,"msg":""}"#.to_string()),
                            }
                        };
                        let reply = format!(
                            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                            resp_body.len(),
                            resp_body
                        );
                        if w.write_all(reply.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::HeaderName::from_static(GATEWAY_INSTANCE_HEADER),
            reqwest::header::HeaderValue::from_str(&Uuid::now_v7().to_string()).unwrap(),
        );
        let client = Client::builder()
            .default_headers(headers)
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let (_tx, rx) = mpsc::channel(8);
        let (stop_tx, stop_rx) = watch::channel(false);
        let (synced_tx, mut synced_rx) = watch::channel(false);
        let pending_hosts = Arc::new(StdMutex::new(HashMap::new()));
        let rep = tokio::spawn(presence_reporter(
            format!("http://{addr}"),
            client,
            rx,
            stop_rx,
            synced_tx,
            pending_hosts,
        ));

        // Must stay unsynced while first heartbeat and first snapshot fail!
        time::sleep(Duration::from_millis(200)).await;
        assert!(
            !*synced_rx.borrow(),
            "must not mark synced before snapshot succeeds"
        );

        timeout(Duration::from_secs(9), synced_rx.wait_for(|v| *v))
            .await
            .expect("reporter must converge after transient failures")
            .unwrap();
        {
            let s = state.lock().unwrap();
            assert!(s.heartbeats >= 3);
            assert!(s.snapshots >= 2);
            assert!(
                s.sessions.is_empty(),
                "startup snapshot must clear stale sessions"
            );
            assert!(!s.instances_seen.is_empty());
        }
        let _ = stop_tx.send(true);
        rep.await.unwrap();
        server.abort();
    }
}
