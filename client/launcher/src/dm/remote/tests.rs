use super::*;
use crate::{api::server::ServerApi, tasks::Cancellation};
use rdi_dm::{
    client::{remote, sync_chunks},
    wire::{Delta, Envelope, File, Manifest, Object, Records, Upload},
};
use serde_json::{Value, json};
use sha1::Digest;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use uuid::Uuid;

fn identity(origin: &str) -> Identity {
    let mut identity = Identity::new(&ServerApi::with_token(origin, "login"))
    .unwrap();
    identity.origin = origin.to_owned();
    identity
}

async fn setup() -> Result<(TcpListener, Identity, Session)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}/", listener.local_addr()?);
    let mut identity = identity(&origin);
    identity.server = identity.server.with_dm_origin(&origin);
    let session = Session {
        account: identity.account_id,
        host: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    Ok((listener, identity, session))
}

async fn receive(
    listener: &TcpListener,
    line: &str,
    headers: &[(&str, String)],
) -> Result<(TcpStream, Vec<u8>)> {
    let (socket, _) = listener.accept().await?;
    let mut reader = BufReader::new(socket);
    let mut first = String::new();
    reader.read_line(&mut first).await?;
    assert_eq!(first, format!("{line} HTTP/1.1\r\n"));
    let mut received = std::collections::BTreeMap::new();
    loop {
        first.clear();
        ensure!(reader.read_line(&mut first).await? > 0, "missing header");
        if first == "\r\n" {
            break;
        }
        let (name, value) = first.split_once(':').context("invalid header")?;
        assert!(
            received
                .insert(name.to_ascii_lowercase(), value.trim().to_owned())
                .is_none()
        );
    }
    for (name, value) in headers {
        assert_eq!(received.get(&name.to_ascii_lowercase()), Some(value));
    }
    for key in ["authorization", "x-dm-session", "x-dm-upload-sha1"] {
        assert_eq!(
            received.contains_key(key),
            headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case(key))
        );
    }
    let size = received
        .get("content-length")
        .map_or(Ok(0), |n| n.parse::<usize>())?;
    ensure!(size <= 1024 * 1024, "unexpected test body");
    let mut body = vec![0; size];
    reader.read_exact(&mut body).await?;
    Ok((reader.into_inner(), body))
}

async fn reply(mut socket: TcpStream, status: &str, value: Value) -> Result<()> {
    let body = value.to_string();
    socket.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await?;
    socket.write_all(body.as_bytes()).await?;
    Ok(())
}

#[test]
fn dm_remote_requires_explicit_loopback_and_matching_session() -> Result<()> {
    for origin in [
        "https://127.0.0.1:1234/",
        "http://127.0.0.1.example.org/",
        "http://127.0.0.1:1234/path",
        "http://127.0.0.1:1234/?x",
        "http://user@127.0.0.1/",
    ] {
        assert!(Http::new(identity(origin), origin, None).is_err());
    }
    let origin = "http://127.0.0.1:15566/";
    let identity = identity(origin);
    assert!(Http::new(identity.clone(), "http://127.0.0.1:15567/", None).is_err());
    let session = Session {
        account: Uuid::now_v7(),
        host: Uuid::now_v7(),
        session: Uuid::now_v7(),
    };
    assert!(Http::new(identity.clone(), origin, Some(session)).is_err());
    let session = Session {
        account: identity.account_id,
        ..session
    };
    let mut http = Http::new(identity, origin, Some(session))?;
    let stale = Session {
        session: Uuid::now_v7(),
        ..session
    };
    assert!(remote::status(&mut http, stale, &|| Ok(())).is_err());
    let wrong = Session {
        host: Uuid::now_v7(),
        ..session
    };
    assert!(remote::leaving(&mut http, wrong, &|| Ok(())).is_err());
    let cancelled = Cancellation::default();
    cancelled.cancel();
    assert!(remote::leaving(&mut http, session, &|| cancelled.check()).is_err());
    Ok(())
}

#[tokio::test]
async fn dm_remote_streams_frozen_upload_and_reads_receipt_without_auth_leak() -> Result<()> {
    let (listener, identity, session) = setup().await?;
    let mut http = Http::new(identity.clone(), &identity.origin, Some(session))?;
    let raw = (0..256 * 1024u32)
        .map(|i| (i.wrapping_mul(123_456_789).rotate_right(i % 31)) as u8)
        .collect::<Vec<_>>();
    let base = Manifest {
        host: session.host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records: Records::default(),
    };
    let mut target = Manifest {
        sequence: 2,
        cycle: Uuid::now_v7(),
        ..base.clone()
    };
    target
        .records
        .files
        .insert("data.bin".into(), File::Raw(Object::of(&raw)?));
    let version = target.version()?;
    let delta = Delta {
        host: session.host,
        base: base.version()?,
        target: version,
        records: target.records,
    };
    let upload = Upload {
        player: session.account,
        session: session.session,
        captured_at: 20,
        mods: vec![],
    };
    let mut bytes = vec![];
    let sha1 =
        Envelope::Upload(upload, delta).encode(&mut bytes, Some(&base), |_| Ok(raw.clone()))?;
    let frozen = bytes.clone();
    let server = tokio::spawn(async move {
        let path = format!("/hosts/{}", session.host);
        let headers = [
            ("X-DM-Session", session.session.to_string()),
            (
                "X-DM-Upload-Sha1",
                format!("{:x}", sha1::Sha1::digest(&frozen)),
            ),
            ("Content-Type", "application/octet-stream".into()),
        ];
        let (socket, body) = receive(
            &listener,
            &format!("POST {path}/world-checkpoint/upload"),
            &headers,
        )
        .await?;
        assert_eq!(body, frozen);
        reply(socket, "200 OK", json!({"code":0,"data":version})).await?;
        let (socket, body) = receive(
            &listener,
            &format!("GET {path}/world-checkpoint/status"),
            &headers[..1],
        )
        .await?;
        assert!(body.is_empty());
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":{"version":version,"uploadSha1":format!("{:x}", sha1::Sha1::digest(&frozen)), "uploadDictionary":true}}),
        )
        .await?;
        let (socket, _) = receive(
            &listener,
            &format!("GET {path}/world-checkpoint/status"),
            &headers[..1],
        )
        .await?;
        reply(socket, "200 OK", json!({"code":0,"data":{"version":version}})).await?;
        let (socket, _) =
            receive(&listener, &format!("POST {path}/leaving"), &headers[..1]).await?;
        reply(socket, "200 OK", json!({"code":0})).await
    });
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let len = bytes.len() as u64;
        let result = remote::upload(
            &mut http,
            session,
            &mut bytes.as_slice(),
            len,
            sha1,
            version,
            &|| Ok(()),
        )?;
        assert_eq!(result, version);
        assert_eq!(
            remote::status(&mut http, session, &|| Ok(()))?,
            remote::Receipt {
                version,
                upload_sha1: Some(sha1)
            }
        );
        assert!(http.upload_dictionary);
        remote::status(&mut http, session, &|| Ok(()))?;
        assert!(!http.upload_dictionary);
        remote::leaving(&mut http, session, &|| Ok(()))?;
        Ok(())
    });
    timeout(Duration::from_secs(10), worker).await???;
    server.await??;
    Ok(())
}

#[tokio::test]
#[cfg(debug_assertions)]
async fn dm_remote_records_only_a_confirmed_upload_in_the_candidate_cache() -> Result<()> {
    use crate::{dm::election::Election, test_dir::TestDir};
    use rdi_dm::client::takeover::Transport as _;
    let (listener, mut identity, session) = setup().await?;
    let root = TestDir::new("dm-remote-speed");
    identity.select_managed(&root, &root)?;
    let environment = Election::new(identity.clone(), session.host)?.environment();
    let mut http = Http::new(identity.clone(), &identity.origin, Some(session))?;
    let paths = CachePaths::new(&root, &identity.origin, session.account, session.host)?;
    let pool = rdi_dm::client::cache::WorldPool::open(paths.clone(), || false)?;
    let cache = paths
        .dm()
        .join(format!("upload-speed-{}.json", session.account));
    // The sample threshold applies to bytes on the wire, after Raw compression.
    let mut random = 0x49f2_ac31_u32;
    let raw: Vec<u8> = (0..128 * 1024)
        .flat_map(|_| {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            random.to_le_bytes()
        })
        .collect();
    let base = Manifest {
        host: session.host,
        sequence: 1,
        cycle: Uuid::now_v7(),
        records: Records::default(),
    };
    let mut target = Manifest {
        sequence: 2,
        cycle: Uuid::now_v7(),
        ..base.clone()
    };
    target
        .records
        .files
        .insert("data.bin".into(), File::Raw(Object::of(&raw)?));
    let version = target.version()?;
    let delta = Delta {
        host: session.host,
        base: base.version()?,
        target: version,
        records: target.records,
    };
    let upload = Upload {
        player: session.account,
        session: session.session,
        captured_at: 20,
        mods: vec![],
    };
    let mut bytes = vec![];
    let sha1 =
        Envelope::Upload(upload, delta).encode(&mut bytes, Some(&base), |_| Ok(raw.clone()))?;
    let frozen = bytes.clone();
    assert!(frozen.len() >= 512 * 1024);
    let server = tokio::spawn(async move {
        let path = format!("POST /hosts/{}/world-checkpoint/upload", session.host);
        let headers = [
            ("X-DM-Session", session.session.to_string()),
            (
                "X-DM-Upload-Sha1",
                format!("{:x}", sha1::Sha1::digest(&frozen)),
            ),
        ];
        let wrong = rdi_dm::wire::Version {
            cycle: Uuid::now_v7(),
            ..version
        };
        for receipt in [wrong, version] {
            let (socket, received) = receive(&listener, &path, &headers).await?;
            assert_eq!(received, frozen);
            tokio::time::sleep(Duration::from_millis(120)).await;
            reply(socket, "200 OK", json!({"code":0,"data":receipt})).await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let len = bytes.len() as u64;
        let send = |http: &mut Http| {
            remote::upload(
                http,
                session,
                &mut bytes.as_slice(),
                len,
                sha1,
                version,
                &|| Ok(()),
            )
        };
        assert!(matches!(send(&mut http), Err(Failure::Unknown(_))));
        assert!(!cache.exists());
        assert_eq!(send(&mut http)?, version);
        let sample: Value = serde_json::from_slice(&std::fs::read(cache)?)?;
        assert_eq!(sample["environment"], json!(environment));
        assert!(
            sample["bytesPerSecond"]
                .as_u64()
                .is_some_and(|speed| speed > 0 && speed <= len * 10)
        );
        drop(pool);
        Ok(())
    });
    timeout(Duration::from_secs(10), worker).await???;
    server.await??;
    Ok(())
}

#[tokio::test]
async fn dm_remote_unauthorized_creation_invalidates_ticket_without_replaying() -> Result<()> {
    let (listener, identity, session) = setup().await?;
    let mut http = Http::new(identity.clone(), &identity.origin, None)?;
    let server = tokio::spawn(async move {
        for ticket in ["expired", "fresh"] {
            let (socket, body) = receive(
                &listener,
                "POST /player/dm-ticket",
                &[("Authorization", "Bearer login".into())],
            )
            .await?;
            assert_eq!(
                serde_json::from_slice::<Value>(&body)?,
                json!({"aud":"api"})
            );
            reply(socket, "200 OK", json!({"code":0,"data":ticket})).await?;
            if ticket == "expired" {
                let (socket, body) = receive(
                    &listener,
                    "POST /hosts",
                    &[("Authorization", "Bearer expired".into())],
                )
                .await?;
                assert_eq!(body, b"frozen");
                reply(socket, "401 Unauthorized", Value::Null).await?;
            }
        }
        Ok::<_, anyhow::Error>(())
    });
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let request = Request {
            method: Method::Post,
            path: "/hosts".into(),
            auth: Auth::Api(session.account),
            upload_sha1: None,
            body: Body::Binary {
                stream: &mut b"frozen".as_slice(),
                len: 6,
            },
            timeout: Duration::from_secs(5),
        };
        let result = http.send(request, &|| Ok(()));
        assert_eq!(result.err().unwrap().reason(), Some("Unauthorized"));
        Ok(())
    });
    timeout(Duration::from_secs(10), worker).await???;
    assert_eq!(
        timeout(Duration::from_secs(5), identity.api_ticket()).await??,
        "fresh"
    );
    server.await??;
    Ok(())
}

#[tokio::test]
async fn dm_remote_lost_reply_and_oversized_response_leave_write_unknown() -> Result<()> {
    let (listener, identity, session) = setup().await?;
    let mut http = Http::new(identity.clone(), &identity.origin, Some(session))?;
    let server = tokio::spawn(async move {
        let path = format!("POST /hosts/{}/leaving", session.host);
        let headers = [("X-DM-Session", session.session.to_string())];
        for response in [
            "",
            "HTTP/1.1 200 OK\r\nContent-Length: 1048577\r\n\r\n",
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: /another\r\nContent-Length: 0\r\n\r\n",
        ] {
            let (mut socket, _) = receive(&listener, &path, &headers).await?;
            socket.write_all(response.as_bytes()).await?;
        }
        assert!(
            timeout(Duration::from_millis(150), listener.accept())
                .await
                .is_err()
        );
        Ok::<_, anyhow::Error>(())
    });
    let worker = tokio::task::spawn_blocking(move || {
        for _ in 0..3 {
            assert!(matches!(
                remote::leaving(&mut http, session, &|| Ok(())),
                Err(Failure::Unknown(_))
            ));
        }
    });
    timeout(Duration::from_secs(10), worker).await??;
    server.await??;
    Ok(())
}

#[tokio::test]
async fn dm_remote_sync_chunk_mutation_and_cancelled_stall_are_session_scoped() -> Result<()> {
    let (listener, identity, session) = setup().await?;
    let mut http = Http::new(identity.clone(), &identity.origin, Some(session))?;
    let stop = Cancellation::default();
    let cancel = stop.clone();
    let server = tokio::spawn(async move {
        let path = format!("/hosts/{}/sync-chunks", session.host);
        let headers = [("X-DM-Session", session.session.to_string())];
        let (socket, _) = receive(&listener, &format!("GET {path}"), &headers).await?;
        reply(
            socket,
            "200 OK",
            json!({"code":0,"data":{"revision":0,"limits":{"maxTotal":5},"chunks":[]}}),
        )
        .await?;
        let (mut socket, body) = receive(
            &listener,
            &format!("PUT {path}"),
            &[("Content-Type", "application/json".into())],
        )
        .await?;
        let json = serde_json::from_slice::<Value>(&body)?;
        assert_eq!(json["sessionId"], session.session.to_string());
        assert_eq!(json["expectedRevision"], 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .await?;
        cancel.cancel();
        let mut buf = [0; 1];
        assert!(!matches!(socket.read(&mut buf).await, Ok(1)));
        Ok::<_, anyhow::Error>(())
    });
    let worker = tokio::task::spawn_blocking(move || -> Result<()> {
        let mut controller = sync_chunks::Controller::new(session)?;
        controller.load(&mut http, session, &|| stop.check())?;
        let change = sync_chunks::Change {
            action: sync_chunks::Action::Add,
            player: session.account,
            key: sync_chunks::Key {
                dimension_id: "minecraft:overworld".into(),
                chunk_x: -1,
                chunk_z: 0,
            },
        };
        assert!(matches!(
            controller.mutate(&mut http, session, change, &|| stop.check()),
            Err(Failure::Unknown(_))
        ));
        assert_eq!(controller.current().unwrap().revision, 0);
        Ok(())
    });
    timeout(Duration::from_secs(10), worker).await???;
    timeout(Duration::from_secs(2), server).await???;
    Ok(())
}
