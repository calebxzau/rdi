//! A shutdown request outlives the RPC acknowledgement. Only the child watcher
//! releases the version. Timeouts give the player a choice, never permission to kill.
use super::{GameAi, Sessions, recovery};
use crate::dm::{capabilities, identity::Identity, session::Session as DmSession};
use std::sync::Arc;
use crate::ipc::{IpcServer, Session, wire::Codec};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

#[derive(Default)]
pub(super) struct Lifecycle {
    pub link: Option<Session>,
    identity: Option<Identity>,
    pub dm: Option<Arc<DmSession>>,
    pub draining: crate::dm::session::Draining,
    pub game_cache: Option<std::sync::Arc<crate::game::Cache>>,
    pub stop: Option<oneshot::Sender<()>>,
    pub forced: bool,
    pub window: Vec<String>,
    pub prompt: Option<Instant>,
    phase: String,
    deadline: Option<Instant>,
    hosting: bool,
    ordinary: bool,
    outcome: Option<String>,
}

impl Lifecycle {
    pub fn dm_detail(&self) -> Option<String> {
        let dm = self.dm.as_ref()?;
        let events = self.link.as_ref()?.events();
        let status = events.borrow();
        if !status.responsive || status.closed {
            return None;
        }
        dm.describe(status.dm.as_ref()?)
    }

    pub fn close_dm(&mut self) {
        self.identity = None;
        if let Some(dm) = self.dm.take() {
            self.draining = dm.close();
        }
    }

    pub fn request(&mut self, now: Instant) {
        // The last world may already have finished saving before the launcher started to close.
        if self.prompt.is_some() {
            return;
        }
        let initial = now + Duration::from_secs(if self.ordinary { 5 } else { 15 });
        self.prompt = Some(match self.phase.as_str() {
            "saving_world" | "final_sync" => self.deadline.unwrap_or(initial),
            _ => initial,
        });
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    fn progress(&mut self, p: &Value, now: Instant) {
        let phase = p["phase"].as_str().unwrap_or_default();
        if self.phase == phase {
            return;
        }
        if self.phase == "final_sync" && phase == "saving_world" {
            return;
        }
        let wait = match phase {
            "saving_world" => {
                self.outcome = None;
                Duration::from_secs(15)
            }
            "final_sync" => {
                self.hosting = true;
                Duration::from_millis(p["remainingMs"].as_u64().unwrap_or(20_000).min(20_000))
            }
            "finished" => {
                self.outcome = Some(p["sync"].as_str().unwrap_or("unknown").to_owned());
                Duration::from_secs(5)
            }
            _ => return,
        };
        self.phase = phase.into();
        self.deadline = Some(now + wait);
        if self.prompt.is_some() {
            self.prompt = self.deadline;
        }
    }

    pub fn refresh(&mut self) {
        let Some(link) = &self.link else { return };
        let status = link.events().borrow().clone();
        if let Some(state) = &status.state {
            if state["hosting"] == true {
                self.hosting = true;
            }
            self.ordinary = state["hosting"] == false
                && matches!(state["state"].as_str(), Some("title" | "multiplayer"))
                && status.responsive
                && !status.closed;
            if status.progress.is_none() && state["state"] == "singleplayer" {
                self.phase.clear();
                self.deadline = None;
                self.outcome = None;
                self.hosting = state["hosting"] == true;
            }
        }
        if let Some(p) = &status.progress {
            self.progress(p, Instant::now());
        }
    }

    pub fn restart_safe(&self) -> bool {
        if self.draining.pending() || self.draining.uncertain() {
            return false;
        }
        match self.outcome.as_deref() {
            Some("confirmed") => true,
            Some("not_applicable") | None => !self.hosting,
            _ => false,
        }
    }

    pub fn exit_message(&self, message: Option<String>) -> Option<String> {
        let note = match self.outcome.as_deref() {
            _ if self.draining.uncertain() => "房间存档同步未确认，请保留本地世界",
            Some("confirmed") => "房间存档同步完成",
            Some("failed") => "房间存档同步失败，请保留本地世界",
            _ if !self.restart_safe() => "房间存档同步未确认，请保留本地世界",
            _ => return message,
        };
        tracing::info!(%note, "游戏退出");
        Some(format!("{} · {note}", message.as_deref().unwrap_or("游戏退出")))
    }
}

impl Sessions {
    pub(super) fn bind_dm(&self, id: &str, identity: Identity) -> Result<()> {
        self.with(|inner| {
            let game = inner.list.iter_mut().find(|s| s.id == id && s.preparing && !s.stop_requested)
                .context("启动已取消")?;
            ensure!(game.lifecycle.identity.is_none() && game.lifecycle.dm.is_none(), "游戏已绑定房间账号");
            game.lifecycle.identity = Some(identity);
            Ok(())
        })
    }

    pub(crate) fn dm_session(&self, id: &str) -> Option<Arc<DmSession>> {
        let inner = self.0.lock().unwrap();
        inner.list.iter().find(|s| s.id == id && s.alive())?.lifecycle.dm.clone()
    }

    pub(super) async fn ipc_args(&self, id: &str, jvm: &mut Vec<String>) -> Result<()> {
        let cell = self.0.lock().unwrap().server.clone();
        let server = cell.get_or_try_init(IpcServer::bind).await?;
        let pid = std::process::id();
        let (start, _) = recovery::strict_identity(pid)?.context("无法读取启动器进程身份")?;
        jvm.extend([
            format!("-Drdi.ipc.port={}", server.port()),
            format!("-Drdi.ipc.instance={id}"),
            format!("-Drdi.ipc.launcherPid={pid}"),
            format!("-Drdi.ipc.launcherStartedAt={start}"),
        ]);
        Ok(())
    }

    pub(super) fn expect_ipc(&self, id: &str, mc: &str, loader: &str, version_dir: &std::path::Path) -> Result<()> {
        let (tx, mut stop) = oneshot::channel();
        let pending = self.with(|inner| {
            let s = inner
                .list
                .iter_mut()
                .find(|s| s.id == id && s.preparing && !s.stop_requested)
                .context("启动已取消")?;
            let server = inner.server.get().context("游戏通信服务未启动")?;
            let loader = loader.to_ascii_lowercase();
            let pending = if let Some(identity) = s.lifecycle.identity.take() {
                let local = capabilities::for_game(mc, &loader, true);
                ensure!(local.join, "当前游戏不支持DM房间");
                let root = version_dir.to_owned();
                let dm = Arc::new(DmSession::new(identity, local));
                s.lifecycle.dm = Some(dm.clone());
                let slot = Arc::new(tokio::sync::Semaphore::new(1));
                server.expect_with_handler(id, mc, &loader, move |method, codec, body| {
                    super::dm_ipc::handle(dm.clone(), root.clone(), slot.clone(), method, codec, body)
                })?
            } else {
                server.expect(id, mc, &loader)?
            };
            s.lifecycle.stop = Some(tx);
            Ok::<_, anyhow::Error>(pending)
        })?;
        let (sessions, id) = (self.clone(), id.to_owned());
        tokio::spawn(async move {
            let Ok(link) = pending.await else { return };
            let mut events = link.events();
            let attached = sessions.with(|inner| {
                let s = inner.list.iter_mut().find(|s| s.id == id && s.alive())?;
                s.lifecycle.link = Some(link.clone());
                Some(())
            });
            if attached.is_none() {
                link.close();
                return;
            }
            let mut sent = false;
            let mut last = None;
            loop {
                let status = events.borrow_and_update().clone();
                let health = (status.closed, status.responsive);
                if last != Some(health) {
                    if status.closed {
                        sessions.append(&id, "[RDI] 游戏通信已断开，请在游戏内保存并退出");
                    } else if !status.responsive {
                        sessions.append(&id, "[RDI] 游戏暂时无响应，正在等待恢复");
                    } else if last.is_some() {
                        sessions.append(&id, "[RDI] 游戏通信已恢复");
                    }
                    last = Some(health);
                }
                sessions.with(|inner| {
                    let Some(s) = inner.list.iter_mut().find(|s| s.id == id && s.alive()) else {
                        return;
                    };
                    s.lifecycle.refresh();
                    if !s.stop_requested
                        && status.ready
                        && status.responsive
                        && link.supports("window.v1")
                        && !s.lifecycle.window.is_empty()
                    {
                        let args = std::mem::take(&mut s.lifecycle.window);
                        let link = link.clone();
                        tokio::spawn(async move {
                            if let Err(error) = super::window::apply(&link, args).await {
                                tracing::warn!(%error, "游戏窗口更新失败");
                            }
                        });
                    }
                    if status.closed {
                        s.lifecycle.close_dm();
                        s.lifecycle.game_cache = None;
                    } else if let Some(dm) = &s.lifecycle.dm {
                        dm.set_responsive(status.responsive);
                    }
                    s.ai = if status.closed || !status.responsive {
                        GameAi::Disconnected
                    } else if !status.ready {
                        GameAi::Waiting
                    } else if !status.operations.is_empty() && link.supports("game.v1") {
                        GameAi::Ready
                    } else {
                        GameAi::Unsupported
                    };
                });
                if status.closed {
                    break;
                }
                tokio::select! {
                    changed = events.changed() => if changed.is_err() { break; },
                    requested = &mut stop, if !sent => {
                        if requested.is_err() { break; }
                        sent = true;
                        let (link, sessions, id) = (link.clone(), sessions.clone(), id.clone());
                        tokio::spawn(async move {
                            let accepted = async {
                                let (codec, body) = link.call("lifecycle.shutdown", Codec::Json,
                                    br#"{"reason":"launcher"}"#.to_vec(), Duration::from_secs(5)).await?;
                                ensure!(codec == Codec::Json && serde_json::from_slice::<Value>(&body)?["accepted"] == true, "游戏未接受退出请求");
                                Ok::<_, anyhow::Error>(())
                            }.await;
                            if let Err(error) = accepted {
                                if sessions.session_alive(&id) { sessions.append(&id, format!("[RDI] 退出请求未确认，请在游戏内保存并退出。{error}")); }
                            }
                        });
                    }
                }
            }
        });
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn test_ipc(&self, id: &str) -> u16 {
        let cell = self.0.lock().unwrap().server.clone();
        let server = cell.get_or_try_init(IpcServer::bind).await.unwrap();
        self.expect_game_tools(id);
        self.expect_ipc(id, "1.21.1", "neoforge", std::path::Path::new(".")).unwrap();
        server.set_pid(id, 42);
        server.port()
    }

    pub fn connection(&self, id: &str) -> Result<Session> {
        let inner = self.0.lock().unwrap();
        let s = inner
            .list
            .iter()
            .find(|s| s.id == id && s.alive() && !s.stop_requested)
            .context("游戏已结束或正在退出")?;
        s.lifecycle.link.clone().context("游戏通信尚未就绪")
    }

    pub(crate) fn game_cache(&self, id: &str) -> Result<std::sync::Arc<crate::game::Cache>> {
        let mut inner = self.0.lock().unwrap();
        let s = inner.list.iter_mut().find(|s| s.id == id && s.alive() && !s.stop_requested && s.ai == GameAi::Ready)
            .context("游戏通信已断开")?;
        Ok(s.lifecycle.game_cache.get_or_insert_with(Default::default).clone())
    }

    pub fn begin_close(&self) {
        self.0.lock().unwrap().closing = true;
        self.stop_all(false);
    }

    pub fn awaiting_games(&self) -> bool {
        self.0.lock().unwrap().list.iter().any(|s| s.occupied())
    }

    pub fn prompt(&self) -> Option<(String, String)> {
        let now = Instant::now();
        let inner = self.0.lock().unwrap();
        let s = inner
            .list
            .iter()
            .find(|s| s.child.is_some() && s.lifecycle.prompt.is_some_and(|at| now >= at))?;
        Some((s.id.clone(), s.title.clone()))
    }

    pub fn force_stalled(&self, id: &str) {
        self.with(|inner| {
            let Some(s) = inner.list.iter_mut().find(|s| s.id == id) else {
                return;
            };
            let Some(child) = &s.child else { return };
            // A final sync can start while the player is deciding. Recheck under the session lock.
            s.lifecycle.refresh();
            if s.lifecycle.prompt.is_some_and(|at| Instant::now() >= at) {
                s.lifecycle.prompt = Some(Instant::now() + Duration::from_secs(15));
                s.lifecycle.forced = true;
                super::kill(child);
            }
        });
    }

    pub fn wait_longer(&self, id: &str) {
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                s.lifecycle.prompt = Some(Instant::now() + Duration::from_secs(15));
            }
        });
    }

    pub fn waiting_text(&self) -> Option<&'static str> {
        let inner = self.0.lock().unwrap();
        let phases = || inner.list.iter().filter(|s| s.alive()).map(|s| s.lifecycle.phase.as_str());
        if phases().any(|p| p == "final_sync") {
            Some("正在同步房间存档…")
        } else if phases().any(|p| p == "saving_world") {
            Some("正在保存世界…")
        } else if inner.list.iter().any(|s| s.lifecycle.draining.pending()) {
            Some("正在等待房间存档任务结束…")
        } else if phases().next().is_some() {
            Some("正在等待游戏退出…")
        } else {
            None
        }
    }
}

// Without Core there is no acknowledgement. Never turn a failed request into a kill.
pub(super) fn request_native_close(child: &std::sync::Mutex<std::process::Child>) {
    let mut child = child.lock().unwrap();
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    let pid = child.id();
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe extern "system" fn close(hwnd: HWND, target: LPARAM) -> i32 {
            let mut owner = 0;
            // SAFETY: EnumWindows supplies the handle. Only post to this child's visible windows.
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut owner);
                if owner == target as u32 && IsWindowVisible(hwnd) != 0 {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
            }
            1
        }
        // SAFETY: The callback uses only the PID value passed by EnumWindows.
        unsafe {
            EnumWindows(Some(close), pid as LPARAM);
        }
    }
    #[cfg(unix)]
    if !std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
    {
        tracing::warn!(pid, "请求退出游戏失败，请在游戏中保存并退出");
    }
}

#[test]
fn final_sync_has_its_own_deadline_and_retries_never_extend_it() {
    let mut lc = Lifecycle::default();
    let now = Instant::now();
    lc.request(now);
    lc.progress(&serde_json::json!({"phase":"saving_world"}), now);
    assert_eq!(lc.prompt, Some(now + Duration::from_secs(15)));
    let saved = now + Duration::from_secs(19);
    let progress = serde_json::json!({"phase":"final_sync","remainingMs":20000});
    lc.progress(&progress, saved);
    lc.progress(&progress, saved + Duration::from_secs(5));
    assert_eq!(lc.prompt, Some(saved + Duration::from_secs(20)));
    assert!(lc.exit_message(None).unwrap().contains("未确认"));
    lc.progress(&serde_json::json!({"phase":"finished","sync":"confirmed"}), saved);
    assert!(lc.exit_message(None).unwrap().contains("同步完成"));
}

#[test]
fn old_deadlines_and_failed_receipts_do_not_authorize_restart() {
    let mut lc = Lifecycle::default();
    let now = Instant::now();
    lc.progress(&serde_json::json!({"phase":"finished","sync":"failed"}), now);
    lc.ordinary = true;
    lc.request(now + Duration::from_secs(80));
    assert_eq!(lc.prompt, Some(now + Duration::from_secs(85)));
    assert!(!lc.restart_safe());
}

#[test]
fn a_new_final_sync_invalidates_the_save_prompt() {
    let now = Instant::now();
    let mut lc = Lifecycle::default();
    lc.request(now);
    lc.progress(&serde_json::json!({"phase":"saving_world"}), now);
    let expired = now + Duration::from_secs(16);
    assert!(expired >= lc.prompt.unwrap());
    lc.progress(&serde_json::json!({"phase":"final_sync","remainingMs":19000}), expired);
    assert!(expired < lc.prompt.unwrap());
    lc.progress(&serde_json::json!({"phase":"saving_world"}), expired);
    assert_eq!(lc.prompt.unwrap(), expired + Duration::from_secs(19));
    assert!(!lc.restart_safe());
}

#[tokio::test]
async fn dm_exit_retains_the_version_until_the_blocking_worker_releases_its_lock() -> Result<()> {
    use crate::api::server::ServerApi;
    let games = Sessions::default();
    let id = games.admit("访客", "dm-test", false)?.unwrap();
    let api = ServerApi::with_token("http://127.0.0.1:65331", "test-token");
    let dm = Arc::new(DmSession::new(
        Identity::new(&api, "66a000000000000000000001")?,
        capabilities::for_game("1.21.1", "neoforge", true),
    ));
    games.with(|inner| inner.list[0].lifecycle.dm = Some(dm.clone()));
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../common/dm-client-vectors/session.json"
    ))?;
    let request = &fixture["attach"];
    dm.control("dm.attach", &serde_json::to_vec(request)?)
        .await?;
    let binding = serde_json::from_value(request["dmSessionId"].clone())?;
    let host = serde_json::from_value(request["hostId"].clone())?;
    let operation = uuid::Uuid::now_v7();
    dm.set_responsive(false);
    assert!(
        dm.inspect(binding, operation, host, Value::Null, |_| panic!("paused"))
            .await
            .is_err()
    );
    dm.set_responsive(true);
    let (signal, entered) = oneshot::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    let worker = tokio::spawn(async move {
        dm.inspect(binding, operation, host, Value::Null, move |cancel| {
            signal.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5))?;
            cancel.check()?;
            Ok(Value::Null)
        })
        .await
    });
    entered.await?;
    games.mark_exited(&id, None);
    assert!(!games.session_alive(&id));
    assert!(games.awaiting_games());
    assert_eq!(games.alive_count("dm-test"), 1);
    assert!(games.reserve_pack_removal("dm-test").is_err());
    assert!(games.remove(&id).unwrap_err().to_string().contains("存档任务"));
    assert!(games.admit("第二个游戏", "dm-test", true).is_err());
    assert!(games.waiting_text().unwrap().contains("存档任务"));
    resume.send(())?;
    assert!(worker.await?.is_err());
    assert!(!games.awaiting_games());
    assert_eq!(games.alive_count("dm-test"), 0);
    assert!(games.reserve_pack_removal("dm-test").is_ok());
    Ok(())
}
