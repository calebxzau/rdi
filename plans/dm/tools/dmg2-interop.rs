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
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};
use uuid::{Uuid, uuid};

const HOST: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789ab");
const CLAIM: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789cd");
const CYCLE: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789ef");

#[derive(Default)]
struct Source(AtomicU8);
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

async fn master(listener: TcpListener, registrations: Arc<Mutex<Vec<Value>>>, synced: Arc<Notify>) {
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
                    4 => json!({"allowed": false, "refusal": "notOwner"}),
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

async fn guest(
    gateway: std::net::SocketAddr,
    game: &TcpListener,
    port: u16,
) -> (TcpStream, TcpStream) {
    let mut guest = TcpStream::connect(gateway).await.unwrap();
    // Login handshake, protocol 767, empty hostname and the logical port.
    let mut bytes = vec![7, 0, 0xff, 0x05, 0];
    bytes.extend(port.to_be_bytes());
    bytes.push(2);
    bytes.extend(b"payload");
    guest.write_all(&bytes).await.unwrap();
    let (mut local, _) = game.accept().await.unwrap();
    let mut got = vec![0; bytes.len()];
    local.read_exact(&mut got).await.unwrap();
    assert_eq!(got, bytes);
    (guest, local)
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

async fn check() {
    let registrations = Arc::new(Mutex::new(Vec::new()));
    let server = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let master_addr = server.local_addr().unwrap();
    let synced = Arc::new(Notify::new());
    let requests = tokio::spawn(master(server, registrations.clone(), synced.clone()));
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
    let tunnel = tunnel::spawn(config, Source::default());
    let mut status = tunnel.status();
    let first_ready = ready(&mut status).await;
    // The gateway can defer registration until its initial snapshot is committed.
    assert!(first_ready.base.sequence >= 301);
    let (mut one, mut left) = guest(addr, &game, first_ready.game_port.get()).await;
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
    let (mut guest, mut local) = guest(addr, &game, second_ready.game_port.get()).await;
    local.write_all(b"new").await.unwrap();
    let mut answer = [0; 3];
    guest.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"new");
    println!("PASS gateway restart, original guest cleanup, role 1, new session rejoin");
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
    tunnel.shutdown().await.unwrap();
    third.abort();
    assert!(third.await.unwrap_err().is_cancelled());
    let regs = registrations.lock().unwrap();
    assert_eq!(regs.len(), 4);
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
        "PASS 4 registrations with fresh tickets and bases, no claims after first READY, NOT_OWNER terminal"
    );
    requests.abort();
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt().with_target(false).init();
    timeout(Duration::from_secs(30), check()).await.unwrap();
}
