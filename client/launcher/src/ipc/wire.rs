use anyhow::{Context, Result, bail, ensure};
use std::io::{Cursor, Read};
use std::time::Duration;

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_FRAME_LEN: usize = 256 * 1024;
pub const CHUNK_PAYLOAD_SIZE: usize = 64 * 1024;
pub const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_MESSAGE_FRAMES: usize = MAX_MESSAGE_BYTES / CHUNK_PAYLOAD_SIZE;
pub const MAX_REASSEMBLY_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_ASSEMBLIES: usize = 4;
pub const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
pub const MAX_NAME_LEN: usize = 256;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
pub const PING_INTERVAL: Duration = Duration::from_secs(15);
pub const PONG_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_INFLIGHT_PER_DIR: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Json = 0,
    Raw = 1,
    JsonBin = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub codec: Codec,
    pub more: bool,
}

impl Meta {
    fn decode(bits: u8) -> Result<Self> {
        ensure!(bits & 0xf8 == 0, "reserved IPC meta bits");
        let codec = match bits & 3 {
            0 => Codec::Json,
            1 => Codec::Raw,
            2 => Codec::JsonBin,
            _ => bail!("reserved IPC codec"),
        };
        Ok(Self {
            codec,
            more: bits & 4 != 0,
        })
    }

    fn encode(self) -> u8 {
        self.codec as u8 | (u8::from(self.more) << 2)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Packet {
    Hello {
        version: u16,
        json: String,
    },
    Ping {
        nonce: u64,
    },
    Pong {
        nonce: u64,
    },
    RpcReq {
        req_id: u32,
        meta: Meta,
        method: String,
        body: Vec<u8>,
    },
    RpcResp {
        req_id: u32,
        meta: Meta,
        body: Vec<u8>,
    },
    RpcErr {
        req_id: u32,
        code: String,
        message: String,
    },
    Event {
        meta: Meta,
        topic: String,
        body: Vec<u8>,
    },
    Chunk {
        req_id: u32,
        more: bool,
        data: Vec<u8>,
    },
    Cancel {
        req_id: u32,
    },
}

/// Check the prefix before allocating a buffer for the packet ID and payload.
pub fn frame_len(prefix: [u8; 4]) -> Result<usize> {
    let len = u32::from_be_bytes(prefix) as usize;
    ensure!(
        (1..=MAX_FRAME_LEN).contains(&len),
        "invalid IPC frame length {len}"
    );
    Ok(len)
}

pub fn split_json_bin(body: &[u8]) -> Result<(&str, &[u8])> {
    let (prefix, rest) = body
        .split_first_chunk::<4>()
        .context("missing IPC json_len")?;
    let len = u32::from_be_bytes(*prefix) as usize;
    ensure!((1..=rest.len()).contains(&len), "invalid IPC json_len");
    let (json, raw) = rest.split_at(len);
    Ok((std::str::from_utf8(json)?, raw))
}

/// A multiframe body can split even a single UTF-8 character.
pub fn validate_body(codec: Codec, body: &[u8]) -> Result<()> {
    match codec {
        Codec::Json => {
            ensure!(!body.is_empty(), "empty IPC JSON body");
            std::str::from_utf8(body)?;
        }
        Codec::Raw => {}
        Codec::JsonBin => {
            split_json_bin(body)?;
        }
    }
    Ok(())
}

pub(super) fn validate_name(name: &str) -> Result<()> {
    ensure!(
        (1..=MAX_NAME_LEN).contains(&name.len()),
        "invalid IPC name length"
    );
    Ok(())
}

fn validate_fragment(more: bool, data: &[u8]) -> Result<()> {
    ensure!(
        (1..=CHUNK_PAYLOAD_SIZE).contains(&data.len()),
        "invalid IPC fragment length"
    );
    ensure!(
        !more || data.len() == CHUNK_PAYLOAD_SIZE,
        "short non-final IPC fragment"
    );
    Ok(())
}

impl Packet {
    pub(super) fn validate(&self) -> Result<()> {
        let req_id = match self {
            Self::Hello { .. } | Self::Ping { .. } | Self::Pong { .. } | Self::Event { .. } => None,
            Self::RpcReq { req_id, .. }
            | Self::RpcResp { req_id, .. }
            | Self::RpcErr { req_id, .. }
            | Self::Chunk { req_id, .. }
            | Self::Cancel { req_id } => Some(*req_id),
        };
        ensure!(req_id != Some(0), "zero IPC request ID");
        match self {
            Self::Hello { json, .. } => ensure!(!json.is_empty(), "empty IPC Hello"),
            Self::RpcReq { method, .. } => validate_name(method)?,
            Self::RpcErr { code, .. } => validate_name(code)?,
            Self::Event { meta, topic, body } => {
                ensure!(!meta.more, "fragmented IPC event");
                validate_name(topic)?;
                validate_body(meta.codec, body)?;
            }
            Self::Chunk { more, data, .. } => validate_fragment(*more, data)?,
            _ => {}
        }
        if let Self::RpcReq { meta, body, .. } | Self::RpcResp { meta, body, .. } = self {
            if meta.more {
                validate_fragment(true, body)?;
            } else {
                ensure!(body.len() <= CHUNK_PAYLOAD_SIZE, "oversized IPC RPC body");
                validate_body(meta.codec, body)?;
            }
        }
        Ok(())
    }
}

fn write_name(out: &mut Vec<u8>, name: &str) {
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(name.as_bytes());
}

pub fn encode(packet: &Packet) -> Result<Vec<u8>> {
    packet.validate()?;
    let (id, len) = match packet {
        Packet::Hello { json, .. } => (0, 3 + json.len()),
        Packet::Ping { .. } => (1, 9),
        Packet::Pong { .. } => (2, 9),
        Packet::RpcReq { method, body, .. } => (3, 8 + method.len() + body.len()),
        Packet::RpcResp { body, .. } => (4, 6 + body.len()),
        Packet::RpcErr { code, message, .. } => (5, 7 + code.len() + message.len()),
        Packet::Event { topic, body, .. } => (6, 4 + topic.len() + body.len()),
        Packet::Chunk { data, .. } => (7, 6 + data.len()),
        Packet::Cancel { .. } => (8, 5),
    };
    ensure!(len <= MAX_FRAME_LEN, "oversized IPC frame");
    let mut out = Vec::with_capacity(4 + len);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.push(id);
    match packet {
        Packet::Hello { version, json } => {
            out.extend_from_slice(&version.to_be_bytes());
            out.extend_from_slice(json.as_bytes());
        }
        Packet::Ping { nonce } | Packet::Pong { nonce } => {
            out.extend_from_slice(&nonce.to_be_bytes())
        }
        Packet::RpcReq {
            req_id,
            meta,
            method,
            body,
        } => {
            out.extend_from_slice(&req_id.to_be_bytes());
            out.push(meta.encode());
            write_name(&mut out, method);
            out.extend_from_slice(body);
        }
        Packet::RpcResp { req_id, meta, body } => {
            out.extend_from_slice(&req_id.to_be_bytes());
            out.push(meta.encode());
            out.extend_from_slice(body);
        }
        Packet::RpcErr {
            req_id,
            code,
            message,
        } => {
            out.extend_from_slice(&req_id.to_be_bytes());
            write_name(&mut out, code);
            out.extend_from_slice(message.as_bytes());
        }
        Packet::Event { meta, topic, body } => {
            out.push(meta.encode());
            write_name(&mut out, topic);
            out.extend_from_slice(body);
        }
        Packet::Chunk { req_id, more, data } => {
            out.extend_from_slice(&req_id.to_be_bytes());
            out.push(u8::from(*more));
            out.extend_from_slice(data);
        }
        Packet::Cancel { req_id } => out.extend_from_slice(&req_id.to_be_bytes()),
    }
    debug_assert_eq!(out.len(), 4 + len);
    Ok(out)
}

fn read<const N: usize>(input: &mut Cursor<&[u8]>) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_name(input: &mut Cursor<&[u8]>) -> Result<String> {
    let len = u16::from_be_bytes(read(input)?) as usize;
    ensure!((1..=MAX_NAME_LEN).contains(&len), "invalid IPC name length");
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    Ok(String::from_utf8(bytes)?)
}

fn remaining<'a>(input: &Cursor<&'a [u8]>) -> &'a [u8] {
    &input.get_ref()[input.position() as usize..]
}

/// Decode exactly one frame, including its length prefix.
pub fn decode(frame: &[u8]) -> Result<Packet> {
    let mut input = Cursor::new(frame);
    let len = frame_len(read(&mut input)?)?;
    ensure!(frame.len() == 4 + len, "IPC frame length mismatch");
    let [id] = read(&mut input)?;
    let packet = match id {
        0 => Packet::Hello {
            version: u16::from_be_bytes(read(&mut input)?),
            json: std::str::from_utf8(remaining(&input))?.to_owned(),
        },
        1 => Packet::Ping {
            nonce: u64::from_be_bytes(read(&mut input)?),
        },
        2 => Packet::Pong {
            nonce: u64::from_be_bytes(read(&mut input)?),
        },
        3 => Packet::RpcReq {
            req_id: u32::from_be_bytes(read(&mut input)?),
            meta: Meta::decode(read::<1>(&mut input)?[0])?,
            method: read_name(&mut input)?,
            body: remaining(&input).to_vec(),
        },
        4 => Packet::RpcResp {
            req_id: u32::from_be_bytes(read(&mut input)?),
            meta: Meta::decode(read::<1>(&mut input)?[0])?,
            body: remaining(&input).to_vec(),
        },
        5 => Packet::RpcErr {
            req_id: u32::from_be_bytes(read(&mut input)?),
            code: read_name(&mut input)?,
            message: std::str::from_utf8(remaining(&input))?.to_owned(),
        },
        6 => Packet::Event {
            meta: Meta::decode(read::<1>(&mut input)?[0])?,
            topic: read_name(&mut input)?,
            body: remaining(&input).to_vec(),
        },
        7 => {
            let req_id = u32::from_be_bytes(read(&mut input)?);
            let [flags] = read(&mut input)?;
            ensure!(flags <= 1, "reserved IPC chunk flags");
            Packet::Chunk {
                req_id,
                more: flags == 1,
                data: remaining(&input).to_vec(),
            }
        }
        8 => Packet::Cancel {
            req_id: u32::from_be_bytes(read(&mut input)?),
        },
        _ => bail!("unknown IPC packet ID {id}"),
    };
    if matches!(
        packet,
        Packet::Ping { .. } | Packet::Pong { .. } | Packet::Cancel { .. }
    ) {
        ensure!(remaining(&input).is_empty(), "trailing IPC packet bytes");
    }
    packet.validate()?;
    Ok(packet)
}
