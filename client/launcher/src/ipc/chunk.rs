use super::wire::{
    CHUNK_IDLE_TIMEOUT, CHUNK_PAYLOAD_SIZE, Codec, MAX_ASSEMBLIES, MAX_MESSAGE_BYTES,
    MAX_MESSAGE_FRAMES, MAX_REASSEMBLY_BYTES, Meta, Packet, validate_body,
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, VecDeque};
use tokio::time::Instant;

const CONTROL_LIMIT: usize = 256;
const RESERVED_CONTROL: usize = 16;
const HIGH_BURST: usize = 8;
const BULK_LIMIT: usize = 64;
const OUTBOUND_BYTES: usize = 64 * 1024 * 1024;

struct Transfer {
    id: u32,
    method: Option<String>,
    codec: Codec,
    body: Vec<u8>,
    offset: usize,
}

impl Transfer {
    fn next(&mut self) -> Packet {
        let start = self.offset;
        self.offset = (start + CHUNK_PAYLOAD_SIZE).min(self.body.len());
        let data = self.body[start..self.offset].to_vec();
        let more = self.offset < self.body.len();
        if start != 0 {
            return Packet::Chunk {
                req_id: self.id,
                more,
                data,
            };
        }
        let meta = Meta {
            codec: self.codec,
            more,
        };
        match self.method.take() {
            Some(method) => Packet::RpcReq {
                req_id: self.id,
                meta,
                method,
                body: data,
            },
            None => Packet::RpcResp {
                req_id: self.id,
                meta,
                body: data,
            },
        }
    }
}

#[derive(Default)]
pub(super) struct Outbox {
    high: VecDeque<Packet>,
    bulk: VecDeque<Transfer>,
    retained: usize,
    high_burst: usize,
    #[cfg(test)]
    queued_at: HashMap<u32, Instant>,
    #[cfg(test)]
    pub(super) wait_micros: Vec<u128>,
}

impl Outbox {
    pub fn control(&mut self, packet: Packet) -> Result<()> {
        ensure!(self.high.len() < CONTROL_LIMIT, "IPC control queue full");
        self.high.push_back(packet);
        Ok(())
    }

    pub fn message(
        &mut self,
        id: u32,
        method: Option<String>,
        codec: Codec,
        body: Vec<u8>,
    ) -> Result<()> {
        let shutdown =
            method.as_deref() == Some("lifecycle.shutdown") && body.len() <= CHUNK_PAYLOAD_SIZE;
        let limit = OUTBOUND_BYTES + if shutdown { CHUNK_PAYLOAD_SIZE } else { 0 };
        ensure!(
            body.capacity() <= limit.saturating_sub(self.retained),
            "IPC BUSY"
        );
        if body.len() <= CHUNK_PAYLOAD_SIZE {
            ensure!(
                shutdown || self.high.len() < CONTROL_LIMIT - RESERVED_CONTROL,
                "IPC BUSY"
            );
            let meta = Meta { codec, more: false };
            let packet = match method {
                Some(method) => Packet::RpcReq {
                    req_id: id,
                    meta,
                    method,
                    body,
                },
                None => Packet::RpcResp {
                    req_id: id,
                    meta,
                    body,
                },
            };
            #[cfg(test)]
            if matches!(&packet, Packet::RpcReq { method, body, .. } if method == "test.echo" && body.len() == 2)
            {
                self.queued_at.insert(id, Instant::now());
            }
            let capacity = body_capacity(&packet);
            self.control(packet)?;
            self.retained += capacity;
            return Ok(());
        }
        ensure!(self.bulk.len() < BULK_LIMIT, "IPC BUSY");
        self.retained += body.capacity();
        self.bulk.push_back(Transfer {
            id,
            method,
            codec,
            body,
            offset: 0,
        });
        Ok(())
    }

    /// Once the writer takes a frame it finishes that frame before any Cancel.
    pub fn pop(&mut self) -> Option<Packet> {
        if !self.high.is_empty() && (self.bulk.is_empty() || self.high_burst < HIGH_BURST) {
            self.high_burst = (self.high_burst + 1).min(HIGH_BURST);
            let packet = self.high.pop_front().unwrap();
            #[cfg(test)]
            if let Packet::RpcReq { req_id, .. } = &packet
                && let Some(start) = self.queued_at.remove(req_id)
            {
                self.wait_micros.push(start.elapsed().as_micros());
            }
            self.retained -= body_capacity(&packet);
            return Some(packet);
        }
        let mut transfer = self.bulk.pop_front()?;
        self.high_burst = 0;
        let packet = transfer.next();
        if transfer.offset < transfer.body.len() {
            self.bulk.push_back(transfer);
        } else {
            self.retained -= transfer.body.capacity();
        }
        Some(packet)
    }

    /// Returns true if the first frame was still queued and nothing reached the peer.
    pub fn remove(&mut self, id: u32) -> bool {
        if let Some(index) = self.high.iter().position(|packet| {
            matches!(packet, Packet::RpcReq { req_id, .. } | Packet::RpcResp { req_id, .. } | Packet::RpcErr { req_id, .. } if *req_id == id)
        }) {
            let packet = self.high.remove(index).unwrap();
            self.retained -= body_capacity(&packet);
            return true;
        }
        if let Some(index) = self.bulk.iter().position(|transfer| transfer.id == id) {
            let transfer = self.bulk.remove(index).unwrap();
            self.retained -= transfer.body.capacity();
            return transfer.offset == 0;
        }
        false
    }
}

fn body_capacity(packet: &Packet) -> usize {
    match packet {
        Packet::RpcReq { body, .. } | Packet::RpcResp { body, .. } => body.capacity(),
        _ => 0,
    }
}

pub(super) struct Message {
    pub method: Option<String>,
    pub codec: Codec,
    pub body: Vec<u8>,
}

struct Partial {
    method: Option<String>,
    codec: Codec,
    parts: Vec<Vec<u8>>,
    bytes: usize,
    deadline: Instant,
}

pub(super) enum Progress {
    Waiting,
    Busy,
    Complete(Message),
}

#[derive(Default)]
pub(super) struct ChunkAssembler {
    active: HashMap<u32, Partial>,
    retained: usize,
}

impl ChunkAssembler {
    pub fn contains(&self, id: u32) -> bool {
        self.active.contains_key(&id)
    }

    pub fn begin(
        &mut self,
        id: u32,
        method: Option<String>,
        meta: Meta,
        body: Vec<u8>,
    ) -> Result<Progress> {
        ensure!(!self.contains(id), "duplicate IPC fragment start");
        if !meta.more {
            return Ok(Progress::Complete(Message {
                method,
                codec: meta.codec,
                body,
            }));
        }
        if self.active.len() == MAX_ASSEMBLIES || body.len() > MAX_REASSEMBLY_BYTES - self.retained
        {
            return Ok(Progress::Busy);
        }
        self.retained += body.len();
        self.active.insert(
            id,
            Partial {
                method,
                codec: meta.codec,
                bytes: body.len(),
                parts: vec![body],
                deadline: Instant::now() + CHUNK_IDLE_TIMEOUT,
            },
        );
        Ok(Progress::Waiting)
    }

    pub fn append(&mut self, id: u32, more: bool, data: Vec<u8>) -> Result<Progress> {
        let partial = self.active.get_mut(&id).context("orphan IPC chunk")?;
        ensure!(
            partial.bytes + data.len() <= MAX_MESSAGE_BYTES
                && partial.parts.len() + 1 + usize::from(more) <= MAX_MESSAGE_FRAMES,
            "oversized IPC message"
        );
        if data.len() > MAX_REASSEMBLY_BYTES - self.retained {
            self.remove(id);
            return Ok(Progress::Busy);
        }
        self.retained += data.len();
        partial.bytes += data.len();
        partial.parts.push(data);
        partial.deadline = Instant::now() + CHUNK_IDLE_TIMEOUT;
        if more {
            return Ok(Progress::Waiting);
        }
        // The sole reader merges one message at a time, using at most 32 MiB extra.
        let partial = self.remove(id).unwrap();
        let mut body = Vec::new();
        if body.try_reserve_exact(partial.bytes).is_err() {
            return Ok(Progress::Busy);
        }
        for part in partial.parts {
            body.extend_from_slice(&part);
        }
        validate_body(partial.codec, &body)?;
        Ok(Progress::Complete(Message {
            method: partial.method,
            codec: partial.codec,
            body,
        }))
    }

    pub fn discard(&mut self, id: u32) {
        self.remove(id);
    }

    fn remove(&mut self, id: u32) -> Option<Partial> {
        let partial = self.active.remove(&id)?;
        self.retained -= partial.bytes;
        Some(partial)
    }

    pub fn expired(&self, now: Instant) -> Vec<u32> {
        self.active
            .iter()
            .filter_map(|(&id, partial)| (partial.deadline <= now).then_some(id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: Meta = Meta {
        codec: Codec::Raw,
        more: true,
    };

    fn start(chunks: &mut ChunkAssembler, id: u32) -> Progress {
        chunks
            .begin(id, None, FIRST, vec![1; CHUNK_PAYLOAD_SIZE])
            .unwrap()
    }

    #[test]
    fn cancel_before_and_after_first_frame() {
        let mut queue = Outbox::default();
        for id in [1, 3] {
            queue
                .message(
                    id,
                    Some("echo".into()),
                    Codec::Raw,
                    vec![0; MAX_MESSAGE_BYTES],
                )
                .unwrap();
        }
        assert!(
            queue
                .message(5, None, Codec::Raw, vec![0; CHUNK_PAYLOAD_SIZE + 1])
                .is_err()
        );
        queue
            .message(
                7,
                Some("lifecycle.shutdown".into()),
                Codec::Json,
                b"{}".to_vec(),
            )
            .unwrap();
        assert!(queue.message(9, None, Codec::Raw, vec![1]).is_err());
        assert!(matches!(
            queue.pop(),
            Some(Packet::RpcReq { req_id: 7, .. })
        ));
        assert!(queue.remove(1));
        assert!(matches!(
            queue.pop(),
            Some(Packet::RpcReq {
                req_id: 3,
                meta: FIRST,
                ..
            })
        ));
        assert!(!queue.remove(3));
        assert_eq!(queue.retained, 0);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn high_priority_and_round_robin_both_make_progress() {
        let mut queue = Outbox::default();
        for id in [1, 3] {
            queue
                .message(id, None, Codec::Raw, vec![0; 2 * CHUNK_PAYLOAD_SIZE])
                .unwrap();
        }
        assert!(matches!(
            queue.pop(),
            Some(Packet::RpcResp { req_id: 1, .. })
        ));
        for nonce in 0..=HIGH_BURST {
            queue
                .control(Packet::Ping {
                    nonce: nonce as u64,
                })
                .unwrap();
        }
        for nonce in 0..HIGH_BURST {
            assert_eq!(
                queue.pop(),
                Some(Packet::Ping {
                    nonce: nonce as u64
                })
            );
        }
        assert!(matches!(
            queue.pop(),
            Some(Packet::RpcResp { req_id: 3, .. })
        ));
        assert!(matches!(queue.pop(), Some(Packet::Ping { .. })));
        for id in [1, 3] {
            assert!(
                matches!(queue.pop(), Some(Packet::Chunk { req_id, more: false, .. }) if req_id == id)
            );
        }
        assert_eq!(queue.retained, 0);
    }

    #[test]
    fn assembly_slots_and_idle_deadlines_are_released() {
        let mut chunks = ChunkAssembler::default();
        for id in 1..=MAX_ASSEMBLIES as u32 {
            assert!(matches!(start(&mut chunks, id), Progress::Waiting));
        }
        assert!(matches!(start(&mut chunks, 7), Progress::Busy));
        chunks.discard(1);
        assert!(matches!(start(&mut chunks, 7), Progress::Waiting));
        let deadline = chunks.active[&7].deadline;
        assert!(
            !chunks
                .expired(deadline - std::time::Duration::from_nanos(1))
                .contains(&7)
        );
        assert!(chunks.expired(deadline).contains(&7));
        for id in chunks.expired(deadline) {
            chunks.discard(id);
        }
        assert_eq!(chunks.retained, 0);
        assert!(chunks.append(7, false, vec![1]).is_err());
    }

    #[test]
    fn two_maximum_messages_and_shared_budget() {
        let mut chunks = ChunkAssembler::default();
        for id in [1, 3] {
            start(&mut chunks, id);
            for _ in 1..MAX_MESSAGE_FRAMES - 1 {
                chunks
                    .append(id, true, vec![1; CHUNK_PAYLOAD_SIZE])
                    .unwrap();
            }
        }
        assert!(chunks.append(1, true, vec![1; CHUNK_PAYLOAD_SIZE]).is_err());
        assert!(matches!(start(&mut chunks, 5), Progress::Waiting));
        assert!(matches!(
            chunks.append(5, true, vec![1; CHUNK_PAYLOAD_SIZE]).unwrap(),
            Progress::Waiting
        ));
        assert!(matches!(
            chunks.append(5, false, vec![1]).unwrap(),
            Progress::Busy
        ));
        assert!(!chunks.contains(5));
        for id in [1, 3] {
            let Progress::Complete(message) = chunks
                .append(id, false, vec![1; CHUNK_PAYLOAD_SIZE])
                .unwrap()
            else {
                panic!("expected full 32 MiB message");
            };
            assert_eq!(message.body.len(), MAX_MESSAGE_BYTES);
        }
        assert_eq!(chunks.retained, 0);
    }
}
