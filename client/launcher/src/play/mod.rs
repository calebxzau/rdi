//! J5a: game sessions in Rust (`McPlayStore`, `McGameSession`, `RunningGameGuard`) and the local
//! pack start of `McPlayController.startSession` for `withRdiCore = false`, offline or with a
//! Microsoft identity (`crate::msa_play`, J5c). Rooms start here too (`room`, J5b; GTNH and Fabric
//! since J5c). Since J5c every game of the launcher is one of these sessions. Rust games survive
//! a launcher crash (`recovery`).
//! No Slint types here, so the planned launcher MCP can call these functions.
pub mod core;
pub mod mods_sync;
pub mod recovery;
pub mod restart;
pub mod room;
pub mod runtime;
mod kotlin_migration;
pub mod window;
#[cfg(test)]
mod tests;

use crate::mc_launch::{self, Account};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_LOG_LINES: usize = 5000;

/// A game process: started by this launcher, or recovered after a launcher crash.
#[derive(Clone)]
enum Proc {
    Child(Arc<Mutex<std::process::Child>>),
    /// Only the identity is known: no output, no exit code (`RecoveredGameProcess`).
    Recovered { pid: u32, started_at: u64 },
}

/// One game: preparing until its process is attached, then running until it exits.
struct Session {
    id: String,
    title: String,
    version_id: String,
    preparing: bool,
    stop_requested: bool,
    child: Option<Proc>,
    exit_message: Option<String>,
    console: std::collections::VecDeque<String>,
    cancel: Cancellation,
    /// A room game: it needs the room connection while it is alive.
    room: bool,
    /// What `running_games.json` keeps while the process lives.
    record: Option<recovery::Entry>,
    /// The in-game RMCP address, for the launcher MCP's game tools.
    ai: GameAi,
    /// How to start it again; `None` for recovered games and save import marking launches.
    relaunch: Option<Relaunch>,
    /// Stopped for a restart that has not started the new game yet.
    restarting: bool,
    /// Unix milliseconds of the admission, or of the recovered process start.
    started_at: i64,
}

/// How a game was started, so that the 游戏 menu and the launcher MCP can start it again.
#[derive(Clone, Debug, PartialEq)]
pub enum Relaunch {
    Room { host_id: String },
    DmHost { host_id: uuid::Uuid },
    /// An installed RDI pack played alone (`room::start_solo`).
    Solo { version_id: String },
    /// A local pack (`start_local`); `online` resolves the Microsoft identity again.
    Local {
        version_id: String,
        name: String,
        mc_version: String,
        loader: String,
        version_dir: PathBuf,
        nickname: String,
        online: bool,
    },
}

/// Whether the launcher MCP can reach a game's own tools (RMCP).
#[derive(Clone, Debug, PartialEq)]
pub enum GameAi {
    /// Started without the RDI core (local packs) or with no RMCP (GTNH 1.7.10).
    Unsupported,
    /// Recovered after a launcher crash: its output, and so its address, is not seen.
    Recovered,
    /// Started with the RDI core; the address line has not appeared yet.
    Waiting,
    /// `http://127.0.0.1:<port>/mcp`.
    Ready(String),
}

/// The game prints its RMCP address once at startup (`RDIMain`: `AI MCP URL: <url>`).
pub const GAME_MCP_MARKER: &str = "AI MCP URL: ";

/// The address in a game line, only when it is exactly `http://127.0.0.1:<port>/mcp`.
pub fn game_mcp_url(line: &str) -> Option<String> {
    let (_, rest) = line.split_once(GAME_MCP_MARKER)?;
    let port = rest.trim_end().strip_prefix("http://127.0.0.1:")?.strip_suffix("/mcp")?;
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
    Some(format!("http://127.0.0.1:{port}/mcp"))
}

impl Session {
    fn alive(&self) -> bool {
        self.preparing || self.child.is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionView {
    pub id: String,
    pub title: String,
    pub version_id: String,
    pub preparing: bool,
    pub running: bool,
    pub exit_message: Option<String>,
    pub ai: GameAi,
    /// It was started in a way that can be repeated, and no restart runs yet.
    pub can_restart: bool,
    pub restarting: bool,
    /// Unix milliseconds.
    pub started_at: i64,
}

#[derive(Default)]
struct Inner {
    list: Vec<Session>,
    packs: PackLocks,
    revision: u64,
    /// Called once no room game is alive any more (`stopLocalMcProxy`).
    rooms_idle: Option<Arc<dyn Fn() + Send + Sync>>,
    /// `running_games.json`; `None` keeps nothing (tests).
    journal: Option<PathBuf>,
    journal_write: Arc<Mutex<()>>,
    /// Restarted games: the old id to the new one, so a console showing the old game follows.
    moved: std::collections::HashMap<String, String>,
}

/// The Rust session store; cheap to clone.
#[derive(Clone, Default)]
pub struct Sessions(Arc<Mutex<Inner>>);

#[derive(Clone, Copy)]
pub enum MutationKind {
    Upgrade,
    Repair,
    Install,
    Remove,
    Content,
    World,
    SaveImport,
    Archive,
    Options,
}

#[derive(Default)]
struct PackLocks {
    mutating: std::collections::HashMap<String, MutationKind>,
    blocked: std::collections::HashMap<String, (String, String)>,
    frozen: bool,
    versions: Option<PathBuf>,
}

impl PackLocks {
    fn check(&self, id: &str, recovery: Option<&str>) -> Result<()> {
        ensure!(!self.frozen, "游戏记录异常，已暂停整合包操作");
        if recovery.is_none()
            && let Some(root) = &self.versions
        {
            ensure!(!root.join(id).join(".rdi/retired.json").try_exists()?, "此版本已停用");
        }
        let key = id.to_lowercase();
        ensure!(!self.mutating.contains_key(&key), "整合包正在处理中，请稍后再试");
        if let Some((tx, reason)) = self.blocked.get(&key) {
            ensure!(Some(tx.as_str()) == recovery, "整合包需要恢复，{reason}");
        }
        Ok(())
    }
}

#[must_use]
pub struct PackMutationLease {
    sessions: Sessions,
    keys: std::collections::HashSet<String>,
}

impl Drop for PackMutationLease {
    fn drop(&mut self) {
        let mut inner = self.sessions.0.lock().unwrap();
        for key in &self.keys {
            inner.packs.mutating.remove(key);
        }
    }
}

impl Sessions {
    fn with<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        let mut inner = self.0.lock().unwrap();
        let value = f(&mut inner);
        inner.revision += 1;
        value
    }

    /// Changes whenever a session or its console changes.
    pub fn revision(&self) -> u64 {
        self.0.lock().unwrap().revision
    }

    /// `McPlayStore.admitSession`: `None` when the version already runs and no duplicate is allowed.
    pub fn admit(&self, title: &str, version_id: &str, allow_duplicate: bool) -> Result<Option<String>> {
        self.admit_kind(title, version_id, allow_duplicate, false)
    }

    /// `admit` for a room game, which keeps the room connection alive.
    pub fn admit_room(&self, title: &str, version_id: &str, allow_duplicate: bool) -> Result<Option<String>> {
        self.admit_kind(title, version_id, allow_duplicate, true)
    }

    fn admit_kind(&self, title: &str, version_id: &str, allow_duplicate: bool, room: bool) -> Result<Option<String>> {
        self.with(|inner| {
            inner.packs.check(version_id, None)?;
            ensure!(
                !inner.list.iter().any(|s| s.version_id.eq_ignore_ascii_case(version_id) && s.preparing && s.stop_requested),
                "正在停止游戏，请稍后再启动"
            );
            let alive = inner.list.iter().filter(|s| s.version_id == version_id && s.alive()).count();
            if !allow_duplicate && alive > 0 {
                return Ok(None);
            }
            let id = uuid::Uuid::now_v7().to_string();
            inner.list.push(Session {
                id: id.clone(),
                title: title.into(),
                version_id: version_id.into(),
                preparing: true,
                stop_requested: false,
                child: None,
                exit_message: None,
                console: Default::default(),
                cancel: Cancellation::default(),
                room,
                record: None,
                ai: GameAi::Unsupported,
                relaunch: None,
                restarting: false,
                started_at: chrono::Utc::now().timestamp_millis(),
            });
            Ok(Some(id))
        })
    }

    pub fn reserve_pack_removal(&self, version_id: &str) -> Result<PackMutationLease> {
        self.reserve_pack_mutation(&[version_id], MutationKind::Remove)
    }

    pub fn reserve_pack_mutation(&self, ids: &[&str], kind: MutationKind) -> Result<PackMutationLease> {
        self.reserve(ids, kind, None)
    }

    pub fn reserve_saves(&self, saves: &Path, source: Option<&Path>, kind: MutationKind) -> Result<PackMutationLease> {
        let version = saves.parent().context("存档目录无效")?;
        let mut ids = vec![version.file_name().and_then(|v| v.to_str()).context("整合包目录无效")?];
        if let Some(root) = version.parent()
            && let Some(src) = source.and_then(|s| s.strip_prefix(root).ok())
            && let Some(name) = src.iter().next().and_then(|v| v.to_str())
        {
            ids.push(name);
        }
        self.reserve_pack_mutation(&ids, kind)
    }

    // A failed operation can retain its block after dropping its temporary lease.
    #[allow(dead_code)]
    pub(crate) fn block_versions(&self, ids: &[&str], tx: &str, reason: &str) -> Result<()> {
        let mut inner = self.0.lock().unwrap();
        ensure!(!tx.is_empty() && !ids.is_empty(), "缺少恢复记录");
        for id in ids {
            ensure!(
                inner.packs.blocked.get(&id.to_lowercase()).is_none_or(|(owner, _)| owner == tx),
                "整合包已有其他恢复任务"
            );
        }
        for id in ids {
            inner.packs.blocked.insert(id.to_lowercase(), (tx.to_owned(), reason.to_owned()));
        }
        Ok(())
    }

    #[allow(dead_code)]
    pub(crate) fn clear_blocks(&self, tx: &str) {
        self.0.lock().unwrap().packs.blocked.retain(|_, (owner, _)| owner != tx);
    }

    // Recovery may enter only its own blocked versions. The WAL supplies the transaction id.
    #[allow(dead_code)]
    pub(crate) fn reserve_recovery(&self, ids: &[&str], tx: &str) -> Result<PackMutationLease> {
        self.reserve(ids, MutationKind::Install, Some(tx))
    }

    fn reserve(&self, ids: &[&str], kind: MutationKind, recovery: Option<&str>) -> Result<PackMutationLease> {
        ensure!(!ids.is_empty() && ids.iter().all(|id| !id.is_empty()), "整合包版本无效");
        let keys: std::collections::HashSet<_> = ids.iter().map(|id| id.to_lowercase()).collect();
        let mut inner = self.0.lock().unwrap();
        ensure!(!inner.packs.frozen, "游戏运行记录异常，已暂停整合包操作");
        for id in ids {
            inner.packs.check(id, recovery)?;
        }
        if inner
            .list
            .iter()
            .any(|s| keys.contains(&s.version_id.to_lowercase()) && (s.alive() || s.restarting))
        {
            anyhow::bail!(if matches!(kind, MutationKind::Install) {
                "整合包正在运行，不能安装"
            } else {
                "请先结束正在运行的游戏"
            });
        }
        inner.packs.mutating.extend(keys.iter().map(|key| (key.clone(), kind)));
        Ok(PackMutationLease {
            sessions: self.clone(),
            keys,
        })
    }

    pub fn append(&self, id: &str, line: impl Into<String>) {
        let line = line.into();
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                if s.console.len() >= MAX_LOG_LINES {
                    s.console.pop_front();
                }
                s.console.push_back(line);
            }
        });
    }

    /// A line of the game's own output. The first valid RMCP address line of a game that waits
    /// for one becomes its address; later lines (chat, mods) cannot change it.
    pub fn game_line(&self, id: &str, line: impl Into<String>) {
        let line = line.into();
        let url = line.contains(GAME_MCP_MARKER).then(|| game_mcp_url(&line)).flatten();
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                if let Some(url) = url
                    && s.ai == GameAi::Waiting
                {
                    s.ai = GameAi::Ready(url);
                }
                if s.console.len() >= MAX_LOG_LINES {
                    s.console.pop_front();
                }
                s.console.push_back(line);
            }
        });
    }

    /// Marks a game about to start with the RDI core as one whose RMCP address will appear.
    pub fn expect_game_tools(&self, id: &str) {
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                s.ai = GameAi::Waiting;
            }
        });
    }

    /// `McPlayStore.appendProxyLog`: a line for every game that is preparing or running.
    pub fn append_alive(&self, line: impl Into<String>) {
        let line = line.into();
        let ids: Vec<String> = self.0.lock().unwrap().list.iter().filter(|s| s.alive()).map(|s| s.id.clone()).collect();
        for id in ids {
            self.append(&id, line.clone());
        }
    }

    pub fn set_rooms_idle(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        self.0.lock().unwrap().rooms_idle = Some(hook);
    }

    fn check_rooms_idle(&self) {
        let hook = {
            let inner = self.0.lock().unwrap();
            // A room game being restarted keeps the connection for the new one.
            if inner.list.iter().any(|s| s.room && (s.alive() || s.restarting)) { None } else { inner.rooms_idle.clone() }
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    fn cancel(&self, id: &str) -> Option<Cancellation> {
        self.0.lock().unwrap().list.iter().find(|s| s.id == id).map(|s| s.cancel.clone())
    }

    pub(crate) fn session_alive(&self, id: &str) -> bool {
        self.0.lock().unwrap().list.iter().any(|s| s.id == id && s.alive())
    }

    pub fn stop_requested(&self, id: &str) -> bool {
        self.0.lock().unwrap().list.iter().find(|s| s.id == id).is_none_or(|s| s.stop_requested)
    }

    // A pid of zero is a durable launch intent. Strict recovery blocks on it
    // because a crash may have happened just after the OS created the child.
    fn begin_spawn(&self, id: &str) -> Result<()> {
        self.with(|inner| {
            ensure!(!inner.packs.frozen, "游戏记录异常");
            let s = inner
                .list
                .iter_mut()
                .find(|s| s.id == id && s.preparing && !s.stop_requested)
                .context("启动已取消")?;
            s.record = Some(recovery::Entry {
                session_id: id.into(),
                title: s.title.clone(),
                version_id: s.version_id.clone(),
                pid: 0,
                started_at: 0,
                room: s.room,
                room_port: None,
            });
            Ok::<_, anyhow::Error>(())
        })?;
        self.persist();
        ensure!(!self.frozen(), "无法保存启动记录，已取消启动");
        Ok(())
    }

    fn attach(&self, id: &str, child: std::process::Child, room_port: Option<u16>) -> Option<Arc<Mutex<std::process::Child>>> {
        let pid = child.id();
        let child = Arc::new(Mutex::new(child));
        let identity = recovery::identity(pid);
        if identity.is_none() {
            tracing::warn!(pid, "读取游戏进程身份失败，取消启动");
        }
        let attached = self.with(|inner| match inner.list.iter_mut().find(|s| s.id == id) {
            Some(s) if !s.stop_requested && identity.as_ref().is_some_and(|(start, name)| *start != 0 && !name.is_empty()) => {
                s.child = Some(Proc::Child(child.clone()));
                s.preparing = false;
                s.record = Some(recovery::Entry {
                    session_id: s.id.clone(),
                    title: s.title.clone(),
                    version_id: s.version_id.clone(),
                    pid,
                    started_at: identity.map_or(0, |(t, _)| t),
                    room: s.room,
                    room_port: room_port.filter(|_| s.room),
                });
                true
            }
            _ => false,
        });
        if attached {
            self.persist();
            if !self.frozen() {
                return Some(child);
            }
        }
        kill(&child, true);
        if restart::wait_exit(&child, std::time::Duration::from_secs(5)) {
            self.mark_exited(id, Some("游戏启动已取消".into()));
        } else {
            self.freeze();
            tracing::error!(pid, "无法确认游戏退出，保持冻结");
        }
        None
    }

    pub(crate) fn blocked_reason(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .packs
            .blocked
            .values()
            .next()
            .map(|(_, reason)| reason.clone())
    }
    pub(crate) fn freeze(&self) {
        self.0.lock().unwrap().packs.frozen = true;
    }
    pub(crate) fn frozen(&self) -> bool {
        self.0.lock().unwrap().packs.frozen
    }
    /// Uses `path` for `running_games.json` from now on.
    pub fn set_journal(&self, path: PathBuf) {
        let mut inner = self.0.lock().unwrap();
        inner.packs.versions = path.parent().map(|dir| dir.join("mc/versions"));
        inner.journal = Some(path);
    }

    /// Serialize writes so that a stale snapshot cannot overwrite a newer game record.
    fn persist(&self) {
        let writer = self.0.lock().unwrap().journal_write.clone();
        let _guard = writer.lock().unwrap();
        let (path, games) = {
            let inner = self.0.lock().unwrap();
            if inner.packs.frozen {
                return;
            }
            let Some(path) = inner.journal.clone() else {
                return;
            };
            (
                path,
                inner
                    .list
                    .iter()
                    .filter(|s| s.alive())
                    .filter_map(|s| s.record.clone())
                    .collect::<Vec<_>>(),
            )
        };
        if let Err(error) = recovery::write(&path, &games) {
            self.0.lock().unwrap().packs.frozen = true;
            tracing::warn!(error = %format!("{error:#}"), "保存运行中的游戏记录失败");
        }
    }

    /// Takes the games in `running_games.json` that still run back into the list, then rewrites
    /// the file with only those. Each one is watched until it exits. Returns how many came back.
    pub fn recover(&self) -> usize {
        self.recover_matching(|entry| match recovery::running(entry) {
            Ok(alive) => alive,
            Err(error) => {
                self.freeze();
                tracing::error!(%error,"无法确认游戏身份，保留运行记录");
                false
            }
        })
    }

    fn recover_matching(&self, matches: impl Fn(&recovery::Entry) -> bool) -> usize {
        let Some(path) = self.0.lock().unwrap().journal.clone() else {
            return 0;
        };
        let entries = match recovery::read_strict(&path) {
            Ok(entries) => entries,
            Err(error) => {
                self.0.lock().unwrap().packs.frozen = true;
                tracing::warn!(error = %format!("{error:#}"), "读取运行中的游戏记录失败，跳过找回游戏");
                return 0;
            }
        };
        let mut recovered = vec![];
        for entry in entries {
            if self.contains(&entry.session_id) || !matches(&entry) {
                continue;
            }
            let (pid, started_at) = (entry.pid, entry.started_at);
            self.with(|inner| {
                let mut console = std::collections::VecDeque::new();
                console.push_back("[RDI] 已恢复对此游戏的管理，之前的游戏输出无法显示".to_owned());
                inner.list.push(Session {
                    id: entry.session_id.clone(),
                    title: entry.title.clone(),
                    version_id: entry.version_id.clone(),
                    preparing: false,
                    stop_requested: false,
                    child: Some(Proc::Recovered { pid, started_at }),
                    exit_message: None,
                    console,
                    cancel: Cancellation::default(),
                    room: entry.room,
                    record: Some(entry.clone()),
                    ai: GameAi::Recovered,
                    relaunch: None,
                    restarting: false,
                    started_at: entry.started_at.saturating_mul(1000) as i64,
                });
            });
            tracing::info!(pid, version = %entry.version_id, room = entry.room, "已找回运行中的游戏");
            recovered.push(entry);
        }
        self.persist();
        for entry in &recovered {
            self.watch_recovered(entry.session_id.clone(), entry.pid, entry.started_at);
        }
        recovered.len()
    }

    /// The port a recovered, still running room game connects to.
    pub fn recovered_room_port(&self) -> Option<u16> {
        let inner = self.0.lock().unwrap();
        inner
            .list
            .iter()
            .filter(|s| s.room && matches!(s.child, Some(Proc::Recovered { .. })))
            .find_map(|s| s.record.as_ref().and_then(|r| r.room_port))
    }

    fn watch_recovered(&self, id: String, pid: u32, started_at: u64) {
        let sessions = self.clone();
        let spawned = std::thread::Builder::new().name("mc-recovered-watch".into()).spawn(move || {
            while sessions.contains(&id) {
                match recovery::strict_identity(pid) {
                    Ok(None) => break,
                    Ok(Some((started, _))) if started != 0 && started != started_at => break,
                    Err(error) => tracing::warn!(%error, "无法确认游戏是否退出"),
                    _ => {}
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            // No exit code is known; Kotlin's recovered process reports 0.
            let line = mc_launch::exit_line(Some(0));
            sessions.append(&id, line.clone());
            sessions.mark_exited(&id, Some(line));
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "启动找回游戏的状态监视失败");
        }
    }

    /// `McGameSession.markExited`.
    pub fn mark_exited(&self, id: &str, message: Option<String>) {
        let had_process = self.with(|inner| {
            let s = inner.list.iter_mut().find(|s| s.id == id)?;
            if !s.alive() {
                return None;
            }
            s.preparing = false;
            s.exit_message = message;
            s.ai = GameAi::Unsupported;
            s.child.take();
            Some(s.record.take().is_some())
        });
        if had_process == Some(true) {
            self.persist();
        }
        self.check_rooms_idle();
    }

    // Never clear a launch intent here. Once spawning starts, only spawn failure
    // or a confirmed process exit can release ownership of the version.
    fn finish_cancelled_preparation(&self, id: &str) {
        let cancelled = self.0.lock().unwrap().list.iter().any(|s| {
            s.id == id && s.preparing && s.stop_requested && s.record.is_none()
        });
        if cancelled {
            self.mark_exited(id, Some("已停止".into()));
        }
    }

    /// `McGameSession.requestStop`.
    pub fn stop(&self, id: &str, force: bool) -> Result<()> {
        let (child, cancel) = self.with(|inner| {
            let s = inner.list.iter_mut().find(|s| s.id == id).context("该游戏已结束")?;
            s.stop_requested = true;
            Ok::<_, anyhow::Error>((s.child.clone(), s.cancel.clone()))
        })?;
        cancel.cancel();
        match &child {
            Some(Proc::Child(child)) => kill(child, force),
            Some(Proc::Recovered { pid, started_at }) => recovery::kill(*pid, *started_at, force),
            None => {}
        }
        let exited = match child {
            // Only the preparation worker knows when its last directory write has finished.
            None => return Ok(()),
            Some(Proc::Child(child)) => restart::wait_exit(
                &child,
                std::time::Duration::from_millis(if force || cfg!(windows) { 500 } else { 0 }),
            ),
            Some(Proc::Recovered { pid, started_at }) => {
                let mut gone = false;
                for attempt in 0..25 {
                    match recovery::strict_identity(pid) {
                        Ok(None) => {
                            gone = true;
                            break;
                        }
                        Ok(Some((start, _))) if start != 0 && start != started_at => {
                            gone = true;
                            break;
                        }
                        // On Unix a process can lose its image before its parent reaps it.
                        // Retry within the existing deadline, keeping the lease on uncertainty.
                        Err(error) if attempt == 24 => return Err(error),
                        _ => std::thread::sleep(std::time::Duration::from_millis(10)),
                    }
                }
                gone
            }
        };
        if !exited {
            ensure!(
                !force || !self.0.lock().unwrap().list.iter().any(|s| s.id == id && s.child.is_some()),
                "无法确认游戏退出，仍保留版本占用"
            );
            return Ok(());
        }
        self.mark_exited(id, Some(if force { "已强制结束" } else { "已停止" }.into()));
        Ok(())
    }

    pub fn stop_all(&self, force: bool) {
        let ids: Vec<String> = self.0.lock().unwrap().list.iter().filter(|s| s.alive()).map(|s| s.id.clone()).collect();
        for id in ids {
            if let Err(error) = self.stop(&id, force) {
                tracing::warn!(error = %format!("{error:#}"), "结束游戏失败");
            }
        }
    }

    /// `McPlayStore.aliveCount`, also the running-game guard of installs (`RunningGameGuard`).
    pub fn alive_count(&self, version_id: &str) -> usize {
        self.0.lock().unwrap().list.iter().filter(|s| s.version_id == version_id && s.alive()).count()
    }

    pub fn views(&self) -> Vec<SessionView> {
        self.0
            .lock()
            .unwrap()
            .list
            .iter()
            .map(|s| SessionView {
                id: s.id.clone(),
                title: s.title.clone(),
                version_id: s.version_id.clone(),
                preparing: s.preparing,
                running: s.child.is_some(),
                exit_message: s.exit_message.clone(),
                ai: s.ai.clone(),
                can_restart: s.relaunch.is_some() && !s.restarting,
                restarting: s.restarting,
                started_at: s.started_at,
            })
            .collect()
    }

    /// Remembers how the game was started, for a restart.
    pub fn set_relaunch(&self, id: &str, relaunch: Relaunch) {
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                s.relaunch = Some(relaunch);
            }
        });
    }

    /// Marks a game for a restart: how it was started, and whether it still has to be stopped.
    fn begin_restart(&self, id: &str) -> Result<(Relaunch, bool)> {
        self.with(|inner| {
            let s = inner.list.iter_mut().find(|s| s.id == id).context("找不到这个游戏")?;
            inner.packs.check(&s.version_id, None)?;
            ensure!(!s.restarting, "这个游戏正在重新启动");
            let relaunch = s.relaunch.clone().context("这个游戏不能重新启动")?;
            s.restarting = true;
            Ok((relaunch, s.alive()))
        })
    }

    /// The child process of a running game, to wait for its exit.
    fn child(&self, id: &str) -> Option<Arc<Mutex<std::process::Child>>> {
        let inner = self.0.lock().unwrap();
        match inner.list.iter().find(|s| s.id == id)?.child.as_ref()? {
            Proc::Child(child) => Some(child.clone()),
            Proc::Recovered { .. } => None,
        }
    }

    /// A restart that failed: the old game stays in the list as ended.
    fn end_restart(&self, id: &str) {
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                s.restarting = false;
            }
        });
        self.check_rooms_idle();
    }

    /// The new game of a restart takes the old one's place in the list; the old log goes.
    fn replace(&self, old: &str, new: &str) {
        self.with(|inner| {
            let Some(at) = inner.list.iter().position(|s| s.id == old) else {
                return;
            };
            inner.list.remove(at);
            if let Some(from) = inner.list.iter().position(|s| s.id == new) {
                let session = inner.list.remove(from);
                inner.list.insert(at.min(inner.list.len()), session);
            }
            for target in inner.moved.values_mut() {
                if target == old {
                    *target = new.to_owned();
                }
            }
            inner.moved.insert(old.to_owned(), new.to_owned());
        });
    }

    /// The game that replaced `id` in a restart.
    pub fn successor(&self, id: &str) -> Option<String> {
        self.0.lock().unwrap().moved.get(id).cloned()
    }

    /// Takes an ended game and its log out of the list.
    pub fn remove(&self, id: &str) -> Result<()> {
        self.with(|inner| {
            let at = inner.list.iter().position(|s| s.id == id).context("找不到这个游戏")?;
            let s = &inner.list[at];
            ensure!(!s.alive() && !s.restarting, "游戏还在运行，请先结束游戏");
            inner.list.remove(at);
            Ok(())
        })
    }

    pub fn contains(&self, id: &str) -> bool {
        self.0.lock().unwrap().list.iter().any(|s| s.id == id)
    }

    /// Console lines with Kotlin's snapshot bound (`boundedConsoleLines`).
    pub fn lines(&self, id: &str) -> Vec<String> {
        let inner = self.0.lock().unwrap();
        let Some(s) = inner.list.iter().find(|s| s.id == id) else {
            return vec![];
        };
        bounded_lines(s.console.iter().cloned().collect())
    }

    pub fn clear(&self, id: &str) {
        self.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == id) {
                s.console.clear();
            }
        });
    }
}

/// `boundedConsoleLines`: the newest lines, each cut to 4096 characters, about 1MB in total.
pub fn bounded_lines(lines: Vec<String>) -> Vec<String> {
    let mut remaining: i64 = 1_000_000;
    let mut out = std::collections::VecDeque::new();
    for line in lines.into_iter().rev() {
        let units: Vec<u16> = line.encode_utf16().take(4096).collect();
        let bytes = units.len() as i64 * 6 + 8;
        let bounded = String::from_utf16_lossy(&units);
        if bytes > remaining {
            break;
        }
        remaining -= bytes;
        out.push_front(bounded);
    }
    out.into()
}

/// Java's `destroy` asks the game to end (SIGTERM on macOS/Linux); `destroyForcibly` kills it.
/// On Windows both terminate the process, as in Java.
fn kill(child: &Arc<Mutex<std::process::Child>>, force: bool) {
    let mut child = child.lock().unwrap();
    #[cfg(unix)]
    if !force {
        let pid = child.id().to_string();
        match std::process::Command::new("kill").args(["-TERM", &pid]).status() {
            Ok(status) if status.success() => return,
            Ok(status) => tracing::warn!(?status, "请求结束游戏失败，改为强制结束"),
            Err(error) => tracing::warn!(%error, "请求结束游戏失败，改为强制结束"),
        }
    }
    let _ = force;
    if let Err(error) = child.kill() {
        tracing::warn!(%error, "结束游戏进程失败");
    }
}

/// `OfflineGameAccount.create`: vanilla's `OfflinePlayer:<name>` UUID, token `0`, user type `legacy`.
pub fn offline_account(nickname: &str) -> Result<Account> {
    let name = nickname.trim();
    ensure!(!name.is_empty(), "请输入游戏昵称");
    ensure!(name.encode_utf16().count() <= 16, "游戏昵称最多16个字符");
    ensure!(!name.chars().any(char::is_whitespace), "游戏昵称不能包含空格");
    use md5::Digest as _;
    let digest: [u8; 16] = md5::Md5::digest(format!("OfflinePlayer:{name}").as_bytes()).into();
    let uuid = uuid::Builder::from_md5_bytes(digest).into_uuid();
    Ok(Account { name: name.into(), uuid: uuid.to_string(), access_token: "0".into(), user_type: "legacy".into() })
}

/// `isGameWindowJvmArg`: the window title and icon belong to the launcher.
pub fn is_window_jvm_arg(argument: &str) -> bool {
    matches!(argument.split('=').next(), Some("-Drdi.window.icon" | "-Drdi.window.title"))
}

/// `EarlyDisplayCleanup.clean`: what old launchers left for the removed RDI loading screen.
pub fn clean_early_display(version_dir: &Path) -> Result<()> {
    let config = version_dir.join("config").join("fml.toml");
    if config.is_file() {
        let text = std::fs::read_to_string(&config)?;
        let re = regex::Regex::new(r#"(?m)^([ \t]*earlyWindowProvider[ \t]*=[ \t]*)"rdiearlywindow""#).unwrap();
        let updated = re.replace_all(&text, r#"${1}"fmlearlywindow""#);
        if updated != text {
            std::fs::write(&config, updated.as_bytes())?;
        }
    }
    match std::fs::remove_file(version_dir.join("mods").join("rdi-early-display.jar")) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

/// `LocalModpackStore.update` for the last play mode; other fields are kept as written.
pub fn remember_offline_name(version_dir: &Path, name: &str) -> Result<()> {
    update_local_pack(version_dir, |object| {
        object.insert("lastAccountMode".into(), "Offline".into());
        object.insert("lastOfflineName".into(), name.into());
    })
}

/// Kotlin `LocalPackPlay.prepare` for online play: the mode changes, the offline name stays.
pub fn remember_online(version_dir: &Path) -> Result<()> {
    update_local_pack(version_dir, |object| {
        object.insert("lastAccountMode".into(), "Online".into());
    })
}

fn update_local_pack(version_dir: &Path, change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>)) -> Result<()> {
    let file = version_dir.join("rdi-local-pack.json");
    let mut info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&file).with_context(|| format!("缺少本地整合包信息: {}", file.display()))?)?;
    change(info.as_object_mut().context("本地整合包信息格式无效")?);
    let temporary = version_dir.join(".rdi-local-pack.json.tmp");
    std::fs::write(&temporary, serde_json::to_string(&info)?)?;
    std::fs::rename(&temporary, &file)?;
    Ok(())
}

/// What the start of a local pack needs besides the request.
#[derive(Clone)]
pub struct Deps {
    pub sessions: Sessions,
    pub runtime: tokio::runtime::Handle,
    pub install: crate::mc_install::Deps,
    /// `data.db`, for the pack's launch options.
    pub database: PathBuf,
    /// `config.toml` `maxMemory`.
    pub max_memory_mb: i32,
    pub launcher_version: String,
}

pub struct LocalStart {
    pub version_id: String,
    pub name: String,
    pub mc_version: String,
    pub loader: String,
    pub version_dir: PathBuf,
    pub nickname: String,
    /// J5c: the Microsoft identity from `crate::msa_play`; `None` plays offline as `nickname`.
    pub online: Option<Account>,
    /// Physical pixels of the launcher window, as Kotlin received them.
    pub window: (u32, u32),
    pub allow_duplicate: bool,
}

pub enum Admitted {
    Started(String),
    Duplicate,
}

/// Starts a local pack offline or with a resolved Microsoft identity: admits a session and runs
/// the preparation in the background. Errors before admission are returned; later ones go to the
/// session's console.
pub fn start_local(deps: &Deps, mut request: LocalStart) -> Result<Admitted> {
    let (account, online) = match request.online.take() {
        Some(account) => (account, true),
        None => (offline_account(&request.nickname)?, false),
    };
    crate::mc_install::meta::runtime(&request.mc_version, &request.loader)?;
    ensure!(request.version_dir.is_dir(), "未找到整合包目录");
    let title = format!("单机 - {}", request.name);
    let Some(id) = deps.sessions.admit(&title, &request.version_id, request.allow_duplicate)? else {
        return Ok(Admitted::Duplicate);
    };
    let saved = if online {
        remember_online(&request.version_dir)
    } else {
        remember_offline_name(&request.version_dir, &account.name)
    };
    if let Err(error) = saved {
        tracing::warn!(error = %format!("{error:#}"), version = %request.version_id, "保存整合包的游玩方式失败");
    }
    deps.sessions.set_relaunch(
        &id,
        Relaunch::Local {
            version_id: request.version_id.clone(),
            name: request.name.clone(),
            mc_version: request.mc_version.clone(),
            loader: request.loader.clone(),
            version_dir: request.version_dir.clone(),
            nickname: request.nickname.clone(),
            online,
        },
    );
    let (deps, session) = (deps.clone(), id.clone());
    deps.runtime.clone().spawn(async move {
        let sessions = deps.sessions.clone();
        sessions.append(&session, format!("[RDI] 准备启动 {title}"));
        match run(&deps, &session, &request, &account).await {
            Ok(()) => {}
            Err(_) if sessions.stop_requested(&session) => {}
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), version = %request.version_id, "游戏启动失败");
                let message = root_message(&error);
                sessions.append(&session, format!("[RDI] 启动前检查失败: {message}"));
                sessions.mark_exited(&session, Some(message));
            }
        }
        sessions.finish_cancelled_preparation(&session);
    });
    Ok(Admitted::Started(id))
}

/// The innermost cause, as Kotlin's `e.message` shows it.
pub fn root_message(error: &anyhow::Error) -> String {
    error.to_string()
}

/// No Java 25 was found; the UI offers the automatic download before starting.
#[derive(Debug)]
pub struct JavaMissing;
impl std::fmt::Display for JavaMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::java_runtime::MISSING_MESSAGE)
    }
}
impl std::error::Error for JavaMissing {}

async fn run(deps: &Deps, session: &str, request: &LocalStart, account: &Account) -> Result<()> {
    let sessions = &deps.sessions;
    let cancel = sessions.cancel(session).context("该游戏已结束")?;
    let stopped = || sessions.stop_requested(session);
    let (database, version_id) = (deps.database.clone(), request.version_id.clone());
    let snapshot = tokio::task::spawn_blocking(move || crate::pack_options::snapshot(&database, &version_id)).await??;
    if stopped() {
        return Ok(());
    }
    // The installer and, without a per-pack Java, the game both need the Java 25 found at startup.
    let jdk = crate::java_runtime::resolved().await.ok_or(JavaMissing)?;
    let mut install = deps.install.clone();
    install.java = jdk.java();
    sessions.append(session, "[RDI] 检查游戏安装...");
    let log = |line: String| sessions.append(session, format!("[RDI] {line}"));
    let target = crate::mc_install::Target {
        mc_version: &request.mc_version,
        loader: &request.loader,
        version_id: &request.version_id,
        version_dir: &request.version_dir,
    };
    let launch = crate::mc_install::prepare_for_launch(&install, &target, &cancel, &log).await?;
    sessions.append(session, "[RDI] 游戏安装已就绪");
    if stopped() {
        return Ok(());
    }
    if let Err(error) = clean_early_display(&request.version_dir) {
        tracing::warn!(error = %format!("{error:#}"), version = %request.version_id, "旧版加载界面清理失败");
        sessions.append(session, format!("[RDI] 旧版加载界面清理失败: {error}"));
    }
    let mut jvm: Vec<String> = snapshot.custom_jvm_args.iter().filter(|a| !is_window_jvm_arg(a)).cloned().collect();
    if let Some(jdwp) = &snapshot.jdwp_jvm_arg {
        jvm.push("-Xlog:os+exit=trace".into());
        jvm.push(jdwp.clone());
    }
    let dirs = install.directories();
    core::check_offline(&request.version_dir.join("mods"))?;
    check_launch(&launch, &request.version_dir, &dirs, &install.host).await?;
    let java = jdk.java().to_string_lossy().into_owned();
    let free = || free_memory_mb();
    let command = mc_launch::command(
        &mc_launch::Request {
            mc_version: &request.mc_version,
            version_id: &request.version_id,
            version_dir: &request.version_dir,
            manifest: &launch.manifest,
            loader: &launch.loader,
            account,
            window: request.window,
            java_override: snapshot.java_path.as_deref(),
            max_memory_override: snapshot.max_memory_mb,
            extra_jvm_args: &jvm,
            extra_game_args: &[],
            rdi: None,
            gtnh_root: launch.gtnh_root.as_deref(),
        },
        &mc_launch::Environment {
            directories: &dirs,
            host: &install.host,
            java: &java,
            java_major: 25,
            max_memory_mb: deps.max_memory_mb,
            launcher_version: &deps.launcher_version,
            free_memory_mb: &free,
        },
    )?;
    let masked = mc_launch::mask_secrets(&command);
    tracing::info!(command = %masked.join(" "), "Launch Command");
    if stopped() {
        return Ok(());
    }
    spawn_and_watch(sessions, session, &command, &request.version_dir, &request.version_id, None, false)
}

/// The start of `launchInternal`: GTNH's lwjgl3ify mod into `mods`, then every library checked.
pub(crate) async fn check_launch(launch: &crate::mc_install::Launch, version_dir: &Path, dirs: &mc_launch::Directories, host: &mc_launch::manifest::Host) -> Result<()> {
    let (m, l, libraries, h) = (launch.manifest.clone(), launch.loader.clone(), dirs.libraries.clone(), host.clone());
    let (root, dir) = (launch.gtnh_root.clone(), version_dir.to_owned());
    tokio::task::spawn_blocking(move || {
        if let Some(root) = &root {
            mc_launch::gtnh::ensure_runtime_mods(&dir, root, &h)?;
        }
        mc_launch::validate_libraries(&m, &l, &libraries, &h)
    })
    .await?
}

/// Starts the command, attaches the process to the session and adds the exit line when it ends
/// (`readProcessOutput`). A session stopped meanwhile kills the new process instead.
/// `game_tools` (the MCP `game_tool_list`): the game runs the RDI core with RMCP, so its address line is awaited.
fn spawn_and_watch(sessions: &Sessions, session: &str, command: &[String], version_dir: &Path, version_id: &str, room_port: Option<u16>, game_tools: bool) -> Result<()> {
    if game_tools {
        sessions.expect_game_tools(session);
    }
    let (lines, id) = (sessions.clone(), session.to_owned());
    sessions.begin_spawn(session)?;
    let started = mc_launch::spawn(command, version_dir, move |line| {
        if !line.is_empty() {
            lines.game_line(&id, line);
        }
    })
    .inspect_err(|_| sessions.mark_exited(session, Some("游戏启动失败".into())))?;
    let pid = started.child.id();
    let Some(child) = sessions.attach(session, started.child, room_port) else {
        anyhow::bail!("无法安全登记游戏进程，启动已取消");
    };
    tracing::info!(pid, version = %version_id, "游戏已启动");
    let guard = sessions.clone();
    let (sessions, id) = (sessions.clone(), session.to_owned());
    std::thread::Builder::new()
        .name("mc-exit-watch".into())
        .spawn(move || {
            let status = loop {
                match child.lock().unwrap().try_wait() {
                    Ok(Some(status)) => break Some(status),
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(%error, "读取游戏进程状态失败");
                        sessions.freeze();
                        return;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            };
            let line = mc_launch::exit_line(status.and_then(|s| s.code()));
            sessions.append(&id, line.clone());
            sessions.mark_exited(&id, Some(line));
        })
        .map(|_| ())
        .unwrap_or_else(|error| {
            guard.freeze();
            tracing::error!(%error,"启动游戏状态监视失败，保持游戏占用");
        });
    Ok(())
}

pub(crate) fn free_memory_mb() -> u64 {
    match sysinfo::System::new() {
        Ok(mut system) => {
            system.refresh_memory();
            system.available_memory() / (1024 * 1024)
        }
        Err(error) => {
            tracing::warn!(%error, "读取剩余内存失败，按8GiB计算");
            8192
        }
    }
}
