use std::sync::atomic::{AtomicU8, Ordering};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket};
use uuid::uuid;

use super::*;

const HOST: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789ab");
const CLAIM: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789cd");
const CYCLE: Uuid = uuid!("018f1234-5678-7abc-8000-0123456789ef");
const SESSION: Uuid = uuid!("018f1234-5678-7abc-8000-fedcba987654");
const NEW_SESSION: Uuid = uuid!("018f1234-5678-7abc-8000-fedcba987655");
const CONNECTION: u64 = 0x0102_0304_0506_0708;
const GAME_PORT: u16 = 0xfedc;
const WAIT: Duration = Duration::from_secs(8);

fn base(attempt: u8) -> Version {
    Version {
        sequence: u32::from(attempt) + 299,
        cycle: CYCLE,
        digest: [0xcc; 20],
    }
}

#[derive(Default)]
struct Source {
    ticket: AtomicU8,
    base: AtomicU8,
}

impl RegistrationSource for Source {
    async fn ticket(&self, host_id: Uuid) -> Result<String, RegistrationError> {
        assert_eq!(host_id, HOST);
        let number = self.ticket.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(format!("ticket-{number}"))
    }

    async fn registration_base(&self, host_id: Uuid) -> Result<Version, RegistrationError> {
        assert_eq!(host_id, HOST);
        let number = self.base.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(number, self.ticket.load(Ordering::SeqCst));
        Ok(base(number))
    }
}

async fn listener() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
}

fn port(listener: &TcpListener) -> NonZeroU16 {
    listener.local_addr().unwrap().port().try_into().unwrap()
}

fn config(gateway: &TcpListener, target_port: NonZeroU16) -> TunnelConfig {
    TunnelConfig {
        host_id: HOST,
        claim_id: None,
        target_port,
        gateway: GatewayEndpoint {
            host: Ipv4Addr::LOCALHOST.to_string(),
            port: port(gateway),
        },
        fallback: None,
    }
}

async fn accept(listener: &TcpListener) -> TcpStream {
    let (stream, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
    stream.set_nodelay(true).unwrap();
    stream
}

async fn read_size(stream: &mut TcpStream, size: usize) -> Vec<u8> {
    let mut bytes = vec![0; size];
    timeout(WAIT, stream.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    bytes
}

/// Fixed DMG2 v2 frames, with variable ticket suffix and sequence from Source.
fn register_vector(claiming: bool, attempt: u8) -> Vec<u8> {
    let header = if claiming {
        "444d473203018f123456787abc80000123456789ab018f123456787abc80000123456789cd"
    } else {
        "444d473201018f123456787abc80000123456789ab"
    };
    let mut frame = hex::decode(header).unwrap();
    frame.extend_from_slice(b"\x00\x08ticket-");
    frame.extend_from_slice(&[b'0' + attempt, 0xab + attempt, 0x02]);
    frame.extend_from_slice(
        &hex::decode("018f123456787abc80000123456789efcccccccccccccccccccccccccccccccccccccccc")
            .unwrap(),
    );
    frame
}

async fn register_at(gateway: &TcpListener, claiming: bool, attempt: u8) -> TcpStream {
    let mut control = accept(gateway).await;
    let expected = register_vector(claiming, attempt);
    assert_eq!(read_size(&mut control, expected.len()).await, expected);
    control
}

async fn send_ready(control: &mut TcpStream, session: Uuid) {
    let mut bytes = vec![1];
    bytes.extend_from_slice(session.as_bytes());
    bytes.extend_from_slice(&GAME_PORT.to_be_bytes());
    for byte in bytes {
        control.write_u8(byte).await.unwrap();
        tokio::task::yield_now().await;
    }
}

async fn wait_status(
    status: &mut watch::Receiver<TunnelStatus>,
    predicate: impl Fn(&TunnelStatus) -> bool,
) -> TunnelStatus {
    timeout(WAIT, status.wait_for(predicate))
        .await
        .unwrap()
        .unwrap()
        .clone()
}

async fn wait_ready(
    status: &mut watch::Receiver<TunnelStatus>,
    expected_session: Uuid,
    attempt: u8,
) {
    let status = wait_status(status, |event| matches!(event, TunnelStatus::Ready(_))).await;
    assert!(
        matches!(status, TunnelStatus::Ready(ready) if ready == Ready {
            session_id: expected_session,
            game_port: GAME_PORT.try_into().unwrap(),
            base: base(attempt),
        })
    );
}

async fn send_open(control: &mut TcpStream, connection: u64) {
    control.write_u8(4).await.unwrap();
    control.write_u64(connection).await.unwrap();
}

async fn assert_rejected(control: &mut TcpStream, connection: u64) {
    send_open(control, connection).await;
    let mut expected = vec![5];
    expected.extend_from_slice(&connection.to_be_bytes());
    assert_eq!(read_size(control, expected.len()).await, expected);
}

async fn accept_visitor(
    gateway: &TcpListener,
    game: &TcpListener,
    session: Uuid,
    connection: u64,
) -> (TcpStream, TcpStream) {
    let local = accept(game).await;
    let mut data = accept(gateway).await;
    let mut frame = Vec::from(*b"DMG2\x02");
    frame.extend_from_slice(session.as_bytes());
    frame.extend_from_slice(&connection.to_be_bytes());
    assert_eq!(read_size(&mut data, frame.len()).await, frame);
    (local, data)
}

async fn assert_eof(stream: &mut TcpStream) {
    let mut byte = [0];
    assert_eq!(
        timeout(WAIT, stream.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn role_frames_match_fixed_dmg2_vectors() {
    for claim in [None, Some(CLAIM)] {
        assert_eq!(
            protocol::register_frame(HOST, claim, "ticket-1", &base(1)).unwrap(),
            register_vector(claim.is_some(), 1)
        );
    }
    let mut bytes = Vec::new();
    protocol::write_attach(&mut bytes, SESSION, CONNECTION)
        .await
        .unwrap();
    assert_eq!(
        hex::encode(bytes),
        "444d473202018f123456787abc8000fedcba9876540102030405060708"
    );
    for ticket in ["", "票据", &"x".repeat(2049)] {
        assert!(protocol::register_frame(HOST, None, ticket, &base(1)).is_err());
    }
    assert!(protocol::register_frame(HOST, None, &"x".repeat(2048), &base(1)).is_ok());
    let mut invalid = base(1);
    invalid.sequence = 0;
    assert!(protocol::register_frame(HOST, None, "ticket-1", &invalid).is_err());
}

#[tokio::test]
async fn forwards_multiple_visitors_and_preserves_half_close_and_partial_control() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn(config(&gateway, port(&game)), Source::default());
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut status, SESSION, 1).await;
    assert!(tunnel.is_ready(SESSION));

    send_open(&mut control, CONNECTION).await;
    let (mut local, mut data) = accept_visitor(&gateway, &game, SESSION, CONNECTION).await;

    // Leave the next OPEN incomplete while the first visitor finishes relaying.
    let next = (CONNECTION + 1).to_be_bytes();
    control.write_all(&[4, next[0]]).await.unwrap();
    data.write_all(b"visitor").await.unwrap();
    data.shutdown().await.unwrap();
    assert_eq!(read_size(&mut local, 7).await, b"visitor");
    assert_eof(&mut local).await;
    local.write_all(b"game after visitor fin").await.unwrap();
    local.shutdown().await.unwrap();
    assert_eq!(read_size(&mut data, 22).await, b"game after visitor fin");
    assert_eof(&mut data).await;

    control.write_all(&next[1..]).await.unwrap();
    let (mut local, mut data) = accept_visitor(&gateway, &game, SESSION, CONNECTION + 1).await;
    local.write_all(b"game").await.unwrap();
    local.shutdown().await.unwrap();
    assert_eq!(read_size(&mut data, 4).await, b"game");
    assert_eof(&mut data).await;
    data.write_all(b"visitor after game fin").await.unwrap();
    assert_eq!(read_size(&mut local, 22).await, b"visitor after game fin");

    control.write_u8(6).await.unwrap();
    assert_eq!(read_size(&mut control, 1).await, [7]);
    tunnel.shutdown().await.unwrap();
    assert_eof(&mut control).await;
    assert_eof(&mut local).await;
    assert!(matches!(*status.borrow(), TunnelStatus::Stopped));
}

#[tokio::test]
async fn refreshes_registration_inputs_and_claim_until_ready_then_reconnects_without_claim() {
    let gateway = listener().await;
    let game = listener().await;
    let mut options = config(&gateway, port(&game));
    options.claim_id = Some(CLAIM);
    let tunnel = spawn(options, Source::default());
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, true, 1).await;
    control.write_u8(9).await.unwrap();
    let status_retry = wait_status(&mut status, |event| {
        matches!(event, TunnelStatus::Retry { .. })
    })
    .await;
    assert!(matches!(
        status_retry,
        TunnelStatus::Retry { attempt: 1, reason: RetryReason::MasterUnavailable, delay }
            if delay >= Duration::from_millis(1800) && delay <= Duration::from_millis(2200)
    ));
    assert_eof(&mut control).await;

    let mut control = register_at(&gateway, true, 2).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut status, SESSION, 2).await;
    send_open(&mut control, 1).await;
    let (mut local, mut data) = accept_visitor(&gateway, &game, SESSION, 1).await;
    drop(control);
    assert_eof(&mut local).await;
    assert_eof(&mut data).await;
    assert!(!tunnel.is_ready(SESSION));

    let mut control = register_at(&gateway, false, 3).await;
    send_ready(&mut control, NEW_SESSION).await;
    wait_ready(&mut status, NEW_SESSION, 3).await;
    assert!(!tunnel.is_ready(SESSION));
    assert!(tunnel.is_ready(NEW_SESSION));
    drop(control);

    let mut control = register_at(&gateway, false, 4).await;
    control.write_u8(2).await.unwrap();
    let status_terminal = wait_status(&mut status, |event| {
        matches!(event, TunnelStatus::Terminal(_))
    })
    .await;
    assert!(matches!(
        status_terminal,
        TunnelStatus::Terminal(TerminalFailure::TakenOver)
    ));
    assert!(!tunnel.is_ready(NEW_SESSION));
    assert_eof(&mut control).await;
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn third_ticket_refusal_is_terminal() {
    let gateway = listener().await;
    let tunnel = spawn(config(&gateway, port(&gateway)), Source::default());
    let mut status = tunnel.status();
    for attempt in 1..=3 {
        let mut control = register_at(&gateway, false, attempt).await;
        control.write_u8(11).await.unwrap();
        assert_eof(&mut control).await;
        if attempt < 3 {
            let state = wait_status(&mut status, |state| {
                matches!(state, TunnelStatus::Retry { attempt: current, .. } if *current == u32::from(attempt))
            }).await;
            assert!(matches!(
                state,
                TunnelStatus::Retry {
                    reason: RetryReason::TicketRefused,
                    ..
                }
            ));
        }
    }
    let state = wait_status(&mut status, |state| {
        matches!(state, TunnelStatus::Terminal(_))
    })
    .await;
    assert!(matches!(
        state,
        TunnelStatus::Terminal(TerminalFailure::TicketRefused)
    ));
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_registration_replies_stop_the_tunnel() {
    let gateway = listener().await;
    for (reply, expected) in [
        (2, TerminalFailure::Busy),
        (3, TerminalFailure::NoPort),
        (8, TerminalFailure::HostNotFound),
        (10, TerminalFailure::ClaimRefused),
        (12, TerminalFailure::NotOwner),
        (13, TerminalFailure::VersionOutdated),
        (255, TerminalFailure::InvalidGatewayReply),
    ] {
        let tunnel = spawn(config(&gateway, port(&gateway)), Source::default());
        let mut status = tunnel.status();
        let mut control = register_at(&gateway, false, 1).await;
        control.write_u8(reply).await.unwrap();
        let state = wait_status(&mut status, |state| {
            matches!(state, TunnelStatus::Terminal(_))
        })
        .await;
        assert!(matches!(state, TunnelStatus::Terminal(reason) if reason == expected));
        assert_eof(&mut control).await;
        assert!(timeout(WAIT, status.changed()).await.unwrap().is_err());
        tunnel.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn a_local_connection_failure_sends_failed_and_leaves_control_open() {
    let blocked = TcpSocket::new_v4().unwrap();
    blocked.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let gateway = listener().await;
    let tunnel = spawn(
        config(
            &gateway,
            blocked.local_addr().unwrap().port().try_into().unwrap(),
        ),
        Source::default(),
    );
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    send_open(&mut control, CONNECTION).await;
    assert_eq!(
        hex::encode(read_size(&mut control, 9).await),
        "050102030405060708"
    );
    control.write_u8(6).await.unwrap();
    assert_eq!(read_size(&mut control, 1).await, [7]);
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn limits_parallel_visitors_and_drop_closes_every_socket() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn(config(&gateway, port(&game)), Source::default());
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;

    let mut active = Vec::new();
    for connection in 1..=MAX_VISITORS as u64 {
        send_open(&mut control, connection).await;
        active.push(accept_visitor(&gateway, &game, SESSION, connection).await);
    }
    send_open(&mut control, (MAX_VISITORS + 1) as u64).await;
    let failure = read_size(&mut control, 9).await;
    assert_eq!(failure[0], 5);
    assert_eq!(
        u64::from_be_bytes(failure[1..].try_into().unwrap()),
        (MAX_VISITORS + 1) as u64
    );
    active[0].1.write_all(b"first").await.unwrap();
    active[1].1.write_all(b"second").await.unwrap();
    assert_eq!(read_size(&mut active[1].0, 6).await, b"second");
    assert_eq!(read_size(&mut active[0].0, 5).await, b"first");
    drop(tunnel);
    wait_status(&mut status, |state| matches!(state, TunnelStatus::Stopped)).await;
    assert_eof(&mut control).await;
    for (mut local, mut data) in active {
        assert_eof(&mut local).await;
        assert_eof(&mut data).await;
    }
}

#[tokio::test]
async fn falls_back_to_a_reachable_gateway() {
    let blocked = TcpSocket::new_v4().unwrap();
    blocked.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let gateway = listener().await;
    let game = listener().await;
    let mut options = config(&gateway, port(&game));
    options.fallback = Some(options.gateway.clone());
    options.gateway.port = blocked.local_addr().unwrap().port().try_into().unwrap();
    let tunnel = spawn(options, Source::default());
    let mut control = register_at(&gateway, false, 2).await;
    send_ready(&mut control, SESSION).await;
    send_open(&mut control, 1).await;
    accept_visitor(&gateway, &game, SESSION, 1).await;
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn login_expiry_is_terminal_without_opening_a_gateway_socket() {
    struct Expired;
    impl RegistrationSource for Expired {
        async fn ticket(&self, _: Uuid) -> Result<String, RegistrationError> {
            Err(RegistrationError::Terminal(TerminalFailure::LoginExpired))
        }

        async fn registration_base(&self, _: Uuid) -> Result<Version, RegistrationError> {
            panic!("registration base requested after expired login");
        }
    }
    let gateway = listener().await;
    let tunnel = spawn(config(&gateway, port(&gateway)), Expired);
    let state = wait_status(&mut tunnel.status(), |state| {
        matches!(state, TunnelStatus::Terminal(_))
    })
    .await;
    assert!(matches!(
        state,
        TunnelStatus::Terminal(TerminalFailure::LoginExpired)
    ));
    assert!(
        timeout(Duration::from_millis(20), gateway.accept())
            .await
            .is_err()
    );
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn retries_transient_ticket_service_failure() {
    #[derive(Default)]
    struct Temporary {
        source: Source,
        calls: AtomicU8,
    }
    impl RegistrationSource for Temporary {
        async fn ticket(&self, host: Uuid) -> Result<String, RegistrationError> {
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(RegistrationError::Retry(anyhow::anyhow!("HTTP 503")));
            }
            self.source.ticket(host).await
        }

        async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
            self.source.registration_base(host).await
        }
    }
    let gateway = listener().await;
    let tunnel = spawn(config(&gateway, port(&gateway)), Temporary::default());
    let mut status = tunnel.status();
    let state = wait_status(&mut status, |state| {
        matches!(state, TunnelStatus::Retry { .. })
    })
    .await;
    assert!(matches!(
        state,
        TunnelStatus::Retry { reason: RetryReason::Registration(ref error), attempt: 1, .. }
            if error.to_string() == "HTTP 503"
    ));
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut status, SESSION, 1).await;
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn accepted_registration_survives_a_coalesced_ready_and_disconnect() {
    struct Observed {
        source: Source,
        accepted: mpsc::UnboundedSender<Ready>,
    }

    impl RegistrationSource for Observed {
        async fn ticket(&self, host: Uuid) -> Result<String, RegistrationError> {
            self.source.ticket(host).await
        }

        async fn registration_base(&self, host: Uuid) -> Result<Version, RegistrationError> {
            self.source.registration_base(host).await
        }

        fn registered(&self, ready: Ready) {
            self.accepted.send(ready).unwrap();
        }
    }

    let gateway = listener().await;
    let (accepted, mut event) = mpsc::unbounded_channel();
    let tunnel = spawn_gated(
        config(&gateway, port(&gateway)),
        Observed {
            source: Source::default(),
            accepted,
        },
    );
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    drop(control);
    wait_status(&mut status, |event| {
        matches!(event, TunnelStatus::Retry { .. })
    })
    .await;
    assert_eq!(
        timeout(WAIT, event.recv())
            .await
            .unwrap()
            .unwrap()
            .session_id,
        SESSION
    );
    assert!(!tunnel.accept_visitors(SESSION));
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn early_open_waits_for_current_game_ack_without_blocking_heartbeat() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn_gated(config(&gateway, port(&game)), Source::default());
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut tunnel.status(), SESSION, 1).await;
    send_open(&mut control, 1).await;
    control.write_u8(6).await.unwrap();
    assert_eq!(read_size(&mut control, 1).await, [7]);
    assert!(!tunnel.accept_visitors(NEW_SESSION));
    assert!(
        timeout(Duration::from_millis(100), game.accept())
            .await
            .is_err()
    );
    assert!(tunnel.accept_visitors(SESSION));
    accept_visitor(&gateway, &game, SESSION, 1).await;
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn waiting_opens_are_bounded_and_cancelled_when_leaving() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn_gated(config(&gateway, port(&game)), Source::default());
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut tunnel.status(), SESSION, 1).await;
    for id in 1..=MAX_WAITING_OPENS as u64 {
        send_open(&mut control, id).await;
    }
    assert_rejected(&mut control, MAX_WAITING_OPENS as u64 + 1).await;
    tunnel.stop_accepting_visitors();
    let mut rejected = Vec::new();
    for _ in 0..MAX_WAITING_OPENS {
        assert_eq!(control.read_u8().await.unwrap(), 5);
        rejected.push(control.read_u64().await.unwrap());
    }
    rejected.sort_unstable();
    assert_eq!(rejected, (1..=MAX_WAITING_OPENS as u64).collect::<Vec<_>>());
    assert!(!tunnel.accept_visitors(SESSION));
    assert!(
        timeout(Duration::from_millis(50), game.accept())
            .await
            .is_err()
    );
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn gated_tunnel_requires_a_new_acknowledgement_after_route_switch() {
    let primary = listener().await;
    let fallback = listener().await;
    let game = listener().await;
    let mut options = config(&primary, port(&game));
    options.fallback = Some(config(&fallback, port(&game)).gateway);
    let tunnel = spawn_gated(options, Source::default());
    let mut status = tunnel.status();
    assert!(!tunnel.accept_visitors(SESSION));
    let mut control = register_at(&primary, false, 1).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut status, SESSION, 1).await;
    send_open(&mut control, 1).await;
    control.write_u8(6).await.unwrap();
    assert_eq!(read_size(&mut control, 1).await, [7]);
    assert!(tunnel.accept_visitors(SESSION));
    let (mut local, mut data) = accept_visitor(&primary, &game, SESSION, 1).await;
    drop(control);
    assert_eof(&mut local).await;
    assert_eof(&mut data).await;
    assert!(!tunnel.accept_visitors(SESSION));

    let mut control = register_at(&fallback, false, 2).await;
    send_ready(&mut control, NEW_SESSION).await;
    wait_ready(&mut status, NEW_SESSION, 2).await;
    assert!(!tunnel.accept_visitors(SESSION));
    assert_rejected(&mut control, 3).await;
    assert!(tunnel.accept_visitors(NEW_SESSION));
    send_open(&mut control, 4).await;
    let (mut local, mut data) = accept_visitor(&fallback, &game, NEW_SESSION, 4).await;
    tunnel.stop_accepting_visitors();
    assert!(!tunnel.accept_visitors(NEW_SESSION));
    assert_rejected(&mut control, 5).await;
    data.write_all(b"existing").await.unwrap();
    assert_eq!(read_size(&mut local, 8).await, b"existing");

    drop(control);
    assert_eof(&mut local).await;
    assert_eof(&mut data).await;
    let mut control = register_at(&primary, false, 3).await;
    let final_session = Uuid::now_v7();
    send_ready(&mut control, final_session).await;
    wait_ready(&mut status, final_session, 3).await;
    assert!(!tunnel.accept_visitors(final_session));
    assert_rejected(&mut control, 6).await;
    tunnel.shutdown().await.unwrap();
    assert_eof(&mut control).await;
    assert!(matches!(*status.borrow(), TunnelStatus::Stopped));
}

#[tokio::test]
async fn final_save_during_gated_registration_keeps_control_but_rejects_visitors() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn_gated(config(&gateway, port(&game)), Source::default());
    let mut control = register_at(&gateway, false, 1).await;
    tunnel.stop_accepting_visitors();
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut tunnel.status(), SESSION, 1).await;
    assert!(!tunnel.accept_visitors(SESSION));
    assert_rejected(&mut control, 1).await;
    tunnel.shutdown().await.unwrap();
    assert_eof(&mut control).await;
}

#[tokio::test]
async fn final_save_rejects_new_visitors_but_keeps_the_current_session() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn(config(&gateway, port(&game)), Source::default());
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    wait_ready(&mut status, SESSION, 1).await;
    send_open(&mut control, 1).await;
    let (mut local, mut data) = accept_visitor(&gateway, &game, SESSION, 1).await;

    tunnel.stop_accepting_visitors();
    send_open(&mut control, 2).await;
    assert_eq!(
        read_size(&mut control, 9).await,
        [5, 0, 0, 0, 0, 0, 0, 0, 2]
    );
    control.write_u8(6).await.unwrap();
    assert_eq!(read_size(&mut control, 1).await, [7]);
    assert!(tunnel.is_ready(SESSION));
    data.write_all(b"existing").await.unwrap();
    assert_eq!(read_size(&mut local, 8).await, b"existing");

    drop(control);
    wait_status(&mut status, |event| matches!(event, TunnelStatus::Stopped)).await;
    assert_eof(&mut local).await;
    assert_eof(&mut data).await;
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn final_save_stops_pending_registration_before_ready() {
    let gateway = listener().await;
    let tunnel = spawn(config(&gateway, port(&gateway)), Source::default());
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, false, 1).await;
    tunnel.stop_accepting_visitors();
    wait_status(&mut status, |event| matches!(event, TunnelStatus::Stopped)).await;
    assert_eof(&mut control).await;
    tunnel.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_a_truncated_registration_reply() {
    let gateway = listener().await;
    let tunnel = spawn(config(&gateway, port(&gateway)), Source::default());
    let mut status = tunnel.status();
    let mut control = register_at(&gateway, false, 1).await;
    control.write_all(&[1, 0, 0]).await.unwrap();
    timeout(Duration::from_secs(1), tunnel.shutdown())
        .await
        .unwrap()
        .unwrap();
    // The incomplete reply can still be unread at cancellation. Closing that
    // socket may send RST. The normal relay tests still require FIN.
    let read = timeout(WAIT, control.read(&mut [0])).await.unwrap();
    match read {
        Ok(0) => {}
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
        other => panic!("unexpected read after cancelling registration: {other:?}"),
    }
    assert!(matches!(*status.borrow_and_update(), TunnelStatus::Stopped));
}

#[tokio::test]
async fn shutdown_cancels_a_pending_ticket_request() {
    struct Waiting {
        started: tokio::sync::Notify,
    }

    impl RegistrationSource for Arc<Waiting> {
        async fn ticket(&self, _: Uuid) -> Result<String, RegistrationError> {
            self.started.notify_one();
            std::future::pending().await
        }

        async fn registration_base(&self, _: Uuid) -> Result<Version, RegistrationError> {
            panic!("registration base requested before ticket receipt");
        }
    }

    let gateway = listener().await;
    let source = Arc::new(Waiting {
        started: tokio::sync::Notify::new(),
    });
    let tunnel = spawn(config(&gateway, port(&gateway)), source.clone());
    timeout(WAIT, source.started.notified()).await.unwrap();
    timeout(Duration::from_secs(1), tunnel.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Arc::strong_count(&source), 1);
}

#[tokio::test]
async fn a_slow_visitor_does_not_block_control_messages() {
    let gateway = listener().await;
    let game = listener().await;
    let tunnel = spawn(config(&gateway, port(&game)), Source::default());
    let mut control = register_at(&gateway, false, 1).await;
    send_ready(&mut control, SESSION).await;
    send_open(&mut control, CONNECTION).await;
    let (mut local, mut data) = accept_visitor(&gateway, &game, SESSION, CONNECTION).await;
    let payload: Vec<u8> = (0..8 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let (started, writing) = oneshot::channel();
    let sending = tokio::spawn(async move {
        started.send(()).unwrap();
        data.write_all(&payload).await.unwrap();
        data.shutdown().await.unwrap();
        payload
    });

    writing.await.unwrap();
    control.write_u8(6).await.unwrap();
    assert_eq!(read_size(&mut control, 1).await, [7]);
    let mut received = Vec::new();
    timeout(WAIT, local.read_to_end(&mut received))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, sending.await.unwrap());
    tunnel.shutdown().await.unwrap();
}

#[test]
fn retry_backoff_has_separate_regular_and_claim_caps() {
    assert_eq!(reconnect_delay(1, true, HOST).as_millis(), 2060);
    assert_eq!(reconnect_delay(2, false, HOST).as_millis(), 4120);
    assert_eq!(reconnect_delay(3, true, HOST).as_millis(), 5000);
    assert_eq!(reconnect_delay(u32::MAX, false, HOST).as_millis(), 30000);
}

#[test]
fn refused_visitors_leave_room_for_heartbeat() {
    let (out, mut queue) = mpsc::channel(128);
    for id in 0..512 {
        enqueue(&out, ControlWrite::Failed(id)).unwrap();
    }
    enqueue(&out, ControlWrite::Pong).unwrap();
    for _ in 0..124 {
        assert!(matches!(queue.try_recv(), Ok(ControlWrite::Failed(_))));
    }
    assert!(matches!(queue.try_recv(), Ok(ControlWrite::Pong)));
    drop(queue);
    assert!(enqueue(&out, ControlWrite::Failed(1)).is_err());
}
