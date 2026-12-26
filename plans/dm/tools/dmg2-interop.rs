//! Offline DMG2 interoperability check. Run with bash plans/dm/tools/dmg2-interop.sh.
//! The real gateway runs in-process, with synthetic visitors and a loopback HTTP
//! master. Aborting its task simulates abrupt loss of the control and data sockets.
#[allow(dead_code)]
mod config;
mod gateway;
mod protocol;
mod relay;
mod rooms;

use rdi_dm::{
    client::tunnel::{self, *},
    wire::Version,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Barrier, Notify, mpsc},
    task::JoinSet,
    time::timeout,
};
use tracing::{
    Event, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{Layer, filter::LevelFilter, layer::Context, prelude::*};
use uuid::{Uuid, uuid};

const HOST: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789ab");
const CLAIM: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789cd");
const CYCLE: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789ef");
const VISITORS: usize = 8;
const UP: usize = 1 << 20;
const DOWN: usize = 512 << 10;

#[derive(Clone, Default)]
struct Traffic(Arc<Mutex<BTreeMap<(Uuid, u64), (u64, u64)>>>);

#[derive(Default)]
struct RelayEvent {
    session: Option<Uuid>,
    connection: u64,
    to_host: u64,
    to_guest: u64,
}

impl Visit for RelayEvent {
    fn record_u64(&mut self, field: &Field, value: u64) {
        match field.name() {
            "connection" => self.connection = value,
            "to_host" => self.to_host = value,
            "to_guest" => self.to_guest = value,
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "session" {
            self.session = Some(format!("{value:?}").parse().unwrap());
        }
    }
}

impl<S: Subscriber> Layer<S> for Traffic {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        if event.metadata().fields().field("to_host").is_none() {
            return;
        }
        let mut relay = RelayEvent::default();
        event.record(&mut relay);
        let key = (relay.session.unwrap(), relay.connection);
        assert!(
            self.0
                .lock()
                .unwrap()
                .insert(key, (relay.to_host, relay.to_guest))
                .is_none()
        );
    }
}

impl Traffic {
    fn check(&self, session: Uuid) {
        let records = self.0.lock().unwrap();
        let relays: Vec<_> = records
            .iter()
            .filter(|((id, _), _)| *id == session)
            .collect();
        assert_eq!(relays.len(), VISITORS);
        // The gateway includes the eight-byte login handshake, the visitor ID
        // and one byte in each direction sent after new visitors are rejected.
        for (_, counters) in &relays {
            assert_eq!(**counters, ((UP + 10) as u64, (DOWN + 1) as u64));
        }
        println!(
            "PASS 1 host + {VISITORS} simultaneous visitors, gateway counters to_host={} to_guest={}",
            (UP + 10) * VISITORS,
            (DOWN + 1) * VISITORS
        );
    }
}

#[derive(Clone, Default)]
struct Source(Arc<AtomicU8>);
impl RegistrationSource for Source {
    async fn ticket(&self, host: Uuid) -> Result<String, RegistrationError> {
        assert_eq!(host, HOST);
        let id = self.0.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(format!("ticket-{id}"))
    }
    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        assert_eq!(host, HOST);
        Ok(Version {
            sequence: 299 + u32::from(self.0.load(Ordering::SeqCst)),
            cycle: CYCLE,
            digest: [0xcc; 20],
        })
    }
}

async fn master(
    listener: TcpListener,
    registrations: Arc<Mutex<Vec<Value>>>,
    synced: Arc<Notify>,
    offline: mpsc::UnboundedSender<Uuid>,
) {
    loop {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            bytes.push(stream.read_u8().await.unwrap());
        }
        let headers = String::from_utf8(bytes).unwrap();
        let mut request = headers.lines().next().unwrap().split_whitespace();
        let method = request.next().unwrap();
        let path = request.next().unwrap();
        let length = headers
            .lines()
            .find_map(|line| {
                line.to_lowercase()
                    .strip_prefix("content-length: ")
                    .map(|s| s.parse::<usize>().unwrap())
            })
            .unwrap_or(0);
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await.unwrap();
        let mut status = "200 OK";
        let data = match (method, path) {
            ("POST", "/gateway/heartbeat") => json!({"syncRequired": false, "leavingCount": 0}),
            ("PUT", "/gateway/sessions") => json!({"rejected": []}),
            ("POST", path) if path == format!("/gateway/hosts/{HOST}/registration") => {
                let body: Value = serde_json::from_slice(&body).unwrap();
                registrations.lock().unwrap().push(body);
                match registrations.lock().unwrap().len() {
                    1 => {
                        status = "503 Service Unavailable";
                        json!(null)
                    }
                    5 => json!({"allowed": false, "refusal": "notOwner"}),
                    _ => json!({"allowed": true}),
                }
            }
            ("PUT" | "DELETE", path) if path == format!("/gateway/hosts/{HOST}") => json!({}),
            _ => panic!("unexpected {method} {path}"),
        };
        let response = json!({"code":0,"msg":"","data":data}).to_string();
        let message = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        );
        stream.write_all(message.as_bytes()).await.unwrap();
        if path == "/gateway/sessions" {
            synced.notify_one();
        }
        if method == "DELETE" {
            let body: Value = serde_json::from_slice(&body).unwrap();
            offline
                .send(serde_json::from_value(body["sessionId"].clone()).unwrap())
                .unwrap();
        }
    }
}

async fn start_gateway(
    addr: std::net::SocketAddr,
    master: std::net::SocketAddr,
    synced: &Notify,
) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let config = config::ServeConfig {
        tunnel_listen: addr,
        master_url: format!("http://{master}"),
        master_token: "local-test".into(),
    };
    let task = tokio::spawn(gateway::run(config));
    synced.notified().await;
    task
}

fn handshake(port: u16) -> Vec<u8> {
    // Login handshake, protocol 767, empty hostname and the logical port.
    let mut bytes = vec![7, 0, 0xff, 0x05, 0];
    bytes.extend(port.to_be_bytes());
    bytes.push(2);
    bytes
}

async fn guest(
    gateway: std::net::SocketAddr,
    game: &TcpListener,
    port: u16,
) -> (TcpStream, TcpStream) {
    let mut guest = TcpStream::connect(gateway).await.unwrap();
    let mut bytes = handshake(port);
    bytes.extend(b"payload");
    guest.write_all(&bytes).await.unwrap();
    let (mut local, _) = game.accept().await.unwrap();
    let mut got = vec![0; bytes.len()];
    local.read_exact(&mut got).await.unwrap();
    assert_eq!(got, bytes);
    (guest, local)
}

async fn assert_eof(stream: &mut TcpStream) {
    let mut byte = [0];
    match stream.read(&mut byte).await {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("expected closed stream, got {other:?}"),
    }
}

async fn reject_stale(gateway: std::net::SocketAddr, game: &TcpListener, old: Ready) {
    let mut data = TcpStream::connect(gateway).await.unwrap();
    let mut frame = Vec::from(*b"DMG2\x02");
    frame.extend_from_slice(old.session_id.as_bytes());
    frame.extend_from_slice(&1u64.to_be_bytes());
    data.write_all(&frame).await.unwrap();
    assert_eof(&mut data).await;
    let mut guest = TcpStream::connect(gateway).await.unwrap();
    guest
        .write_all(&handshake(old.game_port.get()))
        .await
        .unwrap();
    assert_eof(&mut guest).await;
    assert!(
        timeout(Duration::from_millis(50), game.accept())
            .await
            .is_err()
    );
}

async fn stress(
    gateway: std::net::SocketAddr,
    game: &TcpListener,
    tunnel: &Tunnel,
    ready: Ready,
) -> Vec<(TcpStream, TcpStream)> {
    let mut guests = Vec::new();
    for id in 0..VISITORS {
        let mut stream = TcpStream::connect(gateway).await.unwrap();
        let mut frame = handshake(ready.game_port.get());
        frame.push(id as u8);
        stream.write_all(&frame).await.unwrap();
        guests.push(Some(stream));
    }
    let barrier = Arc::new(Barrier::new(VISITORS + 1));
    let mut relays = JoinSet::new();
    for _ in 0..VISITORS {
        let (mut local, _) = game.accept().await.unwrap();
        let mut header = [0; 9];
        local.read_exact(&mut header).await.unwrap();
        assert_eq!(&header[..8], handshake(ready.game_port.get()));
        let id = header[8];
        let mut guest = guests[id as usize].take().unwrap();
        let start = barrier.clone();
        relays.spawn(async move {
            let to_host = vec![id; UP / 2];
            let to_guest = vec![255 - id; DOWN / 2];
            let mut received_host = vec![0; UP / 2];
            let mut received_guest = vec![0; DOWN / 2];
            let (mut gr, mut gw) = guest.split();
            let (mut lr, mut lw) = local.split();
            for half in 0..2 {
                start.wait().await;
                tokio::try_join!(
                    gw.write_all(&to_host),
                    lw.write_all(&to_guest),
                    lr.read_exact(&mut received_host),
                    gr.read_exact(&mut received_guest),
                )
                .unwrap();
                assert_eq!(received_host, to_host);
                assert_eq!(received_guest, to_guest);
                received_host.fill(0);
                received_guest.fill(0);
                if half == 0 {
                    start.wait().await;
                }
            }
            (guest, local)
        });
    }
    barrier.wait().await;
    // All eight pairs finish their first half before the save gate closes.
    // Release the second half only after rejecting the late guest.
    barrier.wait().await;
    tunnel.stop_accepting_visitors();
    let mut late = TcpStream::connect(gateway).await.unwrap();
    late.write_all(&handshake(ready.game_port.get()))
        .await
        .unwrap();
    assert_eof(&mut late).await;
    assert!(tunnel.is_ready(ready.session_id));
    barrier.wait().await;
    let mut active = Vec::new();
    while let Some(pair) = relays.join_next().await {
        let (mut guest, mut local) = pair.unwrap();
        guest.write_u8(0x55).await.unwrap();
        local.write_u8(0xaa).await.unwrap();
        assert_eq!(local.read_u8().await.unwrap(), 0x55);
        assert_eq!(guest.read_u8().await.unwrap(), 0xaa);
        active.push((guest, local));
    }
    assert_eq!(active.len(), VISITORS);
    assert!(
        timeout(Duration::from_millis(50), game.accept())
            .await
            .is_err()
    );
    println!(
        "PASS leaving during eight full-duplex transfers, late visitor rejected, all existing connections usable"
    );
    active
}

async fn ready(status: &mut tokio::sync::watch::Receiver<TunnelStatus>) -> Ready {
    let state = status
        .wait_for(|s| matches!(s, TunnelStatus::Ready(_)))
        .await
        .unwrap();
    let TunnelStatus::Ready(ready) = *state else {
        unreachable!()
    };
    ready
}

async fn check(traffic: Traffic) {
    let registrations = Arc::new(Mutex::new(Vec::new()));
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let master_addr = server.local_addr().unwrap();
    let synced = Arc::new(Notify::new());
    let (offline, mut departures) = mpsc::unbounded_channel();
    let requests = tokio::spawn(master(
        server,
        registrations.clone(),
        synced.clone(),
        offline,
    ));
    let addr = TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let first = start_gateway(addr, master_addr, &synced).await;
    let game = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let config = TunnelConfig {
        host_id: HOST,
        claim_id: Some(CLAIM),
        target_port: game.local_addr().unwrap().port().try_into().unwrap(),
        gateway: GatewayEndpoint {
            host: "127.0.0.1".into(),
            port: addr.port().try_into().unwrap(),
        },
        fallback: None,
    };
    let source = Source::default();
    let tunnel = tunnel::spawn_gated(config.clone(), source.clone());
    let mut status = tunnel.status();
    let first_ready = ready(&mut status).await;
    // The gateway can defer registration until its initial snapshot is committed.
    assert!(first_ready.base.sequence >= 301);
    // Reproduce a losing candidate reconnecting between registration and
    // the game thread binding the new session. Keep the same socket throughout.
    let mut one = TcpStream::connect(addr).await.unwrap();
    let login = handshake(first_ready.game_port.get());
    one.write_all(&login).await.unwrap();
    assert!(
        timeout(Duration::from_millis(500), game.accept())
            .await
            .is_err()
    );
    assert!(tunnel.accept_visitors(first_ready.session_id));
    let (mut left, _) = timeout(Duration::from_secs(2), game.accept())
        .await
        .unwrap()
        .unwrap();
    let mut received = vec![0; login.len()];
    left.read_exact(&mut received).await.unwrap();
    assert_eq!(received, login);
    println!("PASS early guest held for game admission and forwarded on the original connection");
    let (mut two, mut right) = guest(addr, &game, first_ready.game_port.get()).await;
    one.shutdown().await.unwrap();
    assert_eq!(
        left.read_u8().await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    left.write_all(b"tail").await.unwrap();
    left.shutdown().await.unwrap();
    let mut answer = Vec::new();
    one.read_to_end(&mut answer).await.unwrap();
    assert_eq!(answer, b"tail");
    right.write_all(b"still online").await.unwrap();
    let mut answer = [0; 12];
    two.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"still online");
    println!("PASS 503, role 3, two independent Minecraft guest handshakes, half-close");
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    assert_eq!(
        right.read_u8().await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert_eq!(
        two.read_u8().await.unwrap_err().kind(),
        std::io::ErrorKind::UnexpectedEof
    );
    assert!(!tunnel.is_ready(first_ready.session_id));
    let second = start_gateway(addr, master_addr, &synced).await;
    let second_ready = ready(&mut status).await;
    assert_ne!(second_ready.session_id, first_ready.session_id);
    assert!(second_ready.base.sequence > first_ready.base.sequence);
    assert!(!tunnel.accept_visitors(first_ready.session_id));
    assert!(tunnel.accept_visitors(second_ready.session_id));
    let guests = stress(addr, &game, &tunnel, second_ready).await;
    let start = Instant::now();
    tunnel.shutdown().await.unwrap();
    for (mut guest, mut local) in guests {
        assert_eof(&mut guest).await;
        assert_eof(&mut local).await;
    }
    assert_eq!(departures.recv().await.unwrap(), second_ready.session_id);
    assert!(matches!(*status.borrow(), TunnelStatus::Stopped));
    traffic.check(second_ready.session_id);
    println!(
        "PASS 8 guest connections released and offline acknowledged in {} ms",
        start.elapsed().as_millis()
    );

    let replacement = tunnel::spawn(
        TunnelConfig {
            claim_id: None,
            ..config
        },
        source,
    );
    let mut status = replacement.status();
    let current = ready(&mut status).await;
    assert_ne!(current.session_id, second_ready.session_id);
    assert_ne!(current.game_port, second_ready.game_port);
    assert!(!replacement.is_ready(second_ready.session_id));
    reject_stale(addr, &game, second_ready).await;
    let (mut guest, mut local) = guest(addr, &game, current.game_port.get()).await;
    local.write_all(b"new").await.unwrap();
    let mut answer = [0; 3];
    guest.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"new");
    println!(
        "PASS restart, orderly re-registration, stale data and guest rejection, new session rejoin"
    );
    second.abort();
    assert!(second.await.unwrap_err().is_cancelled());
    let third = start_gateway(addr, master_addr, &synced).await;
    let end = status
        .wait_for(|s| matches!(s, TunnelStatus::Terminal(_)))
        .await
        .unwrap()
        .clone();
    assert!(matches!(
        end,
        TunnelStatus::Terminal(TerminalFailure::TakenOver)
    ));
    replacement.shutdown().await.unwrap();
    third.abort();
    assert!(third.await.unwrap_err().is_cancelled());
    let regs = registrations.lock().unwrap();
    assert_eq!(regs.len(), 5);
    let mut previous = 0;
    for (i, reg) in regs.iter().enumerate() {
        let sequence = reg["base"]["sequence"].as_u64().unwrap();
        assert!(sequence > previous);
        previous = sequence;
        assert_eq!(reg["base"]["cycleId"], CYCLE.to_string());
        assert_eq!(reg["base"]["manifestSha1"], "cc".repeat(20));
        assert_eq!(reg["ticket"], format!("ticket-{}", sequence - 299));
        assert_eq!(
            reg["claimId"],
            if i < 2 { json!(CLAIM) } else { Value::Null }
        );
    }
    println!(
        "PASS 5 registrations with fresh tickets and bases, no claims after first READY, NOT_OWNER terminal"
    );
    requests.abort();
}

#[tokio::main]
async fn main() {
    let traffic = Traffic::default();
    tracing_subscriber::registry()
        .with(LevelFilter::INFO)
        .with(tracing_subscriber::fmt::layer().with_target(false))
        .with(traffic.clone())
        .init();
    timeout(Duration::from_secs(45), check(traffic))
        .await
        .unwrap();
}
