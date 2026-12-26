//! One launch owns one binding. RPC cancellation drops a waiter, never the
//! supervisor that owns the blocking operation and its file handles.
use super::{capabilities::Capabilities, identity::Identity, prefetch};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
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
struct Detach {
    dm_session_id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OperationId {
    dm_session_id: Uuid,
    operation_id: Uuid,
}

fn check_id(id: Uuid) -> Result<()> {
    ensure!(
        id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122,
        "DM操作标识无效"
    );
    Ok(())
}

#[derive(Clone)]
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
    stop: Cancellation,
    outcome: watch::Sender<Outcome>,
}

impl Operation {
    fn cancel(&self) {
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

struct Binding {
    request: Attach,
    negotiated: Value,
    operations: HashMap<Uuid, Operation>,
    leaving: bool,
}

impl Binding {
    fn stop(&mut self) {
        self.leaving = true;
        for task in self.operations.values() {
            task.cancel();
        }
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
pub(crate) struct Draining(Vec<watch::Receiver<Outcome>>);

impl Draining {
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
}

impl Session {
    pub fn new(identity: Identity, local: Capabilities) -> Self {
        Self {
            identity,
            local,
            state: Mutex::default(),
        }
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
            status["writer"] == "game" && status["layout"].as_str() == self.local.layout,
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
        let negotiated = json!({"dmSessionId":request.dm_session_id,"writer":"game","layout":request.layout,"capabilities":ops});
        state.current = Some(Binding {
            request,
            negotiated: negotiated.clone(),
            operations: HashMap::new(),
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
                active
                    .operations
                    .values()
                    .map(|op| op.outcome.subscribe())
                    .collect::<Vec<_>>()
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
        if let Some(active) = state.current.as_mut() {
            active.stop();
            return Draining(
                active
                    .operations
                    .values()
                    .filter(|op| !op.outcome.borrow().terminal())
                    .map(|op| op.outcome.subscribe())
                    .collect(),
            );
        }
        Draining::default()
    }

    pub fn attached(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.closed && state.current.as_ref().is_some_and(|b| !b.leaving)
    }

    pub async fn control(&self, method: &str, body: &[u8]) -> Result<Value> {
        match method {
            "dm.attach" => self.attach(serde_json::from_slice(body)?),
            "dm.detach" => {
                self.detach(serde_json::from_slice::<Detach>(body)?.dm_session_id)
                    .await
            }
            "dm.operation" | "dm.cancel" => {
                let key: OperationId = serde_json::from_slice(body)?;
                let state = self.state.lock().unwrap();
                ensure!(!state.closed, "房间通信已关闭");
                let op = state
                    .binding(key.dm_session_id)?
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
        let mut result = self.start(id, operation, host, "takeover", request, inspect)?;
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
            request.host_id,
            "prefetch",
            serde_json::from_slice(body)?,
            move |stop| prefetch::download(identity, &root, request, stop),
        )?;
        let reply = rx.borrow().json(&key);
        Ok(reply)
    }

    fn start<F>(
        &self,
        id: Uuid,
        operation: Uuid,
        host: Uuid,
        capability: &str,
        request: Value,
        run: F,
    ) -> Result<watch::Receiver<Outcome>>
    where
        F: FnOnce(Cancellation) -> Result<Value> + Send + 'static,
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
            ensure!(active.request.host_id == Some(host), "房间编号不符");
            ensure!(
                active.negotiated["capabilities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|op| op == capability),
                "游戏未协商此房间操作"
            );
            if let Some(task) = active.operations.get(&operation) {
                ensure!(task.request == request, "DM操作编号重复且请求不一致");
                task.outcome.subscribe()
            } else {
                ensure!(!paused, "游戏通信尚未恢复");
                ensure!(active.operations.len() < 4096, "本次房间操作过多");
                ensure!(
                    active
                        .operations
                        .values()
                        .all(|op| op.outcome.borrow().terminal()),
                    "上次房间操作尚未结束"
                );
                let stop = Cancellation::default();
                let (outcome, rx) = watch::channel(Outcome::Running);
                active.operations.insert(
                    operation,
                    Operation {
                        request,
                        stop: stop.clone(),
                        outcome: outcome.clone(),
                    },
                );
                tokio::spawn(async move {
                    let job = tokio::task::spawn_blocking(move || {
                        stop.check()?;
                        run(stop)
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
        let account = Identity::new(&server, "66a000000000000000000001").unwrap();
        Arc::new(Session::new(
            account,
            capabilities::for_game("1.21.1", "neoforge", true),
        ))
    }

    async fn call(dm: &Session, method: &str, body: &Value) -> Result<Value> {
        dm.control(method, &serde_json::to_vec(body)?).await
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
}
