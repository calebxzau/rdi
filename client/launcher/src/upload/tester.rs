//! Stage A6c of the launcher MCP plan: the processes of the upload tests, ported from
//! `ModpackTestSession` (`start`, `runClientTest`, `runServerTest`, `handleClientLine`,
//! `handleServerLine`, `stop`, `close`), `McModpackTestLauncher` and `DesktopModpackTestProcess`
//! (`ModpackTestAdapter.kt`) and `MinecraftLauncher.launchServer`.
//!
//! Each run is a launcher task (owner decision E6). The client starts like a room game with the
//! game runtime (Kotlin `rdiRuntime = true`), but as an offline test player and without the RDI
//! core, the room link or the window title; the server is the local test server of
//! `mc_install::server`, installed first when it is missing (Kotlin's separate 下载测试服务端 task,
//! inline here). The join test runs both and lets the client join the server (`upload::join`).
use super::diagnostics::Monitor;
use super::exceptions::{JfrStatus, Recording};
use super::join::{self, Action, Join, Peer};
use super::testrun::{self, Line, State, Status, Target};
use crate::mc_install::server::{self as test_server, ServerRuntime};
use crate::pack_install::extras::Content;
use crate::pack_install::mods::Mod;
use crate::play::room::RoomDeps;
use crate::tasks::{Cancellation, Context};
use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[path = "test_feedback.rs"]
mod feedback;
use feedback::RepeatedFailure;

const FABRIC_STOP_WAIT: Duration = Duration::from_secs(20);
const FORCE_STOP_WAIT: Duration = Duration::from_secs(5);
/// Below this much free memory a join test is told to the agent as risky.
const JOIN_MEMORY_MB: u64 = 8 * 1024;
/// The client's heap when the player set none: the automatic value is all free memory, which the
/// server next to it needs too.
const CLIENT_MEMORY_MB: i32 = 8 * 1024;
const POLL: Duration = Duration::from_millis(200);

/// A started test process (`DesktopModpackTestProcess`).
pub struct Proc {
    child: Mutex<std::process::Child>,
    stdin: Mutex<Option<std::process::ChildStdin>>,
    /// The Fabric server is asked to `stop` before it is killed.
    graceful: bool,
}

impl Proc {
    pub(super) fn new(mut child: std::process::Child, graceful: bool) -> Self {
        let stdin = child.stdin.take();
        Self { child: Mutex::new(child), stdin: Mutex::new(stdin), graceful }
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.lock().unwrap_or_else(PoisonError::into_inner).id()
    }

    /// Writes a line to the server's console.
    pub(super) fn send(&self, line: &str) -> Result<()> {
        use std::io::Write;
        let mut stdin = self.stdin.lock().unwrap_or_else(PoisonError::into_inner);
        let stdin = stdin.as_mut().ok_or_else(|| anyhow!("标准输入已关闭"))?;
        stdin.write_all(format!("{line}\n").as_bytes())?;
        stdin.flush()?;
        Ok(())
    }

    /// `Some(code)` once the process has ended.
    fn exited(&self) -> Option<Option<i32>> {
        match self.child.lock().unwrap_or_else(PoisonError::into_inner).try_wait() {
            Ok(Some(status)) => Some(status.code()),
            Ok(None) => None,
            Err(error) => {
                tracing::warn!(%error, "读取整合包测试进程状态失败");
                Some(None)
            }
        }
    }

    pub(super) fn alive(&self) -> bool {
        self.exited().is_none()
    }

    fn ended_within(&self, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while self.alive() {
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    }

    fn kill(&self) {
        if let Err(error) = self.child.lock().unwrap_or_else(PoisonError::into_inner).kill() {
            tracing::debug!(%error, "结束整合包测试进程");
        }
    }

    /// `DesktopModpackTestProcess.stop`.
    pub fn stop(&self) -> Result<()> {
        if !self.alive() {
            return Ok(());
        }
        let mut input_failure = None;
        if self.graceful {
            use std::io::Write;
            let sent = match self.stdin.lock().unwrap_or_else(PoisonError::into_inner).take() {
                Some(mut stdin) => stdin.write_all(b"stop\n").and_then(|()| stdin.flush()),
                None => Err(std::io::Error::other("标准输入已关闭")),
            };
            match sent {
                Ok(()) if self.ended_within(FABRIC_STOP_WAIT) => return Ok(()),
                Ok(()) => {}
                Err(error) => input_failure = Some(error),
            }
        }
        self.kill();
        ensure!(self.ended_within(FORCE_STOP_WAIT), "无法停止测试服务端进程");
        if let Some(error) = input_failure {
            bail!("无法向Fabric测试服务端发送stop命令: {error}");
        }
        Ok(())
    }
}

/// One target's test: its state and the current run (`activeRun`, `process`, `testDir`).
#[derive(Default)]
struct Slot {
    state: State,
    monitors: Vec<Monitor>,
    /// The number of the current run; output and results of older runs are ignored.
    run: u64,
    active: bool,
    crashed: bool,
    stop_requested: bool,
    started: Option<Instant>,
    /// The run's mods signature, recorded when it passes.
    signature: String,
    /// The server, and the client of a join test.
    processes: Vec<Arc<Proc>>,
    cancel: Option<Cancellation>,
    /// The folders of the latest run, the server's first.
    dirs: Vec<PathBuf>,
    record_exceptions: bool,
    recording: Option<Arc<Recording>>,
    failure_evidence: Option<String>,
    repeated_failure: Option<RepeatedFailure>,
}

impl Slot {
    fn running(&self) -> bool {
        self.active || self.processes.iter().any(|p| p.alive())
    }

    /// A passed run is shown as running until its processes are gone, as the upload waits for that.
    fn view(&self) -> Value {
        let mut view = self.state.view();
        if self.state.status == Status::Passed && self.running() {
            view["status"] = json!(Status::Running.name());
        }
        if self.state.status != Status::NotRun && let Some(monitor) = self.monitors.last() {
            view["diagnostic"] = json!(monitor.describe(3, None));
        }
        view
    }
}

#[derive(Default)]
struct Inner {
    join: Slot,
    server: Slot,
    closed: bool,
    warm: Option<WarmServer>,
}

impl Inner {
    fn slot(&mut self, target: Target) -> &mut Slot {
        match target {
            Target::Join => &mut self.join,
            Target::Server => &mut self.server,
        }
    }
}

/// The join and server tests of one draft; cheap to clone.
#[derive(Clone, Default)]
pub struct Tests(Arc<Mutex<Inner>>);

impl Tests {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Recheck the live run and its mod signature. At handoff, close the idle session
    /// under the same lock so a pending test start cannot race the upload.
    pub(super) fn check_upload(&self, has_server: bool, mods: &[Mod], fabric: bool, waived: bool, handoff: bool) -> Result<()> {
        let mut inner = self.lock();
        ensure!(!inner.server.running(), "服务端测试进行中");
        ensure!(!inner.join.running(), "进服测试进行中");
        // reset() clears the displayed result, but the run counter lasts for the whole draft.
        let untested_server_pack = has_server && inner.join.run == 0;
        if !waived && !untested_server_pack && !inner.join.state.passed_for(mods, fabric) {
            if inner.join.state.status == Status::Failed {
                bail!("进服测试失败，请修复后重新测试并通过");
            }
            bail!("请先完成进服测试并通过");
        }
        if handoff {
            inner.warm.take();
            inner.closed = true;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn state(&self, target: Target) -> State {
        self.lock().slot(target).state.clone()
    }

    pub fn running(&self, target: Target) -> bool {
        self.lock().slot(target).running()
    }

    pub(super) fn reopen(&self) {
        self.lock().closed = false;
    }

    pub fn busy(&self) -> bool {
        self.running(Target::Join) || self.running(Target::Server)
    }

    /// `onModsChanged` of both tests.
    pub fn mods_changed(&self) {
        let mut inner = self.lock();
        inner.join.state.mods_changed();
        inner.server.state.mods_changed();
    }

    /// `replaceTesters`: a new server pack starts both tests over.
    pub fn reset(&self) {
        let mut inner = self.lock();
        for target in [Target::Join, Target::Server] {
            let slot = inner.slot(target);
            let task = slot.state.task.take();
            slot.monitors.clear();
            slot.recording = None;
            slot.repeated_failure = None;
            slot.failure_evidence = None;
            slot.state = State::default();
            slot.state.task = task;
        }
    }

    pub(crate) fn singleplayer_view(&self) -> Value {
        self.lock().join.view()
    }

    pub fn view(&self, draft_id: &str) -> Value {
        let inner = self.lock();
        let mut join = inner.join.view();
        feedback::extend(&mut join, inner.join.feedback(draft_id));
        if join["next_action"]["kind"] == "review_draft" {
            // The agent already has the draft. Do not send it back to draft_get in a loop.
            join["next_action"] = json!({
                "kind": "confirm_submission",
                "instruction": "Check the target, version, form and mod sides with the player. Submit only after approval.",
            });
        }
        json!({"join": join, "server": inner.server.view(),"reusable_server":inner.warm.is_some()})
    }

    fn publish_feedback(&self, ctx: &Context, draft_id: &str, run: u64) {
        let inner = self.lock();
        if inner.join.run == run {
            ctx.details(inner.join.feedback(draft_id));
        }
    }

    /// `close`: no new run starts, running ones are cancelled and their processes stopped.
    /// Returns once nothing runs or after `limit`; `true` when nothing runs any more.
    pub fn close(&self, limit: Duration) -> bool {
        self.clear_warm();
        let processes: Vec<Arc<Proc>> = {
            let mut inner = self.lock();
            inner.closed = true;
            [Target::Join, Target::Server]
                .into_iter()
                .flat_map(|target| {
                    let slot = inner.slot(target);
                    slot.stop_requested = true;
                    if let Some(cancel) = &slot.cancel {
                        cancel.cancel();
                    }
                    slot.processes.clone()
                })
                .collect()
        };
        for process in processes {
            if let Err(error) = process.stop() {
                tracing::warn!(error = %format!("{error:#}"), "关闭整合包测试进程失败");
            }
        }
        let until = Instant::now() + limit;
        while self.busy() && Instant::now() < until {
            std::thread::sleep(POLL);
        }
        !self.busy()
    }

    /// `start` up to the job: refuses a second run, then marks a new one running.
    pub(super) fn begin(&self, target: Target, signature: String) -> Result<u64> {
        let mut inner = self.lock();
        ensure!(!inner.closed, "整合包测试会话已关闭");
        let slot = inner.slot(target);
        ensure!(!slot.running(), "{}", if target == Target::Join { "进服测试已经在运行中" } else { "测试服务器已经在运行中" });
        slot.run += 1;
        slot.active = true;
        slot.crashed = false;
        slot.stop_requested = false;
        slot.started = Some(Instant::now());
        slot.signature = signature;
        slot.processes.clear();
        slot.monitors.clear();
        slot.record_exceptions = false;
        slot.recording = None;
        slot.failure_evidence = None;
        slot.cancel = None;
        slot.state = State::default();
        slot.state.status = Status::Running;
        if target == Target::Join {
            slot.state.stage = Some("preflight");
        }
        slot.state.push_line(if slot.signature == "singleplayer" {
            "[RDI] 启动单人世界测试..."
        } else if target == Target::Join { "[RDI] 启动进服测试..." } else { "[RDI] 启动测试服务器..." });
        Ok(slot.run)
    }

    fn current(&self, target: Target, run: u64) -> bool {
        let mut inner = self.lock();
        let closed = inner.closed;
        let slot = inner.slot(target);
        !closed && slot.run == run && slot.active
    }

    /// `ensureRunActive`.
    pub(super) fn check(&self, target: Target, run: u64, cancel: &Cancellation) -> Result<()> {
        cancel.check()?;
        ensure!(self.current(target, run) && !self.lock().slot(target).stop_requested, "整合包测试已结束");
        Ok(())
    }

    /// A line of the launcher's own, shown in the task too.
    fn say(&self, target: Target, run: u64, ctx: &Context, line: String) {
        self.log(target, run, &format!("[RDI] {line}"));
        ctx.progress(line, None);
    }

    /// `emitLog`: only the current run reaches the console.
    pub(super) fn log(&self, target: Target, run: u64, line: &str) {
        let mut inner = self.lock();
        let slot = inner.slot(target);
        if slot.run == run && slot.active {
            slot.state.push_line(line);
        }
    }

    pub(super) fn set_task(&self, target: Target, run: u64, task: &str, cancel: Cancellation) {
        let mut inner = self.lock();
        let closed = inner.closed;
        let slot = inner.slot(target);
        if slot.run == run {
            slot.state.task = Some(task.to_owned());
            slot.cancel = Some(cancel.clone());
        }
        if closed || slot.stop_requested {
            cancel.cancel();
        }
    }

    pub fn diagnose(
        &self,
        draft_id: &str,
        target: Target,
        server: bool,
        tail: usize,
        dump: bool,
        tasks: &crate::tasks::Manager,
    ) -> Result<Value> {
        let (run, monitor, process) = {
            let mut inner = self.lock();
            let slot = inner.slot(target);
            let index = usize::from(!server);
            (slot.run, slot.monitors.get(index).cloned(), slot.processes.get(index).filter(|_| slot.active).cloned())
        };
        let diagnostic = monitor.as_ref().map(|m| m.diagnose(tail, process.as_ref(), dump));
        let mut inner = self.lock();
        let join_attempts = inner.join.run;
        let slot = inner.slot(target);
        ensure!(slot.run == run, "The test run changed while reading diagnostics. Check the current draft.");
        let mut response = json!({
            "draft_id": draft_id,
            "target": if !server { "client" } else if target == Target::Join { "join_server" } else { "server" },
            "status": slot.state.status.name(),
            "task_id": slot.state.task,
            "diagnostic": diagnostic.unwrap_or_else(|| "No diagnostics have been captured for this test process yet.".into()),
        });
        if target == Target::Join {
            let feedback = slot.feedback(draft_id);
            if slot.state.status != Status::NotRun && let Some(task) = &slot.state.task {
                tasks.update_details(task, feedback.clone());
            }
            feedback::extend(&mut response, feedback);
        } else {
            response["stage"] = json!(slot.state.stage.unwrap_or(match slot.state.status {
                Status::NotRun => "not_run",
                Status::Passed => "complete",
                _ => "server_start",
            }));
            response["join_attempts"] = json!(join_attempts);
            response["jfr_status"] = json!(JfrStatus::Off.name());
            response["next_action"] = feedback::action("review_draft",
                format!("Check the server test result with modpack_upload_draft_query action=get draft_id={draft_id}."),
                crate::mcp::dispatch::InternalOp::DraftGet, json!({"draft_id":draft_id}));
        }
        Ok(response)
    }

    /// The target's folders of the run before go.
    pub(super) fn clear_dirs(&self, target: Target) {
        let previous = std::mem::take(&mut self.lock().slot(target).dirs);
        previous.iter().for_each(|dir| super::reader::remove_tree(dir));
    }

    /// A new folder of the run.
    pub(super) fn new_dir(&self, target: Target, run: u64, make: impl FnOnce() -> Result<PathBuf>) -> Result<PathBuf> {
        let dir = make()?;
        let mut inner = self.lock();
        let slot = inner.slot(target);
        slot.dirs.push(dir.clone());
        ensure!(slot.run == run && slot.active, "整合包测试已结束");
        Ok(dir)
    }

    #[cfg(test)]
    pub(super) fn processes(&self, target: Target) -> Vec<Arc<Proc>> {
        self.lock().slot(target).processes.clone()
    }

    /// The join test passed.
    pub(super) fn pass(&self, target: Target, run: u64) {
        let mut inner = self.lock();
        let slot = inner.slot(target);
        if slot.run != run || !slot.active || slot.state.status != Status::Running {
            return;
        }
        let elapsed = slot.started.map(|s| s.elapsed().as_secs_f64()).unwrap_or_default();
        slot.state.status = Status::Passed;
        slot.state.pass_seconds = Some(format!("{elapsed:.1}"));
        slot.state.signature = Some(slot.signature.clone());
        slot.state.error = None;
        let label = if slot.signature == "singleplayer" { "单人世界测试" } else { target.label() };
        slot.state.push_line(&format!("[RDI] {label}通过"));
    }

    fn set_stage(&self, target: Target, run: u64, stage: join::Stage) {
        self.set_phase(target, run, stage.name());
    }

    pub(super) fn set_phase(&self, target: Target, run: u64, stage: &'static str) {
        let mut inner = self.lock();
        let slot = inner.slot(target);
        if slot.run == run {
            slot.state.stage = Some(stage);
        }
    }

    /// `handleServerLine` of the server test.
    pub(super) fn line(&self, target: Target, run: u64, line: &str, hint: &str) {
        let verdict = {
            let mut inner = self.lock();
            let closed = inner.closed;
            let slot = inner.slot(target);
            if closed || slot.run != run || !slot.active {
                return;
            }
            slot.state.push_line(line);
            if slot.state.status != Status::Running {
                return;
            }
            let verdict = testrun::server_line(line);
            match &verdict {
                Line::Passed(seconds) => {
                    let elapsed = slot.started.map(|s| s.elapsed().as_secs_f64()).unwrap_or_default();
                    slot.state.status = Status::Passed;
                    slot.state.pass_seconds = Some(seconds.clone().unwrap_or_else(|| format!("{elapsed:.1}")));
                    slot.state.signature = Some(slot.signature.clone());
                    slot.state.error = None;
                }
                Line::Crashed => {
                    slot.crashed = true;
                    slot.state.status = Status::Failed;
                }
                Line::MissingServerFiles => slot.state.push_line(hint),
                Line::Other => {}
            }
            verdict
        };
        match verdict {
            Line::Passed(_) | Line::Crashed => self.terminate_after(target, run, 1000),
            _ => {}
        }
    }

    /// `terminateProcessAfter`.
    fn terminate_after(&self, target: Target, run: u64, millis: u64) {
        let tests = self.clone();
        let spawned = std::thread::Builder::new().name("modpack-test-stop".into()).spawn(move || {
            std::thread::sleep(Duration::from_millis(millis));
            let processes = {
                let mut inner = tests.lock();
                let slot = inner.slot(target);
                if slot.run == run { slot.processes.clone() } else { Vec::new() }
            };
            for process in processes {
                if let Err(error) = process.stop() {
                    tracing::warn!(error = %format!("{error:#}"), "终止整合包测试进程失败");
                }
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "终止整合包测试进程失败");
        }
    }

    /// `launchAndRegisterProcess`: `false` when the run ended meanwhile (the caller stops it).
    pub(super) fn attach(&self, target: Target, run: u64, process: Arc<Proc>) -> bool {
        let decided = {
            let mut inner = self.lock();
            let closed = inner.closed;
            let slot = inner.slot(target);
            if closed || slot.run != run || !slot.active || slot.stop_requested {
                return false;
            }
            slot.processes.push(process);
            slot.state.status != Status::Running
        };
        // A passing or a crash line came before the process was registered.
        if decided {
            self.terminate_after(target, run, 500);
        }
        true
    }

    /// `stop` of a running run, for a cancelled task.
    pub(super) fn request_stop(&self, target: Target, run: u64) {
        let mut inner = self.lock();
        let slot = inner.slot(target);
        if slot.run != run {
            return;
        }
        slot.stop_requested = true;
        if slot.state.status == Status::Running {
            slot.state.status = Status::Stopped;
        }
        slot.state.push_line(if target == Target::Join { "[RDI] 已发送停止进服测试指令" } else { "[RDI] 已发送停止测试服务器指令" });
    }

    /// `completeProcess` and the end of the job: the final state of the run.
    pub(super) fn end(&self, target: Target, run: u64, exit: Option<Option<i32>>, failure: Option<String>) -> State {
        let mut inner = self.lock();
        let slot = inner.slot(target);
        if slot.run != run {
            return slot.state.clone();
        }
        // A process that could not be stopped still counts as running.
        slot.monitors.iter().for_each(Monitor::finish);
        slot.processes.retain(|p| p.alive());
        slot.cancel = None;
        slot.active = false;
        if let Some(message) = failure {
            if slot.state.status != Status::Passed {
                slot.state.status = Status::Failed;
                slot.state.error = Some(message);
            }
        } else if slot.state.status != Status::Passed {
            let failed = slot.crashed;
            if let Some(code) = exit
                && failed
                && code != Some(0)
            {
                slot.state.error = Some(format!("测试服务器异常退出: {}", code.unwrap_or(-1)));
            }
            slot.state.status = if failed { Status::Failed } else { Status::Stopped };
        }
        if target == Target::Join {
            slot.update_repeated_failure();
        }
        if slot.state.status == Status::Passed {
            slot.state.stage = None;
        } else {
            slot.state.files = slot.dirs.iter().flat_map(|dir| testrun::log_files(dir)).collect();
        }
        slot.state.clone()
    }
}

/// What one run needs from the draft.
pub struct Input {
    pub target: Target,
    pub(super) history: super::history::Snapshot,
    /// The draft, for the task's dedupe key.
    pub draft_id: String,
    pub revision: u64,
    /// The pack's name, for the task title.
    pub name: String,
    /// `LoadedLocalModpack.sourceDir`.
    pub source: PathBuf,
    pub server_files: Vec<super::server_pack::ServerExtra>,
    /// Where the test folders go (inside the draft's work folder).
    pub work: PathBuf,
    /// The draft's mods; the run processes them as `start` does.
    pub mods: Vec<Mod>,
    pub fabric: bool,
    /// The client extras (resource and shader packs).
    pub extras: Vec<Content>,
    /// `V201`, as the draft names the version.
    pub mc_label: String,
    /// `1.20.1`.
    pub mc_version: String,
    /// `forge`, `neoforge` or `Fabric`.
    pub loader: String,
}

/// What the processes need from the launcher: the room deps (install, content store, game
/// runtime, account) and the window size a game started from the UI gets.
pub struct Needs {
    pub room: RoomDeps,
    pub window: (u32, u32),
    pub reuse_server: bool,
    pub record_exceptions: bool,
    pub reviewed_revision: Option<u64>,
}

pub fn task_key(draft_id: &str, target: Target) -> String {
    format!("modpack-test:{draft_id}:{}", target.name())
}

fn steps(target: Target) -> &'static [&'static str] {
    match target {
        Target::Join => &["下载测试服务端", "准备服务端和客户端", "启动服务端", "启动客户端并进服", "停留"],
        Target::Server => &["下载测试服务端", "准备测试服务器", "运行服务端测试"],
    }
}

/// `start`: marks the run running and submits its task; returns the task id.
pub fn start(tests: &Tests, input: Input, needs: Needs, drafts: super::drafts::Drafts) -> Result<String> {
    let target = input.target;
    let mods = testrun::run_mods(&input.mods, input.fabric);
    let run = tests.begin(target, testrun::signature(&mods))?;
    if target == Target::Join {
        tests.lock().join.record_exceptions = needs.record_exceptions;
    }
    let title = format!("{} {}", target.label(), input.name);
    let key = task_key(&input.draft_id, target);
    let (tasks, handle) = (needs.room.install.tasks.clone(), needs.room.install.runtime.clone());
    let worker = tests.clone();
    let started = Instant::now();
    let task = tasks.submit_steps(&handle, title, key, steps(target), move |ctx| {
        if target == Target::Join {
            worker.set_task(target, run, ctx.id(), ctx.cancel.clone());
            worker.publish_feedback(&ctx, &input.draft_id, run);
        }
        let preflight = super::analyze::Input {
            source: input.source.clone(),
            cache: needs.room.install.store.root.clone(),
            mods: mods.clone(),
            server: input.server_files.clone(),
            mc: input.mc_version.clone(),
            loader: input.loader.clone(),
        };
        let scan = super::analyze::prepare(&preflight, &needs.room.install, &ctx, &needs.room.play.database);
        let mut evidence = None;
        let result = scan.and_then(|report| {
            evidence = Some(report);
            let report = evidence.as_ref().unwrap();
            ctx.cancel.check()?;
            for issue in report["issues"].as_array().into_iter().flatten().filter(|i| i["severity"] == "high").take(8) {
                ctx.event(format!("Preflight: {}: {}", issue["mod"], issue["detail"]));
            }
            if input.fabric && drafts.with(&input.draft_id, |d| Ok(d.reconcile_fabric()))? {
                bail!("下载后的Fabric声明已更正草稿分端，请核对新分端并重新启动测试");
            }
            match target {
                Target::Join => execute_join(&worker, run, &input, &mods, &needs, &ctx),
                Target::Server => execute_server(&worker, run, &input, &mods, &needs, &ctx),
            }
        });
        let cancelled = ctx.cancel.cancelled();
        let failure = match &result {
            Ok(End::Failed(message)) => Some(message.clone()),
            Ok(_) => None,
            Err(_) if cancelled => None,
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "整合包测试失败");
                let prefix = if target == Target::Join { "启动进服测试失败" } else { "启动测试服务器失败" };
                Some(format!("{prefix}: {error}"))
            }
        };
        let exit = match &result {
            Ok(End::Exited(code)) => Some(*code),
            _ => None,
        };
        if cancelled {
            worker.request_stop(target, run);
        }
        let state = worker.end(target, run, exit, if cancelled { None } else { failure });
        if target == Target::Join {
            worker.publish_feedback(&ctx, &input.draft_id, run);
        }
        if let Some(report) = evidence {
            if state.status == Status::Failed && !cancelled {
                match super::analyze::record_failure(&needs.room.play.database, &preflight, &report, &state) {
                    Ok(n) if n > 0 => ctx.event(format!("Recorded {n} file references from failure diagnostics.")),
                    Err(error) => tracing::warn!(%error,"无法记录兼容性线索"),
                    _ => {}
                }
            }
            if let Err(e) = drafts.with(&input.draft_id, |d| {
                if d.revision == input.revision {
                    d.analysis = Some(report);
                }
                Ok(())
            }) {
                tracing::debug!(%e,"测试草稿已关闭");
            }
        }
        if state.status == Status::Failed {
            ctx.event(format!("Test draft_id={}, target={}.", input.draft_id, target.name()));
            for file in &state.files {
                ctx.event(format!("Test log: {}", file.display()));
            }
        }
        match state.status {
            Status::Passed => {
                if matches!(result, Ok(End::Passed)) && !cancelled
                    && let Err(error) = super::history::record(&needs.room.play.database, &input, run, &state, &mods, started.elapsed())
                {
                    tracing::warn!(error = %format!("{error:#}"), "保存进服测试分端记录失败");
                    ctx.event("进服测试已通过，但未能保存本地Mod分端记录");
                }
                ctx.finish(format!("{}通过，用时{}秒", target.label(), state.pass_seconds.unwrap_or_default()));
                Ok(())
            }
            _ if cancelled => Err(anyhow!("任务已取消")),
            _ => Err(anyhow!(state.error.unwrap_or_else(|| format!("{}已停止，未通过", target.label())))),
        }
    });
    // Closing the draft cancels the run through its task's cancellation.
    tests.set_task(target, run, &task, tasks.cancellation(&task).unwrap_or_default());
    Ok(task)
}

/// How a run ended that was not cancelled.
#[derive(Debug)]
pub(super) enum End {
    /// The server test's process exit; its lines decided the result.
    Exited(Option<i32>),
    Passed,
    Failed(String),
}

/// The server's command, folder and whether it is stopped with `stop`; installs the test server
/// when it is missing. Steps 0 and 1 of the task.
fn prepare_server(tests: &Tests, run: u64, input: &Input, mods: &[Mod], needs: &Needs, install: &crate::mc_install::Deps, ctx: &Context) -> Result<(Vec<String>, PathBuf, bool)> {
    let target = input.target;
    let (deps, cancel) = (&needs.room, &ctx.cancel);
    let handle = &deps.install.runtime;
    let say = |line: String| tests.say(target, run, ctx, line);
    if target == Target::Join {
        tests.set_phase(target, run, "download_server");
        tests.publish_feedback(ctx, &input.draft_id, run);
    }
    ctx.step(0);
    let runtime = ServerRuntime::resolve(&input.mc_version, &input.loader).ok_or_else(|| anyhow!("不支持{} {}测试服务端", input.mc_version, input.loader))?;
    let (i, r) = (install.clone(), runtime);
    if handle.block_on(tokio::task::spawn_blocking(move || test_server::installed(&i, &r)))? {
        say("测试服务端已就绪".into());
    } else {
        say(runtime.task_title());
        let titles = runtime.steps();
        let step = |index: usize| say(format!("== {}", titles[index]));
        handle.block_on(test_server::install(install, &runtime, cancel, &step, &say))?;
        let (i, r) = (install.clone(), runtime);
        ensure!(handle.block_on(tokio::task::spawn_blocking(move || test_server::installed(&i, &r)))?, "测试服务端下载后仍不完整，请重试");
    }
    tests.check(target, run, cancel)?;
    if target == Target::Join {
        tests.set_phase(target, run, "prepare");
        tests.publish_feedback(ctx, &input.draft_id, run);
    }
    ctx.step(1);
    let unknown = mods.iter().filter(|m| m.side == crate::pack_install::mods::Side::Unknown).count();
    if unknown > 0 {
        say(format!("有{unknown}个Mod的端未知，没有参与测试，请先设置它们的端"));
    }
    let libraries = install.libraries();
    let dir = tests.new_dir(target, run, || testrun::create_server_dir(&input.source, &input.work, &libraries))?;
    materialize_mods(deps, &dir, mods, cancel, &say)?;
    testrun::prepare_server_content(&dir, &input.source, mods)?;
    testrun::apply_server_files(&dir, &input.server_files)?;
    tests.check(target, run, cancel)?;
    let command = server_command(&runtime, install, &dir)?;
    Ok((command, dir, runtime == ServerRuntime::Fabric))
}

/// The Java and the folders of a run.
pub(super) fn install_deps(deps: &RoomDeps) -> Result<crate::mc_install::Deps> {
    let jdk = deps.install.runtime.block_on(crate::java_runtime::resolved()).ok_or_else(|| anyhow!(crate::java_runtime::MISSING_MESSAGE))?;
    let mut install = deps.play.install.clone();
    install.java = jdk.java();
    Ok(install)
}

fn log_command(command: &[String]) {
    tracing::info!(command = %crate::mc_launch::mask_secrets(command).join(" "), "整合包测试启动命令");
}

/// The server test up to the process exit.
fn execute_server(tests: &Tests, run: u64, input: &Input, mods: &[Mod], needs: &Needs, ctx: &Context) -> Result<End> {
    let target = input.target;
    let cancel = &ctx.cancel;
    tests.check(target, run, cancel)?;
    tests.clear_dirs(target);
    let install = install_deps(&needs.room)?;
    let (command, dir, graceful) = prepare_server(tests, run, input, mods, needs, &install, ctx)?;
    log_command(&command);
    ctx.step(steps(target).len() - 1);
    ctx.progress("测试服务器启动中", None);

    let hint = format!("{}-{}缺少测试服务端文件，请重新开始服务端测试", input.mc_version, input.loader);
    let monitor = Monitor::new(&dir, &command[0], "server");
    tests.lock().slot(target).monitors.push(monitor.clone());
    let output = monitor.clone();
    let (lines, id) = (tests.clone(), run);
    let on_line = move |line: String| {
        if !line.is_empty() {
            output.line(&line);
            lines.line(target, id, &line, &hint);
        }
    };
    let started = if graceful { crate::mc_launch::spawn_with_input(&command, &dir, on_line)? } else { crate::mc_launch::spawn(&command, &dir, on_line)? };
    let process = Arc::new(Proc::new(started.child, graceful));
    if !tests.attach(target, run, process.clone()) {
        process.stop()?;
        bail!("整合包测试已取消");
    }
    let mut stopping = false;
    loop {
        if let Some(code) = process.exited() {
            return Ok(End::Exited(code));
        }
        if !stopping && let Some(reason) = monitor.tick(&process, ctx) {
            process.stop()?;
            return Ok(End::Failed(reason));
        }
        if cancel.cancelled() && !stopping {
            stopping = true;
            tests.request_stop(target, run);
            if let Err(error) = process.stop() {
                tracing::warn!(error = %format!("{error:#}"), "停止整合包测试失败");
            }
        }
        std::thread::sleep(POLL);
    }
}

// A server may survive a client startup failure only with explicit opt-in.
// The output reader holds a weak session pointer so dropping the draft releases it.
type ServerOutput = Arc<Mutex<Option<(u64, Monitor, Arc<Mutex<Join>>)>>>;
struct WarmServer {
    process: Option<Arc<Proc>>,
    signature: String,
    port: u16,
    dir: PathBuf,
    command: Vec<String>,
    route: ServerOutput,
    parked: Instant,
}
const REUSE: Duration = Duration::from_secs(180);
impl Drop for WarmServer {
    fn drop(&mut self) {
        if let Some(server) = self.process.take()
            && server.alive()
        {
            server.kill();
        }
    }
}
pub(super) fn server_signature(mods: &[Mod]) -> String {
    use crate::pack_install::mods::Side;
    testrun::signature(&mods.iter().filter(|m| matches!(m.side, Side::Server | Side::Both)).cloned().collect::<Vec<_>>())
}
impl Tests {
    pub(super) fn clear_warm(&self) {
        self.lock().warm.take();
    }
    fn park(&self, server: WarmServer) -> bool {
        let mut inner = self.lock();
        if inner.closed || inner.join.stop_requested {
            return false;
        }
        let parked = server.parked;
        let weak = Arc::downgrade(&self.0);
        if std::thread::Builder::new()
            .name("upload-server-expiry".into())
            .spawn(move || {
                std::thread::sleep(REUSE);
                if let Some(inner) = weak.upgrade() {
                    let mut inner = inner.lock().unwrap_or_else(PoisonError::into_inner);
                    if inner.warm.as_ref().is_some_and(|s| s.parked == parked) {
                        inner.warm.take();
                    }
                }
            })
            .is_err()
        {
            return false;
        }
        inner.join.processes.retain(|p| !Arc::ptr_eq(p, server.process.as_ref().unwrap()));
        inner.warm = Some(server);
        true
    }
}
fn execute_join(tests: &Tests, run: u64, input: &Input, mods: &[Mod], needs: &Needs, ctx: &Context) -> Result<End> {
    let target = input.target;
    let (deps, cancel) = (&needs.room, &ctx.cancel);
    let say = |line: String| tests.say(target, run, ctx, line);
    tests.check(target, run, cancel)?;
    let signature = server_signature(mods);
    let mut warm =
        tests.lock().warm.take().filter(|s| {
            needs.reuse_server && s.signature == signature && s.parked.elapsed() < REUSE && s.process.as_ref().is_some_and(|p| p.alive())
        });
    let install = install_deps(deps)?;
    let (server_command, server_dir, graceful, port, route) = if let Some(s) = &warm {
        let old = tests.lock().slot(target).dirs.split_off(1);
        for dir in old {
            super::reader::remove_tree(&dir);
        }
        say("复用同一草稿中仍在运行的测试服务端，重新验证进服".into());
        (s.command.clone(), s.dir.clone(), false, s.port, s.route.clone())
    } else {
        tests.clear_dirs(target);
        let (command, dir, graceful) = prepare_server(tests, run, input, mods, needs, &install, ctx)?;
        let port = join::free_port()?;
        join::write_server_properties(&dir, port)?;
        (command, dir, graceful, port, Arc::new(Mutex::new(None)))
    };
    let client_dir = tests.new_dir(target, run, || testrun::create_client_dir(&input.source, &input.work, &input.mc_label))?;
    materialize_mods(deps, &client_dir, mods, cancel, &say)?;
    testrun::prepare_client_content(&client_dir, &input.source, mods, &input.mc_label)?;
    materialize_extras(deps, &client_dir, &input.extras, cancel, &say)?;
    join::write_client_settings(&client_dir, &input.loader)?;
    tests.check(target, run, cancel)?;
    // The port may be taken until the server binds it; the server then fails to start.
    let recording = needs.record_exceptions.then(|| Recording::new(&client_dir, &install.java)).transpose()?;
    tests.lock().join.recording = recording.clone();
    let jvm_args = recording.as_ref().map(|r| r.jvm_args()).unwrap_or_default();
    let client_command = client_command(input, needs, &install, &client_dir, port, cancel, &say, &jvm_args)?;
    let free = crate::play::free_memory_mb();
    if free < JOIN_MEMORY_MB {
        say(format!("可用内存只有{:.1}GB，服务端和客户端要同时运行，内存可能不够", free as f64 / 1024.0));
    }
    tests.check(target, run, cancel)?;

    let machine = Arc::new(Mutex::new(if warm.is_some() { Join::ready_server(Instant::now()) } else { Join::new(Instant::now()) }));
    let mut processes = Processes::default();
    let monitor = Monitor::new(&server_dir, &server_command[0], "server");
    tests.lock().slot(target).monitors.push(monitor.clone());
    *route.lock().unwrap_or_else(PoisonError::into_inner) = Some((run, monitor, machine.clone()));
    if let Some(s) = &mut warm {
        processes.server = s.process.take();
    }
    tests.set_stage(target, run, if warm.is_some() { join::Stage::Client } else { join::Stage::Server });
    tests.publish_feedback(ctx, &input.draft_id, run);
    let end = run_join(tests, run, &input.draft_id, ctx, &machine, &mut processes, |side| {
        let (command, dir) = match side {
            Peer::Server => (&server_command, &server_dir),
            Peer::Client => (&client_command, &client_dir),
        };
        log_command(command);
        let weak = Arc::downgrade(&tests.0);
        let started = match side {
            Peer::Server => {
                let route = route.clone();
                crate::mc_launch::spawn_with_input(command, dir, move |line: String| {
                    if !line.is_empty()
                        && let Some(inner) = weak.upgrade()
                        && let Some((id, monitor, machine)) = route.lock().unwrap_or_else(PoisonError::into_inner).clone()
                    {
                        monitor.line(&line);
                        Tests(inner).log(target, id, &format!("{} {line}", side.tag()));
                        machine.lock().unwrap_or_else(PoisonError::into_inner).line(side, &line, Instant::now());
                    }
                })?
            }
            Peer::Client => {
                let monitor = Monitor::new(dir, &command[0], "client");
                if let Some(recording) = &recording {
                    monitor.record_exceptions(recording.clone());
                    ctx.event("The client was launched with startup JFR exception recording enabled.");
                }
                tests.lock().slot(target).monitors.push(monitor.clone());
                let machine = machine.clone();
                crate::mc_launch::spawn(command, dir, move |line: String| {
                    if !line.is_empty()
                        && let Some(inner) = weak.upgrade()
                    {
                        monitor.line(&line);
                        Tests(inner).log(target, run, &format!("{} {line}", side.tag()));
                        machine.lock().unwrap_or_else(PoisonError::into_inner).line(side, &line, Instant::now());
                    }
                })?
            }
        };
        Ok(Proc::new(started.child, side == Peer::Server && graceful))
    });
    if let Some(evidence) = machine.lock().unwrap_or_else(PoisonError::into_inner).failure_evidence() {
        tests.lock().join.failure_evidence = Some(evidence);
    }
    // The launcher force-stops the client, so dumponexit alone cannot preserve a stalled join.
    if let (Some(recording), Some(client)) = (&recording, &processes.client)
        && let Err(error) = recording.snapshot(client)
    {
        ctx.event(format!("Could not save final client JFR snapshot. {error}"));
    }
    if matches!(end, Ok(End::Passed)) {
        tests.pass(target, run);
    }
    *route.lock().unwrap_or_else(PoisonError::into_inner) = None;
    if needs.reuse_server
        && matches!(end, Ok(End::Failed(_)))
        && !cancel.cancelled()
        && machine.lock().unwrap_or_else(PoisonError::into_inner).stage() == join::Stage::Client
        && processes.server.as_ref().is_some_and(|p| p.alive())
        && let Some(client) = &processes.client
        && client.stop().is_ok()
        && !client.alive()
        && tests.park(WarmServer {
            process: processes.server.take(),
            signature,
            dir: server_dir,
            port,
            command: server_command,
            route,
            parked: Instant::now(),
        })
    {
        ctx.event("Local server reusable for up to 180 seconds with reuse_server=true and the same server files.");
    }
    processes.stop(matches!(end, Ok(End::Passed)));
    end
}

/// The processes of a join run.
#[derive(Default)]
pub(super) struct Processes {
    server: Option<Arc<Proc>>,
    client: Option<Arc<Proc>>,
}

impl Processes {
    /// The client first; a server that did nothing wrong may end by itself.
    pub(super) fn stop(&self, ask_server: bool) {
        if let Some(Err(error)) = self.client.as_ref().map(|p| p.stop()) {
            tracing::warn!(error = %format!("{error:#}"), "停止测试客户端失败");
        }
        let Some(server) = &self.server else { return };
        if ask_server && server.send("stop").is_ok() {
            server.ended_within(FABRIC_STOP_WAIT);
        }
        if let Err(error) = server.stop() {
            tracing::warn!(error = %format!("{error:#}"), "停止测试服务器失败");
        }
    }
}

/// Drives the processes as the rules say until the run passed, failed or was cancelled.
pub(super) fn run_join(
    tests: &Tests,
    run: u64,
    draft_id: &str,
    ctx: &Context,
    machine: &Mutex<Join>,
    processes: &mut Processes,
    spawn: impl Fn(Peer) -> Result<Proc>,
) -> Result<End> {
    let target = Target::Join;
    let lock = || machine.lock().unwrap_or_else(PoisonError::into_inner);
    let start = |side: Peer| -> Result<Arc<Proc>> {
        let process = Arc::new(spawn(side)?);
        if !tests.attach(target, run, process.clone()) {
            process.stop()?;
            bail!("整合包测试已取消");
        }
        Ok(process)
    };
    let mut shown = None;
    if let Some(server) = &processes.server {
        ensure!(tests.attach(target, run, server.clone()), "整合包测试已取消");
    } else {
        processes.server = Some(start(Peer::Server)?);
    }
    loop {
        if cancel_requested(tests, target, run, ctx) {
            bail!("任务已取消");
        }
        let stage = lock().stage();
        if shown != Some(stage) {
            shown = Some(stage);
            tests.set_stage(target, run, stage);
            let (step, message) = match stage {
                join::Stage::Server => (2, "测试服务器启动中"),
                join::Stage::Client => (3, "测试客户端启动中，会自动进入测试服务器"),
                join::Stage::Enter => (3, "已进服，等待客户端加载世界"),
                join::Stage::Stay => (4, "已进入世界，检查客户端是否正常"),
            };
            if let Some(monitor) = tests.lock().slot(target).monitors.get(usize::from(stage != join::Stage::Server)) { monitor.stage(); }
            tests.publish_feedback(ctx, draft_id, run);
            ctx.step(step);
            tests.say(target, run, ctx, message.into());
            ctx.event(format!("The join test reached {}.", stage.name()));
        }
        for (side, process) in [(Peer::Server, &processes.server), (Peer::Client, &processes.client)] {
            if let Some(code) = process.as_ref().and_then(|p| p.exited()) {
                lock().exited(side, code, Instant::now());
            }
        }
        let index = usize::from(processes.client.is_some());
        let monitor = tests.lock().slot(target).monitors.get(index).cloned();
        if let (Some(monitor), Some(process)) = (monitor, processes.client.as_ref().or(processes.server.as_ref())) {
            let failure = monitor.tick_join(process, ctx, || tests.publish_feedback(ctx, draft_id, run));
            if let Some(reason) = failure {
                tests.lock().join.failure_evidence = monitor.failure_evidence();
                return Ok(End::Failed(reason));
            }
        }
        let action = lock().tick(Instant::now());
        match action {
            Action::Wait => {}
            Action::StartClient => processes.client = Some(start(Peer::Client)?),
            Action::Send(line) => {
                if let Some(Err(error)) = processes.server.as_ref().map(|p| p.send(&line)) {
                    // A server that ended is seen above; its exit names the cause.
                    tracing::warn!(error = %format!("{error:#}"), "向测试服务器发送命令失败");
                }
            }
            Action::Passed => {
                tests.log(target, run, &format!("[RDI] 客户端回应最慢{}毫秒", lock().slowest().as_millis()));
                return Ok(End::Passed);
            }
            Action::Failed(message) => {
                let message = format!("{}阶段失败：{message}", lock().stage().label());
                tests.log(target, run, &format!("[RDI] {message}"));
                return Ok(End::Failed(message));
            }
        }
        std::thread::sleep(POLL);
    }
}

fn cancel_requested(tests: &Tests, target: Target, run: u64, ctx: &Context) -> bool {
    ctx.cancel.cancelled() || !tests.current(target, run) || tests.lock().slot(target).stop_requested
}

/// `modpackTestModSourceResolver`: the run's mods linked from the content store.
fn materialize_mods(deps: &RoomDeps, dir: &Path, mods: &[Mod], cancel: &Cancellation, say: &(dyn Fn(String) + Sync)) -> Result<()> {
    let requests = crate::pack_install::mod_download_requests(&deps.install, mods)?;
    let progress = |_: crate::download::Progress| {};
    deps.install.runtime.block_on(deps.install.store.materialize(&requests, &dir.join(testrun::MOD_SOURCES), cancel, &progress))?;
    say(format!("已准备{}个Mod", mods.len()));
    Ok(())
}

/// `modpackTestClientExtraResolver` (`materializeClientExtras`): extras whose file is already in
/// the test folder are kept.
fn materialize_extras(deps: &RoomDeps, dir: &Path, extras: &[Content], cancel: &Cancellation, say: &(dyn Fn(String) + Sync)) -> Result<()> {
    if extras.is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    for extra in crate::pack_install::extras::merge(extras)? {
        let relative = crate::pack_install::extras::normalize_path(&extra.target()?)?;
        match std::fs::symlink_metadata(dir.join(&relative)) {
            Ok(meta) => ensure!(meta.is_file(), "客户端额外内容目标不是安全的普通文件: {relative}"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing.push(extra),
            Err(error) => return Err(error.into()),
        }
    }
    if !missing.is_empty() {
        say(format!("准备{}个资源包和光影", missing.len()));
        let requests = crate::pack_install::extra_download_requests(&deps.install, &missing)?;
        let progress = |_: crate::download::Progress| {};
        deps.install.runtime.block_on(deps.install.store.materialize(&requests, dir, cancel, &progress))?;
    }
    Ok(())
}

/// `prepareClientLoader` and `prepareClientLaunch`: the install, the game runtime and the
/// command of a room game without the RDI core, joining the test server on `port` by itself.
fn client_command(input: &Input, needs: &Needs, install: &crate::mc_install::Deps, dir: &Path, port: u16, cancel: &Cancellation, say: &(dyn Fn(String) + Sync), jvm_args: &[String]) -> Result<Vec<String>> {
    let args = ["--quickPlayMultiplayer".to_owned(), format!("127.0.0.1:{port}")];
    game_command(needs, install, dir, cancel, say, jvm_args, &input.mc_version, &input.loader, &args, None)
}

/// Only test clients have the RDI runtime. The server keeps its own dependencies.
pub(super) fn prepare_test_mods(
    runtime: &crate::play::runtime::GameRuntime,
    selection: crate::play::runtime::Selection,
    dir: &Path,
    cancel: &Cancellation,
    say: &dyn Fn(String),
) -> Result<usize> {
    if !runtime.deduplicate_zstd(selection) {
        return Ok(0);
    }
    crate::zstd_jni::prepare_test(dir, cancel, say)
}

pub(super) fn game_command(needs: &Needs, install: &crate::mc_install::Deps, dir: &Path,
    cancel: &Cancellation, say: &(dyn Fn(String) + Sync), jvm_args: &[String], mc_version: &str,
    loader: &str, args: &[String], task: Option<&Context>) -> Result<Vec<String>> {
    use crate::mc_launch;
    let deps = &needs.room;
    let handle = &deps.install.runtime;
    let version_id = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let target = crate::mc_install::Target { mc_version: mc_version, loader: loader, version_id: &version_id, version_dir: dir };
    let launch = if let Some(ctx) = task {
        let batch = crate::tasks::mods::Batch::new(0);
        batch.phase("准备Minecraft和加载器");
        handle.block_on(batch.watch_files(ctx, crate::mc_install::prepare_for_launch(
            install, &target, cancel, &|line| batch.phase(line),
        )))?
    } else {
        handle.block_on(crate::mc_install::prepare_for_launch(install, &target, cancel, say))?
    };
    if let Err(error) = crate::play::clean_early_display(dir) {
        tracing::warn!(error = %format!("{error:#}"), "旧版加载界面清理失败");
    }
    let runtime = crate::play::runtime::GameRuntime::load(&deps.runtime_dir)?;
    let selection = crate::play::runtime::Selection::for_room(mc_version, loader);
    let stripped = prepare_test_mods(&runtime, selection, dir, cancel, say)?;
    if stripped > 0 {
        let line = format!("已移除{stripped}个测试Mod中重复的zstd-jni，使用RDI运行库");
        if let Some(ctx) = task {
            ctx.event(line);
        } else {
            say(line);
        }
    }
    say("准备游戏媒体运行库".into());
    let natives = if selection.media {
        Some(runtime.prepare_media_natives(&deps.tools).map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "Minecraft媒体模块不可用");
            anyhow!("媒体模块缺失或损坏，请先修复")
        })?)
    } else {
        None
    };
    let dirs = install.directories();
    handle.block_on(crate::play::check_launch(&launch, dir, &dirs, &install.host))?;
    let account = crate::play::offline_account(join::PLAYER)?;
    let java = install.java.to_string_lossy().into_owned();
    let classpath = runtime.classpath_for(selection);
    let free = || crate::play::free_memory_mb();
    mc_launch::command(
        &mc_launch::Request {
            mc_version: mc_version,
            version_id: &version_id,
            version_dir: dir,
            manifest: &launch.manifest,
            loader: &launch.loader,
            account: &account,
            window: needs.window,
            java_override: None,
            max_memory_override: (deps.play.max_memory_mb <= 0).then_some(CLIENT_MEMORY_MB),
            extra_jvm_args: jvm_args,
            extra_game_args: args,
            rdi: Some(mc_launch::RdiRuntime { loader: loader, classpath: &classpath, media_natives: natives.as_deref() }),
            gtnh_root: None,
        },
        &mc_launch::Environment {
            directories: &dirs,
            host: &install.host,
            java: &java,
            java_major: 25,
            max_memory_mb: deps.play.max_memory_mb,
            launcher_version: &deps.play.launcher_version,
            free_memory_mb: &free,
        },
    )
}

/// `MinecraftLauncher.launchServer` and `startServerDesktop`; writes `eula.txt`. The heap starts
/// small (Kotlin: 6 GiB at once), since the join test runs a client next to the server.
pub fn server_command(runtime: &ServerRuntime, install: &crate::mc_install::Deps, dir: &Path) -> Result<Vec<String>> {
    let mut command = vec![install.java.to_string_lossy().into_owned(), crate::mc_launch::JAVA4SHELL_MITIGATION.into(), "-Xmx6G".into(), "-Xms1G".into()];
    command.extend(crate::mc_launch::UTF8_LOGGING.iter().map(|s| s.to_string()));
    match runtime {
        ServerRuntime::Fabric => {
            test_server::stage_fabric_runtime(install, dir)?;
            ensure!(
                dir.join(test_server::FABRIC_SERVER_LAUNCHER_JAR).is_file() && dir.join(test_server::FABRIC_SERVER_JAR).is_file(),
                "Fabric测试服务端运行文件不完整，请先下载测试服务端"
            );
            command.extend(["--enable-native-access=ALL-UNNAMED".into(), "-jar".into(), test_server::FABRIC_SERVER_LAUNCHER_JAR.into(), "nogui".into()]);
        }
        ServerRuntime::Installer(_) => {
            let args = runtime.args_file(test_server::unix(install)).unwrap_or_default();
            command.extend([format!("@libraries/{args}"), "%*".into(), "--nogui".into()]);
        }
    }
    std::fs::write(dir.join("eula.txt"), "eula=true")?;
    Ok(command)
}

#[cfg(test)]
mod reuse_tests {
    use super::*;
    #[test]
    fn closing_a_draft_terminates_its_parked_server() {
        let tests = Tests::default();
        let server = Arc::new(Proc::new(super::super::tester_tests::sleeper(), false));
        let run = tests.begin(Target::Join, "run".into()).unwrap();
        assert!(tests.attach(Target::Join, run, server.clone()));
        let warm = WarmServer {
            process: Some(server.clone()),
            signature: "run".into(),
            port: 1234,
            dir: Default::default(),
            command: vec![],
            route: Default::default(),
            parked: Instant::now(),
        };
        assert!(tests.park(warm));
        tests.end(Target::Join, run, None, Some("client failed".into()));
        assert!(!tests.busy() && server.alive());
        assert!(tests.close(Duration::ZERO));
        assert!(server.ended_within(Duration::from_secs(5)));
    }
}

#[cfg(test)]
#[path = "feedback_tests.rs"]
mod feedback_tests;
