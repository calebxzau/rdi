use super::*;
use crate::{
    api::server::{ServerApi, tests::read_request},
    dm::prefetch::tests::{account, receive, reply, ticket},
    test_dir::TestDir,
};
use rdi_dm::client::transfer::Endpoint;
use rdi_dm::wire::{Cache, File, Manifest, Object, Records, Reply, SyncRequest, write_world};
use tokio::{net::TcpListener, time::timeout};

#[test]
fn dm_takeover_requires_an_explicit_local_instance_and_excludes_visitor_mode() -> Result<()> {
    let dir = TestDir::new("managed");
    let other = TestDir::new("other");
    let mut identity = account(&ServerApi::with_token("http://127.0.0.1:65331", "test"));
    identity.select_managed(&dir, &other)?;
    assert!(!identity.managed);
    identity.select_managed(&dir, Path::new("relative"))?;
    assert!(!identity.managed);
    identity.select_managed(&dir, &dir)?;
    assert!(identity.managed);
    identity.prefetch_host = Some(Uuid::now_v7());
    assert!(identity.select_managed(&dir, &dir).is_err());
    let mut remote = account(&ServerApi::with_token("https://example.invalid", "test"));
    assert!(remote.select_managed(&dir, &dir).is_err());
    assert!(!remote.managed);
    Ok(())
}

#[tokio::test]
async fn dm_takeover_recovery_prompt_releases_locks_and_cancel_releases_claim() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}/", listener.local_addr()?);
    let mut identity = account(&ServerApi::with_token(&origin, "login").with_dm_origin(&origin));
    identity.origin = origin;
    let root = TestDir::new("dm-takeover");
    identity.select_managed(&root, &root)?;
    let host = Uuid::now_v7();
    let candidate = Uuid::now_v7();
    let claim = Uuid::now_v7();
    let token = ticket(identity.account_id, "takeover");
    let paths = CachePaths::new(&root, &identity.origin, identity.account_id, host)?;
    let mut records = Records::default();
    let level = b"\x0a\x00\x00\x0a\x00\x04Data\x00\x00";
    records
        .files
        .insert("level.dat".into(), File::Nbt(Object::of(level)?));
    let target = Manifest {
        host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records,
    };
    let version = target.version()?;
    let server = tokio::spawn(async move {
        let (socket, _) = receive(&listener, "/player/dm-ticket", "login").await?;
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":token}).to_string().as_bytes(),
        )
        .await?;
        let (mut socket, _) = listener.accept().await?;
        let headers = read_request(&mut socket).await;
        assert!(headers.starts_with(&format!(
            "PUT /hosts/{host}/candidates/{candidate} HTTP/1.1"
        )));
        reply(socket, "200 OK", br#"{"code":0}"#).await?;
        let (socket, body) = receive(&listener, &format!("/hosts/{host}/takeover"), &token).await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?["candidateId"],
            candidate.to_string()
        );
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":{"outcome":"Granted","claimId":claim,"leaseMs":30000}})
                .to_string()
                .as_bytes(),
        )
        .await?;
        for cache in [Cache::Empty, Cache::Ready(version)] {
            let (socket, data) = receive(&listener, &Endpoint::Sync.path(host), &token).await?;
            assert_eq!(
                SyncRequest::decode(&data)?,
                SyncRequest {
                    candidate,
                    mode: Mode::Takeover,
                    cache
                }
            );
            let mut response = Vec::new();
            if cache == Cache::Empty {
                Reply::World(version).write(&mut response, 180)?;
                write_world(&mut response, &target, |_| Ok(level.to_vec()))?;
            } else {
                Reply::Current.write(&mut response, 180)?;
            }
            reply(socket, "200 OK", &response).await?;
        }
        let lease = format!("/hosts/{host}/takeover/{claim}");
        for (request, data) in [
            (format!("PUT {lease}"), json!({"leaseMs":30000})),
            (
                format!("GET /hosts/{host}"),
                json!({"id":host,"state":"Offline","checkpointSequence":version.sequence,"checkpointCycleId":version.cycle,"checkpointManifestSha1":json!(version)["manifestSha1"]}),
            ),
            (format!("DELETE {lease}"), Value::Null),
        ] {
            let (mut socket, _) = listener.accept().await?;
            let headers = read_request(&mut socket).await;
            assert!(headers.starts_with(&format!("{request} HTTP/1.1")));
            reply(
                socket,
                "200 OK",
                json!({"code":0,"data":data}).to_string().as_bytes(),
            )
            .await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        std::fs::create_dir_all(paths.hosting())?;
        std::fs::write(paths.hosting().join("evidence"), b"keep")?;
        let mut takeover = Takeover::new(WorldLayout::Anvil1201);
        let stop = Cancellation::default();
        let report = takeover.run(
            &identity,
            &root,
            host,
            "dm.candidate",
            &json!({
                "candidateId":candidate,
                "manual":true,
                "maxMemoryBytes":8u64 << 30,
                "cpuCores":4,
                "registryFingerprint":"a".repeat(40),
            }),
            &stop,
        )?;
        assert_eq!(
            report["metrics"],
            json!({"maxMemoryBytes":8u64 << 30,"cpuCores":4,"registryFingerprint":"a".repeat(40)})
        );
        let result = takeover.run(
            &identity,
            &root,
            host,
            "dm.takeover",
            &json!({"candidateId":candidate,"manual":true}),
            &stop,
        )?;
        assert_eq!(
            result,
            json!({"state":"RecoveryChoice","choice":"PreserveLocal","confirmed":version})
        );
        drop(WorldPool::open(paths.clone(), || false)?);
        assert!(takeover.verify(claim, &stop).is_err());
        let stale = Version {
            cycle: Uuid::now_v7(),
            ..version
        };
        assert!(
            takeover
                .run(
                    &identity,
                    &root,
                    host,
                    "dm.takeover.confirm",
                    &json!({"confirmed":stale,"decision":"UseHost"}),
                    &stop,
                )
                .is_err()
        );
        let cancelled = takeover.run(
            &identity,
            &root,
            host,
            "dm.takeover.confirm",
            &json!({"confirmed":version,"decision":"Cancel"}),
            &stop,
        )?;
        assert_eq!(cancelled["state"], "Cancelled");
        assert_eq!(std::fs::read(paths.hosting().join("evidence"))?, b"keep");
        assert!(!paths.hosting().join("world").exists());
        Ok(())
    });
    timeout(Duration::from_secs(12), worker).await???;
    timeout(Duration::from_secs(2), server).await???;
    Ok(())
}
