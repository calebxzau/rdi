use super::*;
use crate::{
    api::server::{ServerApi, tests::read_request},
    dm::prefetch::tests::{account, receive, reply, ticket},
    dm::{election::WaitingForOffline, writer::Writer},
    tasks::Cancellation,
    test_dir::TestDir,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rdi_dm::{
    client::{
        cache::{CachePaths, WorldPool},
        submit,
    },
    wire::{Manifest, ReadWire, Records},
};
use serde_json::{Value, json};
use std::path::PathBuf;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};

#[derive(Clone)]
struct WriterRegistration {
    identity: Identity,
    root: PathBuf,
    writer: Arc<Mutex<Writer>>,
    worker: Arc<tokio::sync::Mutex<()>>,
    stop: Cancellation,
}

impl WriterRegistration {
    fn new(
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

    async fn ready(&self, session: Session, base: Version) -> Result<Version> {
        self.run(move |writer, binding| {
            binding.stop.check()?;
            writer.ready_checked(
                &binding.identity,
                &binding.root,
                session,
                base,
                &binding.stop,
            )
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

const WAIT: Duration = Duration::from_secs(8);

async fn listener() -> Result<TcpListener> {
    Ok(TcpListener::bind("127.0.0.1:0").await?)
}

fn port(listener: &TcpListener) -> NonZeroU16 {
    listener.local_addr().unwrap().port().try_into().unwrap()
}

fn identity(issuer: &TcpListener) -> Identity {
    let origin = format!("http://{}/", issuer.local_addr().unwrap());
    let mut identity = account(&ServerApi::with_token(&origin, "login").with_dm_origin(&origin));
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
    assert!(!tunnel.accept_visitors(Uuid::now_v7(), session));
    assert!(!tunnel.accept_visitors(
        dm_id,
        Session {
            account: Uuid::now_v7(),
            ..session
        }
    ));
    control.write_u8(4).await?;
    control.write_u64(6).await?;
    control.write_u8(6).await?;
    assert_eq!(timeout(WAIT, control.read_u8()).await??, 7);
    assert!(
        timeout(Duration::from_millis(100), game.accept())
            .await
            .is_err()
    );
    assert!(tunnel.accept_visitors(dm_id, session));
    assert!(tunnel.accept_visitors(dm_id, session));
    let (mut local, _) = timeout(WAIT, game.accept()).await??;
    let (mut data, _) = timeout(WAIT, gateway.accept()).await??;
    let mut header = [0; 5];
    data.read_exact(&mut header).await?;
    assert_eq!(&header, b"DMG2\x02");
    assert_eq!(data.read_u128().await?, session_id.as_u128());
    assert_eq!(data.read_u64().await?, 6);
    data.write_all(b"game").await?;
    let mut payload = [0; 4];
    local.read_exact(&mut payload).await?;
    assert_eq!(&payload, b"game");
    tunnel.stop_accepting_visitors();
    assert!(!tunnel.accept_visitors(dm_id, session));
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
    let accelerated = listener().await?;
    let address = accelerated.local_addr()?.to_string();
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
        HostTunnel::start_routed(
            identity,
            dm_id,
            host,
            Some(claim),
            port(&game),
            Some(&address),
            hooks.clone()
        ),
    );
    setup?;
    let tunnel = tunnel?;
    let mut status = tunnel.status();
    let first_ticket = issue(&issuer, account_id, host).await?;
    let mut control = register(&accelerated, host, Some(claim), &first_ticket, hooks.base).await?;
    let old = Session {
        session: Uuid::now_v7(),
        host,
        account: account_id,
    };
    ready(&mut control, old.session).await?;
    assert!(matches!(event(&mut status).await?, Status::Ready { .. }));
    assert!(tunnel.is_current(dm_id, old));
    assert!(tunnel.accept_visitors(dm_id, old));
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
    assert!(!tunnel.accept_visitors(dm_id, old));
    assert!(tunnel.accept_visitors(dm_id, current));
    assert_eq!(*hooks.sessions.lock().unwrap(), vec![current]);
    tunnel.stop_accepting_visitors();
    drop(control);
    assert!(matches!(event(&mut status).await?, Status::Retry { .. }));
    let final_ticket = timeout(WAIT, issue(&issuer, account_id, host)).await??;
    let mut control = register(&accelerated, host, None, &final_ticket, hooks.base).await?;
    let final_session = Session {
        session: Uuid::now_v7(),
        ..current
    };
    ready(&mut control, final_session.session).await?;
    assert!(
        matches!(event(&mut status).await?, Status::Ready { session, .. } if session == final_session)
    );
    assert!(tunnel.is_current(dm_id, final_session));
    assert!(!tunnel.accept_visitors(dm_id, final_session));
    control.write_u8(4).await?;
    control.write_u64(1).await?;
    assert_eq!(timeout(WAIT, control.read_u8()).await??, 5);
    assert_eq!(control.read_u64().await?, 1);
    tunnel.shutdown().await?;
    assert!(hooks.sessions.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn dm_tunnel_reports_rejected_takeover_without_retry() -> Result<()> {
    let issuer = listener().await?;
    let gateway = listener().await?;
    let game = listener().await?;
    let identity = identity(&issuer);
    let account_id = identity.account_id;
    let host = Uuid::now_v7();
    let claim = Uuid::now_v7();
    let hooks = Hooks::new(host);
    let (setup, tunnel) = tokio::join!(
        info(&issuer, &gateway, None),
        HostTunnel::start(
            identity,
            Uuid::now_v7(),
            host,
            Some(claim),
            port(&game),
            hooks.clone(),
        ),
    );
    setup?;
    let tunnel = tunnel?;
    let mut status = tunnel.status();
    let ticket = issue(&issuer, account_id, host).await?;
    let mut control = register(&gateway, host, Some(claim), &ticket, hooks.base).await?;
    control.write_u8(10).await?;
    assert!(matches!(
        event(&mut status).await?,
        Status::Terminal {
            claim_refused: true,
            ..
        }
    ));
    assert!(hooks.sessions.lock().unwrap().is_empty());
    tunnel.shutdown().await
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
    let session = Session {
        account: account_id,
        host,
        session: Uuid::now_v7(),
    };
    ready(&mut control, session.session).await?;
    timeout(WAIT, hooks.entered.notified()).await?;
    control.write_u8(4).await?;
    control.write_u64(1).await?;
    control.write_u8(6).await?;
    assert_eq!(timeout(WAIT, control.read_u8()).await??, 7);
    assert!(
        timeout(Duration::from_millis(100), game.accept())
            .await
            .is_err()
    );
    let mut raw = tunnel.tunnel.lock().unwrap().as_ref().unwrap().status();
    drop(control);
    timeout(
        WAIT,
        raw.wait_for(|s| matches!(s, TunnelStatus::Retry { .. })),
    )
    .await??;
    let next = timeout(WAIT, issue(&issuer, account_id, host)).await??;
    assert!(
        timeout(Duration::from_millis(100), gateway.accept())
            .await
            .is_err()
    );
    hooks.resume.notify_one();
    assert!(matches!(event(&mut status).await?, Status::Retry { .. }));
    assert!(hooks.sessions.lock().unwrap().is_empty());
    let _next = register(&gateway, host, None, &next, hooks.base).await?;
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
            matches!(event(&mut status).await?, Status::Terminal { reason, claim_refused: false } if reason.contains(if expired {"登录已过期"} else {"账号验证失败"}))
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
    for address in ["example.invalid:1234", "192.0.2.1:1234", "127.0.0.1:0"] {
        assert!(local_route(address).is_err());
    }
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

#[test]
fn gateway_selection_accepts_service_dns_and_ipv6_only_on_service_routes() -> Result<()> {
    let port = NonZeroU16::new(15567).unwrap();
    for host in ["gateway.example", "192.0.2.1", "2001:db8::1"] {
        assert_eq!(endpoint(host, port, true)?.host, host);
        assert!(endpoint(host, port, false).is_err());
    }
    assert_eq!(service_route("[2001:db8::1]:15567")?.host, "2001:db8::1");
    assert_eq!(service_route("gateway.example:15567")?.port, port);
    for addr in [
        "host:0",
        "host:+80",
        "host:65536",
        "host:90/path",
        "user@host:80",
        "https://gateway:443",
        "bad..host:80",
        "bad host:80",
        "host\n:80",
        "2001:db8::1:80",
    ] {
        assert!(service_route(addr).is_err(), "{addr}");
    }
    Ok(())
}

// Run via plans/dm/tools/live/https.py. Trust only the test's ephemeral CA,
// including during discovery. Never touch the machine's certificate store.
#[tokio::test]
#[ignore = "requires isolated HTTPS endpoints and a packed Core"]
async fn https_core_selection_and_failover() -> Result<()> {
    use crate::dm::launch;
    use std::env;
    let core = PathBuf::from(env::var("RDI_DM_TEST_CORE")?);
    let ca = std::fs::read(env::var("RDI_DM_TEST_CA")?)?;
    let api_port: NonZeroU16 = env::var("RDI_DM_TEST_PORT")?.parse()?;
    let client = launch::loopback_tls_client(&ca)?;
    let mut server = ServerApi::with_token("https://127.0.0.2", "test-login");
    server.switch_base(&format!("https://127.0.0.2:{api_port}/api"));
    server.clients = server.clients.with_api(client.clone());
    let mut identity = account(&server);
    let dir = TestDir::new("dm-https");
    let mut args = vec![];
    let mode = launch::configure(&mut identity, &dir, core, None, &mut args).await?;
    assert!(args.contains(&format!("-Drdi.dm.master=https://127.0.0.2:{api_port}")));
    assert!(args.contains(&"-Drdi.dm.gateway=gateway.example:3456".to_owned()));
    if env::var("RDI_DM_BACKEND").as_deref() == Ok("kotlin") {
        assert_eq!(mode, "Kotlin");
        assert!(!identity.managed && !identity.launcher_tunnel);
        assert_eq!(args.len(), 2);
        return Ok(());
    }
    assert!(identity.production && identity.managed && identity.launcher_tunnel);
    assert!(args.contains(&"-Drdi.dm.managedNetwork=service".to_owned()));
    identity.server.clients = identity.server.clients.with_api(client);
    let host = Uuid::now_v7();
    let mut election = Election::new(identity.clone(), host)?;
    election.tunnel_ticket().await?;
    tokio::task::spawn_blocking(move || election.host_info(&|| Ok(()))).await??;
    assert!(!identity.master_failed.using_direct());
    let direct = super::gateway(&identity).await?;
    assert_eq!(direct.host, "direct.example");
    assert_eq!(direct.port.get(), 15567);
    assert!(identity.master_failed.using_direct());
    assert_eq!(identity.origin, "https://127.0.0.2:15566/");
    Ok(())
}
