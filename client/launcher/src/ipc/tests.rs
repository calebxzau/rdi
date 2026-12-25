use super::wire::{Codec, Meta, Packet, decode, encode, frame_len, split_json_bin};
use serde::Deserialize;
use std::path::Path;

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
