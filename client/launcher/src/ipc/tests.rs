use super::session::{read_packet, write_packet};
use super::wire::{Codec, Meta, Packet, decode, encode, frame_len, split_json_bin};
use super::{IpcServer, Session};
use serde::Deserialize;
use std::net::Ipv4Addr;
use std::path::Path;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);
const JSON: Meta = Meta {
    codec: Codec::Json,
    more: false,
};

async fn hello(server: &IpcServer, id: &str, pid: u32) -> TcpStream {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port()))
        .await
        .unwrap();
    write_packet(
        &mut stream,
        &Packet::Hello {
            version: 1,
            json: serde_json::json!({
                "instanceId": id, "pid": pid, "mcVersion": "1.21.1",
                "loader": "neoforge", "coreVersion": "core",
                "features": ["lifecycle.v1", "game.v1", "ignored"],
            })
            .to_string(),
        },
    )
    .await
    .unwrap();
    stream
}

async fn receive(stream: &mut TcpStream) -> Packet {
    timeout(LIMIT, read_packet(stream)).await.unwrap().unwrap()
}

async fn connected() -> (IpcServer, Session, TcpStream) {
    let server = IpcServer::bind().await.unwrap();
    let session = server.expect("test", "1.21.1", "neoforge").unwrap();
    server.set_pid("test", 42);
    let mut stream = hello(&server, "test", 42).await;
    assert!(matches!(receive(&mut stream).await, Packet::Hello { .. }));
    (
        server,
        timeout(LIMIT, session).await.unwrap().unwrap(),
        stream,
    )
}

#[tokio::test]
async fn hello_waits_for_pid_and_binds_once() {
    let server = IpcServer::bind().await.unwrap();
    let receiver = server.expect("game", "1.21.1", "neoforge").unwrap();
    let mut stream = hello(&server, "game", 42).await;
    assert!(
        timeout(Duration::from_millis(20), stream.readable())
            .await
            .is_err()
    );
    server.set_pid("game", 42);
    let Packet::Hello { version, json } = receive(&mut stream).await else {
        panic!("missing Hello")
    };
    assert_eq!(version, 1);
    let reply: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        reply["features"],
        serde_json::json!(["lifecycle.v1", "game.v1"])
    );
    let session = timeout(LIMIT, receiver).await.unwrap().unwrap();
    assert!(session.supports("game.v1"));
    assert!(!session.supports("ignored"));
    let _waiting = server.expect("other", "1.21.1", "neoforge").unwrap();
    server.set_pid("other", 42);
    for (id, pid) in [("game", 42), ("unknown", 42), ("other", 43)] {
        let mut wrong = hello(&server, id, pid).await;
        assert!(
            timeout(LIMIT, read_packet(&mut wrong))
                .await
                .unwrap()
                .is_err()
        );
    }
    write_packet(&mut stream, &Packet::Ping { nonce: 2026 })
        .await
        .unwrap();
    assert_eq!(receive(&mut stream).await, Packet::Pong { nonce: 2026 });
    server.forget("game");
    assert!(session.events().borrow().closed);
}

#[tokio::test]
async fn lifecycle_events_survive_disconnect() {
    let (_server, session, mut stream) = connected().await;
    let mut status = session.events();
    for (topic, body) in [
        ("lifecycle.ready", r#"{"operations":["player.get"]}"#),
        (
            "lifecycle.state",
            r#"{"state":"singleplayer","hosting":true}"#,
        ),
        (
            "lifecycle.shutdown_progress",
            r#"{"phase":"finished","sync":"confirmed","remainingMs":0}"#,
        ),
    ] {
        write_packet(
            &mut stream,
            &Packet::Event {
                topic: topic.into(),
                meta: JSON,
                body: body.as_bytes().to_vec(),
            },
        )
        .await
        .unwrap();
    }
    drop(stream);
    let last = timeout(LIMIT, status.wait_for(|status| status.closed))
        .await
        .unwrap()
        .unwrap();
    assert!(last.ready && !last.responsive);
    assert_eq!(&*last.operations, &["player.get"]);
    assert_eq!(last.state.as_ref().unwrap()["hosting"], true);
    assert_eq!(last.progress.as_ref().unwrap()["sync"], "confirmed");
}

fn call(
    session: &Session,
    method: &'static str,
    limit: Duration,
) -> tokio::task::JoinHandle<anyhow::Result<(Codec, Vec<u8>)>> {
    let session = session.clone();
    tokio::spawn(async move {
        session
            .call(method, Codec::Json, b"{}".to_vec(), limit)
            .await
    })
}

async fn request_id(stream: &mut TcpStream) -> u32 {
    let Packet::RpcReq { req_id, .. } = receive(stream).await else {
        panic!("expected request")
    };
    assert_eq!(req_id % 2, 1);
    req_id
}

#[tokio::test]
async fn calls_complete_out_of_order_and_late_packets_are_ignored() {
    let (_server, session, mut stream) = connected().await;
    let a = call(&session, "first", LIMIT);
    let first = request_id(&mut stream).await;
    let b = call(&session, "second", LIMIT);
    let second = request_id(&mut stream).await;
    let response = Packet::RpcResp {
        req_id: second,
        meta: JSON,
        body: b"true".to_vec(),
    };
    write_packet(&mut stream, &response).await.unwrap();
    assert_eq!(b.await.unwrap().unwrap(), (Codec::Json, b"true".to_vec()));
    write_packet(&mut stream, &response).await.unwrap();
    write_packet(
        &mut stream,
        &Packet::RpcErr {
            req_id: first,
            code: "BUSY".into(),
            message: "busy".into(),
        },
    )
    .await
    .unwrap();
    assert!(a.await.unwrap().unwrap_err().to_string().contains("BUSY"));

    let timed = call(&session, "timeout", Duration::from_millis(100));
    let id = request_id(&mut stream).await;
    assert!(
        timed
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("TIMEOUT")
    );
    assert_eq!(receive(&mut stream).await, Packet::Cancel { req_id: id });
    write_packet(
        &mut stream,
        &Packet::RpcResp {
            req_id: id,
            meta: JSON,
            body: b"{}".to_vec(),
        },
    )
    .await
    .unwrap();

    let pending = call(&session, "pending", LIMIT);
    request_id(&mut stream).await;
    drop(stream);
    assert!(
        pending
            .await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("closed")
    );
}

#[tokio::test]
async fn handler_is_available_immediately_and_can_be_cancelled() {
    let server = IpcServer::bind().await.unwrap();
    let receiver = server
        .expect_with_handler(
            "game",
            "1.21.1",
            "neoforge",
            |method, codec, body| async move {
                if method == "wait" {
                    std::future::pending::<()>().await;
                }
                Ok((codec, body))
            },
        )
        .unwrap();
    server.set_pid("game", 42);
    let mut stream = hello(&server, "game", 42).await;
    receive(&mut stream).await;
    for (req_id, method) in [(2, "wait"), (4, "echo")] {
        write_packet(
            &mut stream,
            &Packet::RpcReq {
                req_id,
                method: method.into(),
                meta: JSON,
                body: b"{}".to_vec(),
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(
        receive(&mut stream).await,
        Packet::RpcResp {
            req_id: 4,
            meta: JSON,
            body: b"{}".to_vec()
        }
    );
    write_packet(&mut stream, &Packet::Cancel { req_id: 2 })
        .await
        .unwrap();
    write_packet(&mut stream, &Packet::Cancel { req_id: 2 })
        .await
        .unwrap();
    write_packet(&mut stream, &Packet::Ping { nonce: 1 })
        .await
        .unwrap();
    assert_eq!(receive(&mut stream).await, Packet::Pong { nonce: 1 });
    assert!(!receiver.await.unwrap().events().borrow().closed);
}

#[tokio::test]
async fn new_world_clears_previous_shutdown_progress() {
    let (_server, session, mut stream) = connected().await;
    for (topic, body) in [
        (
            "lifecycle.shutdown_progress",
            r#"{"phase":"finished","sync":"confirmed"}"#,
        ),
        ("lifecycle.state", r#"{"state":"title","hosting":false}"#),
        (
            "lifecycle.state",
            r#"{"state":"singleplayer","hosting":false}"#,
        ),
    ] {
        write_packet(
            &mut stream,
            &Packet::Event {
                topic: topic.into(),
                meta: JSON,
                body: body.as_bytes().to_vec(),
            },
        )
        .await
        .unwrap();
    }
    write_packet(&mut stream, &Packet::Ping { nonce: 1 })
        .await
        .unwrap();
    assert_eq!(receive(&mut stream).await, Packet::Pong { nonce: 1 });
    let status = session.events().borrow().clone();
    assert_eq!(status.state.unwrap()["state"], "singleplayer");
    assert!(status.progress.is_none());
}

#[tokio::test]
async fn fragmented_response_with_interleaved_control_and_late_chunks() {
    let (_server, session, mut stream) = connected().await;
    let call = call(&session, "screenshot.capture", LIMIT);
    let id = request_id(&mut stream).await;
    let mut body = vec![0; 3 * 1024 * 1024];
    let metadata = r#"{"mime":"image/png"}"#.as_bytes();
    body[..4].copy_from_slice(&(metadata.len() as u32).to_be_bytes());
    body[4..4 + metadata.len()].copy_from_slice(metadata);
    let mut parts = body.chunks(super::wire::CHUNK_PAYLOAD_SIZE).peekable();
    write_packet(
        &mut stream,
        &Packet::RpcResp {
            req_id: id,
            meta: Meta {
                codec: Codec::JsonBin,
                more: true,
            },
            body: parts.next().unwrap().to_vec(),
        },
    )
    .await
    .unwrap();
    write_packet(&mut stream, &Packet::Ping { nonce: 9 })
        .await
        .unwrap();
    assert_eq!(receive(&mut stream).await, Packet::Pong { nonce: 9 });
    while let Some(data) = parts.next() {
        write_packet(
            &mut stream,
            &Packet::Chunk {
                req_id: id,
                more: parts.peek().is_some(),
                data: data.to_vec(),
            },
        )
        .await
        .unwrap();
    }
    let (codec, result) = call.await.unwrap().unwrap();
    assert_eq!(codec, Codec::JsonBin);
    assert!(result == body);
    write_packet(
        &mut stream,
        &Packet::Chunk {
            req_id: id,
            more: false,
            data: vec![1],
        },
    )
    .await
    .unwrap();
    write_packet(&mut stream, &Packet::Ping { nonce: 10 })
        .await
        .unwrap();
    assert_eq!(receive(&mut stream).await, Packet::Pong { nonce: 10 });
    write_packet(
        &mut stream,
        &Packet::Chunk {
            req_id: 123,
            more: false,
            data: vec![1],
        },
    )
    .await
    .unwrap();
    assert!(
        timeout(LIMIT, read_packet(&mut stream))
            .await
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn incoming_fragmented_request_and_response() {
    let server = IpcServer::bind().await.unwrap();
    let receiver = server
        .expect_with_handler("game", "1.21.1", "neoforge", |_, codec, body| async move {
            Ok((codec, body))
        })
        .unwrap();
    server.set_pid("game", 42);
    let mut stream = hello(&server, "game", 42).await;
    receive(&mut stream).await;
    let _session = receiver.await.unwrap();
    let sequence = std::fs::read(vector_dir().join("vectors/json_bin_split_utf8.bin")).unwrap();
    let mut frames = sequence.as_slice();
    let mut expected = Vec::new();
    while !frames.is_empty() {
        let len = frame_len(*frames.first_chunk::<4>().unwrap()).unwrap();
        let (frame, remaining) = frames.split_at(4 + len);
        let packet = match decode(frame).unwrap() {
            Packet::RpcReq {
                meta, method, body, ..
            } => {
                expected.extend_from_slice(&body);
                Packet::RpcReq {
                    req_id: 2,
                    meta,
                    method,
                    body,
                }
            }
            Packet::RpcResp { meta, body, .. } => {
                expected.extend_from_slice(&body);
                Packet::RpcReq {
                    req_id: 2,
                    meta,
                    method: "echo".into(),
                    body,
                }
            }
            Packet::Chunk { more, data, .. } => {
                expected.extend_from_slice(&data);
                Packet::Chunk {
                    req_id: 2,
                    more,
                    data,
                }
            }
            _ => panic!("unexpected fixture packet"),
        };
        write_packet(&mut stream, &packet).await.unwrap();
        frames = remaining;
    }
    let Packet::RpcResp {
        req_id: 2,
        meta,
        mut body,
    } = receive(&mut stream).await
    else {
        panic!("missing response");
    };
    assert_eq!(
        meta,
        Meta {
            codec: Codec::JsonBin,
            more: true
        }
    );
    let Packet::Chunk {
        req_id: 2,
        more: false,
        data,
    } = receive(&mut stream).await
    else {
        panic!("missing tail");
    };
    body.extend_from_slice(&data);
    assert!(body == expected);
}

#[derive(Deserialize)]
struct Manifest {
    vectors: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    name: String,
    file: String,
    kind: String,
}

fn vector_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../common/ipc-vectors"
    ))
}

fn round_trip(name: &str, frame: &[u8]) {
    let packet = decode(frame).unwrap_or_else(|error| panic!("{name}: {error}"));
    let encoded = encode(&packet).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert!(encoded == frame, "{name}: re-encoded bytes differ");
}

#[test]
fn shared_vectors() {
    let root = vector_dir();
    let manifest = std::fs::read(root.join("manifest.json")).unwrap();
    let manifest: Manifest = serde_json::from_slice(&manifest).unwrap();
    assert!(!manifest.vectors.is_empty());
    for vector in manifest.vectors {
        let bytes = std::fs::read(root.join(&vector.file)).unwrap();
        let name = &vector.name;
        match vector.kind.as_str() {
            "valid" => round_trip(name, &bytes),
            "invalid" => assert!(decode(&bytes).is_err(), "{name}: invalid packet accepted"),
            "sequence" => {
                assert!(!bytes.is_empty(), "{name}: empty sequence");
                let mut frames = bytes.as_slice();
                while !frames.is_empty() {
                    let prefix = frames.first_chunk::<4>().expect(name);
                    let len = frame_len(*prefix).expect(name);
                    let (frame, rest) = frames.split_at_checked(4 + len).expect(name);
                    round_trip(name, frame);
                    frames = rest;
                }
            }
            kind => panic!("{name}: unknown vector kind {kind}"),
        }
    }
}

#[test]
fn shared_fields_preserve_unsigned_values_and_utf8() {
    let read = |file: &str| decode(&std::fs::read(vector_dir().join(file)).unwrap()).unwrap();
    assert_eq!(
        read("vectors/ping.bin"),
        Packet::Ping {
            nonce: 0xfedc_ba98_7654_3210
        }
    );
    assert_eq!(
        read("vectors/rpc_req_json.bin"),
        Packet::RpcReq {
            req_id: 0x89ab_cdef,
            meta: Meta {
                codec: Codec::Json,
                more: false
            },
            method: "window.set_title".into(),
            body: r#"{"title":"世界"}"#.as_bytes().to_vec(),
        }
    );
    let Packet::RpcResp { meta, body, .. } = read("vectors/rpc_resp_json_bin.bin") else {
        panic!("expected RPC response");
    };
    assert_eq!(
        meta,
        Meta {
            codec: Codec::JsonBin,
            more: false
        }
    );
    assert_eq!(
        split_json_bin(&body).unwrap(),
        (r#"{"name":"图标"}"#, &[0, 0xfe, 0xff][..])
    );
}

#[test]
fn invalid_outbound_packets_are_rejected() {
    let invalid = [
        Packet::Cancel { req_id: 0 },
        Packet::Event {
            topic: "test".into(),
            meta: Meta {
                codec: Codec::Raw,
                more: true,
            },
            body: vec![],
        },
        Packet::RpcResp {
            req_id: 1,
            meta: Meta {
                codec: Codec::JsonBin,
                more: false,
            },
            body: vec![0, 0, 0, 3, b'{', b'}'],
        },
        Packet::Chunk {
            req_id: 1,
            more: true,
            data: vec![1],
        },
    ];
    for packet in invalid {
        assert!(encode(&packet).is_err(), "{packet:?}");
    }
}

#[tokio::test]
async fn dm_business_calls_and_status_require_negotiation_and_an_instance_handler()
-> anyhow::Result<()> {
    use crate::{
        api::server::ServerApi,
        dm::{capabilities, identity::Identity, session::Session as DmSession},
    };
    use serde_json::{Value, json};
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../common/dm-client-vectors/session.json"
    ))?;
    let api = ServerApi::with_token("http://127.0.0.1:65331", "test-token");
    for (enabled, offered) in [(false, true), (true, false), (true, true)] {
        let server = IpcServer::bind().await?;
        let dm = std::sync::Arc::new(DmSession::new(
            Identity::new(&api)?,
            capabilities::for_game("1.21.1", "neoforge", true),
        ));
        let handler = dm.clone();
        let receiver = if enabled {
            server.expect_with_handler("dm", "1.21.1", "neoforge", move |method, codec, body| {
                let handler = handler.clone();
                async move {
                    Ok((
                        codec,
                        serde_json::to_vec(&handler.control(&method, &body).await?)?,
                    ))
                }
            })?
        } else {
            server.expect("dm", "1.21.1", "neoforge")?
        };
        server.set_pid("dm", 42);
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, server.port())).await?;
        let mut features = vec!["lifecycle.v1", "dm.v1", "dm.ticket.v1"];
        if offered {
            features.push("dm.session.v1");
        }
        write_packet(
            &mut stream,
            &Packet::Hello {
                version: 1,
                json: json!({
                    "instanceId":"dm","pid":42,"mcVersion":"1.21.1","loader":"neoforge",
                    "coreVersion":"core","features":features,
                })
                .to_string(),
            },
        )
        .await?;
        assert!(matches!(receive(&mut stream).await, Packet::Hello { .. }));
        let link = timeout(LIMIT, receiver).await??;
        assert_eq!(link.supports("dm.session.v1"), enabled && offered);
        assert_eq!(link.supports("dm.ticket.v1"), enabled && offered);
        write_packet(
            &mut stream,
            &Packet::RpcReq {
                req_id: 2,
                method: "dm.attach".into(),
                meta: JSON,
                body: serde_json::to_vec(&fixture["attach"])?,
            },
        )
        .await?;
        let result = receive(&mut stream).await;
        if enabled && offered {
            let Packet::RpcResp { body, .. } = result else {
                panic!("missing attach reply")
            };
            assert_eq!(serde_json::from_slice::<Value>(&body)?, fixture["attached"]);
        } else {
            assert!(matches!(result,Packet::RpcErr{code,..} if code=="METHOD_NOT_FOUND"));
        }
        let mut status = fixture["attached"].clone();
        status["hostId"] = fixture["attach"]["hostId"].clone();
        status["state"] = json!("Connected");
        status["confirmed"] = json!({"sequence":8});
        write_packet(
            &mut stream,
            &Packet::Event {
                topic: "dm.status".into(),
                meta: JSON,
                body: serde_json::to_vec(&status)?,
            },
        )
        .await?;
        write_packet(&mut stream, &Packet::Ping { nonce: 4321 }).await?;
        assert_eq!(receive(&mut stream).await, Packet::Pong { nonce: 4321 });
        let event = link.events().borrow().dm.clone();
        if enabled && offered {
            assert_eq!(event.as_ref(), Some(&status));
            assert_eq!(
                dm.describe(&status).as_deref(),
                Some("正在托管 · 已确认第8版")
            );
            dm.control("dm.detach", &serde_json::to_vec(&fixture["detach"])?)
                .await?;
            assert!(dm.describe(&status).is_none());
        } else {
            assert_eq!(event, None);
        }
    }
    Ok(())
}
