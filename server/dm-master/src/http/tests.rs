use super::host_router as router;
use super::*;
use crate::{
    model::{HostRecord, SessionRequest},
    takeover::ClaimOutcome,
};
use sha1::{Digest, Sha1};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

const GW: Uuid = Uuid::from_u128(0x019aa000000070008000000000000001);
use crate::tickets::test_support::{TEST_PLAYER, test_key, valid_ticket};
use axum::body::Body;
use http_body_util::BodyExt;

use tempfile::tempdir;
use tower::ServiceExt;

const TEST_GATEWAY_TOKEN: &str = "test-gateway-token";

pub(super) async fn assert_staging_empty(state: &AppState) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while state.store.staging_path().read_dir().unwrap().count() != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

fn with_auth_config(mut state: AppState) -> AppState {
    state.config.ticket_keys.add(test_key().verifying_key());
    state.config.gateway_token = Some(TEST_GATEWAY_TOKEN.to_owned());
    state
}

/// The real router, with the credentials a well-behaved caller would send filled in.
fn authed_router(state: AppState) -> Router {
    router(with_auth_config(state)).layer(axum::middleware::map_request(
        |mut request: Request| async move {
            if request.uri().path().starts_with("/gateway/") {
                request
                    .headers_mut()
                    .entry(GATEWAY_INSTANCE_HEADER)
                    .or_insert(GW.to_string().parse().unwrap());
            }
            if !request.headers().contains_key(header::AUTHORIZATION) {
                let credential = if request.uri().path().starts_with("/gateway/") {
                    TEST_GATEWAY_TOKEN.to_owned()
                } else {
                    valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None)
                };
                request.headers_mut().insert(
                    header::AUTHORIZATION,
                    format!("Bearer {credential}").parse().unwrap(),
                );
            }
            request
        },
    ))
}

fn initial(name: &str, creator: Uuid) -> Vec<u8> {
    initial_pack(name, creator, test_pack_id(), None)
}

fn initial_pack(name: &str, creator: Uuid, pack_id: Uuid, pin: Option<(Uuid, i32)>) -> Vec<u8> {
    use crate::v3::*;
    let mut data = serde_json::json!({
        "name":name, "hostPlayerId":creator, "createRequestId":Uuid::now_v7(),
        "modpackId":pack_id, "packVer":"1.0", "capturedAtMs":123,
        "modFingerprint":crate::mods::tests::fingerprint(&[("minecraft","a")])
    });
    if let Some((version, rev)) = pin {
        data["modpackSource"] = "v2".into();
        data["modpackVersionId"] = version.to_string().into();
        data["modpackRevId"] = rev.into();
    }
    let meta = serde_json::to_vec(&data).unwrap();
    let mut records = Records::default();
    records
        .files
        .insert("level.dat".into(), File::Raw(Object::of(b"init").unwrap()));
    let mut body = vec![];
    Envelope::Initial {
        meta,
        manifest: Manifest {
            host: Uuid::nil(),
            sequence: 1,
            cycle: Uuid::now_v7(),
            records,
        },
    }
    .encode(&mut body, None, |_| Ok(b"init".to_vec()))
    .unwrap();
    body
}

async fn test_version(app: &Router, host: Uuid) -> serde_json::Value {
    let data = player_call(
        app,
        "GET",
        &format!("/hosts/{host}"),
        &valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None),
    )
    .await;
    let h = &data["data"];
    serde_json::json!({"sequence":h["checkpointSequence"],"cycleId":h["checkpointCycleId"],"manifestSha1":h["checkpointManifestSha1"]})
}

#[tokio::test]
async fn upload_receivers_are_shared_and_slow_bodies_do_not_use_processing_slots() {
    let dir = tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.max_upload_bytes = 2;
    let state = unit_state(config);
    gateway_ready(&state).await;
    let id = Uuid::now_v7();
    let session = host_online(&state, id).await;
    let app = authed_router(state.clone());
    let _other_receivers = state.upload_receive_slots.try_acquire_many(127).unwrap();
    let (mut client, server) = tokio::io::duplex(1);
    let request = Request::post("/hosts")
        .body(Body::from_stream(ReaderStream::new(server)))
        .unwrap();
    let upload = tokio::spawn(app.clone().oneshot(request));
    // The second byte cannot be sent until the handler has read the first.
    tokio::time::timeout(Duration::from_secs(3), client.write_all(b"ab"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.upload_receive_slots.available_permits(), 0);
    assert_eq!(state.upload_processing_slots.available_permits(), 32);
    let checkpoint = Request::post(format!("/hosts/{id}/world-checkpoint/upload"))
        .header("X-DM-Session", session.to_string())
        .header("X-DM-Upload-Sha1", hex::encode(Sha1::digest(b"")))
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(checkpoint).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "3");

    client.write_all(b"c").await.unwrap();
    drop(client);
    assert_eq!(
        upload.await.unwrap().unwrap().status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(state.upload_receive_slots.available_permits(), 1);
    assert_eq!(state.upload_processing_slots.available_permits(), 32);
    assert_staging_empty(&state).await;
}

#[tokio::test]
async fn shutdown_waits_for_detached_uploads() {
    let dir = tempdir().unwrap();
    let state = unit_state(test_config(dir.path()));
    let staged = receive_upload(
        &state,
        Request::new(Body::from("staged")),
        UploadKind::Create,
    )
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), state.drain_uploads())
            .await
            .is_err()
    );
    drop(staged);
    tokio::time::timeout(Duration::from_secs(1), state.drain_uploads())
        .await
        .unwrap();
}

#[tokio::test]
async fn creation_cannot_exhaust_checkpoint_capacity() {
    let dir = tempdir().unwrap();
    let state = unit_state(test_config(dir.path()));
    let request = || Request::new(Body::from("staged"));
    let full = state.create_receive_slots.try_acquire_many(32).unwrap();
    assert!(
        matches!(receive_upload(&state, request(), UploadKind::Create).await, Err(r) if r.status()==503)
    );
    let checkpoint = receive_upload(&state, request(), UploadKind::Checkpoint)
        .await
        .unwrap();
    drop((full, checkpoint));
    let mut creates = Vec::new();
    for _ in 0..8 {
        creates.push(
            receive_upload(&state, request(), UploadKind::Create)
                .await
                .unwrap(),
        );
    }
    let waiting = receive_upload(&state, request(), UploadKind::Create);
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut waiting)
            .await
            .is_err()
    );
    assert_eq!(state.upload_processing_slots.available_permits(), 24);
    let checkpoint = receive_upload(&state, request(), UploadKind::Checkpoint)
        .await
        .unwrap();
    assert_eq!(state.upload_processing_slots.available_permits(), 23);
    drop((checkpoint, creates));
    waiting.await.unwrap();
    assert_eq!(state.create_processing_slots.available_permits(), 8);
    assert_eq!(state.create_receive_slots.available_permits(), 32);
}

#[tokio::test]
async fn upload_processing_is_bounded_and_releases_the_receive_slot_on_handoff() {
    let dir = tempdir().unwrap();
    let state = unit_state(test_config(dir.path()));
    let request = || Request::new(Body::from("staged"));
    let mut writers = Vec::new();
    for _ in 0..32 {
        writers.push(
            receive_upload(&state, request(), UploadKind::Checkpoint)
                .await
                .unwrap(),
        );
    }
    assert_eq!(state.upload_processing_slots.available_permits(), 0);
    assert_eq!(state.upload_receive_slots.available_permits(), 128);

    let waiting = receive_upload(&state, request(), UploadKind::Checkpoint);
    tokio::pin!(waiting);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut waiting)
            .await
            .is_err()
    );
    assert_eq!(state.upload_receive_slots.available_permits(), 127);
    drop(writers.pop());
    let next = tokio::time::timeout(Duration::from_secs(3), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.upload_receive_slots.available_permits(), 128);
    assert_eq!(state.upload_processing_slots.available_permits(), 0);
    drop((writers, next));
    assert_eq!(state.upload_processing_slots.available_permits(), 32);
    assert_staging_empty(&state).await;
}

#[tokio::test]
async fn checkpoint_admission_is_per_host_and_releases_on_drop() {
    let dir = tempdir().unwrap();
    let state = unit_state(Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    });
    let host_a = Uuid::now_v7();
    let host_b = Uuid::now_v7();
    let guard = state.host_gate(host_a).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(10), state.host_gate(host_a))
            .await
            .is_err()
    );
    let other_gate = tokio::time::timeout(Duration::from_secs(1), state.host_gate(host_b))
        .await
        .unwrap();
    assert!(state.gateway_sync_gate.try_write().is_err());
    drop((guard, other_gate));
    assert!(state.gateway_sync_gate.try_write().is_ok());
    let first = state.host_upload_slot(host_a).try_acquire_owned().unwrap();
    assert!(state.host_upload_slot(host_a).try_acquire_owned().is_err());
    let other = state.host_upload_slot(host_b).try_acquire_owned().unwrap();
    drop(other);
    drop(first);
    assert!(state.host_upload_slot(host_a).try_acquire_owned().is_ok());
}

#[tokio::test]
async fn retired_sync_chunk_snapshot_routes_are_gone() {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let app = authed_router(unit_state(config));
    let host_id = Uuid::now_v7();
    for uri in [
        format!("/hosts/{host_id}/sync-chunks/snapshot"),
        format!("/hosts/{host_id}/sync-chunks/snapshot/status"),
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], -1);
        assert_eq!(value["msg"], "route not found");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn create_response_is_http_200_and_omits_null_data_on_error(pool: sqlx::PgPool) {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let app = authed_router(pg_state(config, pool).await);
    let (content_type, body) = ("application/octet-stream", initial("Room", TEST_PLAYER));
    let request = Request::builder()
        .method("POST")
        .uri("/hosts")
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["code"], 0);
    assert!(value.get("data").is_some());

    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/hosts/{}", Uuid::now_v7()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["code"], -1);
    assert!(value.get("data").is_none());
}

pub(super) fn test_config(dir: &std::path::Path) -> Config {
    Config {
        data_dir: dir.to_owned(),
        ..Config::default()
    }
}

pub(super) fn unit_state(config: Config) -> AppState {
    let repo = PgHostRepo::test_lazy();
    let store = HostDiskStore::open(&config.data_dir).unwrap();
    AppState::with_storage(config, repo, store)
}

async fn pg_state(config: Config, pool: sqlx::PgPool) -> AppState {
    let repo = PgHostRepo::test_pool(pool).await;
    let store = HostDiskStore::open(&config.data_dir).unwrap();
    let state = with_auth_config(AppState::with_storage(config, repo, store));
    state.repo.test_account(TEST_PLAYER).await;
    state
}

async fn auth_state(pool: sqlx::PgPool) -> (tempfile::TempDir, AppState) {
    let dir = tempdir().unwrap();
    let state = pg_state(test_config(dir.path()), pool).await;
    (dir, state)
}

fn test_host(creator: Uuid) -> HostRecord {
    HostRecord {
        id: Uuid::now_v7(),
        name: "room".into(),
        is_public: false,
        creator_id: creator,
        last_host_id: creator,
        modpack_id: test_pack_id(),
        pack_ver: "1.0".into(),
        modpack_version_id: None,
        modpack_rev_id: None,
        checkpoint_sequence: 0,
        checkpoint_cycle_id: None,
        world_bytes: 0,
        manifest_sha1: None,
    }
}

fn test_pack_id() -> Uuid {
    Uuid::from_u128(Uuid::now_v7().as_u128().rotate_left(32) & !0xffff_ffff)
}

async fn room_with_creator(state: &AppState, creator: Uuid) -> Uuid {
    state.repo.test_account(creator).await;
    let app = router(state.clone());
    let reply = create_room(
        &app,
        &valid_ticket(tickets::AUDIENCE_API, creator, None),
        None,
    )
    .await;
    serde_json::from_value(reply["data"]["id"].clone()).unwrap_or_else(|_| panic!("{reply}"))
}

async fn status_with(
    app: &Router,
    method: &str,
    uri: &str,
    credential: Option<&str>,
) -> StatusCode {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(credential) = credential {
        builder = builder
            .header(header::AUTHORIZATION, format!("Bearer {credential}"))
            .header(GATEWAY_INSTANCE_HEADER, GW.to_string());
    }
    app.clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

async fn register(
    app: &Router,
    room: Uuid,
    claim: Option<Uuid>,
    ticket: &str,
) -> serde_json::Value {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/gateway/hosts/{room}/registration"))
        .header(header::CONTENT_TYPE, "application/json")
        .header(
            header::AUTHORIZATION,
            format!("Bearer {TEST_GATEWAY_TOKEN}"),
        ).header(GATEWAY_INSTANCE_HEADER, GW.to_string())
        .body(Body::from(
            serde_json::json!({"claimId": claim, "ticket": ticket, "base":test_version(app,room).await}).to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["data"].clone()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn player_routes_need_an_api_ticket(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let room = room_with_creator(&state, TEST_PLAYER).await;
    let app = router(state);
    let api = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    let tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(room));
    let expired =
        crate::tickets::test_support::ticket(tickets::AUDIENCE_API, TEST_PLAYER, None, 1000);
    let candidate = Uuid::now_v7();
    let claim = Uuid::now_v7();
    for (method, uri) in [
        ("POST", "/hosts".to_owned()),
        ("GET", format!("/hosts/{room}")),
        ("GET", format!("/hosts/{room}/mods")),
        ("POST", format!("/hosts/{room}/world-checkpoint/sync")),
        ("POST", format!("/hosts/{room}/world-checkpoint/entries")),
        ("PUT", format!("/hosts/{room}/candidates/{candidate}")),
        ("POST", format!("/hosts/{room}/takeover")),
        ("PUT", format!("/hosts/{room}/takeover/{claim}")),
        ("DELETE", format!("/hosts/{room}/takeover/{claim}")),
        ("POST", "/speedtest/upload".to_owned()),
    ] {
        for bad in [
            None,
            Some("garbage"),
            Some(tunnel.as_str()),
            Some(expired.as_str()),
            Some(TEST_GATEWAY_TOKEN),
        ] {
            assert_eq!(
                status_with(&app, method, &uri, bad).await,
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
        }
    }
    assert_eq!(
        status_with(&app, "GET", &format!("/hosts/{room}"), Some(&api)).await,
        StatusCode::OK
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn gateway_routes_need_the_gateway_credential(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let room = room_with_creator(&state, TEST_PLAYER).await;
    let app = router(state);
    let api = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    for (method, uri) in [
        ("POST", "/gateway/heartbeat".to_owned()),
        ("PUT", format!("/gateway/hosts/{room}")),
        ("DELETE", format!("/gateway/hosts/{room}")),
        ("POST", format!("/gateway/hosts/{room}/registration")),
        ("PUT", "/gateway/sessions".to_owned()),
    ] {
        for bad in [
            None,
            Some("test-gateway-toke"),
            Some("test-gateway-tokex"),
            Some(api.as_str()),
        ] {
            assert_eq!(
                status_with(&app, method, &uri, bad).await,
                StatusCode::UNAUTHORIZED,
                "{method} {uri}"
            );
        }
    }
    assert_eq!(
        status_with(&app, "POST", "/gateway/heartbeat", Some(TEST_GATEWAY_TOKEN)).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn local_gateway_only_serves_authenticated_gateway_routes() {
    let dir = tempdir().unwrap();
    let app = gateway_router(with_auth_config(unit_state(test_config(dir.path()))));
    for invalid in [
        None,
        Some("bad"),
        Some("00000000-0000-0000-0000-000000000000"),
    ] {
        let mut request = Request::builder()
            .method("POST")
            .uri("/gateway/heartbeat")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {TEST_GATEWAY_TOKEN}"),
            );
        if let Some(value) = invalid {
            request = request.header(GATEWAY_INSTANCE_HEADER, value);
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(
        status_with(&app, "GET", "/info", None).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status_with(&app, "POST", "/gateway/heartbeat", None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_with(&app, "POST", "/gateway/heartbeat", Some(TEST_GATEWAY_TOKEN)).await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn nothing_is_open_when_no_credentials_are_configured() {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let app = router(unit_state(config));
    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    assert_eq!(
        status_with(&app, "POST", "/speedtest/upload", Some(&ticket)).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_with(&app, "POST", "/gateway/heartbeat", Some("")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status_with(&app, "GET", "/info", None).await,
        StatusCode::OK
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn info_is_public_and_tells_the_server_time(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let response = router(state)
        .oneshot(Request::builder().uri("/info").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let reported = value["data"]["serverTimeSeconds"].as_i64().unwrap();
    assert!((tickets::unix_seconds() - reported).abs() < 5);
}

#[tokio::test]
async fn entry_uses_only_direct_peer_and_does_not_change_info() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    let dir = tempdir().unwrap();
    let mut config = test_config(dir.path());
    config.public_host = Some("direct.test".into());
    config.tunnel_port = 15567;
    config.routing = crate::routing::Routing::new(
        Some("https://direct.test:15566".into()),
        Some(dm_config::Acceleration {
            url: "https://accelerated.test".into(),
            enabled: true,
            peak_hour_only: true,
            excluded_carriers: vec!["电信".into()],
        }),
        (0..24).collect(),
        vec![dm_config::GatewayNode {
            id: 1,
            name: "联通移动加速".into(),
            addr: "frp-leg.com:32847".into(),
            enabled: true,
            carriers: vec!["联通".into(), "移动".into()],
            provinces: vec![],
            peak_hour_only: true,
            match_outside_china: false,
        }],
    )
    .unwrap()
    .into();
    let app = router(unit_state(config));
    for (peer, host, accelerated, id) in [
        ("221.179.38.7:23", "direct.test:15566", true, 1),
        ("202.96.128.86:23", "direct.test:15566", false, 0),
        ("223.5.5.5:23", "direct.test:15566", true, 0),
        ("221.179.38.7:23", "accelerated.test", false, 0),
        ("127.0.0.1:23", "direct.test:15566", false, 0),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/server-entry?myIp=221.179.38.7")
                    .header(header::HOST, host)
                    .header("X-Forwarded-For", "221.179.38.7")
                    .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let entry = &body["data"];
        assert_eq!(entry["master"]["accelerated"], accelerated);
        assert_eq!(
            entry["master"]["url"],
            if accelerated {
                "https://accelerated.test"
            } else {
                "https://direct.test:15566"
            }
        );
        assert_eq!(entry["gateway"]["id"], id);
        assert_eq!(
            entry["gateway"]["addr"],
            if id == 1 {
                "frp-leg.com:32847"
            } else {
                "direct.test:15567"
            }
        );
    }
    let response = app
        .oneshot(Request::builder().uri("/info").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["data"]["publicHost"], "direct.test");
    assert_eq!(body["data"]["tunnelPort"], 15567);
}

async fn create_room(
    app: &Router,
    ticket: &str,
    claimed_creator: Option<Uuid>,
) -> serde_json::Value {
    let mut keys = crate::tickets::TicketKeys::default();
    keys.add(test_key().verifying_key());
    let creator = keys.verify(ticket, tickets::AUDIENCE_API, None).unwrap().id;
    let content_type = "application/octet-stream";
    let body = initial("room", claimed_creator.unwrap_or(creator));
    let request = Request::builder()
        .method("POST")
        .uri("/hosts")
        .header(header::CONTENT_TYPE, content_type)
        .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
        .body(Body::from(body))
        .unwrap();
    let bytes = app
        .clone()
        .oneshot(request)
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn player_call(app: &Router, method: &str, uri: &str, ticket: &str) -> serde_json::Value {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
        .body(Body::empty())
        .unwrap();
    let bytes = app
        .clone()
        .oneshot(request)
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

async fn gateway_ready(state: &AppState) {
    state.presence.heartbeat(GW, None).await.unwrap();
    state.presence.sync(GW, vec![]).await.unwrap();
}

async fn host_online(state: &AppState, host_id: Uuid) -> Uuid {
    let session_id = Uuid::now_v7();
    state
        .presence
        .online(
            GW,
            host_id,
            SessionRequest {
                host_id,
                session_id,
                game_port: 25565,
            },
        )
        .await
        .unwrap();
    session_id
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn the_list_shows_only_the_players_own_rooms_newest_first(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let older = room_with_creator(&state, TEST_PLAYER).await;
    let newer = room_with_creator(&state, TEST_PLAYER).await;
    room_with_creator(&state, Uuid::now_v7()).await;
    host_online(&state, newer).await;
    let app = router(state);

    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    let listed = player_call(&app, "GET", "/hosts", &ticket).await;
    assert_eq!(listed["code"], 0, "{listed}");
    let rooms = listed["data"].as_array().unwrap();
    assert_eq!(rooms.len(), 2, "{listed}");
    assert_eq!(rooms[0]["id"], newer.to_string());
    assert_eq!(rooms[0]["state"], "Online");
    assert_eq!(rooms[1]["id"], older.to_string());
    assert_eq!(rooms[1]["state"], "Offline");

    assert_eq!(
        status_with(&app, "GET", "/hosts", None).await,
        StatusCode::UNAUTHORIZED
    );
    let tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(older));
    assert_eq!(
        status_with(&app, "GET", "/hosts", Some(&tunnel)).await,
        StatusCode::UNAUTHORIZED
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn deleting_releases_the_host_slot_before_world_cleanup(pool: sqlx::PgPool) {
    let (_dir, mut state) = auth_state(pool).await;
    state.config.max_hosts_per_player = 1;
    gateway_ready(&state).await;
    let room = room_with_creator(&state, TEST_PLAYER).await;
    let app = router(state.clone());
    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    assert_eq!(create_room(&app, &ticket, None).await["code"], -1);

    let deleted = player_call(&app, "DELETE", &format!("/hosts/{room}"), &ticket).await;
    assert_eq!(deleted["code"], 0, "{deleted}");

    assert!(state.repo.get(room).await.unwrap().is_none());
    assert!(state.store.host_root(room).is_dir());
    state.cleanup_host(room).await.unwrap();
    assert!(!state.store.host_root(room).exists());
    assert_eq!(
        player_call(&app, "GET", "/hosts", &ticket).await["data"],
        serde_json::json!([])
    );
    let again = player_call(&app, "DELETE", &format!("/hosts/{room}"), &ticket).await;
    assert_eq!(again["msg"], NO_HOST_ACCESS);
    assert_eq!(create_room(&app, &ticket, None).await["code"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn only_the_creator_may_delete_a_room(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let room = room_with_creator(&state, TEST_PLAYER).await;
    let app = router(state.clone());
    let uri = format!("/hosts/{room}");

    assert_eq!(
        status_with(&app, "DELETE", &uri, None).await,
        StatusCode::UNAUTHORIZED
    );
    let other_id = Uuid::now_v7();
    let other = valid_ticket(tickets::AUDIENCE_API, other_id, None);
    let refused = player_call(&app, "DELETE", &uri, &other).await;
    assert_eq!(refused["msg"], NO_HOST_ACCESS);
    state.repo.test_invite(room, other_id).await;
    let refused = player_call(&app, "DELETE", &uri, &other).await;
    assert_eq!(refused["msg"], "只有房主或系统管理员才能删除房间");
    assert!(state.repo.get(room).await.unwrap().is_some());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn a_room_in_use_or_of_unknown_state_cannot_be_deleted(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let room = room_with_creator(&state, TEST_PLAYER).await;
    let app = router(state.clone());
    let uri = format!("/hosts/{room}");
    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);

    // No gateway heartbeat yet, so nobody knows whether the room is being hosted.
    let unknown = player_call(&app, "DELETE", &uri, &ticket).await;
    assert_eq!(unknown["msg"], "暂时无法确认房间状态，请稍后再试");

    gateway_ready(&state).await;
    let session = host_online(&state, room).await;
    let online = player_call(&app, "DELETE", &uri, &ticket).await;
    assert_eq!(online["msg"], "房间还在运行，房主退出后才能删除");

    assert!(state.presence.leaving(room, session).await);
    let leaving = player_call(&app, "DELETE", &uri, &ticket).await;
    assert_eq!(leaving["msg"], "房间还在运行，房主退出后才能删除");

    state.presence.offline(GW, room, session).await.unwrap();
    let candidate = Uuid::now_v7();
    state
        .takeovers
        .claim(room, candidate, TEST_PLAYER, 0, None, Instant::now());
    let electing = player_call(&app, "DELETE", &uri, &ticket).await;
    assert_eq!(electing["msg"], "房间正在被接管，请稍后再试");

    assert!(state.repo.get(room).await.unwrap().is_some());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn a_deleted_room_cannot_come_online(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let room = room_with_creator(&state, TEST_PLAYER).await;
    let app = router(state.clone());
    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    assert_eq!(
        player_call(&app, "DELETE", &format!("/hosts/{room}"), &ticket).await["code"],
        0
    );

    let request = Request::builder()
        .method("PUT")
        .uri(format!("/gateway/hosts/{room}"))
        .header(
            header::AUTHORIZATION,
            format!("Bearer {TEST_GATEWAY_TOKEN}"),
        )
        .header(GATEWAY_INSTANCE_HEADER, GW.to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({ "sessionId": Uuid::now_v7(), "gamePort": 25565 }).to_string(),
        ))
        .unwrap();
    let bytes = app
        .oneshot(request)
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let online: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(online["msg"], "host not found");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn a_room_belongs_to_the_ticket_holder_whatever_the_upload_claims(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let app = router(state.clone());
    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    let created = create_room(&app, &ticket, Some(Uuid::now_v7())).await;
    assert_eq!(created["code"], -1);
    assert!(state.repo.checkpoint_hosts().await.unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn a_player_can_create_only_the_allowed_number_of_rooms(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let app = router(state.clone());
    let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    for _ in 0..state.config.max_hosts_per_player {
        assert_eq!(create_room(&app, &ticket, None).await["code"], 0);
    }
    assert_eq!(create_room(&app, &ticket, None).await["msg"], "RateLimited");
    // Even with fresh request capacity, the persistent quota must still hold.
    let app = router(AppState {
        limits: Arc::default(),
        ..state.clone()
    });
    let refused = create_room(&app, &ticket, None).await;
    assert_eq!(refused["code"], -1);
    assert_eq!(refused["msg"], "你最多只能创建5个房间");

    let other_id = Uuid::now_v7();
    state.repo.test_account(other_id).await;
    let other = valid_ticket(tickets::AUDIENCE_API, other_id, None);
    assert_eq!(create_room(&app, &other, None).await["code"], 0);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn the_host_limit_holds_for_concurrent_creations(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let first = test_host(TEST_PLAYER);
    let second = test_host(TEST_PLAYER);
    let (first, second) = tokio::join!(
        state.repo.create(&first, None, 1),
        state.repo.create(&second, None, 1)
    );
    assert_ne!(first.is_ok(), second.is_ok());
    assert_eq!(
        first.err().or(second.err()).unwrap().to_string(),
        "你最多只能创建1个房间"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn registration_checks_the_ticket_and_who_may_host_without_a_claim(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let creator = TEST_PLAYER;
    let room = room_with_creator(&state, creator).await;
    gateway_ready(&state).await;
    let app = router(state.clone());
    let tunnel = |player| valid_ticket(tickets::AUDIENCE_TUNNEL, player, Some(room));
    let stranger = Uuid::now_v7();

    for bad in [
        String::new(),
        valid_ticket(tickets::AUDIENCE_API, creator, None),
        valid_ticket("join", creator, Some(room)),
        valid_ticket(tickets::AUDIENCE_TUNNEL, creator, Some(Uuid::now_v7())),
    ] {
        let refused = register(&app, room, None, &bad).await;
        assert_eq!(refused["allowed"], false);
        assert_eq!(refused["refusal"], "ticket");
    }
    assert_eq!(
        register(&app, room, None, &tunnel(stranger)).await["refusal"],
        "notOwner"
    );
    assert_eq!(
        state.repo.get(room).await.unwrap().unwrap().last_host_id,
        creator
    );

    assert_eq!(
        register(&app, room, None, &tunnel(creator)).await["allowed"],
        true
    );
    assert_eq!(
        state.repo.get(room).await.unwrap().unwrap().last_host_id,
        creator
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn after_a_takeover_only_the_new_host_may_come_back_without_a_claim(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let creator = TEST_PLAYER;
    let new_host = Uuid::now_v7();
    let room = room_with_creator(&state, creator).await;
    state.repo.test_invite(room, new_host).await;
    gateway_ready(&state).await;
    let app = router(state.clone());
    let tunnel = |player| valid_ticket(tickets::AUDIENCE_TUNNEL, player, Some(room));
    let candidate = Uuid::now_v7();
    let start = Instant::now() - std::time::Duration::from_secs(10);
    state
        .takeovers
        .claim(room, candidate, new_host, 0, None, start);
    let ClaimOutcome::Granted { claim_id, .. } =
        state
            .takeovers
            .claim(room, candidate, new_host, 0, None, Instant::now())
    else {
        panic!("the only claimant should win");
    };

    assert_eq!(
        register(&app, room, Some(claim_id), &tunnel(creator)).await["refusal"],
        "claim"
    );
    assert_eq!(
        register(&app, room, None, &tunnel(creator)).await["refusal"],
        "claim"
    );
    assert_eq!(
        register(&app, room, Some(claim_id), &tunnel(new_host)).await["allowed"],
        true
    );
    assert_eq!(
        state.repo.get(room).await.unwrap().unwrap().last_host_id,
        new_host
    );
    state.takeovers.host_online(room);
    state.registering.lock().unwrap().clear();

    assert_eq!(
        register(&app, room, None, &tunnel(new_host)).await["allowed"],
        true
    );
    assert_eq!(
        register(&app, room, None, &tunnel(creator)).await["refusal"],
        "notOwner"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn another_player_cannot_touch_a_claim(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let winner = TEST_PLAYER;
    let room = room_with_creator(&state, winner).await;
    let app = router(state.clone());
    let candidate = Uuid::now_v7();
    let start = Instant::now() - std::time::Duration::from_secs(10);
    state
        .takeovers
        .claim(room, candidate, winner, 0, None, start);
    let ClaimOutcome::Granted { claim_id, .. } =
        state
            .takeovers
            .claim(room, candidate, winner, 0, None, Instant::now())
    else {
        panic!("the only claimant should win");
    };
    let other = valid_ticket(tickets::AUDIENCE_API, Uuid::now_v7(), None);
    let uri = format!("/hosts/{room}/takeover/{claim_id}");
    status_with(&app, "DELETE", &uri, Some(&other)).await;
    assert!(
        state
            .takeovers
            .renew(room, claim_id, winner, Instant::now())
            .is_some()
    );
}

#[tokio::test]
async fn wrong_method_uses_application_response() {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let response = authed_router(unit_state(config))
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/info")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["code"], -1);
    assert!(value.get("data").is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn sync_chunk_api_requires_session_and_returns_revisioned_mutations(pool: sqlx::PgPool) {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let state = pg_state(config, pool).await;
    let host_id = room_with_creator(&state, TEST_PLAYER).await;
    let session_id = Uuid::now_v7();
    let player_id = TEST_PLAYER;
    state.presence.heartbeat(GW, None).await.unwrap();
    state.presence.sync(GW, vec![]).await.unwrap();
    state
        .presence
        .online(
            GW,
            host_id,
            SessionRequest {
                host_id,
                session_id,
                game_port: 25565,
            },
        )
        .await
        .unwrap();
    let limits = state.limits.clone();
    let peer: std::net::SocketAddr = "127.0.0.1:2345".parse().unwrap();
    let app = authed_router(state);
    let get_without_session = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/hosts/{host_id}/sync-chunks"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get_without_session.status(), StatusCode::OK);
    let bytes = get_without_session
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["data"]["reason"], "InvalidRequest");

    let body = serde_json::json!({
        "sessionId": session_id,
        "expectedRevision": 0,
        "playerId": player_id,
        "chunk": {
            "dimensionId": "minecraft:overworld",
            "chunkX": -1,
            "chunkZ": 2
        }
    });
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .extension(axum::extract::ConnectInfo(peer))
                .uri(format!("/hosts/{host_id}/sync-chunks"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["code"], 0);
    assert_eq!(value["data"]["revision"], 1);
    assert_eq!(value["data"]["outcome"], "Added");
    assert!(!limits.has_bucket(limits::Key::Anonymous(peer.ip())));

    let get = app
        .oneshot(
            Request::builder()
                .uri(format!("/hosts/{host_id}/sync-chunks"))
                .header("X-DM-Session", session_id.to_string())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = get.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["data"]["revision"], 1);
    assert_eq!(value["data"]["chunks"][0]["chunkX"], -1);
}

async fn call(
    app: &Router,
    method: &str,
    uri: String,
    body: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let request = builder
        .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn takeover_api_reports_candidates_and_opens_an_election_only_when_offline(
    pool: sqlx::PgPool,
) {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let state = pg_state(config, pool).await;
    let host_id = room_with_creator(&state, TEST_PLAYER).await;
    let session_id = Uuid::now_v7();
    state.presence.heartbeat(GW, None).await.unwrap();
    state.presence.sync(GW, vec![]).await.unwrap();
    state
        .presence
        .online(
            GW,
            host_id,
            SessionRequest {
                host_id,
                session_id,
                game_port: 25565,
            },
        )
        .await
        .unwrap();
    let app = authed_router(state.clone());
    let candidate = Uuid::now_v7();
    let metrics = serde_json::json!({
        "startupMs": 40000,
        "registryFingerprint":crate::mods::tests::part(&[("minecraft","a")]).overall,
        "maxMemoryBytes": 8u64 << 30,
        "cpuCores": 8,
        "rttMs": 30,
        "downloadBps": 5000000,
        "uploadBps": 1000000
    });
    let reported = call(
        &app,
        "PUT",
        format!("/hosts/{host_id}/candidates/{candidate}"),
        Some(metrics),
    )
    .await;
    assert_eq!(reported["code"], 0);
    let invalid = call(
        &app,
        "PUT",
        format!("/hosts/{host_id}/candidates/{candidate}"),
        Some(serde_json::json!({"maxMemoryBytes": 1, "cpuCores": 0})),
    )
    .await;
    assert_eq!(invalid["data"]["reason"], "InvalidRequest");

    let claim = serde_json::json!({"candidateId": candidate});
    let online = call(
        &app,
        "POST",
        format!("/hosts/{host_id}/takeover"),
        Some(claim.clone()),
    )
    .await;
    assert_eq!(online["data"]["reason"], "HostOnline");

    let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
    assert_eq!(host["data"]["checkpointSequence"], 1);
    assert!(host["data"].get("checkpointCycleId").is_some());
    assert!(host["data"].get("takeover").is_none());

    assert!(state.presence.leaving(host_id, session_id).await);
    let leaving = call(
        &app,
        "POST",
        format!("/hosts/{host_id}/takeover"),
        Some(claim.clone()),
    )
    .await;
    assert_eq!(leaving["data"]["reason"], "HostLeaving");
    let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
    assert_eq!(host["data"]["state"], "Leaving");
    assert!(host["data"].get("gamePort").is_none());

    state
        .presence
        .offline(GW, host_id, session_id)
        .await
        .unwrap();
    let pending = call(
        &app,
        "POST",
        format!("/hosts/{host_id}/takeover"),
        Some(claim),
    )
    .await;
    assert_eq!(pending["data"]["outcome"], "Pending");
    assert!(pending["data"]["retryAfterMs"].as_u64().unwrap() <= 3000);
    let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
    assert_eq!(host["data"]["takeover"], "Electing");

    let lost = call(
        &app,
        "PUT",
        format!("/hosts/{host_id}/takeover/{}", Uuid::now_v7()),
        None,
    )
    .await;
    assert_eq!(lost["data"]["reason"], "ClaimLost");

    let returning_owner = call(
        &app,
        "POST",
        format!("/gateway/hosts/{host_id}/registration"),
        Some(serde_json::json!({
            "base":test_version(&app,host_id).await,
            "claimId": null,
            "ticket": valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(host_id)),
        })),
    )
    .await;
    assert_eq!(returning_owner["data"]["allowed"], true);
    let stale_claim = call(
        &app,
        "POST",
        format!("/gateway/hosts/{host_id}/registration"),
        Some(serde_json::json!({
            "claimId": Uuid::now_v7(),
            "ticket": valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(host_id)),
        })),
    )
    .await;
    assert_eq!(stale_claim["data"]["allowed"], false);
    assert_eq!(stale_claim["data"]["refusal"], "claim");
    let unknown_room = call(
        &app,
        "POST",
        format!("/gateway/hosts/{}/registration", Uuid::now_v7()),
        Some(serde_json::json!({})),
    )
    .await;
    assert_eq!(unknown_room["data"]["refusal"], "ticket");

    let back = call(
        &app,
        "PUT",
        format!("/gateway/hosts/{host_id}"),
        Some(serde_json::json!({"sessionId": Uuid::now_v7(), "gamePort": 26001})),
    )
    .await;
    assert_eq!(back["code"], 0);
    let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
    assert!(host["data"].get("takeover").is_none());

    let missing = call(
        &app,
        "POST",
        format!("/hosts/{}/takeover", Uuid::now_v7()),
        Some(serde_json::json!({"candidateId": candidate})),
    )
    .await;
    assert_eq!(missing["msg"], NO_HOST_ACCESS);
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn creation_recovery_keeps_committed_worlds_and_removes_only_uncommitted_worlds(
    pool: sqlx::PgPool,
) {
    let (_dir, state) = auth_state(pool).await;
    let committed = test_host(TEST_PLAYER);
    let rolled_back = test_host(TEST_PLAYER);
    for record in [&committed, &rolled_back] {
        state
            .store
            .begin_creation(record.id, record.creator_id)
            .unwrap();
    }
    state.repo.create(&committed, None, 5).await.unwrap();
    state.recover_creations().await.unwrap();
    assert!(state.store.host_root(committed.id).is_dir());
    assert!(!state.store.host_root(rolled_back.id).exists());
    assert!(state.store.pending_creations().unwrap().is_empty());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn members_are_visible_until_removed_and_active_hosts_can_finish_saving(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let member = Uuid::now_v7();
    let app = router(state.clone());
    let query = format!("/hosts/{host}/session/members/{member}");
    let membership = |session: Uuid| {
        let request = Request::builder()
            .uri(&query)
            .header("X-DM-Session", session.to_string())
            .body(Body::empty())
            .unwrap();
        let app = app.clone();
        async move {
            let bytes = app
                .oneshot(request)
                .await
                .unwrap()
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes();
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
        }
    };
    let member_ticket = valid_ticket(tickets::AUDIENCE_API, member, None);
    let owner_ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
    assert_eq!(
        player_call(&app, "GET", &format!("/hosts/{host}"), &member_ticket).await["msg"],
        NO_HOST_ACCESS
    );
    state.repo.test_account(member).await;
    let invite = Request::builder()
        .method("POST")
        .uri(format!("/hosts/{host}/members"))
        .header(header::AUTHORIZATION, format!("Bearer {owner_ticket}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"qq":"10001"}"#))
        .unwrap();
    let bytes = app
        .clone()
        .oneshot(invite)
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let invited: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(invited["data"]["id"], member.to_string());
    assert!(invited["data"].get("qq").is_none());
    let listed = player_call(&app, "GET", "/hosts", &member_ticket).await;
    assert_eq!(listed["data"][0]["role"], "MEMBER");
    state.repo.set_last_host(host, member).await.unwrap();
    gateway_ready(&state).await;
    let session = host_online(&state, host).await;
    assert_eq!(membership(session).await["data"], true);
    let remove = format!("/hosts/{host}/members/{member}");
    assert_eq!(
        player_call(&app, "DELETE", &remove, &owner_ticket).await["msg"],
        "该玩家正在托管房间，请等对方保存退出后再移除"
    );
    assert!(state.presence.leaving(host, session).await);
    assert_eq!(
        player_call(&app, "DELETE", &remove, &owner_ticket).await["msg"],
        "该玩家正在托管房间，请等对方保存退出后再移除"
    );
    state.presence.offline(GW, host, session).await.unwrap();
    assert_eq!(
        player_call(&app, "DELETE", &remove, &owner_ticket).await["code"],
        0
    );
    assert_ne!(membership(session).await["code"], 0);
    state.repo.set_last_host(host, TEST_PLAYER).await.unwrap();
    assert_eq!(
        membership(host_online(&state, host).await).await["data"],
        false
    );
}

#[tokio::test]
async fn oversized_json_and_speed_rate_return_http_errors() {
    let dir = tempdir().unwrap();
    let app = authed_router(unit_state(test_config(dir.path())));
    let req = Request::patch(format!("/hosts/{}", Uuid::now_v7()))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(vec![b' '; 65537]))
        .unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 413);
    for i in 0..4 {
        let req = Request::post("/speedtest/upload")
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        if i == 3 {
            assert_eq!(res.status(), 429);
            assert!(res.headers().contains_key(header::RETRY_AFTER));
        } else {
            assert_eq!(res.status(), 200);
        }
    }
}

#[tokio::test]
async fn speed_test_counts_chunked_uploads_up_to_the_limit() {
    for size in [
        512 << 10,
        2 << 20,
        SPEED_TEST_MAX_UPLOAD_BYTES,
        SPEED_TEST_MAX_UPLOAD_BYTES + 1,
    ] {
        let stream = tokio_util::io::ReaderStream::with_capacity(
            std::io::Cursor::new(vec![7u8; size]),
            16384,
        );
        let request = Request::post("/speedtest/upload")
            .body(Body::from_stream(stream))
            .unwrap();
        let response = speed_test_upload(request).await;
        if size > SPEED_TEST_MAX_UPLOAD_BYTES {
            assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
        } else {
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["data"]["bytes"], size);
        }
    }
}

#[tokio::test]
async fn speed_test_only_accepts_bounded_uploads() {
    let dir = tempdir().unwrap();
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        ..Config::default()
    };
    let app = authed_router(unit_state(config));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/speedtest/download")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["msg"], "route not found");
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/speedtest/upload")
                .body(Body::from(vec![7_u8; 1024]))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["data"]["bytes"], 1024);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/speedtest/upload")
                .body(Body::from(vec![0_u8; SPEED_TEST_MAX_UPLOAD_BYTES + 1]))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["code"], -1);
}
#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn cold_world_is_verified_on_first_read_after_gateway_reconnect(pool: sqlx::PgPool) {
    use crate::v3::*;
    let (_dir, state) = auth_state(pool).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    // Startup recovery has exclusive access. Let the previous run's creation
    // worker finish deleting its upload before simulating a cold restart.
    assert_staging_empty(&state).await;
    let revision = state.worlds.latest(host).unwrap();
    let root = state.store.host_root(host);
    let interrupted = root.join(format!("transfer-{}", Uuid::now_v7()));
    std::fs::create_dir(&interrupted).unwrap();
    state.worlds.forget(host);
    state.recover_checkpoints().await.unwrap();
    assert!(!interrupted.exists());
    assert!(state.worlds.latest(host).is_none());
    let app = authed_router(state.clone());
    let session = Uuid::now_v7();
    let hb = call(&app, "POST", "/gateway/heartbeat".into(), None).await;
    assert_eq!(hb["data"]["syncRequired"], true);
    let sync = call(
        &app,
        "PUT",
        "/gateway/sessions".into(),
        Some(serde_json::json!({
            "sessions": [{"hostId": host, "sessionId": session, "gamePort": 25565}]
        })),
    )
    .await;
    assert_eq!(sync["data"]["rejected"], serde_json::json!([]));
    assert!(state.presence.has_active_session(host, session).await);
    assert!(state.worlds.latest(host).is_none());

    let prefetch = || {
        Request::post(format!("/hosts/{host}/world-checkpoint/sync"))
            .body(Body::from(
                SyncRequest {
                    mode: Mode::Prefetch,
                    cache: Cache::Empty,
                    candidate: Uuid::now_v7(),
                }
                .encode()
                .unwrap(),
            ))
            .unwrap()
    };
    let entries = Entries {
        target: revision.id,
        indices: vec![0],
    };
    let read = || {
        Request::post(format!("/hosts/{host}/world-checkpoint/entries"))
            .body(Body::from(entries.encode().unwrap()))
            .unwrap()
    };
    let (a, b) = tokio::join!(app.clone().oneshot(prefetch()), app.clone().oneshot(read()));
    assert_eq!(a.unwrap().status(), StatusCode::OK);
    let response = b.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    entries
        .receive(&mut body.as_ref(), &revision.manifest, |_, raw| {
            assert_eq!(raw, b"init");
            Ok(())
        })
        .unwrap();
    assert_eq!(state.worlds.latest(host).unwrap().id, revision.id);

    state.worlds.forget(host);
    let object = revision.sizes.keys().next().unwrap();
    std::fs::write(
        root.join("objects").join(storage::name(*object)),
        b"damaged",
    )
    .unwrap();
    state.recover_checkpoints().await.unwrap();
    assert!(state.worlds.latest(host).is_none());
    for req in [prefetch(), read()] {
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(state.worlds.latest(host).is_none());
    }
    assert_eq!(
        state.repo.receipt(host).await.unwrap().version().unwrap(),
        revision.id
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn cold_offline_world_supports_registration_takeover_and_deletion(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let app = authed_router(state.clone());
    let base = test_version(&app, host).await;
    let ticket = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(host));
    state.worlds.forget(host);
    let registration = call(
        &app,
        "POST",
        format!("/gateway/hosts/{host}/registration"),
        Some(serde_json::json!({"ticket":ticket, "base":base})),
    )
    .await;
    assert_eq!(registration["data"]["allowed"], true);
    assert!(state.worlds.latest(host).is_some());
    state.registering.lock().unwrap().clear();
    state.worlds.forget(host);
    let claim = call(
        &app,
        "POST",
        format!("/hosts/{host}/takeover"),
        Some(serde_json::json!({"candidateId": Uuid::now_v7()})),
    )
    .await;
    assert_eq!(claim["data"]["outcome"], "Pending");
    assert!(state.worlds.latest(host).is_some());

    let idle = room_with_creator(&state, TEST_PLAYER).await;
    state.worlds.forget(idle);
    let response = call(&app, "DELETE", format!("/hosts/{idle}"), None).await;
    assert_eq!(response["code"], 0);
    assert!(state.worlds.latest(idle).is_none());
    assert!(state.repo.get(idle).await.unwrap().is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn partial_entries_request_does_not_block_host_publication(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let id = room_with_creator(&state, TEST_PLAYER).await;
    let app = authed_router(state.clone());
    let revision = state.worlds.latest(id).unwrap();
    let entries = crate::v3::Entries {
        target: revision.id,
        indices: vec![0],
    };
    let bytes = entries.encode().unwrap();
    let (mut client, server) = tokio::io::duplex(128);
    let first_frame = Arc::new(tokio::sync::Notify::new());
    let signal = first_frame.clone();
    let body = Body::from_stream(ReaderStream::new(server)).map_frame(move |frame| {
        signal.notify_one();
        frame
    });
    let request = Request::builder()
        .method("POST")
        .uri(format!("/hosts/{id}/world-checkpoint/entries"))
        .body(Body::new(body))
        .unwrap();
    let response = tokio::spawn(app.oneshot(request));
    client.write_all(&bytes[..1]).await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), first_frame.notified())
        .await
        .unwrap();
    // Publication and gateway reconciliation must both be possible while
    // the guest is still sending the rest of the request.
    drop(
        tokio::time::timeout(Duration::from_secs(1), state.host_gate(id))
            .await
            .expect("waiting for a request body held the host gate"),
    );
    assert!(state.gateway_sync_gate.try_write().is_ok());
    client.write_all(&bytes[1..]).await.unwrap();
    client.shutdown().await.unwrap();
    let reply = response.await.unwrap().unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let data = reply.into_body().collect().await.unwrap().to_bytes();
    entries
        .receive(&mut data.as_ref(), &revision.manifest, |_, raw| {
            assert_eq!(raw, b"init");
            Ok(())
        })
        .unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn publish_retry_recover_and_reject_stale_session(pool: sqlx::PgPool) {
    use crate::v3::*;
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let app = authed_router(state.clone());
    let bytes = initial("v3", TEST_PLAYER);
    let create = || {
        Request::builder()
            .method("POST")
            .uri("/hosts")
            .body(Body::from(bytes.clone()))
            .unwrap()
    };
    let mut results = vec![];
    for _ in 0..2 {
        let reply = app.clone().oneshot(create()).await.unwrap();
        let body = reply.into_body().collect().await.unwrap().to_bytes();
        results.push(serde_json::from_slice::<serde_json::Value>(&body).unwrap());
    }
    assert_eq!(results[0], results[1]);
    let Envelope::Initial { mut meta, manifest } =
        Envelope::read_header(&mut bytes.as_slice(), StreamType::Initial).unwrap()
    else {
        unreachable!()
    };
    let mut metadata: serde_json::Value = serde_json::from_slice(&meta).unwrap();
    metadata["name"] = "changed".into();
    meta = serde_json::to_vec(&metadata).unwrap();
    let mut conflict = Vec::new();
    Envelope::Initial { meta, manifest }
        .encode(&mut conflict, None, |_| Ok(b"init".to_vec()))
        .unwrap();
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/hosts")
                .body(Body::from(conflict))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let id: Uuid = serde_json::from_value(results[0]["data"]["id"].clone()).unwrap();
    let base = state.worlds.latest(id).unwrap();
    let session = host_online(&state, id).await;
    let ask = |mode, cache| {
        Request::builder()
            .method("POST")
            .uri(format!("/hosts/{id}/world-checkpoint/sync"))
            .body(Body::from(
                SyncRequest {
                    mode,
                    cache,
                    candidate: Uuid::now_v7(),
                }
                .encode()
                .unwrap(),
            ))
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(ask(Mode::Takeover, Cache::Empty))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let mut ahead = base.id;
    ahead.sequence += 1;
    assert_eq!(
        app.clone()
            .oneshot(ask(Mode::Prefetch, Cache::Ready(ahead)))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    // Keep the response open across a publication and consume it only afterwards.
    let reader = app
        .clone()
        .oneshot(ask(Mode::Prefetch, Cache::Empty))
        .await
        .unwrap();
    assert_eq!(reader.status(), StatusCode::OK);
    let build = |m: &Manifest, content: &[u8]| {
        let mut records = Records::default();
        records
            .files
            .insert("level.dat".into(), File::Raw(Object::of(content).unwrap()));
        let target = Manifest {
            host: id,
            cycle: Uuid::now_v7(),
            sequence: m.sequence + 1,
            records: records.clone(),
        };
        let delta = Delta {
            host: id,
            base: m.version().unwrap(),
            target: target.version().unwrap(),
            records,
        };
        let mut body = vec![];
        let mods =
            serde_json::to_vec(&crate::mods::tests::fingerprint(&[("updated", "b")])).unwrap();
        let sha = Envelope::Upload(
            Upload {
                session,
                player: TEST_PLAYER,
                captured_at: 12,
                mods,
            },
            delta,
        )
        .encode(&mut body, Some(m), |_| Ok(content.to_vec()))
        .unwrap();
        (body, hex::encode(sha), target)
    };
    let (body, sha, target) = build(&base.manifest, b"next");
    let upload = |sid: Uuid| {
        Request::builder()
            .method("POST")
            .uri(format!("/hosts/{id}/world-checkpoint/upload"))
            .header("X-DM-Session", sid.to_string())
            .header("X-DM-Upload-Sha1", &sha)
            .body(Body::from(body.clone()))
            .unwrap()
    };
    let root = state.store.host_root(id);
    let dir = root.join("journal");
    let pool = storage::ObjectStore::open(&root).unwrap();
    let k = Key(Kind::Raw, Object::of(b"next").unwrap());
    let collision = pool.0.join(storage::name(k));
    std::fs::write(&collision, b"bad!").unwrap();
    let res = app.clone().oneshot(upload(session)).await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert!(!dir.join("2.bin").exists());
    std::fs::remove_file(collision).unwrap();
    for _ in 0..2 {
        let res = app.clone().oneshot(upload(session)).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            state.repo.receipt(id).await.unwrap().version().unwrap(),
            target.version().unwrap()
        );
    }
    assert!(
        state
            .repo
            .mods(id)
            .await
            .unwrap()
            .unwrap()
            .fingerprint
            .registries
            .namespaces
            .contains_key("updated")
    );
    let data = reader.into_body().collect().await.unwrap().to_bytes();
    let mut wire = data.as_ref();
    assert!(matches!(Reply::read(&mut wire).unwrap(),(Reply::World(id),_) if id==base.id));
    assert_eq!(
        read_world(wire, base.id, |_, raw| {
            assert_eq!(raw, b"init");
            Ok(())
        })
        .unwrap(),
        base.manifest
    );
    let (raw, hash, latest) = build(&target, b"after restart");
    // Crash immediately after journal publication. No DB mutation yet.
    let simulate = || {
        std::fs::write(dir.join("3.sha1"), &hash).unwrap();
        std::fs::write(dir.join("3.bin"), &raw).unwrap();
    };
    simulate();
    state.worlds.forget(id);
    state.recover_checkpoints().await.unwrap();
    assert_eq!(
        state.repo.receipt(id).await.unwrap().version().unwrap(),
        latest.version().unwrap()
    );
    // Crash after DB commit but before cleanup must not replay the same delta twice.
    simulate();
    state.worlds.forget(id);
    state.recover_checkpoints().await.unwrap();
    assert!(!dir.join("3.bin").exists());
    assert_eq!(state.worlds.latest(id).unwrap().manifest, latest);
    let replacement = host_online(&state, id).await;
    assert_eq!(
        app.clone().oneshot(upload(session)).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_ne!(
        app.clone()
            .oneshot(upload(replacement))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    state.presence.offline(GW, id, replacement).await.unwrap();
    let ticket = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(id));
    let res = call(
        &app,
        "POST",
        format!("/gateway/hosts/{id}/registration"),
        Some(serde_json::json!({"ticket":ticket,"base":results[0]["data"]["version"]})),
    )
    .await;
    assert_eq!(res["data"]["refusal"], "versionOutdated");
}

async fn wait_for_blocked_host_read(pool: &sqlx::PgPool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_locks WHERE relation = 'host'::regclass AND NOT granted)"
        ).fetch_one(pool).await.unwrap() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn concurrent_offline_queries_and_takeover_share_the_host_gate(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool.clone()).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let guest = Uuid::now_v7();
    state.repo.test_invite(host, guest).await;
    let candidate = Uuid::now_v7();
    let start = Instant::now() - Duration::from_secs(10);
    state
        .takeovers
        .claim(host, candidate, TEST_PLAYER, 0, None, start);
    let ClaimOutcome::Granted { claim_id, .. } =
        state
            .takeovers
            .claim(host, candidate, TEST_PLAYER, 0, None, Instant::now())
    else {
        panic!("expected an active claim");
    };
    let app = authed_router(state.clone());
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE host IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let first = tokio::spawn(
        app.clone().oneshot(
            Request::get(format!("/hosts/{host}"))
                .body(Body::empty())
                .unwrap(),
        ),
    );
    wait_for_blocked_host_read(&pool).await;
    // Access checks now read host.is_public before taking the upload permit.
    // The host gate must already exclude concurrent changes at this point.
    assert!(
        tokio::time::timeout(Duration::from_millis(100), state.host_gate(host))
            .await
            .is_err()
    );
    let second = tokio::spawn(
        app.clone().oneshot(
            Request::get(format!("/hosts/{host}"))
                .header(
                    header::AUTHORIZATION,
                    format!(
                        "Bearer {}",
                        valid_ticket(tickets::AUDIENCE_API, guest, None)
                    ),
                )
                .body(Body::empty())
                .unwrap(),
        ),
    );
    let mut claim = tokio::spawn(
        app.oneshot(
            Request::post(format!("/hosts/{host}/takeover"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({"candidateId": candidate}).to_string(),
                ))
                .unwrap(),
        ),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), &mut claim)
            .await
            .is_err()
    );
    lock.rollback().await.unwrap();
    for query in [first, second] {
        let response = query.await.unwrap().unwrap();
        let data: serde_json::Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        assert_eq!(data["data"]["state"], "Offline");
        assert_eq!(data["data"]["takeover"], "Claimed");
    }
    let response = claim.await.unwrap().unwrap();
    let data: serde_json::Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(data["data"]["outcome"], "Granted");
    assert_eq!(data["data"]["claimId"], claim_id.to_string());

    // An in-flight upload must still prevent an offline recovery.
    let _upload = state.host_upload_slot(host).try_acquire_owned().unwrap();
    let detail = player_call(
        &authed_router(state.clone()),
        "GET",
        &format!("/hosts/{host}"),
        &valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None),
    )
    .await;
    assert_eq!(detail["data"]["state"], "Unavailable");
}

async fn blocked_checkpoint_status(
    state: &AppState,
    pool: &sqlx::PgPool,
    host: Uuid,
    session: Uuid,
) -> tokio::task::JoinHandle<Result<HttpResponse, std::convert::Infallible>> {
    let request = Request::get(format!("/hosts/{host}/world-checkpoint/status"))
        .header("X-DM-Session", session.to_string())
        .body(Body::empty())
        .unwrap();
    let status = tokio::spawn(authed_router(state.clone()).oneshot(request));
    wait_for_blocked_host_read(pool).await;
    status
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn replaced_session_cannot_read_the_new_hosts_receipt(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool.clone()).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let old = host_online(&state, host).await;
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE host IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let status = blocked_checkpoint_status(&state, &pool, host, old).await;
    let replacement = host_online(&state, host).await;
    let checksum = hex::encode(Sha1::digest(b"replacement"));
    sqlx::query("UPDATE host SET upload_session_id = $1, upload_sha1 = $2 WHERE id = $3")
        .bind(replacement)
        .bind(&checksum)
        .bind(host)
        .execute(&mut *lock)
        .await
        .unwrap();
    lock.commit().await.unwrap();
    let response = status.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["reason"], "SessionUnavailable");
    assert!(payload.get("data").is_none());

    let current = host_online(&state, host).await;
    let request = Request::get(format!("/hosts/{host}/world-checkpoint/status"))
        .header("X-DM-Session", current.to_string())
        .body(Body::empty())
        .unwrap();
    let response = authed_router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["data"]["uploadSha1"], checksum);
    assert_eq!(payload["data"]["uploadDictionary"], true);
    assert!(payload["data"]["version"].is_object());
    assert!(payload["data"].get("sessionId").is_none());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn cancelled_status_request_keeps_recovery_exclusive(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool.clone()).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let session = host_online(&state, host).await;
    let latest = state.worlds.latest(host).unwrap().id;
    state.worlds.forget(host);
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE host IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let status = blocked_checkpoint_status(&state, &pool, host, session).await;
    status.abort();
    assert!(status.await.unwrap_err().is_cancelled());
    assert!(state.host_upload_slot(host).try_acquire_owned().is_err());
    lock.rollback().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), state.drain_uploads())
        .await
        .unwrap();
    assert_eq!(state.worlds.latest(host).unwrap().id, latest);
    assert!(state.host_upload_slot(host).try_acquire_owned().is_ok());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn lost_registration_reply_is_retryable_until_lease_expires(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let app = authed_router(state.clone());
    let ticket = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(host));
    let base = test_version(&app, host).await;
    let retry = || {
        let req = Request::post(format!("/gateway/hosts/{host}/registration"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({"ticket": ticket, "base": base}).to_string(),
            ))
            .unwrap();
        app.clone().oneshot(req)
    };
    assert_eq!(retry().await.unwrap().status(), StatusCode::OK);
    let sync = Request::put("/gateway/sessions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(r#"{"sessions":[]}"#))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(sync).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(state.registration_pending(host));
    assert_eq!(
        retry().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    state.registering.lock().unwrap().get_mut(&host).unwrap().0 -= Duration::from_secs(30);
    assert_eq!(retry().await.unwrap().status(), StatusCode::OK);
    assert!(state.registration_pending(host));
    assert_eq!(
        retry().await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn gateway_sync_publishes_valid_sessions_and_identifies_rejections(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let valid = room_with_creator(&state, TEST_PLAYER).await;
    let revoked = room_with_creator(&state, TEST_PLAYER).await;
    let former = Uuid::now_v7();
    state.repo.test_invite(revoked, former).await;
    state.repo.set_last_host(revoked, former).await.unwrap();
    assert!(state.repo.remove_member(revoked, former).await.unwrap());
    let missing = Uuid::now_v7();
    let good_id = Uuid::now_v7();
    let revoked_id = Uuid::now_v7();
    let missing_id = Uuid::now_v7();
    assert!(state.presence.heartbeat(GW, None).await.unwrap());
    let app = authed_router(state.clone());
    let req = Request::put("/gateway/sessions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({"sessions": [
                {"hostId": valid, "sessionId": good_id, "gamePort": 25501},
                {"hostId": missing, "sessionId": missing_id, "gamePort": 25502},
                {"hostId": revoked, "sessionId": revoked_id, "gamePort": 25503}
            ]})
            .to_string(),
        ))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: serde_json::Value =
        serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body["data"]["rejected"],
        serde_json::json!([
            {"hostId": missing, "sessionId": missing_id, "reason": "HostNotFound"},
            {"hostId": revoked, "sessionId": revoked_id, "reason": "NotMember"}
        ])
    );
    assert!(state.presence.has_active_session(valid, good_id).await);
    assert!(matches!(
        state.presence.state_for(revoked).await.0,
        crate::model::PresenceState::Offline
    ));
    assert!(matches!(
        state.presence.state_for(missing).await.0,
        crate::model::PresenceState::Offline
    ));
    assert!(!state.presence.heartbeat(GW, None).await.unwrap());
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn gateway_sync_storage_failure_preserves_existing_sessions(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool.clone()).await;
    gateway_ready(&state).await;
    let host = room_with_creator(&state, TEST_PLAYER).await;
    let previous = host_online(&state, host).await;
    let pending = Uuid::now_v7();
    state
        .registering
        .lock()
        .unwrap()
        .insert(pending, (Instant::now(), Uuid::now_v7()));
    pool.close().await;
    let request = Request::put("/gateway/sessions")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({"sessions": [
                {"hostId": host, "sessionId": Uuid::now_v7(), "gamePort": 25501}
            ]})
            .to_string(),
        ))
        .unwrap();
    let res = authed_router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(state.presence.has_active_session(host, previous).await);
    assert!(state.registration_pending(pending));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn gateway_restart_clears_orphaned_registering_and_fences_stale_instance(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let owner = TEST_PLAYER;
    let room = room_with_creator(&state, owner).await;
    let app = authed_router(state.clone());
    let owner_tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, owner, Some(room));
    let g1 = Uuid::now_v7();
    let g2 = Uuid::now_v7();

    let gw_call = |inst: Uuid, method: &str, uri: String, body: Option<serde_json::Value>| {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(GATEWAY_INSTANCE_HEADER, inst.to_string());
        if body.is_some() {
            b = b.header(header::CONTENT_TYPE, "application/json");
        }
        let req = b
            .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
            .unwrap();
        let app = app.clone();
        async move {
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            )
        }
    };

    // G1 boots and syncs.
    let (st, hb1) = gw_call(g1, "POST", "/gateway/heartbeat".into(), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hb1["data"]["syncRequired"], true);
    let (st, _) = gw_call(
        g1,
        "PUT",
        "/gateway/sessions".into(),
        Some(serde_json::json!({"sessions": []})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // G1 approves registration (sets registering[room] owned by G1), then dies BEFORE PUT online!
    let base = test_version(&app, room).await;
    let (st, reg1) = gw_call(
        g1,
        "POST",
        format!("/gateway/hosts/{room}/registration"),
        Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reg1["data"]["allowed"], true);
    assert!(state.registration_pending(room));

    let (st, observed) = gw_call(g2, "POST", "/gateway/heartbeat".into(), None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(observed, g1.to_string());
    assert!(state.registration_pending(room));
    let confirm = Request::builder()
        .method("POST")
        .uri("/gateway/heartbeat")
        .header(GATEWAY_INSTANCE_HEADER, g2.to_string())
        .header("x-dm-previous-instance", observed.as_str().unwrap())
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(confirm).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    // During reconciliation the old session must not cause a terminal refusal.
    let (st, _) = gw_call(
        g2,
        "POST",
        format!("/gateway/hosts/{room}/registration"),
        Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

    // G2 sends empty snapshot -> orphaned G1 registering entry is IMMEDIATELY cleared!
    let (st, _) = gw_call(
        g2,
        "PUT",
        "/gateway/sessions".into(),
        Some(serde_json::json!({"sessions": []})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!state.registration_pending(room));

    // Late PUT online / PUT sessions / registration from retired G1 are rejected!
    let (st, late_on) = gw_call(
        g1,
        "PUT",
        format!("/gateway/hosts/{room}"),
        Some(serde_json::json!({"sessionId": Uuid::now_v7(), "gamePort": 1})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(late_on["code"], -1);
    let (st, _) = gw_call(
        g1,
        "POST",
        format!("/gateway/hosts/{room}/registration"),
        Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

    // Busy upload slot returns 503 (retryable MASTER_UNAVAILABLE), NOT permanent refusal="claim"!
    let upload_guard = state.host_upload_slot(room).try_acquire_owned().unwrap();
    let (st, _) = gw_call(
        g2,
        "POST",
        format!("/gateway/hosts/{room}/registration"),
        Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    drop(upload_guard);

    // Once upload slot is free, owner registration on G2 succeeds immediately!
    let (st, reg2) = gw_call(
        g2,
        "POST",
        format!("/gateway/hosts/{room}/registration"),
        Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(reg2["data"]["allowed"], true);
    let session = Uuid::now_v7();
    let (_, online) = gw_call(
        g2,
        "PUT",
        format!("/gateway/hosts/{room}"),
        Some(serde_json::json!({"sessionId":session,"gamePort":1})),
    )
    .await;
    assert_eq!(online["code"], 0);
    assert!(state.presence.leaving(room, session).await);
    let (st, _) = gw_call(
        g2,
        "POST",
        format!("/gateway/hosts/{room}/registration"),
        Some(serde_json::json!({"ticket":owner_tunnel,"base":base})),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
}

mod modpacks_v2;
mod public_hosts;
mod sync_chunks;
