//! One launch owns one binding. RPC cancellation drops a waiter, never the
//! supervisor that owns the blocking operation and its file handles.
use super::{capabilities::Capabilities, identity::Identity, managed::Managed, prefetch};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, bail, ensure};
use rdi_dm::client::layout::WorldLayout;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attach {
    dm_session_id: Uuid,
    account_id: Uuid,
    origin: String,
    host_id: Option<Uuid>,
    layout: String,
    capabilities: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GameTicket {
    account_id: Uuid,
    origin: String,
    aud: String,
    host_id: Option<Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Detach {
    dm_session_id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OperationId {
    dm_session_id: Uuid,
    operation_id: Uuid,
}

pub(super) fn check_id(id: Uuid) -> Result<()> {
    ensure!(
        id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122,
        "DM操作标识无效"
    );
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
enum Outcome {
    Running,
    Cancelling,
    Cancelled,
    Failed(String, Option<String>),
    Completed(Value),
}

impl Outcome {
    fn terminal(&self) -> bool {
        !matches!(self, Self::Running | Self::Cancelling)
    }

    fn result(self) -> Result<Value> {
        match self {
            Self::Completed(value) => Ok(value),
            Self::Failed(message, _) => bail!(message),
            Self::Cancelled => bail!("DM操作已取消"),
            _ => bail!("DM操作尚未结束"),
        }
    }

    fn json(&self, id: &OperationId) -> Value {
        let mut reply = json!({"dmSessionId":id.dm_session_id,"operationId":id.operation_id});
        let state = match self {
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Cancelled => "cancelled",
            Self::Completed(result) => {
                reply["result"] = result.clone();
                "completed"
            }
            Self::Failed(message, reason) => {
                if let Some(reason) = reason {
                    reply["reason"] = json!(reason);
                }
                reply["error"] = json!(message);
                "failed"
            }
        };
        reply["state"] = json!(state);
        reply
    }
}

struct Operation {
    request: Value,
    durable: bool,
    stop: Cancellation,
    outcome: watch::Sender<Outcome>,
}

// Long-running hosts submit many batches per checkpoint. Keep replayable
// receipts until detach, without retaining their tasks, request trees or locks.
const MAX_IN_FLIGHT: usize = 4096;

struct Receipt {
    request: [u8; 32],
    outcome: Box<[u8]>,
}

impl Receipt {
    fn fingerprint(request: &Value) -> Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(request)?).into())
    }

    fn read(&self) -> Result<Outcome> {
        Ok(serde_json::from_slice(&self.outcome)?)
    }
}

impl Operation {
    fn cancel(&self) {
        if self.durable {
            // A disappearing waiter must not turn a submitted write into an
            // apparent cancellation. The transaction owns its own deadline.
            return;
        }
        self.outcome.send_if_modified(|outcome| {
            if !matches!(outcome, Outcome::Running) {
                return false;
            }
            self.stop.cancel();
            *outcome = Outcome::Cancelling;
            true
        });
    }
}

struct Queue {
    worker: Arc<Mutex<Managed>>,
    admission: super::managed::AdmissionSlot,
    runtime: tokio::runtime::Handle,
    tail: Option<watch::Receiver<Outcome>>,
    uncertain: Arc<AtomicBool>,
}

impl Queue {
    // close() may be called on the child watcher, outside any Tokio context.
    // Finish exactly once, even if a detach reply is cancelled by disconnect.
    fn finish(&mut self) {
        if let Some((_, gate)) = self.admission.lock().unwrap().as_ref() {
            gate.stop_accepting_visitors();
        }
        let worker = self.worker.clone();
        let uncertain = self.uncertain.clone();
        let previous = self.tail.take();
        let (outcome, done) = watch::channel(Outcome::Running);
        self.tail = Some(done);
        self.runtime.spawn(async move {
            if let Some(mut pending) = previous {
                let _ = pending.wait_for(Outcome::terminal).await;
            }
            let result = tokio::task::spawn_blocking(move || {
                // A disconnect callback also needs the writer lock. Never
                // await the tunnel while holding it, even on game crashes.
                let tunnel = worker
                    .lock()
                    .map_err(|_| anyhow::anyhow!("房间任务中断"))?
                    .tunnel
                    .take();
                let shutdown = tunnel
                    .map(|t| tokio::runtime::Handle::current().block_on(t.shutdown()))
                    .transpose();
                let pending = worker
                    .lock()
                    .map_err(|_| anyhow::anyhow!("房间任务中断"))?
                    .finish()?;
                shutdown?;
                Ok::<_, anyhow::Error>(pending)
            })
            .await;
            if !matches!(result, Ok(Ok(false))) {
                uncertain.store(true, Ordering::Release);
                tracing::warn!(?result, "房间任务结束时仍有未确认的操作");
            }
            outcome.send_replace(Outcome::Completed(Value::Null));
        });
    }
}

struct Binding {
    request: Attach,
    negotiated: Value,
    operations: HashMap<Uuid, Operation>,
    receipts: HashMap<Uuid, Receipt>,
    queue: Option<Queue>,
    leaving: bool,
}

impl Binding {
    fn make_space(&mut self) -> Result<()> {
        if self.operations.len() < MAX_IN_FLIGHT {
            return Ok(());
        }
        let mut finished = Vec::new();
        for (&id, op) in &self.operations {
            let outcome = op.outcome.borrow();
            if outcome.terminal() {
                finished.push((
                    id,
                    Receipt {
                        request: Receipt::fingerprint(&op.request)?,
                        outcome: serde_json::to_vec(&*outcome)?.into_boxed_slice(),
                    },
                ));
            }
        }
        ensure!(!finished.is_empty(), "同时进行的房间操作过多");
        for (id, receipt) in finished {
            self.operations.remove(&id);
            self.receipts.insert(id, receipt);
        }
        Ok(())
    }

    fn stop(&mut self) {
        if self.leaving {
            return;
        }
        self.leaving = true;
        for task in self.operations.values() {
            task.cancel();
        }
        if let Some(queue) = &mut self.queue {
            queue.finish();
        }
    }

    fn outstanding(&self) -> Vec<watch::Receiver<Outcome>> {
        self.operations
            .values()
            .filter(|op| !op.outcome.borrow().terminal())
            .map(|op| op.outcome.subscribe())
            .chain(self.queue.as_ref().and_then(|queue| queue.tail.clone()))
            .collect()
    }
}

#[derive(Default)]
struct State {
    current: Option<Binding>,
    retired: HashSet<Uuid>,
    closed: bool,
    paused: bool,
}

/// Keep only the outstanding workers' completion signals after the game exits.
/// A session holding credentials should not live in the game history.
#[derive(Default)]
pub(crate) struct Draining(Vec<watch::Receiver<Outcome>>, Arc<AtomicBool>);

impl Draining {
    pub fn uncertain(&self) -> bool {
        self.1.load(Ordering::Acquire)
    }

    pub fn pending(&self) -> bool {
        self.0.iter().any(|op| !op.borrow().terminal())
    }
}

impl State {
    fn binding(&self, id: Uuid) -> Result<&Binding> {
        self.current
            .as_ref()
            .filter(|b| b.request.dm_session_id == id)
            .context("房间会话已切换")
    }
}

pub(crate) struct Session {
    identity: Identity,
    local: Capabilities,
    state: Mutex<State>,
    uncertain: Arc<AtomicBool>,
}

impl Session {
    pub fn new(identity: Identity, local: Capabilities) -> Self {
        Self {
            identity,
            local,
            state: Mutex::default(),
            uncertain: Arc::default(),
        }
    }

    pub fn managed(&self) -> bool {
        self.identity.managed
    }

    fn writer(&self) -> &'static str {
        if self.managed() { "launcher" } else { "game" }
    }

    pub fn verify_identity(&self, account: Uuid, origin: &str) -> Result<()> {
        ensure!(
            account == self.identity.account_id && origin == self.identity.origin,
            "房间账号或服务器与启动时不符"
        );
        Ok(())
    }

    pub fn describe(&self, status: &Value) -> Option<String> {
        if status["dmSessionId"].is_null() || self.validate_status(status).is_err() {
            return None;
        }
        let phase = if status["leaving"] == true {
            "正在退出房间"
        } else {
            match status["state"].as_str()? {
                "Creating" => "正在创建房间",
                "Opening" => "正在打开世界",
                "Guest" => "访客",
                "Recovering" => "正在恢复存档",
                "RecoveryChoice" => "等待选择存档",
                "Connecting" => "正在连接网关",
                "Retrying" => "正在重新连接",
                "Connected" | "Hosting" => "正在托管",
                "Failed" => "房间操作失败",
                _ => return None,
            }
        };
        let mut detail = phase.to_owned();
        if let Some(sequence) = status["confirmed"]["sequence"].as_u64() {
            detail.push_str(&format!(" · 已确认第{sequence}版"));
        }
        if let Some(error) = status["failure"].as_str().filter(|s| !s.trim().is_empty()) {
            detail.push_str(" · ");
            detail.extend(error.chars().filter(|c| !c.is_control()).take(120));
        }
        Some(detail)
    }

    pub fn validate_status(&self, status: &Value) -> Result<()> {
        ensure!(
            status["writer"] == self.writer() && status["layout"].as_str() == self.local.layout,
            "房间存档布局或写入方不符"
        );
        let state = self.state.lock().unwrap();
        ensure!(!state.closed, "房间通信已关闭");
        if !status["dmSessionId"].is_null() {
            let b = state.binding(serde_json::from_value(status["dmSessionId"].clone())?)?;
            ensure!(!b.leaving, "正在退出房间");
            ensure!(
                status["capabilities"] == b.negotiated["capabilities"],
                "游戏回报的房间能力发生变化"
            );
            if let Some(host) = b.request.host_id {
                ensure!(status["hostId"] == host.to_string(), "房间已切换");
            }
        } else {
            ensure!(state.current.is_none(), "游戏尚未确认房间会话");
        }
        Ok(())
    }

    fn attach(&self, request: Attach) -> Result<Value> {
        check_id(request.dm_session_id)?;
        self.verify_identity(request.account_id, &request.origin)?;
        let mut state = self.state.lock().unwrap();
        ensure!(!state.paused, "游戏通信尚未恢复");
        ensure!(
            !state.closed && !state.retired.contains(&request.dm_session_id),
            "房间会话已过期"
        );
        if let Some(active) = &state.current {
            ensure!(
                !active.leaving && active.request == request,
                "房间会话仍在使用中"
            );
            return Ok(active.negotiated.clone());
        }
        ensure!(
            !self.local.requires_launcher() || (self.managed() && self.identity.launcher_tunnel),
            "Minecraft 1.20.1的DM房间需要启动器管理存档和隧道"
        );
        let offered = |name| request.capabilities.iter().any(|op| op == name);
        let same_layout = self.local.layout == Some(request.layout.as_str());
        let mut ops = Vec::new();
        if self.local.join && offered("join") {
            ops.push("join");
        }
        if let Some(host) = self.identity.prefetch_host {
            ensure!(
                request.host_id == Some(host)
                    && same_layout
                    && ops.contains(&"join")
                    && offered("prefetch")
                    && !offered("takeover")
                    && !offered("host"),
                "试验实例只支持访客预下载"
            );
            ops.push("prefetch");
        } else if same_layout && self.local.host && offered("host") {
            ops.push("host");
        }
        if same_layout && self.local.takeover && offered("takeover") && ops.contains(&"host") {
            ops.push("takeover");
        }
        ensure!(
            !ops.is_empty() && (request.host_id.is_some() || ops.contains(&"host")),
            "当前游戏不支持此房间操作"
        );
        ensure!(
            offered("launcherWriter") == self.managed(),
            "启动器和游戏的存档写入方不一致"
        );
        ensure!(
            offered("launcherTunnel") == self.identity.launcher_tunnel,
            "启动器和游戏的房间隧道设置不一致"
        );
        let queue = if self.managed() {
            ensure!(
                same_layout
                    && self.identity.prefetch_host.is_none()
                    && ops.contains(&"join")
                    && ops.contains(&"takeover"),
                "当前游戏无法托管房间"
            );
            ops.extend(["prefetch", "launcherWriter"]);
            if self.identity.launcher_tunnel {
                ops.push("launcherTunnel");
            }
            let managed = Managed::new(request.host_id, WorldLayout::from_id(&request.layout)?);
            Some(Queue {
                admission: managed.admission.clone(),
                worker: Arc::new(Mutex::new(managed)),
                runtime: tokio::runtime::Handle::current(),
                tail: None,
                uncertain: self.uncertain.clone(),
            })
        } else {
            None
        };
        let negotiated = json!({"dmSessionId":request.dm_session_id,"writer":self.writer(),"layout":request.layout,"capabilities":ops});
        state.current = Some(Binding {
            request,
            negotiated: negotiated.clone(),
            operations: HashMap::new(),
            receipts: HashMap::new(),
            queue,
            leaving: false,
        });
        Ok(negotiated)
    }

    async fn detach(&self, id: Uuid) -> Result<Value> {
        check_id(id)?;
        let waiting = {
            let mut state = self.state.lock().unwrap();
            ensure!(!state.closed, "房间通信已关闭");
            // A timed-out attach can arrive after detach. Retire the token even
            // if it was never bound. Never detach a newer, unrelated session.
            if let Some(active) = state.current.as_mut() {
                ensure!(active.request.dm_session_id == id, "房间会话已切换");
                active.stop();
                active.outstanding()
            } else {
                state.retired.insert(id);
                vec![]
            }
        };
        for mut outcome in waiting {
            outcome
                .wait_for(Outcome::terminal)
                .await
                .context("DM任务中断")?;
        }
        let mut state = self.state.lock().unwrap();
        if state
            .current
            .as_ref()
            .is_some_and(|b| b.request.dm_session_id == id)
        {
            state.current = None;
        }
        state.retired.insert(id);
        Ok(json!({"dmSessionId":id,"detached":true}))
    }

    pub fn set_responsive(&self, responsive: bool) {
        self.state.lock().unwrap().paused = !responsive;
    }

    pub fn close(&self) -> Draining {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        let pending = if let Some(active) = state.current.as_mut() {
            active.stop();
            active.outstanding()
        } else {
            Vec::new()
        };
        Draining(pending, self.uncertain.clone())
    }

    pub fn attached(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.closed && state.current.as_ref().is_some_and(|b| !b.leaving)
    }

    // Joining and listing hosts can require a ticket before dm.attach. The
    // process-bound IPC link is already authenticated at that point.
    async fn ticket(&self, request: GameTicket) -> Result<Value> {
        self.verify_identity(request.account_id, &request.origin)?;
        if let Some(host) = request.host_id {
            ensure!(!host.is_nil(), "房间标识无效");
            if let Some(expected) = self.identity.prefetch_host {
                ensure!(host == expected, "房间与启动时不符");
            }
        }
        let check = || -> Result<Option<Uuid>> {
            let state = self.state.lock().unwrap();
            ensure!(!state.closed && !state.paused, "游戏通信已中断");
            if let Some(binding) = state.current.as_ref() {
                ensure!(!binding.leaving, "房间会话已切换");
                if let (Some(host), Some(expected)) = (request.host_id, binding.request.host_id) {
                    ensure!(host == expected, "房间与当前会话不符");
                }
            }
            Ok(state.current.as_ref().map(|b| b.request.dm_session_id))
        };
        let binding = check()?;
        let result = self
            .identity
            .game_ticket(&request.aud, request.host_id)
            .await;
        ensure!(binding == check()?, "取票期间房间已切换");
        match result {
            Ok(ticket) => Ok(json!({"ticket":ticket})),
            Err(e) if e.is::<super::identity::LoginExpired>() => Ok(json!({"loginExpired":true})),
            Err(e) => Err(e),
        }
    }

    pub async fn control(&self, method: &str, body: &[u8]) -> Result<Value> {
        match method {
            "dm.ticket" => self.ticket(serde_json::from_slice(body)?).await,
            "dm.attach" => self.attach(serde_json::from_slice(body)?),
            "dm.detach" => {
                self.detach(serde_json::from_slice::<Detach>(body)?.dm_session_id)
                    .await
            }
            "dm.tunnel.status" => {
                ensure!(self.identity.launcher_tunnel, "启动器隧道未启用");
                let args: Value = serde_json::from_slice(body)?;
                let id = serde_json::from_value(args["dmSessionId"].clone())?;
                let host = serde_json::from_value(args["hostId"].clone())?;
                let worker = {
                    let state = self.state.lock().unwrap();
                    ensure!(!state.closed, "房间通信已关闭");
                    let binding = state.binding(id)?;
                    ensure!(!binding.leaving, "房间会话已切换");
                    binding
                        .queue
                        .as_ref()
                        .context("房间尚未托管")?
                        .worker
                        .clone()
                };
                match worker.try_lock() {
                    Ok(managed) => managed.tunnel_status(id, host),
                    Err(std::sync::TryLockError::WouldBlock) => Ok(json!({"state":"Busy"})),
                    Err(_) => bail!("房间任务中断"),
                }
            }
            "dm.operation" | "dm.cancel" => {
                let key: OperationId = serde_json::from_slice(body)?;
                let state = self.state.lock().unwrap();
                ensure!(!state.closed, "房间通信已关闭");
                let binding = state.binding(key.dm_session_id)?;
                if let Some(receipt) = binding.receipts.get(&key.operation_id) {
                    return Ok(receipt.read()?.json(&key));
                }
                let op = binding
                    .operations
                    .get(&key.operation_id)
                    .context("找不到DM操作")?;
                if method == "dm.cancel" {
                    op.cancel();
                }
                let reply = op.outcome.borrow().json(&key);
                Ok(reply)
            }
            _ => bail!("不支持的房间请求"),
        }
    }

    // Retain the original synchronous inspection reply
    // format for callers, including retries after the first waiter disappeared.
    pub async fn inspect<F>(
        &self,
        id: Uuid,
        operation: Uuid,
        host: Uuid,
        request: Value,
        inspect: F,
    ) -> Result<Value>
    where
        F: FnOnce(Cancellation) -> Result<Value> + Send + 'static,
    {
        let mut result =
            self.start(id, operation, Some(host), "takeover", request, |stop, _| {
                inspect(stop)
            })?;
        let outcome = result
            .wait_for(Outcome::terminal)
            .await
            .context("DM任务中断")?
            .clone();
        outcome.result()
    }

    pub fn prefetch(&self, root: std::path::PathBuf, body: &[u8]) -> Result<Value> {
        let request: prefetch::Request = serde_json::from_slice(body)?;
        check_id(request.candidate_id)?;
        let key = OperationId {
            dm_session_id: request.dm_session_id,
            operation_id: request.operation_id,
        };
        let identity = self.identity.clone();
        let rx = self.start(
            key.dm_session_id,
            key.operation_id,
            Some(request.host_id),
            "prefetch",
            serde_json::from_slice(body)?,
            move |stop, _| prefetch::download(identity, &root, request, stop),
        )?;
        let reply = rx.borrow().json(&key);
        Ok(reply)
    }

    pub fn submit(&self, root: std::path::PathBuf, method: String, body: &[u8]) -> Result<Value> {
        let accepted = Instant::now();
        ensure!(self.managed(), "当前实例未启用启动器托管");
        let body: Value = serde_json::from_slice(body)?;
        let key = OperationId {
            dm_session_id: serde_json::from_value(body["dmSessionId"].clone())?,
            operation_id: serde_json::from_value(body["operationId"].clone())?,
        };
        let host = serde_json::from_value(body["hostId"].clone())?;
        let identity = self.identity.clone();
        let request = json!({"method":method, "body":body});
        let rx = self.start(
            key.dm_session_id,
            key.operation_id,
            host,
            "launcherWriter",
            request,
            move |stop, worker| {
                let worker = worker.context("托管任务已停止")?;
                let mut managed = worker.lock().map_err(|_| anyhow::anyhow!("房间任务中断"))?;
                let result = if method == "dm.tunnel.start" {
                    managed.start_tunnel(&identity, &root, &worker, &body)
                } else {
                    managed.run(&identity, &root, &method, &body, accepted, &stop)
                };
                if method == "dm.takeover.release"
                    && let Some(tunnel) = managed.take_released_tunnel(host)
                {
                    // Drain disconnected/ready callbacks before the queue starts another claim.
                    // They acquire the same writer lock.
                    drop(managed);
                    tokio::runtime::Handle::current().block_on(tunnel.shutdown())?;
                    return result;
                }
                if result.is_err() && method == "dm.capture.seal" && !body["remainingMs"].is_null()
                {
                    // Re-registration can settle a durable final packet while
                    // this operation is pending. Reuse its original deadline.
                    while managed.waiting_for_final() {
                        drop(managed);
                        std::thread::sleep(std::time::Duration::from_millis(50));
                        managed = worker.lock().map_err(|_| anyhow::anyhow!("房间任务中断"))?;
                    }
                    if let Some(version) = managed.final_result {
                        return Ok(json!({"hostId":host,"confirmed":version}));
                    }
                }
                if let Err(error) = &result {
                    tracing::warn!(%method, ?host, error = %format!("{error:#}"), "房间操作失败");
                }
                result
            },
        )?;
        let reply = rx.borrow().json(&key);
        Ok(reply)
    }

    fn start<F>(
        &self,
        id: Uuid,
        operation: Uuid,
        host: Option<Uuid>,
        capability: &str,
        request: Value,
        run: F,
    ) -> Result<watch::Receiver<Outcome>>
    where
        F: FnOnce(Cancellation, Option<Arc<Mutex<Managed>>>) -> Result<Value> + Send + 'static,
    {
        check_id(operation)?;
        let result = {
            let mut state = self.state.lock().unwrap();
            ensure!(!state.closed, "房间通信已关闭");
            let paused = state.paused;
            let active = state
                .current
                .as_mut()
                .filter(|b| b.request.dm_session_id == id && !b.leaving)
                .context("房间会话已切换")?;
            ensure!(
                active.queue.is_some() == (capability == "launcherWriter"),
                "存档写入方不匹配"
            );
            if active.request.host_id.is_some() || active.queue.is_none() {
                ensure!(active.request.host_id == host, "房间编号不符");
            }
            ensure!(
                active.negotiated["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|op| op == capability),
                "游戏未协商此房间操作"
            );
            if let Some(receipt) = active.receipts.get(&operation) {
                ensure!(
                    receipt.request == Receipt::fingerprint(&request)?,
                    "DM操作编号重复且请求不一致"
                );
                watch::channel(receipt.read()?).1
            } else if let Some(task) = active.operations.get(&operation) {
                ensure!(task.request == request, "DM操作编号重复且请求不一致");
                task.outcome.subscribe()
            } else {
                ensure!(!paused, "游戏通信尚未恢复");
                active.make_space()?;
                let stop = Cancellation::default();
                let (outcome, rx) = watch::channel(Outcome::Running);
                let (previous, worker) = if let Some(queue) = &mut active.queue {
                    // Closing admission cannot wait behind a long-running upload.
                    if request["method"] == "dm.leaving"
                        && let Some((bound, gate)) = queue.admission.lock().unwrap().as_ref()
                        && host == Some(*bound)
                    {
                        gate.stop_accepting_visitors();
                    }
                    (queue.tail.replace(rx.clone()), Some(queue.worker.clone()))
                } else {
                    ensure!(
                        active
                            .operations
                            .values()
                            .all(|op| op.outcome.borrow().terminal()),
                        "上次房间操作尚未结束"
                    );
                    (None, None)
                };
                let durable = worker.is_some()
                    && matches!(
                        request["method"].as_str(),
                        Some(
                            "dm.capture.seal"
                                | "dm.create.resume"
                                | "dm.create.install"
                                | "dm.leaving"
                                | "dm.saveFailed"
                        )
                    );
                active.operations.insert(
                    operation,
                    Operation {
                        request,
                        durable,
                        stop: stop.clone(),
                        outcome: outcome.clone(),
                    },
                );
                tokio::spawn(async move {
                    if let Some(mut previous) = previous {
                        if previous.wait_for(Outcome::terminal).await.is_err() {
                            outcome.send_replace(Outcome::Failed("前一房间任务中断".into(), None));
                            return;
                        }
                    }
                    let job = tokio::task::spawn_blocking(move || {
                        stop.check()?;
                        run(stop, worker)
                    })
                    .await;
                    outcome.send_modify(|current| {
                        *current = match job {
                            Err(error) => Outcome::Failed(format!("DM任务中断，{error}"), None),
                            _ if matches!(current, Outcome::Cancelling) => Outcome::Cancelled,
                            Ok(Err(error)) => {
                                use rdi_dm::client::transfer::Failure;
                                let reason = match error.downcast_ref::<Failure>() {
                                    Some(Failure::Interrupted) => Some("Interrupted".into()),
                                    Some(Failure::Rejected { reason, .. }) => reason.clone(),
                                    None => None,
                                };
                                Outcome::Failed(format!("{error:#}"), reason)
                            }
                            Ok(Ok(value)) => Outcome::Completed(value),
                        };
                    });
                });
                rx
            }
        };
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{api::server::ServerApi, dm::capabilities};
    use std::{sync::Arc, time::Duration};

    fn sample() -> Value {
        serde_json::from_str(include_str!(
            "../../../../common/dm-client-vectors/session.json"
        ))
        .unwrap()
    }

    fn session() -> Arc<Session> {
        let server = ServerApi::with_token("http://127.0.0.1:65331", "test-token");
        let account = Identity::new(&server).unwrap();
        Arc::new(Session::new(
            account,
            capabilities::for_game("1.21.1", "neoforge", true),
        ))
    }

    async fn call(dm: &Session, method: &str, body: &Value) -> Result<Value> {
        dm.control(method, &serde_json::to_vec(body)?).await
    }

    #[tokio::test]
    async fn ticket_uses_only_the_launch_identity_and_origin() -> Result<()> {
        use crate::api::server::tests::mock;
        let uuid = Uuid::now_v7();
        let value = crate::dm::prefetch::tests::ticket(uuid, "test");
        let body = json!({"code":0, "data":value}).to_string();
        let (api, request) = mock("200 OK", Some("application/json"), &body, None).await;
        let api = api.with_identity("6b36ec80c0804a2bd5000001", uuid);
        let account = Identity::new(&api)?;
        let payload = json!({"accountId":uuid,"origin":account.origin,"aud":"api"});
        let dm = Session::new(account, capabilities::for_game("1.21.1", "neoforge", true));
        for (key, wrong) in [
            ("accountId", json!(Uuid::now_v7())),
            ("origin", json!("https://example.invalid/")),
            ("hostId", json!(Uuid::now_v7())),
            ("aud", json!("join")),
            ("jwt", json!("forbidden")),
        ] {
            let mut bad = payload.clone();
            bad[key] = wrong;
            assert!(call(&dm, "dm.ticket", &bad).await.is_err());
        }
        assert_eq!(
            call(&dm, "dm.ticket", &payload).await?,
            json!({"ticket":value})
        );
        assert!(
            request
                .await?
                .to_lowercase()
                .contains("authorization: bearer fake-token")
        );
        dm.close();
        assert!(call(&dm, "dm.ticket", &payload).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn dm_attachment_is_scoped_to_one_launch_and_cannot_reappear() {
        let v = sample();
        let a = session();
        let b = session();
        let mut attach = v["attach"].clone();
        for field in ["origin", "accountId", "dmSessionId"] {
            let mut bad = attach.clone();
            bad[field] = json!("00000000-0000-0000-0000-000000000000");
            assert!(call(&a, "dm.attach", &bad).await.is_err());
        }
        for _ in 0..2 {
            assert_eq!(call(&a, "dm.attach", &attach).await.unwrap(), v["attached"]);
        }
        assert!(!b.attached());
        assert!(call(&a, "dm.detach", &v["stale"]).await.is_err());
        assert!(a.attached());
        let mut status = v["attached"].clone();
        status["hostId"] = attach["hostId"].clone();
        a.validate_status(&status).unwrap();
        assert!(b.validate_status(&status).is_err());
        status["writer"] = json!("launcher");
        assert!(a.validate_status(&status).is_err());
        status["writer"] = json!("game");
        attach["layout"] = json!("unknown");
        assert!(call(&a, "dm.attach", &attach).await.is_err());
        let joined = call(&b, "dm.attach", &attach).await.unwrap();
        assert_eq!(joined["capabilities"], json!(["join"]));
        for _ in 0..2 {
            assert_eq!(
                call(&a, "dm.detach", &v["detach"]).await.unwrap(),
                v["detached"]
            );
        }
        assert!(call(&a, "dm.attach", &v["attach"]).await.is_err());
        assert!(a.validate_status(&status).is_err());
        assert!(b.attached());
        let mut create = v["attach"].clone();
        create["dmSessionId"] = v["stale"]["dmSessionId"].clone();
        create["hostId"] = Value::Null;
        call(&a, "dm.attach", &create).await.unwrap();
        assert!(call(&a, "dm.detach", &v["detach"]).await.is_err());
        a.close();
        assert!(!a.attached());
        assert!(call(&a, "dm.attach", &create).await.is_err());
    }

    #[tokio::test]
    async fn repeated_inspect_shares_result_and_rejects_different_content() {
        let v = sample();
        let dm = session();
        call(&dm, "dm.attach", &v["attach"]).await.unwrap();
        let key: OperationId = serde_json::from_value(v["operation"].clone()).unwrap();
        let host = serde_json::from_value(v["attach"]["hostId"].clone()).unwrap();
        let inspect = |body, run: fn(Cancellation) -> Result<Value>| {
            dm.inspect(key.dm_session_id, key.operation_id, host, body, run)
        };
        let done = inspect(json!({"bytes":3}), |_| Ok(json!("first")))
            .await
            .unwrap();
        assert_eq!(
            inspect(json!({"bytes":3}), |_| panic!("duplicate execution"))
                .await
                .unwrap(),
            done
        );
        assert!(
            inspect(json!({"bytes":4}), |_| panic!("wrong body"))
                .await
                .is_err()
        );
        assert_eq!(
            call(&dm, "dm.cancel", &v["operation"]).await.unwrap()["state"],
            "completed"
        );
        assert_eq!(
            call(&dm, "dm.operation", &v["operation"]).await.unwrap()["result"],
            done
        );
    }

    #[tokio::test]
    async fn cancelled_waiter_does_not_outlive_its_supervisor_or_release_work_early() {
        let v = sample();
        let dm = session();
        call(&dm, "dm.attach", &v["attach"]).await.unwrap();
        let key: OperationId = serde_json::from_value(v["operation"].clone()).unwrap();
        let host = serde_json::from_value(v["attach"]["hostId"].clone()).unwrap();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, locked) = std::sync::mpsc::channel();
        let task = dm.clone();
        let waiter = tokio::spawn(async move {
            task.inspect(
                key.dm_session_id,
                key.operation_id,
                host,
                Value::Null,
                move |stop| {
                    entered.send(()).unwrap();
                    locked.recv_timeout(Duration::from_secs(5)).unwrap();
                    stop.check()?;
                    Ok(Value::Null)
                },
            )
            .await
        });
        started.await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        assert_eq!(
            call(&dm, "dm.operation", &v["operation"]).await.unwrap()["state"],
            "running"
        );
        assert_eq!(
            call(&dm, "dm.cancel", &v["operation"]).await.unwrap()["state"],
            "cancelling"
        );
        let mut detach = Box::pin(call(&dm, "dm.detach", &v["detach"]));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut detach)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let current = call(&dm, "dm.operation", &v["operation"]).await.unwrap();
                if current == v["cancelled"] {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(detach.await.unwrap(), v["detached"]);
    }

    #[tokio::test]
    async fn panic_is_reported_and_never_promoted_to_success() {
        let v = sample();
        let dm = session();
        call(&dm, "dm.attach", &v["attach"]).await.unwrap();
        let key: OperationId = serde_json::from_value(v["operation"].clone()).unwrap();
        let host = serde_json::from_value(v["attach"]["hostId"].clone()).unwrap();
        assert!(
            dm.inspect(
                key.dm_session_id,
                key.operation_id,
                host,
                Value::Null,
                |_| panic!("injected")
            )
            .await
            .is_err()
        );
        let reply = call(&dm, "dm.operation", &v["operation"]).await.unwrap();
        assert_eq!(reply["state"], "failed");
        assert!(reply["error"].as_str().unwrap().contains("injected"));
    }

    fn managed() -> (Arc<Session>, Value) {
        let mut dm = session();
        Arc::get_mut(&mut dm).unwrap().identity.managed = true;
        let mut attach = sample()["attach"].clone();
        attach["capabilities"] = json!(["join", "host", "takeover", "launcherWriter"]);
        (dm, attach)
    }

    #[tokio::test]
    async fn minecraft_1201_rejects_game_writer_and_partial_launcher_modes() {
        for loader in ["forge", "Fabric"] {
            let mut dm = session();
            Arc::get_mut(&mut dm).unwrap().local = capabilities::for_game("1.20.1", loader, true);
            let mut offer = sample()["attach"].clone();
            offer["layout"] = json!("1.20.1");
            assert!(call(&dm, "dm.attach", &offer).await.is_err());
            assert!(!dm.attached());
            Arc::get_mut(&mut dm).unwrap().identity.managed = true;
            offer["capabilities"] = json!(["join", "host", "takeover", "launcherWriter"]);
            assert!(call(&dm, "dm.attach", &offer).await.is_err());
            assert!(!dm.attached());
        }
    }

    #[tokio::test]
    async fn managed_session_requires_the_runtime_world_layout() -> Result<()> {
        for (local, other) in [("1.20.1", "1.21.1"), ("1.21.1", "1.20.1")] {
            let (mut dm, mut offer) = managed();
            let game = Arc::get_mut(&mut dm).unwrap();
            game.local.layout = Some(local);
            game.identity.launcher_tunnel = true;
            offer["capabilities"]
                .as_array_mut()
                .unwrap()
                .push(json!("launcherTunnel"));
            offer["layout"] = json!(other);
            assert!(call(&dm, "dm.attach", &offer).await.is_err());
            assert!(!dm.attached());
            offer["layout"] = json!(local);
            let reply = call(&dm, "dm.attach", &offer).await?;
            assert_eq!(reply["layout"], local);
            call(
                &dm,
                "dm.detach",
                &json!({"dmSessionId":offer["dmSessionId"]}),
            )
            .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn tunnel_excludes_game_registration() -> Result<()> {
        let (mut dm, attach) = managed();
        let mut offer = attach.clone();
        offer["capabilities"]
            .as_array_mut()
            .unwrap()
            .push(json!("launcherTunnel"));
        assert!(call(&dm, "dm.attach", &offer).await.is_err());
        Arc::get_mut(&mut dm).unwrap().identity.launcher_tunnel = true;
        assert!(call(&dm, "dm.attach", &attach).await.is_err());
        let reply = call(&dm, "dm.attach", &offer).await?;
        assert_eq!(reply["writer"], "launcher");
        assert_eq!(
            reply["capabilities"],
            json!([
                "join",
                "host",
                "takeover",
                "prefetch",
                "launcherWriter",
                "launcherTunnel"
            ])
        );
        let id = offer["dmSessionId"].clone();
        let body = json!({"dmSessionId":id, "hostId":offer["hostId"]});
        assert!(call(&dm, "dm.tunnel.status", &body).await.is_err());
        let other = json!({"dmSessionId":Uuid::now_v7(), "hostId":offer["hostId"]});
        assert!(call(&dm, "dm.tunnel.status", &other).await.is_err());
        let mut active = Managed::new(
            serde_json::from_value(offer["hostId"].clone())?,
            WorldLayout::Anvil1211,
        );
        for method in ["dm.registration", "dm.ready", "dm.disconnected"] {
            let error = active
                .run(
                    &dm.identity,
                    std::path::Path::new("."),
                    method,
                    &body,
                    Instant::now(),
                    &Cancellation::default(),
                )
                .unwrap_err();
            assert_eq!(error.to_string(), "不支持的房间操作");
        }
        call(&dm, "dm.detach", &json!({"dmSessionId":id})).await?;
        Ok(())
    }

    #[tokio::test]
    async fn long_session_can_save_and_replay_old_batch_receipts() -> Result<()> {
        let (dm, attach) = managed();
        call(&dm, "dm.attach", &attach).await?;
        let id = serde_json::from_value(attach["dmSessionId"].clone())?;
        let host = serde_json::from_value(attach["hostId"].clone())?;
        let first = Uuid::now_v7();
        let request = json!({"method":"dm.capture.batch","sequence":0});
        {
            let mut state = dm.state.lock().unwrap();
            let binding = state.current.as_mut().unwrap();
            for index in 0..MAX_IN_FLIGHT {
                let key = if index == 0 { first } else { Uuid::now_v7() };
                let completed = Outcome::Completed(json!({"sequence":index}));
                binding.operations.insert(
                    key,
                    Operation {
                        request: json!({"method":"dm.capture.batch","sequence":index}),
                        durable: false,
                        stop: Cancellation::default(),
                        outcome: watch::channel(completed).0,
                    },
                );
            }
        }
        let mut final_save = dm.start(
            id,
            Uuid::now_v7(),
            host,
            "launcherWriter",
            json!({"method":"dm.capture.seal"}),
            |_, _| Ok(json!("saved")),
        )?;
        assert_eq!(
            final_save
                .wait_for(Outcome::terminal)
                .await?
                .clone()
                .result()?,
            json!("saved")
        );
        let key = json!({"dmSessionId":id,"operationId":first});
        for method in ["dm.operation", "dm.cancel"] {
            assert_eq!(call(&dm, method, &key).await?["result"]["sequence"], 0);
        }
        let replay = dm.start(id, first, host, "launcherWriter", request, |_, _| {
            panic!("batch ran twice")
        })?;
        assert_eq!(replay.borrow().clone().result()?, json!({"sequence":0}));
        assert!(
            dm.start(id, first, host, "launcherWriter", json!({}), |_, _| panic!(
                "reused id"
            ))
            .is_err()
        );
        call(&dm, "dm.detach", &sample()["detach"]).await?;
        Ok(())
    }

    #[tokio::test]
    async fn managed_writer_is_opt_in_and_cannot_fall_back_or_mix_operations() -> Result<()> {
        let (dm, mut attach) = managed();
        let old = session();
        assert!(call(&old, "dm.attach", &attach).await.is_err());
        assert!(call(&dm, "dm.attach", &sample()["attach"]).await.is_err());
        let reply = call(&dm, "dm.attach", &attach).await?;
        assert_eq!(reply["writer"], "launcher");
        assert_eq!(
            reply["capabilities"],
            json!(["join", "host", "takeover", "prefetch", "launcherWriter"])
        );
        let id = serde_json::from_value(attach["dmSessionId"].clone())?;
        let host = serde_json::from_value(attach["hostId"].clone())?;
        assert!(
            dm.inspect(id, Uuid::now_v7(), host, Value::Null, |_| panic!(
                "game writer"
            ))
            .await
            .is_err()
        );
        attach["capabilities"] = json!(["join"]);
        assert!(call(&dm, "dm.attach", &attach).await.is_err());
        call(&dm, "dm.detach", &sample()["detach"]).await?;
        Ok(())
    }

    #[tokio::test]
    async fn close_preserves_submitted_writes_and_waits_for_their_handles() -> Result<()> {
        let (dm, attach) = managed();
        call(&dm, "dm.attach", &attach).await?;
        let id = serde_json::from_value(attach["dmSessionId"].clone())?;
        let host = serde_json::from_value(attach["hostId"].clone())?;
        let op = Uuid::now_v7();
        let key = json!({"dmSessionId":id,"operationId":op});
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, locked) = std::sync::mpsc::channel();
        let write = json!({"method":"dm.capture.seal"});
        let mut result = dm.start(
            id,
            op,
            Some(host),
            "launcherWriter",
            write.clone(),
            move |stop, _| {
                entered.send(()).unwrap();
                locked.recv_timeout(Duration::from_secs(5))?;
                stop.check()?;
                Ok(json!("confirmed"))
            },
        )?;
        started.await?;
        let _retry = dm.start(id, op, Some(host), "launcherWriter", write, |_, _| {
            panic!("duplicate submission")
        })?;
        assert!(
            dm.start(
                id,
                op,
                Some(host),
                "launcherWriter",
                json!({"method":"dm.capture.abort"}),
                |_, _| panic!("reused id")
            )
            .is_err()
        );
        assert_eq!(call(&dm, "dm.cancel", &key).await?["state"], "running");
        let drain = dm.close();
        assert!(drain.pending());
        release.send(())?;
        let final_state = result.wait_for(Outcome::terminal).await?.clone();
        assert_eq!(final_state.result()?, json!("confirmed"));
        tokio::time::timeout(Duration::from_secs(3), async {
            while drain.pending() {
                tokio::task::yield_now().await
            }
        })
        .await?;
        assert!(!drain.uncertain());
        Ok(())
    }

    #[tokio::test]
    async fn detach_discards_unsealed_capture_and_stale_callbacks() -> Result<()> {
        let (dm, mut attach) = managed();
        attach["hostId"] = Value::Null;
        call(&dm, "dm.attach", &attach).await?;
        let root = crate::test_dir::TestDir::new("managed-dm");
        let id = Uuid::now_v7();
        let key = json!({"dmSessionId":attach["dmSessionId"],"operationId":Uuid::now_v7()});
        let mut body = key.clone();
        body["captureId"] = json!(id);
        let bytes = serde_json::to_vec(&body)?;
        dm.submit(root.to_path_buf(), "dm.capture.begin".into(), &bytes)?;
        let reply = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let status = call(&dm, "dm.operation", &key).await.unwrap();
                if status["state"] != "running" {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
        assert_eq!(reply["state"], "completed", "{reply}");
        let directory = std::path::Path::new(reply["result"]["incoming"].as_str().unwrap());
        assert!(directory.is_dir());
        call(&dm, "dm.detach", &sample()["detach"]).await?;
        assert!(!directory.exists());
        assert!(
            dm.submit(root.to_path_buf(), "dm.capture.begin".into(), &bytes)
                .is_err()
        );
        Ok(())
    }
}
