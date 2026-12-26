//! Run with bash plans/dm/tools/p1-legacy.sh from WSL. The client wire types
//! are loaded from d64ef6c6 and the server uses the current shared crate.
#[allow(dead_code)]
mod legacy {
    mod binary;
    mod manifest;
    mod stream;
    mod sync;
    pub use manifest::*;
    pub use stream::*;
    pub use sync::*;
}

use super::{GW, TEST_GATEWAY_TOKEN, TEST_PLAYER, auth_state, test_pack_id, valid_ticket};
use crate::tickets::{AUDIENCE_API, AUDIENCE_TUNNEL};
use legacy::{
    Cache, Delta, Entries, Envelope, File, Manifest, Mode, Object, Records, Reply, SyncRequest,
    Upload, Version,
};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

fn version(v: Version) -> Value {
    json!({"sequence": v.sequence, "cycleId": v.cycle, "manifestSha1": hex::encode(v.digest)})
}

fn records(payload: &[u8]) -> Records {
    let mut records = Records::default();
    records
        .files
        .insert("level.dat".into(), File::Raw(Object::of(payload).unwrap()));
    records
}

fn create(fingerprint: &Value) -> Vec<u8> {
    let meta = json!({
        "name": "legacy", "hostPlayerId": TEST_PLAYER, "createRequestId": Uuid::now_v7(),
        "modpackId": test_pack_id(), "packVer": "1.0", "capturedAtMs": 123,
        "modFingerprint": fingerprint
    });
    let manifest = Manifest {
        host: Uuid::nil(),
        sequence: 1,
        cycle: Uuid::now_v7(),
        records: records(b"initial"),
    };
    let mut body = Vec::new();
    Envelope::Initial {
        meta: serde_json::to_vec(&meta).unwrap(),
        manifest,
    }
    .encode(&mut body, None, |_| Ok(b"initial".to_vec()))
    .unwrap();
    assert!(body.starts_with(b"DMIN"));
    body
}

fn upload(
    base: &Manifest,
    session: Uuid,
    player: Uuid,
    payload: &[u8],
    fingerprint: &Value,
) -> (Manifest, Vec<u8>, String) {
    let target = Manifest {
        host: base.host,
        sequence: base.sequence + 1,
        cycle: Uuid::now_v7(),
        records: records(payload),
    };
    let delta = Delta {
        host: base.host,
        base: base.version().unwrap(),
        target: target.version().unwrap(),
        records: target.records.clone(),
    };
    let header = Upload {
        session,
        player,
        captured_at: 234,
        mods: serde_json::to_vec(fingerprint).unwrap(),
    };
    let mut body = Vec::new();
    let sha = Envelope::Upload(header, delta)
        .encode(&mut body, Some(base), |_| Ok(payload.to_vec()))
        .unwrap();
    assert!(body.starts_with(b"DMUP"));
    (target, body, hex::encode(sha))
}

async fn data(request: RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["code"], 0, "{body}");
    body["data"].clone()
}

fn api(request: RequestBuilder, player: Uuid) -> RequestBuilder {
    request.bearer_auth(valid_ticket(AUDIENCE_API, player, None))
}

fn gateway(request: RequestBuilder) -> RequestBuilder {
    request
        .bearer_auth(TEST_GATEWAY_TOKEN)
        .header("x-dm-gateway-instance", GW.to_string())
}

async fn register(
    client: &Client,
    url: &str,
    host: Uuid,
    player: Uuid,
    claim: Option<Uuid>,
    base: Version,
) -> Value {
    let request = gateway(client.post(format!("{url}/gateway/hosts/{host}/registration")));
    data(request.json(&json!({
        "ticket": valid_ticket(AUDIENCE_TUNNEL, player, Some(host)),
        "claimId": claim,
        "base": version(base)
    })))
    .await
}

async fn sync(client: &Client, url: &str, player: Uuid, request: SyncRequest) -> Vec<u8> {
    api(client.post(format!("{url}/sync")), player)
        .body(request.encode().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .to_vec()
}

async fn download(
    client: &Client,
    url: &str,
    player: Uuid,
    mode: Mode,
    candidate: Uuid,
    payload: &[u8],
) -> Manifest {
    let bytes = sync(
        client,
        url,
        player,
        SyncRequest {
            mode,
            cache: Cache::Empty,
            candidate,
        },
    )
    .await;
    let mut reader = bytes.as_slice();
    let (Reply::World(target), _) = Reply::read(&mut reader).unwrap() else {
        panic!("expected DMWD")
    };
    let mut received = 0;
    let manifest = legacy::read_world(reader, target, |_, raw| {
        assert_eq!(raw, payload);
        received += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(received, 1);
    manifest
}

async fn publish(
    client: &Client,
    url: &str,
    base: &Manifest,
    session: Uuid,
    player: Uuid,
    payload: &[u8],
    fingerprint: &Value,
) -> Manifest {
    let (target, body, sha) = upload(base, session, player, payload, fingerprint);
    let send = || {
        client
            .post(format!("{url}/upload"))
            .header("X-DM-Session", session.to_string())
            .header("X-DM-Upload-Sha1", &sha)
            .body(body.clone())
    };
    let expected = version(target.version().unwrap());
    assert_eq!(data(send()).await, expected);
    let status = data(
        client
            .get(format!("{url}/status"))
            .header("X-DM-Session", session.to_string()),
    )
    .await;
    assert_eq!(status, json!({"version": expected, "uploadSha1": sha}));
    assert_eq!(data(send()).await, expected);
    target
}

#[sqlx::test(migrations = false)]
async fn old_wire_against_current_master(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let visitor = Uuid::now_v7();
    state.repo.test_account(visitor).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = crate::http::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    data(gateway(client.post(format!("{url}/gateway/heartbeat")))).await;
    data(gateway(client.put(format!("{url}/gateway/sessions"))).json(&json!({"sessions": []})))
        .await;

    let fingerprint = json!(crate::mods::tests::fingerprint(&[("minecraft", "a")]));
    let body = create(&fingerprint);
    let create = || api(client.post(format!("{url}/hosts")), TEST_PLAYER).body(body.clone());
    let created = data(create()).await;
    assert_eq!(data(create()).await, created);
    let host: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let checkpoint = format!("{url}/hosts/{host}/world-checkpoint");
    let gateway_host = format!("{url}/gateway/hosts/{host}");
    data(
        api(
            client.post(format!("{url}/hosts/{host}/members")),
            TEST_PLAYER,
        )
        .json(&json!({"qq": "10001"})),
    )
    .await;
    let candidate = Uuid::now_v7();
    let base = download(
        &client,
        &checkpoint,
        visitor,
        Mode::Prefetch,
        candidate,
        b"initial",
    )
    .await;
    assert_eq!(base.host, host);
    assert_eq!(created["version"], version(base.version().unwrap()));
    println!("PASS DMIN creation and replay, membership, DMWD prefetch");

    assert_eq!(
        register(
            &client,
            &url,
            host,
            TEST_PLAYER,
            None,
            base.version().unwrap()
        )
        .await["allowed"],
        true
    );
    let session = Uuid::now_v7();
    data(
        gateway(client.put(&gateway_host)).json(&json!({"sessionId": session, "gamePort": 25565})),
    )
    .await;
    let target = publish(
        &client,
        &checkpoint,
        &base,
        session,
        TEST_PLAYER,
        b"second",
        &fingerprint,
    )
    .await;

    let bytes = sync(
        &client,
        &checkpoint,
        visitor,
        SyncRequest {
            mode: Mode::Prefetch,
            cache: Cache::Repair,
            candidate,
        },
    )
    .await;
    let mut reader = bytes.as_slice();
    let (Reply::Manifest(v), _) = Reply::read(&mut reader).unwrap() else {
        panic!("expected manifest")
    };
    let manifest = legacy::read_manifest_body(&mut reader, v).unwrap();
    assert_eq!(manifest, base);
    let entries = Entries {
        target: v,
        indices: vec![0],
    };
    let bytes = api(client.post(format!("{checkpoint}/entries")), visitor)
        .body(entries.encode().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let mut received = 0;
    entries
        .receive(&mut bytes.as_ref(), &manifest, |_, raw| {
            assert_eq!(raw, b"initial");
            received += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(received, 1);
    println!("PASS DMUP, receipt query and replay, manifest repair and entries");

    let claim_url = format!("{url}/hosts/{host}/takeover");
    let claim = || {
        api(client.post(&claim_url), visitor).json(&json!({
            "candidateId": candidate, "completed": version(base.version().unwrap())
        }))
    };
    let online = claim().send().await.unwrap();
    assert_eq!(online.status(), StatusCode::OK);
    let online: Value = online.json().await.unwrap();
    assert_eq!(online["code"], -1);
    assert_eq!(online["data"]["reason"], "HostOnline");
    data(gateway(client.delete(&gateway_host)).json(&json!({"sessionId": session}))).await;
    data(api(client.put(format!("{url}/hosts/{host}/candidates/{candidate}")), visitor).json(&json!({
        "startupMs": 40000, "registryFingerprint": fingerprint["registries"]["overall"],
        "maxMemoryBytes": 8u64 << 30, "cpuCores": 8, "rttMs": 30, "downloadBps": 5000000, "uploadBps": 1000000
    }))).await;
    let pending = data(claim()).await;
    assert_eq!(pending["outcome"], "Pending");
    tokio::time::sleep(Duration::from_millis(
        pending["retryAfterMs"].as_u64().unwrap() + 50,
    ))
    .await;
    let granted = data(claim()).await;
    assert_eq!(granted["outcome"], "Granted");
    let claim_id: Uuid = serde_json::from_value(granted["claimId"].clone()).unwrap();
    let latest = download(
        &client,
        &checkpoint,
        visitor,
        Mode::Takeover,
        candidate,
        b"second",
    )
    .await;
    assert_eq!(latest, target);
    assert_eq!(
        register(
            &client,
            &url,
            host,
            visitor,
            Some(claim_id),
            base.version().unwrap()
        )
        .await["refusal"],
        "versionOutdated"
    );
    assert_eq!(
        register(
            &client,
            &url,
            host,
            visitor,
            Some(claim_id),
            latest.version().unwrap()
        )
        .await["allowed"],
        true
    );
    let replacement = Uuid::now_v7();
    data(
        gateway(client.put(&gateway_host))
            .json(&json!({"sessionId": replacement, "gamePort": 25566})),
    )
    .await;
    let stale = client
        .get(format!("{checkpoint}/status"))
        .header("X-DM-Session", session.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["reason"],
        "SessionUnavailable"
    );
    let final_target = publish(
        &client,
        &checkpoint,
        &latest,
        replacement,
        visitor,
        b"third",
        &fingerprint,
    )
    .await;
    assert_eq!(final_target.sequence, 3);
    data(gateway(client.delete(&gateway_host)).json(&json!({"sessionId": replacement}))).await;
    assert_eq!(
        register(
            &client,
            &url,
            host,
            TEST_PLAYER,
            None,
            final_target.version().unwrap()
        )
        .await["refusal"],
        "notOwner"
    );
    println!(
        "PASS election, takeover DMWD, stale base/session fencing, replacement upload and receipt"
    );
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
