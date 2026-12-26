use super::*;
use crate::{
    api::server::{ServerApi, tests::read_request},
    dm::prefetch::tests::{account, receive, reply, ticket},
    test_dir::TestDir,
};
use rdi_dm::{
    client::{
        cache::{CachePaths, WorldPool},
        submit,
    },
    wire::{Manifest, ReadWire, Records},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(8);

async fn listener() -> Result<TcpListener> {
    Ok(TcpListener::bind("127.0.0.1:0").await?)
}

fn port(listener: &TcpListener) -> NonZeroU16 {
    listener.local_addr().unwrap().port().try_into().unwrap()
}

fn identity(issuer: &TcpListener) -> Identity {
    let origin = format!("http://{}/", issuer.local_addr().unwrap());
    let mut identity = account(&ServerApi::with_token(&origin, "login"));
    identity.origin = origin;
    identity.managed = true;
    identity
}

async fn info(issuer: &TcpListener, gateway: &TcpListener, host: Option<&str>) -> Result<()> {
    let (mut socket, _) = issuer.accept().await?;
    let request = read_request(&mut socket).await;
    assert!(request.starts_with("GET /info HTTP/1.1"));
    assert!(!request.to_ascii_lowercase().contains("authorization:"));
    let data =
        json!({"publicHost":host, "tunnelPort":port(gateway), "worldCheckpointApiVersion":3});
    reply(
        socket,
        "200 OK",
        json!({"code":0,"data":data}).to_string().as_bytes(),
    )
    .await
}

async fn issue(issuer: &TcpListener, account: Uuid, host: Uuid) -> Result<String> {
    let (socket, body) = receive(issuer, "/player/dm-ticket", "login").await?;
    assert_eq!(
        serde_json::from_slice::<Value>(&body)?,
        json!({"aud":"tunnel","room":host})
    );
    let claims = json!({"aud":"tunnel", "room":host, "sub":account, "jti":Uuid::now_v7()});
    let value = format!("{}.test", URL_SAFE_NO_PAD.encode(claims.to_string()));
    reply(
        socket,
        "200 OK",
        json!({"code":0,"data":value}).to_string().as_bytes(),
    )
    .await?;
    Ok(value)
}

async fn register(
    gateway: &TcpListener,
    host: Uuid,
    claim: Option<Uuid>,
    ticket: &str,
    base: Version,
) -> Result<TcpStream> {
    let (mut socket, _) = timeout(WAIT, gateway.accept()).await??;
    let mut header = [0; 5];
    socket.read_exact(&mut header).await?;
    assert_eq!(&header[..4], b"DMG2");
    assert_eq!(header[4], if claim.is_some() { 3 } else { 1 });
    assert_eq!(socket.read_u128().await?, host.as_u128());
    if let Some(claim) = claim {
        assert_eq!(socket.read_u128().await?, claim.as_u128());
    }
    assert_eq!(socket.read_u16().await? as usize, ticket.len());
    let mut bytes = vec![0; ticket.len()];
    socket.read_exact(&mut bytes).await?;
    assert_eq!(bytes, ticket.as_bytes());
    let mut version = Vec::new();
    rdi_dm::wire::WriteWire::version(&mut version, &base, false)?;
    socket.read_exact(&mut version).await?;
    assert_eq!(version.as_slice().version()?, base);
    Ok(socket)
}

async fn ready(socket: &mut TcpStream, session: Uuid) -> Result<()> {
    socket.write_u8(1).await?;
    socket.write_all(session.as_bytes()).await?;
    socket.write_u16(25565).await?;
    Ok(())
}

async fn event(status: &mut watch::Receiver<Status>) -> Result<Status> {
    timeout(WAIT, status.changed()).await??;
    Ok(status.borrow_and_update().clone())
}

#[derive(Clone)]
struct Hooks {
    host: Uuid,
    base: Version,
    sessions: Arc<Mutex<Vec<Session>>>,
    entered: Arc<Notify>,
    resume: Arc<Notify>,
    hold: bool,
}

impl Hooks {
    fn new(host: Uuid) -> Self {
        Self {
            host,
            base: Version {
                sequence: 1,
                cycle: Uuid::now_v7(),
                digest: [1; 20],
            },
            sessions: Arc::default(),
            entered: Arc::default(),
            resume: Arc::default(),
            hold: false,
        }
    }
}

impl Registration for Hooks {
    async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
        assert_eq!(host, self.host);
        Ok(self.base)
    }

    async fn ready(&self, session: Session, base: Version) -> Result<Version> {
        assert_eq!(base, self.base);
        self.sessions.lock().unwrap().push(session);
        self.entered.notify_one();
        if self.hold {
            self.resume.notified().await;
        }
        Ok(base)
    }

    async fn disconnected(&self, session: Session) -> Result<()> {
        assert_eq!(self.sessions.lock().unwrap().pop(), Some(session));
        Ok(())
    }
}

#[tokio::test]
async fn dm_tunnel_binds_writer_and_forwards_only_to_the_game_port() -> Result<()> {
    let issuer = listener().await?;
    let gateway = listener().await?;
    let game = listener().await?;
    let identity = identity(&issuer);
    let account_id = identity.account_id;
    let host = Uuid::now_v7();
    let dm_id = Uuid::now_v7();
    let session_id = Uuid::now_v7();
    let game_port = port(&game);
    let root = TestDir::new("dm-tunnel-writer");
    let paths = CachePaths::new(&root, &identity.origin, account_id, host)?;
    let pool = WorldPool::open(paths.clone(), || false)?;
    let manifest = Manifest {
        host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records: Records::default(),
    };
    let base = manifest.version()?;
    pool.publish(&manifest)?;
    std::fs::create_dir_all(paths.hosting().join("world"))?;
    submit::open(&pool, base)?;
    drop(pool);
    let writer = Arc::new(Mutex::new(Writer::default()));
    let registration = WriterRegistration::new(
        identity.clone(),
        root.to_path_buf(),
        writer,
        Cancellation::default(),
    );
    let (setup, tunnel) = tokio::join!(
        info(&issuer, &gateway, None),
        HostTunnel::start(identity, dm_id, host, None, game_port, registration),
    );
    setup?;
    let tunnel = tunnel?;
    let mut status = tunnel.status();
    let tunnel_ticket = issue(&issuer, account_id, host).await?;
    let (socket, body) = receive(&issuer, "/player/dm-ticket", "login").await?;
    assert_eq!(
        serde_json::from_slice::<Value>(&body)?,
        json!({"aud":"api"})
    );
    let api_ticket = ticket(account_id, "issuer");
    reply(
        socket,
        "200 OK",
        json!({"code":0,"data":api_ticket}).to_string().as_bytes(),
    )
    .await?;
    let (mut socket, _) = issuer.accept().await?;
    let request = read_request(&mut socket).await;
    assert!(request.starts_with(&format!("GET /hosts/{host} HTTP/1.1")));
    assert!(request.contains(&api_ticket));
    let data = json!({"id":host, "lastHostId":account_id, "state":"Offline", "checkpointSequence":1,
        "checkpointCycleId":base.cycle, "checkpointManifestSha1":json!(base)["manifestSha1"]});
    reply(
        socket,
        "200 OK",
        json!({"code":0,"data":data}).to_string().as_bytes(),
    )
    .await?;
    let mut control = register(&gateway, host, None, &tunnel_ticket, base).await?;
    ready(&mut control, session_id).await?;
    let (mut socket, _) = timeout(WAIT, issuer.accept()).await??;
    let request = read_request(&mut socket).await.to_ascii_lowercase();
    assert!(request.starts_with(&format!(
        "get /hosts/{host}/world-checkpoint/status http/1.1"
    )));
    assert!(request.contains(&format!("x-dm-session: {session_id}")));
    assert!(!request.contains("authorization:"));
    reply(
        socket,
        "200 OK",
        json!({"code":0,"data":{"version":base,"uploadSha1":null}})
            .to_string()
            .as_bytes(),
    )
    .await?;
    let session = Session {
        account: account_id,
        session: session_id,
        host,
    };
    assert!(
        matches!(event(&mut status).await?, Status::Ready { dm_session_id, session: current, game_port, base: confirmed }
        if dm_session_id == dm_id && current == session && game_port.get() == 25565 && confirmed == base)
    );
    assert!(tunnel.is_current(dm_id, session));
    assert!(!tunnel.is_current(Uuid::now_v7(), session));
    assert!(!tunnel.is_current(
        dm_id,
        Session {
            account: Uuid::now_v7(),
            ..session
        }
    ));
    control.write_u8(4).await?;
    control.write_u64(7).await?;
    let (mut local, _) = timeout(WAIT, game.accept()).await??;
    let (mut data, _) = timeout(WAIT, gateway.accept()).await??;
    let mut header = [0; 5];
    data.read_exact(&mut header).await?;
    assert_eq!(&header, b"DMG2\x02");
    assert_eq!(data.read_u128().await?, session_id.as_u128());
    assert_eq!(data.read_u64().await?, 7);
    data.write_all(b"game").await?;
    let mut payload = [0; 4];
    local.read_exact(&mut payload).await?;
    assert_eq!(&payload, b"game");
    tunnel.stop_accepting_visitors();
    control.write_u8(4).await?;
    control.write_u64(8).await?;
    assert_eq!(control.read_u8().await?, 5);
    assert_eq!(control.read_u64().await?, 8);
    assert!(tunnel.is_current(dm_id, session));
    tunnel.shutdown().await?;
    assert!(matches!(*status.borrow(), Status::Stopped));
    assert_eq!(local.read(&mut payload).await?, 0);
    assert_eq!(data.read(&mut payload).await?, 0);
    Ok(())
}

#[tokio::test]
async fn dm_tunnel_reconnect_uses_fresh_ticket_and_retires_old_session() -> Result<()> {
    let issuer = listener().await?;
    let gateway = listener().await?;
    let game = listener().await?;
    let identity = identity(&issuer);
    let account_id = identity.account_id;
    let dm_id = Uuid::now_v7();
    let host = Uuid::now_v7();
    let claim = Uuid::now_v7();
    let hooks = Hooks::new(host);
    let (setup, tunnel) = tokio::join!(
        info(&issuer, &gateway, Some("127.0.0.1")),
        HostTunnel::start(
            identity,
            dm_id,
            host,
            Some(claim),
            port(&game),
            hooks.clone()
        ),
    );
    setup?;
    let tunnel = tunnel?;
    let mut status = tunnel.status();
    let first_ticket = issue(&issuer, account_id, host).await?;
    let mut control = register(&gateway, host, Some(claim), &first_ticket, hooks.base).await?;
    let old = Session {
        session: Uuid::now_v7(),
        host,
        account: account_id,
    };
    ready(&mut control, old.session).await?;
    assert!(matches!(event(&mut status).await?, Status::Ready { .. }));
    assert!(tunnel.is_current(dm_id, old));
    drop(control);
    assert!(
        matches!(event(&mut status).await?, Status::Retry { attempt: 1, reason, delay } if reason.contains("中断") && delay > Duration::ZERO)
    );
    assert!(!tunnel.is_current(dm_id, old));
    let next_ticket = timeout(WAIT, issue(&issuer, account_id, host)).await??;
    assert_ne!(first_ticket, next_ticket);
    let mut control = register(&gateway, host, None, &next_ticket, hooks.base).await?;
    let current = Session {
        session: Uuid::now_v7(),
        ..old
    };
    ready(&mut control, current.session).await?;
    assert!(
        matches!(event(&mut status).await?, Status::Ready { session, .. } if session == current)
    );
    assert!(!tunnel.is_current(dm_id, old));
    assert!(tunnel.is_current(dm_id, current));
    assert_eq!(*hooks.sessions.lock().unwrap(), vec![current]);
    tunnel.shutdown().await?;
    assert!(hooks.sessions.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn dm_tunnel_drops_a_late_writer_ready_after_disconnect() -> Result<()> {
    let issuer = listener().await?;
    let gateway = listener().await?;
    let game = listener().await?;
    let identity = identity(&issuer);
    let account_id = identity.account_id;
    let host = Uuid::now_v7();
    let mut hooks = Hooks::new(host);
    hooks.hold = true;
    let (setup, tunnel) = tokio::join!(
        info(&issuer, &gateway, None),
        HostTunnel::start(
            identity,
            Uuid::now_v7(),
            host,
            None,
            port(&game),
            hooks.clone()
        ),
    );
    setup?;
    let tunnel = tunnel?;
    let mut status = tunnel.status();
    let ticket = issue(&issuer, account_id, host).await?;
    let mut control = register(&gateway, host, None, &ticket, hooks.base).await?;
    ready(&mut control, Uuid::now_v7()).await?;
    timeout(WAIT, hooks.entered.notified()).await?;
    let mut raw = tunnel.tunnel.lock().unwrap().as_ref().unwrap().status();
    drop(control);
    timeout(
        WAIT,
        raw.wait_for(|s| matches!(s, TunnelStatus::Retry { .. })),
    )
    .await??;
    hooks.resume.notify_one();
    assert!(matches!(event(&mut status).await?, Status::Retry { .. }));
    assert!(hooks.sessions.lock().unwrap().is_empty());
    tunnel.shutdown().await
}

#[tokio::test]
async fn dm_tunnel_rejects_an_expired_login_or_wrong_ticket_before_registration() -> Result<()> {
    for expired in [true, false] {
        let issuer = listener().await?;
        let gateway = listener().await?;
        let game = listener().await?;
        let identity = identity(&issuer);
        let host = Uuid::now_v7();
        let hooks = Hooks::new(host);
        let (setup, tunnel) = tokio::join!(
            info(&issuer, &gateway, None),
            HostTunnel::start(
                identity,
                Uuid::now_v7(),
                host,
                None,
                port(&game),
                hooks.clone()
            ),
        );
        setup?;
        let tunnel = tunnel?;
        let mut status = tunnel.status();
        if expired {
            let (socket, _) = receive(&issuer, "/player/dm-ticket", "login").await?;
            reply(socket, "401 Unauthorized", b"").await?;
        } else {
            issue(&issuer, Uuid::now_v7(), host).await?;
        }
        assert!(
            matches!(event(&mut status).await?, Status::Terminal { reason } if reason.contains(if expired {"登录已过期"} else {"账号验证失败"}))
        );
        assert!(hooks.sessions.lock().unwrap().is_empty());
        assert!(
            timeout(Duration::from_millis(50), gateway.accept())
                .await
                .is_err()
        );
        tunnel.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn dm_tunnel_rejects_nonlocal_gateway_and_unmanaged_game() -> Result<()> {
    let issuer = listener().await?;
    let gateway = listener().await?;
    let game = listener().await?;
    let mut identity = identity(&issuer);
    let host = Uuid::now_v7();
    identity.managed = false;
    assert!(
        HostTunnel::start(
            identity.clone(),
            Uuid::now_v7(),
            host,
            None,
            port(&game),
            Hooks::new(host)
        )
        .await
        .is_err()
    );
    identity.managed = true;
    let (setup, tunnel) = tokio::join!(
        info(&issuer, &gateway, Some("example.invalid")),
        HostTunnel::start(
            identity,
            Uuid::now_v7(),
            host,
            None,
            port(&game),
            Hooks::new(host)
        ),
    );
    setup?;
    assert!(tunnel.is_err());
    assert!(
        timeout(Duration::from_millis(50), issuer.accept())
            .await
            .is_err()
    );
    Ok(())
}
