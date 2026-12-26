use super::*;
use crate::{
    api::server::{ServerApi, tests::read_request},
    dm::prefetch::tests::{account, receive, reply, ticket},
    test_dir::TestDir,
};
use rdi_dm::{
    client::{
        takeover::{Candidate, Decision},
        transfer::Endpoint,
    },
    wire::{Cache, File, Manifest, Mode, Object, Records, Reply, SyncRequest, write_world},
};
use tokio::{net::TcpListener, time::timeout};

fn identity(origin: &str) -> Identity {
    let mut server = ServerApi::with_token(origin, "login");
    if origin.starts_with("http://127.0.0.1:") && origin.ends_with('/') {
        server = server.with_dm_origin(origin);
    }
    let mut identity = account(&server);
    identity.origin = origin.to_owned();
    identity
}

#[test]
fn dm_election_rejects_visitor_identity_and_nonlocal_routes_before_access() {
    let host = Uuid::now_v7();
    let root = TestDir::new("election-restricted");
    let mut visitor = identity("http://127.0.0.1:15566/");
    visitor.prefetch_host = Some(host);
    assert!(Election::new(visitor.clone(), host).is_err());
    assert!(
        download(
            visitor,
            &root,
            host,
            Uuid::now_v7(),
            Cancellation::default()
        )
        .is_err()
    );
    assert!(!root.join("rdi").exists());
    for origin in [
        "https://127.0.0.1/",
        "http://127.0.0.1.example.org/",
        "http://127.0.0.1:15566/foo",
    ] {
        assert!(Election::new(identity(origin), host).is_err());
    }
    let mut remote = identity("http://example.invalid/");
    remote.origin = "http://127.0.0.1:15566/".into();
    assert!(Election::new(remote, host).is_err());
}

#[tokio::test]
async fn dm_election_lease_and_download_use_the_same_account_and_authority() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let identity = identity(&format!("http://{}/", listener.local_addr()?));
    let host = Uuid::now_v7();
    let mut election = Election::new(identity.clone(), host)?;
    let candidate = Candidate::new(host, true)?;
    let claim = Uuid::now_v7();
    let token = ticket(identity.account_id, "takeover");
    let mut records = Records::default();
    records
        .files
        .insert("data.bin".into(), File::Raw(Object::of(b"world")?));
    let target = Manifest {
        host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records,
    };
    let version = target.version()?;
    let server = tokio::spawn(async move {
        let (socket, body) = receive(&listener, "/player/dm-ticket", "login").await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?,
            json!({"aud":"api"})
        );
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":token}).to_string().as_bytes(),
        )
        .await?;
        let (socket, body) = receive(&listener, &format!("/hosts/{host}/takeover"), &token).await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&body)?,
            json!({"candidateId":candidate.id()})
        );
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":{"outcome":"Granted","claimId":claim,"leaseMs":30000}})
                .to_string()
                .as_bytes(),
        )
        .await?;

        let host_path = format!("/hosts/{host}");
        let lease_path = format!("{host_path}/takeover/{claim}");
        let info = json!({"id":host,"state":"Offline","checkpointSequence":version.sequence,
            "checkpointCycleId":version.cycle,"checkpointManifestSha1":json!(version)["manifestSha1"]});
        for (request, data) in [
            (format!("PUT {lease_path}"), json!({"leaseMs":30000})),
            (format!("GET {host_path}"), info),
        ] {
            let (mut socket, _) = listener.accept().await?;
            let headers = read_request(&mut socket).await;
            assert!(headers.starts_with(&format!("{request} HTTP/1.1")));
            assert!(
                headers.lines().any(
                    |line| line.eq_ignore_ascii_case(&format!("authorization: Bearer {token}"))
                )
            );
            reply(
                socket,
                "200 OK",
                json!({"code":0,"data":data}).to_string().as_bytes(),
            )
            .await?;
        }
        let path = Endpoint::Sync.path(host);
        for cache in [Cache::Empty, Cache::Ready(version)] {
            let (socket, data) = receive(&listener, &path, &token).await?;
            assert_eq!(
                SyncRequest::decode(&data)?,
                SyncRequest {
                    candidate: candidate.id(),
                    mode: Mode::Takeover,
                    cache
                }
            );
            let mut response = Vec::new();
            if cache == Cache::Empty {
                Reply::World(version).write(&mut response, 180)?;
                write_world(&mut response, &target, |_| Ok(b"world".to_vec()))?;
            } else {
                Reply::Current.write(&mut response, 180)?;
            }
            reply(socket, "200 OK", &response).await?;
        }
        let (mut socket, _) = listener.accept().await?;
        let headers = read_request(&mut socket).await;
        assert!(headers.starts_with(&format!("DELETE {lease_path} HTTP/1.1")));
        reply(socket, "200 OK", br#"{"code":0}"#).await
    });
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let check = || Ok(());
        let Decision::Granted(mut lease) = candidate.claim(&mut election, None, &check)? else {
            anyhow::bail!("missing lease")
        };
        lease.renew(&mut election, &check)?;
        assert_eq!(election.offline_version(&check)?, version);
        let root = TestDir::new("dm-election");
        assert_eq!(
            download(
                identity,
                &root,
                host,
                lease.candidate_id(),
                Cancellation::default()
            )?,
            version
        );
        lease.release(&mut election)?;
        Ok(())
    });
    timeout(Duration::from_secs(12), worker).await???;
    timeout(Duration::from_secs(2), server).await???;
    Ok(())
}

#[tokio::test]
async fn dm_election_rechecks_ownership_before_re_registration() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let identity = identity(&format!("http://{}/", listener.local_addr()?));
    let host = Uuid::now_v7();
    let account = identity.account_id;
    let token = ticket(account, "owner");
    let mut election = Election::new(identity, host)?;
    let version = Version {
        sequence: 3,
        cycle: Uuid::now_v7(),
        digest: [3; 20],
    };
    let server = tokio::spawn(async move {
        let (socket, _) = receive(&listener, "/player/dm-ticket", "login").await?;
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":token}).to_string().as_bytes(),
        )
        .await?;
        for (owner, state) in [
            (account, "Leaving"),
            (Uuid::now_v7(), "Offline"),
            (account, "Offline"),
        ] {
            let (mut socket, _) = listener.accept().await?;
            assert!(
                read_request(&mut socket)
                    .await
                    .starts_with(&format!("GET /hosts/{host} "))
            );
            let data = json!({
                "id":host, "lastHostId":owner, "state":state,
                "checkpointSequence":version.sequence, "checkpointCycleId":version.cycle,
                "checkpointManifestSha1":json!(version)["manifestSha1"]
            });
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
        let check = || Ok(());
        assert!(
            election
                .owner_version(&check)
                .unwrap_err()
                .is::<WaitingForOffline>()
        );
        assert!(
            !election
                .owner_version(&check)
                .unwrap_err()
                .is::<WaitingForOffline>()
        );
        assert_eq!(election.owner_version(&check)?, version);
        Ok(())
    });
    timeout(Duration::from_secs(8), worker).await???;
    timeout(Duration::from_secs(2), server).await???;
    Ok(())
}

#[tokio::test]
async fn dm_election_rejects_wrong_host_online_and_incomplete_versions() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let identity = identity(&format!("http://{}/", listener.local_addr()?));
    let host = Uuid::now_v7();
    let token = ticket(identity.account_id, "takeover");
    let mut election = Election::new(identity, host)?;
    let server = tokio::spawn(async move {
        let (socket, _) = receive(&listener, "/player/dm-ticket", "login").await?;
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":token}).to_string().as_bytes(),
        )
        .await?;
        for data in [
            json!({"id":Uuid::now_v7(),"state":"Offline"}),
            json!({"id":host,"state":"Online","gamePort":20001}),
            json!({"id":host,"state":"Offline","checkpointSequence":1}),
        ] {
            let (mut socket, _) = listener.accept().await?;
            assert!(
                read_request(&mut socket)
                    .await
                    .starts_with(&format!("GET /hosts/{host} "))
            );
            reply(
                socket,
                "200 OK",
                json!({"code":0,"data":data}).to_string().as_bytes(),
            )
            .await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    let worker = tokio::task::spawn_blocking(move || {
        for _ in 0..3 {
            assert!(election.offline_version(&|| Ok(())).is_err());
        }
    });
    timeout(Duration::from_secs(8), worker).await??;
    timeout(Duration::from_secs(2), server).await???;
    Ok(())
}
