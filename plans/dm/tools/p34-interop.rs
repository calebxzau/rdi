//! Run with bash plans/dm/tools/p34-interop.sh. The client runs on a blocking
//! worker and talks over loopback HTTP to the actual Axum router. The gateway
//! sends only the registration and presence requests needed by this test.
use super::{GW, TEST_GATEWAY_TOKEN, TEST_PLAYER, auth_state, test_pack_id, valid_ticket};
use crate::{
    http::AppState,
    tickets::{AUDIENCE_API, AUDIENCE_TUNNEL},
    v3::storage,
};
use anyhow::{Context, Result, bail, ensure};
use rdi_dm::{
    client::{
        ObjectSource,
        builder::{Input, Sealed},
        cache::{CachePaths, SessionState, WorldPool},
        create::Creation,
        layout::WorldLayout,
        remote::{self, Session},
        session::{self, Choice},
        staging::Capture,
        submit::{self, Reconciled},
        takeover::{self, Candidate, Decision},
        transfer,
    },
    wire::{Entries, Key, Kind, Manifest, Mode, Object, Reply, Upload, Version},
};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{
    fs::{self, File, FileTimes},
    io::Cursor,
    path::Path,
    time::{Duration, Instant, SystemTime},
};
use tokio::runtime::Handle;
use uuid::Uuid;

struct Http {
    client: Client,
    origin: String,
    account: Uuid,
    replies: Vec<Reply>,
    entries: Vec<Vec<u32>>,
    lose_upload_reply: bool,
    uploads: usize,
}

impl Http {
    fn new(origin: String, account: Uuid) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(15))
                .build()?,
            origin,
            account,
            replies: Vec::new(),
            entries: Vec::new(),
            lose_upload_reply: false,
            uploads: 0,
        })
    }

    fn request(&self, method: &str, path: &str) -> RequestBuilder {
        self.client
            .request(method.parse().unwrap(), format!("{}{path}", self.origin))
    }

    fn api(&self, request: RequestBuilder) -> RequestBuilder {
        request.bearer_auth(valid_ticket(AUDIENCE_API, self.account, None))
    }

    fn gateway(&self, request: RequestBuilder) -> RequestBuilder {
        request
            .bearer_auth(TEST_GATEWAY_TOKEN)
            .header("x-dm-gateway-instance", GW.to_string())
    }

    fn json(&self, request: RequestBuilder) -> Result<Value> {
        let reply = Handle::current().block_on(async {
            request
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await
        })?;
        ensure!(reply["code"] == 0, "HTTP error: {reply}");
        Ok(reply["data"].clone())
    }

    fn register(&self, host: Uuid, base: Version, claim: Option<Uuid>) -> Result<Session> {
        let path = format!("/gateway/hosts/{host}");
        let reply = self.json(
            self.gateway(self.request("POST", &format!("{path}/registration")))
                .json(&json!({
                    "claimId": claim,
                    "ticket": valid_ticket(AUDIENCE_TUNNEL, self.account, Some(host)),
                    "base": base,
                })),
        )?;
        ensure!(reply["allowed"] == true, "registration rejected: {reply}");
        let session = Uuid::now_v7();
        self.json(
            self.gateway(self.request("PUT", &path))
                .json(&json!({"sessionId":session,"gamePort":25565})),
        )?;
        Ok(Session {
            host,
            session,
            account: self.account,
        })
    }
}

impl remote::Transport for Http {
    fn send(
        &mut self,
        request: remote::Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<remote::Response, remote::Failure> {
        let send = || -> Result<remote::Response> {
            check()?;
            let method = match request.method {
                remote::Method::Get => "GET",
                remote::Method::Post => "POST",
                remote::Method::Put => "PUT",
                remote::Method::Delete => "DELETE",
            };
            let mut outgoing = self.request(method, &request.path).timeout(request.timeout);
            for (name, value) in request.headers() {
                outgoing = outgoing.header(name, value);
            }
            if let remote::Auth::Api(account) = request.auth {
                ensure!(account == self.account, "wrong account");
                outgoing = self.api(outgoing);
            }
            match request.body {
                remote::Body::Empty => {}
                remote::Body::Json(body) => outgoing = outgoing.json(body),
                remote::Body::Binary { stream, len } => {
                    let mut bytes = Vec::new();
                    stream.read_to_end(&mut bytes)?;
                    ensure!(bytes.len() as u64 == len, "truncated archive");
                    outgoing = outgoing.body(bytes);
                }
            }
            let response = Handle::current().block_on(outgoing.send())?;
            if request.path.ends_with("/upload") {
                self.uploads += 1;
                if std::mem::take(&mut self.lose_upload_reply) {
                    ensure!(response.status().is_success(), "lost-reply fixture failed");
                    bail!("simulated lost upload reply");
                }
            }
            let status = response.status().as_u16();
            let body = Handle::current().block_on(response.json())?;
            Ok(remote::Response {
                status,
                body,
                retry_after: None,
            })
        };
        send().map_err(remote::Failure::Unknown)
    }
}

impl transfer::Transport for Http {
    type Body = Cursor<Vec<u8>>;

    fn post(
        &mut self,
        host: Uuid,
        endpoint: transfer::Endpoint,
        data: &[u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Self::Body> {
        check()?;
        let outgoing = self
            .api(self.request("POST", &endpoint.path(host)))
            .header("Content-Type", "application/octet-stream")
            .body(data.to_vec());
        let reply = Handle::current().block_on(outgoing.send())?;
        let status = reply.status().as_u16();
        let body = Handle::current().block_on(reply.bytes())?;
        if status != 200 {
            let error: Value = serde_json::from_slice(&body)?;
            bail!(transfer::Failure::Rejected {
                status,
                reason: error["reason"].as_str().map(str::to_owned),
                retry_after: None,
            });
        }
        match endpoint {
            transfer::Endpoint::Sync => self.replies.push(Reply::read(&mut body.as_ref())?.0),
            transfer::Endpoint::Entries => self.entries.push(Entries::decode(data)?.indices),
        }
        Ok(Cursor::new(body.to_vec()))
    }
}

impl takeover::Transport for Http {
    fn send(
        &mut self,
        request: takeover::Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        check()?;
        let method = match request.method {
            takeover::Method::Get => "GET",
            takeover::Method::Post => "POST",
            takeover::Method::Put => "PUT",
            takeover::Method::Delete => "DELETE",
        };
        let mut outgoing = self.request(method, &request.path).timeout(request.timeout);
        if request.authenticated {
            outgoing = self.api(outgoing);
        }
        outgoing = match request.body {
            takeover::Body::Empty => outgoing,
            takeover::Body::Json(body) => outgoing.json(body),
            takeover::Body::Probe(length) => outgoing.body(sample_bytes(length)),
        };
        Ok(Handle::current()
            .block_on(async { outgoing.send().await?.error_for_status()?.json().await })?)
    }

    fn environment(&self) -> Option<String> {
        None
    }
}

fn sample_bytes(length: usize) -> Vec<u8> {
    let mut state = 0x1234_5678u32;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

fn capture(
    parent: &Path,
    base: Option<&Manifest>,
    input: Input<'_>,
    content: &[u8],
) -> Result<Sealed> {
    let operation = Uuid::now_v7();
    let mut capture = Capture::new(parent, operation, base)?;
    // Gzip of a minimal valid NBT root containing an empty Data compound.
    let level = hex::decode("1f8b08000000000002ffe36260e0626071492c4964600000d800506d0c000000")?;
    let unchanged = sample_bytes(128 * 1024);
    let mut entries = vec![json!({"type":"dir","path":"data"})];
    for (index, (path, ty, bytes)) in [
        ("level.dat", "nbt", level.as_slice()),
        ("data/static.bin", "raw", unchanged.as_slice()),
        ("data/mutable.bin", "raw", content),
    ]
    .into_iter()
    .enumerate()
    {
        let file = format!("{index}.bin");
        fs::write(capture.incoming().join(&file), bytes)?;
        entries.push(json!({"type":ty,"path":path,"file":file,"length":bytes.len(),"sha1":hex::encode(Sha1::digest(bytes))}));
    }
    let batch =
        serde_json::to_vec(&json!({"operationId":operation, "sequence":0, "entries":entries}))?;
    fs::write(capture.incoming().join("0.ready"), &batch)?;
    assert_eq!(capture.accept(&batch, || Ok(()))?, 0);
    let seal = serde_json::to_vec(&json!({
        "operationId":operation, "batchCount":1, "expectedBase":base.map(Manifest::version).transpose()?,
        "files":["level.dat","data","data/static.bin","data/mutable.bin"], "slots":[]
    }))?;
    capture.seal(&seal, input, || Ok(()))
}

fn create(http: &mut Http, game: &Path, fingerprint: &Value) -> Result<(WorldPool, Manifest)> {
    let meta = serde_json::to_vec(&json!({
        "name":"P34", "hostPlayerId":http.account, "createRequestId":Uuid::now_v7(),
        "modpackId":test_pack_id(), "packVer":"1.0", "capturedAtMs":1700000000000u64,
        "modFingerprint":fingerprint
    }))?;
    let sealed = capture(game, None, Input::Initial { meta }, b"first")?;
    let mut creation = Creation::stage(game, &http.origin, http.account, &sealed, || false)?;
    let mut body = creation.open_body()?;
    let len = body.metadata()?.len();
    let account = http.account;
    let receipt = remote::create(http, account, &mut body, len, &|| Ok(()))?;
    drop(body);
    creation.accept(receipt)?;
    let host = http.json(http.api(http.request("GET", &format!("/hosts/{}", receipt.host))))?;
    let authoritative: Version = serde_json::from_value(json!({
        "sequence":host["checkpointSequence"], "cycleId":host["checkpointCycleId"],
        "manifestSha1":host["checkpointManifestSha1"],
    }))?;
    let pool = WorldPool::open(creation.paths(game)?, || false)?;
    let manifest = creation.publish(
        &pool,
        authoritative,
        host["state"] == "Offline" && host["lastHostId"] == http.account.to_string(),
    )?;
    assert_eq!(manifest.version()?, receipt.version);
    assert_eq!(pool.current(true)?, Some(manifest.clone()));
    Ok((pool, manifest))
}

fn install(
    pool: &WorldPool,
    manifest: &Manifest,
    content: &[u8],
    refresh: impl FnMut() -> Result<Version>,
) -> Result<()> {
    let version = manifest.version()?;
    let recovery = session::inspect(pool, version)?;
    assert_eq!(recovery.choice(), Choice::Current);
    let world = recovery
        .confirm(pool, version, session::Decision::UseHost)?
        .install(WorldLayout::Anvil1211, refresh)?;
    assert_eq!(world, pool.paths().hosting().join("world"));
    assert_eq!(fs::read(world.join("data/mutable.bin"))?, content);
    assert_eq!(
        fs::read(world.join("data/static.bin"))?,
        sample_bytes(128 * 1024)
    );
    assert!(world.join("level.dat").is_file());
    assert_eq!(
        pool.read_session_meta()?
            .context("session metadata")?
            .last_confirmed,
        version
    );
    Ok(())
}

fn latest(http: &Http, host: Uuid) -> Result<Version> {
    let data = http.json(http.api(http.request("GET", &format!("/hosts/{host}"))))?;
    Ok(serde_json::from_value(json!({
        "sequence":data["checkpointSequence"], "cycleId":data["checkpointCycleId"],
        "manifestSha1":data["checkpointManifestSha1"],
    }))?)
}

fn checkpoint(
    http: &mut Http,
    pool: &WorldPool,
    session: Session,
    fingerprint: &Value,
    payload: &[u8],
    final_upload: bool,
) -> Result<Manifest> {
    let base = pool.current(true)?.context("missing base")?;
    let info = Upload {
        session: session.session,
        player: session.account,
        captured_at: 1700000100000,
        mods: serde_json::to_vec(fingerprint)?,
    };
    let packet = capture(
        pool.paths().dm(),
        Some(&base),
        Input::Upload {
            base: &base,
            source: pool.store(),
            info,
        },
        payload,
    )?;
    let target = packet.target().clone();
    submit::stage(pool, &packet, final_upload)?;
    let before = remote::status(http, session, &|| Ok(()))?;
    assert_eq!(before.version, base.version()?);
    let ready = submit::ready(pool, session, before.version)?;
    if final_upload {
        http.lose_upload_reply = true;
        let version = ready.finish_final(
            http,
            submit::FinalBudget::from_remaining(Duration::from_secs(20)),
        )?;
        assert_eq!(version, target.version()?);
    } else {
        let Reconciled::Upload(request) = ready.reconcile(before, false)? else {
            bail!("no pending upload")
        };
        let mut body = request.open_body()?;
        let len = body.metadata()?.len();
        let sha = request.sha1();
        let outcome = remote::upload(
            http,
            request.session(),
            &mut body,
            len,
            sha,
            request.target(),
            &|| Ok(()),
        );
        drop(body);
        let actual = remote::status(http, session, &|| Ok(()))?;
        assert!(matches!(outcome, Err(remote::Failure::Unknown(_))));
        drop(request);
        assert!(
            matches!(submit::ready(pool, session, before.version)?.reconcile(actual, false)?, Reconciled::Confirmed(version) if version == actual.version)
        );
    }
    let actual = remote::status(http, session, &|| Ok(()))?;
    assert_eq!(actual.version, target.version()?);
    assert_eq!(actual.upload_sha1, Some(packet.digest()));
    let meta = pool.read_session_meta()?.context("session metadata")?;
    assert_eq!(meta.last_confirmed, actual.version);
    assert!(meta.pending_upload.is_none());
    assert_eq!(
        meta.state,
        if final_upload {
            SessionState::Clean
        } else {
            SessionState::Hosting
        }
    );
    assert_eq!(pool.current(true)?, Some(target.clone()));
    Ok(target)
}

fn promote(state: &AppState, target: &Manifest) -> Result<()> {
    // Age the disposable anchor and reload its index. The real scheduler still
    // builds the patch, verifies the objects and publishes the new anchor.
    let host = target.host;
    let root = state.store.host_root(host);
    let latest = state.worlds.latest(host).context("missing revision")?;
    assert_eq!(latest.id, target.version()?);
    File::options()
        .write(true)
        .open(root.join("anchor.bin"))?
        .set_times(FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(181)))?;
    state.worlds.forget(host);
    state.worlds.publish(host, &root, latest)?;
    state.worlds.schedule(host, root.clone());
    let start = Instant::now();
    while state.worlds.with(host, |view| view.busy()) == Some(true) {
        ensure!(
            start.elapsed() < Duration::from_secs(10),
            "anchor publication timeout"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(storage::read_anchor(&root)?, target.version()?);
    Ok(())
}

fn exercise(state: AppState, origin: String, visitor: Uuid) -> Result<()> {
    let mut owner = Http::new(origin.clone(), TEST_PLAYER)?;
    owner.json(owner.gateway(owner.request("POST", "/gateway/heartbeat")))?;
    owner.json(
        owner
            .gateway(owner.request("PUT", "/gateway/sessions"))
            .json(&json!({"sessions":[]})),
    )?;
    let fingerprint = json!(crate::mods::tests::fingerprint(&[("minecraft", "a")]));
    let game = tempfile::tempdir()?;
    let (pool, first) = create(&mut owner, game.path(), &fingerprint)?;
    let host = first.host;
    owner.json(
        owner
            .api(owner.request("POST", &format!("/hosts/{host}/members")))
            .json(&json!({"qq":"10001"})),
    )?;
    install(&pool, &first, b"first", || latest(&owner, host))?;
    let registration = submit::registration_base(&pool, latest(&owner, host)?)?;
    let session = owner.register(host, registration, None)?;
    assert_eq!(
        remote::status(&mut owner, session, &|| Ok(()))?,
        remote::Receipt {
            version: first.version()?,
            upload_sha1: None
        }
    );
    println!("PASS Capture, DMIN, create receipt, fresh host query and offline materialization");

    let mut guest = Http::new(origin.clone(), visitor)?;
    let guest_game = tempfile::tempdir()?;
    let paths = CachePaths::new(guest_game.path(), &origin, visitor, host)?;
    let guest_pool = WorldPool::open(paths.clone(), || false)?;
    let candidate = Candidate::new(host, true)?;
    let cold = transfer::sync(&guest_pool, &mut guest, candidate.id(), Mode::Prefetch)?;
    assert_eq!(cold.manifest, first);
    assert!(cold.received_bytes > 0 && cold.cleanup_error.is_none());
    assert_eq!(guest.replies, [Reply::World(first.version()?)]);
    let warm = transfer::sync(&guest_pool, &mut guest, candidate.id(), Mode::Prefetch)?;
    assert_eq!(warm.manifest, first);
    assert_eq!(guest.replies.last(), Some(&Reply::Current));
    let missing = Key(Kind::Raw, Object::of(b"first")?);
    fs::remove_file(paths.root().join("objects").join(storage::name(missing)))?;
    let indices = guest_pool.missing(&first)?;
    assert_eq!(indices.len(), 1);
    let repaired = transfer::sync(&guest_pool, &mut guest, candidate.id(), Mode::Prefetch)?;
    assert_eq!(repaired.manifest, first);
    assert_eq!(
        guest.replies.last(),
        Some(&Reply::Manifest(first.version()?))
    );
    assert_eq!(guest.entries, [indices]);
    assert_eq!(guest_pool.get(missing)?, b"first");
    println!("PASS DMWD, warm current, missing object repair and one entries batch");

    owner.lose_upload_reply = true;
    let second = checkpoint(&mut owner, &pool, session, &fingerprint, b"second", false)?;
    assert_eq!(owner.uploads, 1);
    promote(&state, &second)?;
    let patched = transfer::sync(&guest_pool, &mut guest, candidate.id(), Mode::Prefetch)?;
    assert_eq!(patched.manifest, second);
    assert_eq!(
        guest.replies.last(),
        Some(&Reply::Patch(second.version()?, 1))
    );
    assert_eq!(
        guest_pool.get(Key(Kind::Raw, Object::of(b"second")?))?,
        b"second"
    );
    println!("PASS lost DMUP reply, status SHA-1 reconciliation without replay and real DMPT");

    let mut reporter = takeover::Reporter::new(
        candidate,
        paths,
        takeover::GameMetrics {
            startup_ms: Some(40000),
            max_memory_bytes: 8 << 30,
            cpu_cores: 8,
            registry_fingerprint: fingerprint["registries"]["overall"]
                .as_str()
                .unwrap()
                .into(),
        },
    )?;
    reporter.observe(&cold)?;
    assert!(reporter.report(&mut guest, &|| Ok(()))?.warnings.is_empty());
    assert!(matches!(
        candidate.claim(&mut guest, Some(second.version()?), &|| Ok(()))?,
        Decision::Reconnect
    ));
    remote::leaving(&mut owner, session, &|| Ok(()))?;
    owner.json(
        owner
            .gateway(owner.request("DELETE", &format!("/gateway/hosts/{host}")))
            .json(&json!({"sessionId":session.session})),
    )?;
    let Decision::Pending(wait) =
        candidate.claim(&mut guest, Some(second.version()?), &|| Ok(()))?
    else {
        bail!("expected election")
    };
    std::thread::sleep(wait);
    let Decision::Granted(lease) =
        candidate.claim(&mut guest, Some(second.version()?), &|| Ok(()))?
    else {
        bail!("expected lease")
    };
    let downloaded = transfer::sync(&guest_pool, &mut guest, candidate.id(), Mode::Takeover)?;
    assert_eq!(downloaded.manifest, second);
    install(&guest_pool, &second, b"second", || {
        lease.active()?;
        latest(&guest, host)
    })?;
    let registration = submit::registration_base(&guest_pool, latest(&guest, host)?)?;
    lease.active()?;
    let replacement = guest.register(host, registration, Some(lease.claim_id()))?;
    assert_eq!(
        remote::status(&mut owner, session, &|| Ok(()))
            .unwrap_err()
            .reason(),
        Some("SessionUnavailable")
    );
    let third = checkpoint(
        &mut guest,
        &guest_pool,
        replacement,
        &fingerprint,
        b"third",
        true,
    )?;
    assert_eq!(third.sequence, 3);
    assert_eq!(guest.uploads, 1);
    assert_eq!(state.worlds.latest(host).unwrap().manifest, third);
    println!(
        "PASS candidate report, election, takeover, stale session rejection and lost final DMUP receipt"
    );
    Ok(())
}

#[sqlx::test(migrations = false)]
async fn client_against_current_master(pool: sqlx::PgPool) {
    let (_dir, state) = auth_state(pool).await;
    let visitor = Uuid::now_v7();
    state.repo.test_account(visitor).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = crate::http::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let outcome = tokio::task::spawn_blocking(move || exercise(state, origin, visitor)).await;
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    outcome.unwrap().unwrap();
}
