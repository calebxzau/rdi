use super::chunk::{ChunkAssembler, Outbox, Progress};
use super::wire::{
    Codec, MAX_INFLIGHT_PER_DIR, MAX_MESSAGE_BYTES, PING_INTERVAL, PONG_TIMEOUT, Packet, decode,
    encode, frame_len, validate_body, validate_name,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, interval, sleep, timeout};

pub(super) async fn read_packet(input: &mut (impl AsyncRead + Unpin)) -> Result<Packet> {
    let mut prefix = [0; 4];
    input.read_exact(&mut prefix).await?;
    let mut frame = vec![0; 4 + frame_len(prefix)?];
    frame[..4].copy_from_slice(&prefix);
    input.read_exact(&mut frame[4..]).await?;
    decode(&frame)
}

pub(super) async fn write_packet(
    output: &mut (impl AsyncWrite + Unpin),
    packet: &Packet,
) -> Result<()> {
    output.write_all(&encode(packet)?).await?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Status {
    pub ready: bool,
    pub operations: Arc<[String]>,
    pub responsive: bool,
    pub closed: bool,
    pub progress: Option<Value>,
    pub state: Option<Value>,
    pub dm: Option<Value>,
}

type Reply = Result<(Codec, Vec<u8>)>;
type Responder = oneshot::Sender<Reply>;
pub(super) type Handler = Arc<
    dyn Fn(String, Codec, Vec<u8>) -> Pin<Box<dyn Future<Output = Reply> + Send>> + Send + Sync,
>;

const RETIRED_LIMIT: usize = 1024;

struct State {
    next_id: u32,
    pending: HashMap<u32, Responder>,
    incoming: HashMap<u32, Option<AbortHandle>>,
    retired: VecDeque<u32>,
    outgoing: Outbox,
    chunks: ChunkAssembler,
    ping: Option<u64>,
    closed: bool,
}

impl State {
    fn next_id(&mut self) -> u32 {
        loop {
            let id = self.next_id;
            self.next_id = id.wrapping_add(2);
            if !self.pending.contains_key(&id) && !self.retired.contains(&id) {
                return id;
            }
        }
    }

    fn retire(&mut self, id: u32) {
        if self.retired.len() == RETIRED_LIMIT {
            self.retired.pop_front();
        }
        self.retired.push_back(id);
    }

    fn finish(&mut self, id: u32, result: Reply) -> Result<()> {
        if self.retired.contains(&id) {
            return Ok(());
        }
        let responder = self
            .pending
            .remove(&id)
            .context("unknown IPC response ID")?;
        self.chunks.discard(id);
        self.outgoing.remove(id);
        self.retire(id);
        let _ = responder.send(result);
        Ok(())
    }

    fn reject(&mut self, req_id: u32, code: &str, message: &str) -> Result<()> {
        self.chunks.discard(req_id);
        self.incoming.remove(&req_id);
        self.retire(req_id);
        self.outgoing.control(Packet::RpcErr {
            req_id,
            code: code.into(),
            message: message.into(),
        })
    }

    fn fail_assembly(&mut self, id: u32, code: &str) -> Result<()> {
        if id % 2 == 0 {
            self.reject(id, code, "IPC reassembly unavailable")
        } else {
            self.finish(id, Err(anyhow::anyhow!("IPC {code}")))?;
            self.outgoing.control(Packet::Cancel { req_id: id })
        }
    }

    fn cancel(&mut self, id: u32) -> Result<()> {
        if id % 2 == 1 {
            return self.finish(id, Err(anyhow::anyhow!("IPC CANCELLED")));
        }
        self.outgoing.remove(id);
        if let Some(task) = self.incoming.remove(&id) {
            if let Some(task) = task {
                task.abort();
            }
            self.chunks.discard(id);
            self.retire(id);
        } else {
            ensure!(self.retired.contains(&id), "unknown IPC cancellation ID");
        }
        Ok(())
    }
}

struct Shared {
    features: Vec<&'static str>,
    handler: Option<Handler>,
    state: Mutex<State>,
    status: watch::Sender<Status>,
    writable: Notify,
}

#[derive(Clone)]
pub struct Session(Arc<Shared>);

impl Session {
    pub(super) fn start(
        stream: TcpStream,
        features: Vec<&'static str>,
        handler: Option<Handler>,
    ) -> Self {
        let status = Status {
            ready: false,
            operations: Arc::default(),
            responsive: true,
            closed: false,
            progress: None,
            dm: None,
            state: None,
        };
        let session = Self(Arc::new(Shared {
            features,
            handler,
            state: Mutex::new(State {
                next_id: 1,
                pending: HashMap::new(),
                incoming: HashMap::new(),
                retired: VecDeque::new(),
                outgoing: Outbox::default(),
                chunks: ChunkAssembler::default(),
                ping: None,
                closed: false,
            }),
            status: watch::channel(status).0,
            writable: Notify::new(),
        }));
        tokio::spawn(session.clone().run(stream));
        session
    }

    pub fn events(&self) -> watch::Receiver<Status> {
        self.0.status.subscribe()
    }

    pub fn supports(&self, feature: &str) -> bool {
        self.0.features.contains(&feature)
    }

    pub fn close(&self) {
        let mut state = self.0.state.lock().unwrap();
        if state.closed {
            return;
        }
        state.closed = true;
        state.outgoing = Outbox::default();
        state.chunks = ChunkAssembler::default();
        for handler in state.incoming.drain().filter_map(|(_, handler)| handler) {
            handler.abort();
        }
        self.0.status.send_modify(|status| {
            status.closed = true;
            status.responsive = false;
        });
        for (_, pending) in state.pending.drain() {
            let _ = pending.send(Err(anyhow::anyhow!("IPC connection closed")));
        }
    }

    #[cfg(test)]
    pub(super) fn take_queue_samples(&self) -> Vec<u128> {
        std::mem::take(&mut self.0.state.lock().unwrap().outgoing.wait_micros)
    }

    pub async fn call(&self, method: &str, codec: Codec, body: Vec<u8>, limit: Duration) -> Reply {
        ensure!(body.len() <= MAX_MESSAGE_BYTES, "IPC PAYLOAD_TOO_LARGE");
        validate_name(method)?;
        validate_body(codec, &body)?;
        let (sender, receiver) = oneshot::channel();
        let id = {
            let mut state = self.0.state.lock().unwrap();
            ensure!(!state.closed, "IPC connection closed");
            let shutdown = method == "lifecycle.shutdown";
            ensure!(
                shutdown || self.0.status.borrow().responsive,
                "IPC peer unresponsive"
            );
            let reserve = usize::from(!shutdown);
            ensure!(
                state.pending.len() < MAX_INFLIGHT_PER_DIR - reserve,
                "IPC BUSY"
            );
            let req_id = state.next_id();
            state
                .outgoing
                .message(req_id, Some(method.to_owned()), codec, body)?;
            state.pending.insert(req_id, sender);
            req_id
        };
        self.0.writable.notify_one();
        let _cancel = CancelOnDrop { session: self, id };
        timeout(limit, receiver)
            .await
            .context("IPC TIMEOUT")?
            .context("IPC connection closed")?
    }

    async fn run(self, stream: TcpStream) {
        let (mut input, mut output) = stream.into_split();
        let mut status = self.events();
        let result = tokio::select! {
            result = self.read_loop(&mut input) => result,
            result = self.write_loop(&mut output) => result,
            result = self.heartbeat() => result,
            result = self.expire_chunks() => result,
            _ = status.wait_for(|status| status.closed) => Ok(()),
        };
        if let Err(error) = result {
            tracing::warn!(%error, "IPC connection ended");
        }
        self.close();
    }

    async fn write_loop(&self, output: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        loop {
            let packet = {
                let mut state = self.0.state.lock().unwrap();
                let packet = state.outgoing.pop();
                let completed = match &packet {
                    Some(Packet::RpcResp { req_id, .. }) => Some(*req_id),
                    Some(Packet::Chunk {
                        req_id,
                        more: false,
                        ..
                    }) if req_id % 2 == 0 => Some(*req_id),
                    _ => None,
                };
                if let Some(id) = completed {
                    state.incoming.remove(&id);
                    state.retire(id);
                }
                packet
            };
            if let Some(packet) = packet {
                write_packet(output, &packet).await?;
            } else {
                self.0.writable.notified().await;
            }
        }
    }

    async fn expire_chunks(&self) -> Result<()> {
        let mut timer = interval(Duration::from_millis(250));
        loop {
            timer.tick().await;
            let mut state = self.0.state.lock().unwrap();
            for id in state.chunks.expired(Instant::now()) {
                state.fail_assembly(id, "TIMEOUT")?;
                self.0.writable.notify_one();
            }
        }
    }

    async fn heartbeat(&self) -> Result<()> {
        let mut timer = interval(PING_INTERVAL);
        timer.tick().await;
        let mut nonce = 0u64;
        loop {
            timer.tick().await;
            {
                let mut state = self.0.state.lock().unwrap();
                nonce = nonce.wrapping_add(1);
                state.ping = Some(nonce);
                state.outgoing.control(Packet::Ping { nonce })?;
            }
            self.0.writable.notify_one();
            sleep(PONG_TIMEOUT).await;
            let state = self.0.state.lock().unwrap();
            if !state.closed && state.ping == Some(nonce) {
                self.0
                    .status
                    .send_modify(|status| status.responsive = false);
            }
        }
    }

    async fn read_loop(&self, input: &mut (impl AsyncRead + Unpin)) -> Result<()> {
        loop {
            let packet = read_packet(input).await?;
            let mut state = self.0.state.lock().unwrap();
            if state.closed {
                return Ok(());
            }
            match packet {
                Packet::Hello { .. } => bail!("unexpected IPC Hello"),
                Packet::Ping { nonce } => state.outgoing.control(Packet::Pong { nonce })?,
                Packet::Pong { nonce } => {
                    if state.ping == Some(nonce) {
                        state.ping = None;
                        self.0.status.send_modify(|status| status.responsive = true);
                    }
                }
                Packet::RpcReq {
                    req_id,
                    meta,
                    method,
                    body,
                } => {
                    ensure!(
                        req_id % 2 == 0
                            && !state.retired.contains(&req_id)
                            && !state.incoming.contains_key(&req_id)
                            && !state.chunks.contains(req_id),
                        "unexpected or repeated IPC request ID"
                    );
                    if self.0.handler.is_none() {
                        state.reject(req_id, "METHOD_NOT_FOUND", "Unknown launcher method")?;
                    } else if state.incoming.len() >= MAX_INFLIGHT_PER_DIR
                        || !self.0.status.borrow().responsive
                    {
                        state.reject(req_id, "BUSY", "Launcher unavailable")?;
                    } else {
                        state.incoming.insert(req_id, None);
                        let progress = state.chunks.begin(req_id, Some(method), meta, body)?;
                        self.receive_message(&mut state, req_id, progress)?;
                    }
                }
                Packet::RpcResp { req_id, meta, body } => {
                    if state.retired.contains(&req_id) {
                        continue;
                    }
                    ensure!(
                        state.pending.contains_key(&req_id),
                        "unexpected IPC response ID"
                    );
                    state.outgoing.remove(req_id);
                    let progress = state.chunks.begin(req_id, None, meta, body)?;
                    self.receive_message(&mut state, req_id, progress)?;
                }
                Packet::RpcErr {
                    req_id,
                    code,
                    message,
                } => {
                    state.finish(req_id, Err(anyhow::anyhow!("IPC {code}: {message}")))?;
                }
                Packet::Event { meta, topic, body } => self.event(meta.codec, &topic, &body)?,
                Packet::Chunk { req_id, more, data } => {
                    if state.retired.contains(&req_id) {
                        continue;
                    }
                    let progress = state.chunks.append(req_id, more, data)?;
                    self.receive_message(&mut state, req_id, progress)?;
                }
                Packet::Cancel { req_id } => state.cancel(req_id)?,
            }
            self.0.writable.notify_one();
        }
    }

    fn receive_message(&self, state: &mut State, req_id: u32, progress: Progress) -> Result<()> {
        let message = match progress {
            Progress::Waiting => return Ok(()),
            Progress::Busy => return state.fail_assembly(req_id, "BUSY"),
            Progress::Complete(message) => message,
        };
        let Some(method) = message.method else {
            return state.finish(req_id, Ok((message.codec, message.body)));
        };
        let Some(handler) = self.0.handler.clone() else {
            return state.reject(req_id, "METHOD_NOT_FOUND", "Unknown launcher method");
        };
        if method.starts_with("dm.") && (!self.supports("dm.v1")
            || (method != "dm.inspect" && !self.supports("dm.session.v1"))
            || (method == "dm.ticket" && !self.supports("dm.ticket.v1"))) {
            return state.reject(req_id, "METHOD_NOT_FOUND", "DM method not negotiated");
        }
        if !self.0.status.borrow().responsive {
            return state.reject(req_id, "BUSY", "Launcher unavailable");
        }
        let session = self.clone();
        let task = tokio::spawn(async move {
            let reply = handler(method, message.codec, message.body).await;
            let mut state = session.0.state.lock().unwrap();
            if !state.incoming.contains_key(&req_id) {
                return;
            }
            let queued = match reply {
                Ok((_, body)) if body.len() > MAX_MESSAGE_BYTES => {
                    state.reject(req_id, "PAYLOAD_TOO_LARGE", "IPC response too large")
                }
                Ok((codec, body)) if validate_body(codec, &body).is_err() => {
                    state.reject(req_id, "INTERNAL_ERROR", "Invalid IPC response")
                }
                Ok((codec, body)) => match state.outgoing.message(req_id, None, codec, body) {
                    Ok(()) => Ok(()),
                    Err(_) => state.reject(req_id, "BUSY", "IPC response unavailable"),
                },
                Err(error) => {
                    tracing::warn!(%error, "IPC RPC handler failed");
                    state.reject(req_id, "INTERNAL_ERROR", "Launcher request failed")
                }
            };
            if queued.is_err() {
                drop(state);
                session.close();
            } else {
                session.0.writable.notify_one();
            }
        });
        state.incoming.insert(req_id, Some(task.abort_handle()));
        Ok(())
    }

    fn event(&self, codec: Codec, topic: &str, body: &[u8]) -> Result<()> {
        if topic == "dm.status" {
            if self.supports("dm.session.v1") && codec == Codec::Json && body.len() <= 8192 {
                let value: Value = serde_json::from_slice(body)?;
                ensure!(value.is_object(), "invalid DM status");
                self.0.status.send_modify(|s| s.dm = Some(value));
            }
            return Ok(());
        }
        if !matches!(
            topic,
            "lifecycle.ready"
                | "lifecycle.state"
                | "lifecycle.shutdown_progress"
                | "lifecycle.crash"
        ) {
            return Ok(());
        }
        ensure!(codec == Codec::Json, "invalid IPC lifecycle codec");
        let value: Value = serde_json::from_slice(body)?;
        ensure!(value.is_object(), "invalid IPC lifecycle event");
        let operations = if topic == "lifecycle.ready" && self.supports("game.v1") {
            let names: Vec<String> = serde_json::from_value(value["operations"].clone())
                .context("invalid game operation list")?;
            ensure!(names.len() <= 256, "too many game operations");
            for name in &names {
                validate_name(name)?;
            }
            Arc::from(names)
        } else {
            Arc::default()
        };
        self.0.status.send_modify(|status| match topic {
            "lifecycle.ready" => {
                status.ready = true;
                status.operations = operations;
            }
            "lifecycle.state" => {
                if value["state"] == "singleplayer"
                    && !status
                        .state
                        .as_ref()
                        .is_some_and(|s| s["state"] == "singleplayer")
                {
                    status.progress = None;
                }
                status.state = Some(value);
            }
            "lifecycle.shutdown_progress" => status.progress = Some(value),
            "lifecycle.crash" => tracing::error!(
                summary = ?value["summary"].as_str(), path = ?value["path"].as_str(), "Minecraft crash report"
            ),
            _ => unreachable!(),
        });
        Ok(())
    }
}

/// Dropping the call future, including on timeout, is also a cancellation.
struct CancelOnDrop<'a> {
    session: &'a Session,
    id: u32,
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        let mut state = self.session.0.state.lock().unwrap();
        if state.pending.remove(&self.id).is_none() {
            return;
        }
        state.retire(self.id);
        state.chunks.discard(self.id);
        if state.outgoing.remove(self.id) {
            return;
        }
        if state
            .outgoing
            .control(Packet::Cancel { req_id: self.id })
            .is_err()
        {
            drop(state);
            self.session.close();
        } else {
            self.session.0.writable.notify_one();
        }
    }
}
