//! J5b: starting a room game in Rust, the Rust form of Kotlin `Host.DetailVo.startPlay` followed by
//! `McPlayController.startSession` with `withRdiCore = true`, for Forge 1.20.1, NeoForge 1.21.1
//! (J5b), Fabric 1.20.1 and GTNH (J5c).
//! Console lines keep the Kotlin wording. No Slint types, so the planned launcher MCP can call it.
use super::{Admitted, Deps, is_window_jvm_arg, kotlin_migration, mods_sync, root_message};
use crate::api::{dm::Host, server::ServerApi};
use crate::dm::{capabilities, identity::Identity};
use crate::download::Progress;
use crate::mc_launch::{self, Account};
use crate::pack_install::mods::{Mod, Side};
use crate::route;
use crate::modpack_v2::{self, install};
use rdi_modpack::{InstallManifest, Revision};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Kotlin `Modpack.BriefVo`; the server leaves out fields equal to their defaults.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Brief {
    pub id: String,
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_mc_ver")]
    pub mc_ver: String,
    #[serde(default = "default_loader")]
    pub modloader: String,
    /// The pack icon's address, also the game's window icon.
    #[serde(default)]
    pub icon: Option<String>,
}
fn default_name() -> String {
    "未知整合包".into()
}
pub(crate) fn default_mc_ver() -> String {
    "V211".into()
}
pub(crate) fn default_loader() -> String {
    "neoforge".into()
}

/// Kotlin `Host.DetailVo`, the fields a start needs.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    #[serde(rename = "_id")]
    pub id: String,
    pub name: String,
    pub modpack: Brief,
    pub pack_ver: String,
    pub port: i64,
    #[serde(default)]
    pub extra_mods: Vec<Mod>,
    #[serde(default)]
    pub disabled_mods: Vec<Mod>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    name: String,
    #[serde(default)]
    mods: Vec<Mod>,
}

/// The Minecraft version and loader of a room or RDI pack; `None` when the launcher cannot start it.
pub fn supported(brief: &Brief) -> Option<(&'static str, &'static str)> {
    let mc = crate::local_packs::mc_version_name(&brief.mc_ver)?;
    crate::mc_install::meta::runtime(mc, &brief.modloader).ok().map(|r| (mc, r.loader_name()))
}

/// Everything a room start needs besides the request.
#[derive(Clone)]
pub struct RoomDeps {
    pub play: Deps,
    pub install: crate::pack_install::Deps,
    pub endpoint: route::Endpoint,
    pub runtime_dir: PathBuf,
    /// `<data>/tools`: thinning cache and media natives, shared with Compose.
    pub tools: PathBuf,
    pub account_name: String,
}

pub struct ExpectedPack {
    pub id: String,
    pub version: String,
    pub run: String,
    pub cancel: crate::tasks::Cancellation,
}
impl ExpectedPack {
    fn check(&self, tasks: &crate::tasks::Manager, pack: &str, version: &str) -> Result<()> {
        self.cancel.check()?;
        ensure!(
            pack.eq_ignore_ascii_case(&self.id) && version == self.version,
            "房间整合包已变化，请重新进入"
        );
        ensure!(
            tasks
                .install_identity(&self.run)
                .is_some_and(|(id, v)| id.eq_ignore_ascii_case(pack) && v == version)
                && tasks.snapshot(&self.run).is_some_and(|s| s["status"] == 2)
                && tasks.cancellation(&self.run).is_some_and(|c| !c.cancelled()),
            "原安装任务已变化，请重新进入"
        );
        Ok(())
    }
}
pub struct RoomStart {
    pub expected: Option<ExpectedPack>,
    pub host_id: String,
    pub window: (u32, u32),
    pub allow_duplicate: bool,
}

pub enum RoomOutcome {
    Admitted(Admitted),
}

/// Legacy modpack IDs only. Player UUIDs are supplied by the account service.
pub fn uuid_of(uid: &str) -> Result<String> {
    let uid = uid.trim().to_lowercase();
    ensure!(uid.len() == 24 && uid.chars().all(|c| c.is_ascii_hexdigit()), "整合包ID无效");
    let hex = format!("{uid}00000000");
    Ok(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]))
}

/// The six lines of `playArg`; line 2 is the address the game connects to.
pub fn play_arg(server_url: &str, game_addr: &str, room: &str, port: i64, uuid: &str, name: &str) -> String {
    format!("{server_url}\n{game_addr}\n{room}\n{port}\n{uuid}\n{name}")
}

/// `withGameAddr`.
pub fn with_game_addr(play_arg: &str, addr: &str) -> Result<String> {
    let mut lines: Vec<&str> = play_arg.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    ensure!(lines.len() >= 2, "RDI参数错误，请重新启动房间");
    lines[1] = addr;
    Ok(lines.join("\n"))
}

/// `isClientInstallableMod` after the room's disabled mods are taken out (`startPlay`).
pub fn active_base_mods(version_mods: &[Mod], disabled: &[Mod]) -> Vec<Mod> {
    version_mods
        .iter()
        .filter(|m| !disabled.iter().any(|d| crate::pack_install::mods::same_mod(d, m)))
        .filter(|m| !matches!(m.side, Side::Server | Side::Unknown))
        .cloned()
        .collect()
}

fn dm_jvm_arg(server: &crate::api::server::ServerApi) -> Result<String> {
    Ok(format!("-Drdi.dm.server={}", server.dm_base()?))
}

struct Prepared {
    pinned: Option<Revision>,
    pack: Brief,
    /// `None` for an RDI pack played alone (`rdiPackPlayArgs`): no room mods, no host id.
    room: Option<Detail>,
    dm_host: Option<(uuid::Uuid, String)>,
    mc_version: &'static str,
    loader: &'static str,
    version_id: String,
    version_name: String,
    version_dir: PathBuf,
    active: Vec<Mod>,
    play_arg: String,
    overrides: LaunchOverrides,
}

/// What a save import marking launch changes in a host game (Kotlin `markingLaunch` through
/// `McPlayArgs.account`, `extraJvmArgs` and `extraGameArgs`). The default changes nothing.
#[derive(Clone, Default)]
pub struct LaunchOverrides {
    /// Plays as this identity instead of the signed-in RDI account.
    pub account: Option<Account>,
    /// Added after the pack's own JVM arguments, before the window arguments.
    pub extra_jvm_args: Vec<String>,
    pub extra_game_args: Vec<String>,
}

/// The installed pack of a host, as `startPlay` looks it up before it starts anything.
pub struct HostPack {
    pub detail: Detail,
    pub mc_version: &'static str,
    pub loader: &'static str,
    pub version_name: String,
    pub version_id: String,
    pub version_dir: PathBuf,
    pub state: crate::pack_install::State,
    pub(crate) active: Vec<Mod>,
}

/// `startPlay` up to the install check: node refresh, host detail and status, pack version.
/// Starts nothing and counts no play.
pub async fn host_pack(deps: &RoomDeps, host_id: &str) -> Result<HostPack> {
    let server = deps.install.server.clone();
    if let Err(error) = route::refresh(&server, &deps.endpoint).await {
        tracing::warn!(error = %format!("{error:#}"), "启动游戏前刷新节点失败，继续使用当前节点");
    }
    let detail: Detail = server.get(&format!("/host/{host_id}/detail")).await.context("获取房间信息失败")?;
    let Some((mc_version, loader)) = supported(&detail.modpack) else {
        bail!("暂不支持这个房间的游戏版本: {} {}", detail.modpack.mc_ver, detail.modpack.modloader);
    };
    let _status: serde_json::Value = server.get(&format!("/host/{host_id}/status")).await.context("获取房间状态失败")?;
    let pack_id = detail.modpack.id.clone();
    let version: Version = server.get(&format!("/modpack/{pack_id}/version/{}", detail.pack_ver)).await.context("获取整合包版本信息失败")?;
    let state = crate::pack_install::state_in(&deps.install.tasks, &deps.install.versions, &pack_id, &version.name);
    let version_id = crate::pack_install::version_id(&pack_id, &version.name);
    Ok(HostPack {
        active: active_base_mods(&version.mods, &detail.disabled_mods),
        version_dir: deps.install.versions.join(&version_id),
        detail,
        mc_version,
        loader,
        version_name: version.name,
        version_id,
        state,
    })
}

/// A save import marking launch: the host's pack opens a local save copy as another identity.
pub struct MarkingStart {
    pub host_id: String,
    pub overrides: LaunchOverrides,
    pub window: (u32, u32),
    pub allow_duplicate: bool,
}

/// The identity lines of a marking launch's `-Drdi.play`. The RDI core's `mUser` mixin replaces the
/// game's user with them, so they must be the marking identity: with the RDI account's, the game
/// saves the copy's `Data.Player` under that account and `check_identity` refuses the copy.
/// (Kotlin `markingLaunch` passes the RDI account here and has this bug.)
pub(crate) fn marking_play_identity(uid: uuid::Uuid, account_name: &str, overrides: &LaunchOverrides) -> Result<(String, String)> {
    match &overrides.account {
        Some(account) => Ok((account.uuid.clone(), account.name.clone())),
        None => Ok((uid.to_string(), account_name.to_owned())),
    }
}

/// Kotlin `markingLaunch` after its checks: `startPlay(startHost = false)` and `startSession`
/// with the overrides. The host is not started and no play is counted. The pack must be installed.
pub async fn start_marking(deps: &RoomDeps, request: MarkingStart) -> Result<Admitted> {
    let pack = host_pack(deps, &request.host_id).await?;
    ensure_installed(&pack.state)?;
    let (uuid, name) = marking_play_identity(deps.install.server.account_uuid()?, &deps.account_name, &request.overrides)?;
    let server = deps.install.server.base();
    let play_arg = play_arg(&server, "127.0.0.1:55667", &pack.detail.name, pack.detail.port, &uuid, &name);
    let title = format!("标记要保留的区块 {}", pack.detail.name);
    let Some(session) = deps.play.sessions.admit_room(&title, &pack.version_id, request.allow_duplicate)? else {
        return Ok(Admitted::Duplicate);
    };
    let prepared = Prepared {
        pinned: None,
        version_dir: pack.version_dir,
        pack: pack.detail.modpack.clone(),
        dm_host: None,
        room: Some(pack.detail),
        mc_version: pack.mc_version,
        loader: pack.loader,
        version_id: pack.version_id,
        version_name: pack.version_name,
        active: pack.active,
        play_arg,
        overrides: request.overrides,
    };
    spawn_run(deps, &session, title, prepared, request.window);
    Ok(Admitted::Started(session))
}

/// The save import's wording for a host pack that is not ready (Kotlin `playArgs`).
pub fn ensure_installed(state: &crate::pack_install::State) -> Result<()> {
    match state {
        crate::pack_install::State::Installed => Ok(()),
        crate::pack_install::State::Installing(_) => bail!("房间整合包正在安装，请等待安装完成后再试"),
        crate::pack_install::State::Missing => bail!("请先进入房间游玩一次，安装好房间整合包后再导入存档"),
    }
}

/// Until spawn_run takes ownership, dropping the caller must release the preparation.
struct PendingStart<'a> {
    sessions: &'a super::Sessions,
    id: &'a str,
    exit_message: Option<String>,
}

impl<'a> PendingStart<'a> {
    fn new(sessions: &'a super::Sessions, id: &'a str) -> Self {
        Self { sessions, id, exit_message: Some("启动已取消".into()) }
    }

    fn hand_off(mut self) {
        self.exit_message = None;
    }
}

impl Drop for PendingStart<'_> {
    fn drop(&mut self) {
        if let Some(message) = self.exit_message.take() {
            self.sessions.mark_exited(self.id, Some(message));
        }
    }
}

/// Check the refreshed host and reserve the game locally before sending any start request.
pub async fn start(deps: &RoomDeps, request: RoomStart) -> Result<RoomOutcome> {
    let pack = host_pack(deps, &request.host_id).await?;
    start_checked(deps, request, pack).await
}

pub(crate) async fn start_checked(deps: &RoomDeps, request: RoomStart, pack: HostPack) -> Result<RoomOutcome> {
    let server = deps.install.server.clone();
    let host = &request.host_id;
    let HostPack {
        detail,
        mc_version,
        loader,
        version_name,
        version_id,
        version_dir,
        state,
        active,
    } = pack;
    match state {
        crate::pack_install::State::Installed => {}
        crate::pack_install::State::Installing(_) => bail!("整合包正在安装，请稍候"),
        crate::pack_install::State::Missing => bail!("请先安装整合包"),
    }
    let pack_id = detail.modpack.id.clone();
    let uuid = deps.install.server.account_uuid()?.to_string();
    if let Some(expected) = &request.expected {
        ensure!(
            detail.id.eq_ignore_ascii_case(host) && detail.pack_ver == version_name,
            "房间版本已变化，请重新进入"
        );
        expected.check(&deps.install.tasks, &pack_id, &version_name)?;
    }
    let title = format!("游玩 {}", detail.name);
    let Some(session) = deps.play.sessions.admit_room(&title, &version_id, request.allow_duplicate)? else {
        return Ok(RoomOutcome::Admitted(Admitted::Duplicate));
    };
    let mut pending = PendingStart::new(&deps.play.sessions, &session);
    let check_start = || -> Result<()> {
        ensure!(!deps.play.sessions.stop_requested(&session), "启动已取消");
        if let Some(expected) = &request.expected {
            expected.cancel.check()?;
        }
        Ok(())
    };
    let start = async {
        check_start()?;
        server
            .post_empty::<serde_json::Value>(&format!("/host/{host}/start"))
            .await
            .map_err(|e| anyhow::anyhow!("启动房间失败: {e}"))
    }
    .await;
    if let Err(error) = start.and_then(|_| check_start()) {
        pending.exit_message = Some(error.to_string());
        return Err(error);
    }
    let play_arg = play_arg(
        &server.base(),
        "127.0.0.1:55667",
        &detail.name,
        detail.port,
        &uuid,
        &deps.account_name,
    );
    tracing::info!(room = %detail.name, "play arg prepared");
    if let Err(error) = server.post_empty::<serde_json::Value>(&format!("/modpack/{pack_id}/play")).await {
        tracing::warn!(error = %format!("{error:#}"), "记录游玩次数失败");
    }

    if let Err(error) = check_start() {
        pending.exit_message = Some(error.to_string());
        return Err(error);
    }
    deps.play.sessions.set_relaunch(&session, super::Relaunch::Room { host_id: host.clone() });
    let prepared = Prepared {
        pinned: None,
        version_dir,
        pack: detail.modpack.clone(),
        dm_host: None,
        room: Some(detail),
        mc_version,
        loader,
        version_id,
        version_name,
        active,
        play_arg,
        overrides: LaunchOverrides::default(),
    };
    spawn_run(deps, &session, title, prepared, request.window);
    pending.hand_off();
    Ok(RoomOutcome::Admitted(Admitted::Started(session)))
}

/// RMCP is in the RDI core of every supported version except GTNH 1.7.10.
fn has_game_tools(mc_version: &str) -> bool {
    mc_version != "1.7.10"
}

fn spawn_run(deps: &RoomDeps, session: &str, title: String, prepared: Prepared, window: (u32, u32)) {
    // Marked from the start, so the launcher MCP says "starting" while the game is prepared.
    if has_game_tools(prepared.mc_version) {
        deps.play.sessions.expect_game_tools(session);
    }
    let (deps, id) = (deps.clone(), session.to_owned());
    deps.play.runtime.clone().spawn(async move {
        let sessions = deps.play.sessions.clone();
        sessions.append(&id, format!("[RDI] 准备启动 {title}"));
        match run(&deps, &id, &prepared, window).await {
            Ok(()) => {}
            Err(_) if sessions.stop_requested(&id) => {}
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), version = %prepared.version_id, "游戏启动失败");
                let message = root_message(&error);
                sessions.append(&id, format!("[RDI] 启动前检查失败: {message}"));
                sessions.mark_exited(&id, Some(message));
            }
        }
        sessions.finish_cancelled_preparation(&id);
    });
}

/// A host's pack that is not installed: what the install confirmation shows.
#[derive(Clone, Debug, PartialEq)]
pub struct PackNeeded {
    pub modpack_id: String,
    pub version: String,
    pub name: String,
    pub size: Option<u64>,
}

/// The install check before a host start (J4c 4.3).
#[derive(Clone, Debug, PartialEq)]
pub enum PackCheck {
    Installed,
    /// The run id of the install task.
    Installing(String),
    Missing(PackNeeded),
}

/// The fields of Kotlin `Host.DetailVo` the pack check needs.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckDetail {
    modpack: CheckPack,
    pack_ver: String,
}
#[derive(Deserialize)]
struct CheckPack {
    id: String,
    #[serde(default)]
    name: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckVersion {
    total_size: Option<u64>,
}

/// Whether the host's pack is installed in `versions`, being installed, or missing.
pub async fn pack_check(api: &crate::api::Client, host_id: &str, tasks: &crate::tasks::Manager, versions: &Path) -> Result<PackCheck> {
    let detail: CheckDetail = api.get(&format!("/host/{host_id}/detail")).await?;
    let (id, version) = (detail.modpack.id, detail.pack_ver);
    Ok(match crate::pack_install::state_in(tasks, versions, &id, &version) {
        crate::pack_install::State::Installed => PackCheck::Installed,
        crate::pack_install::State::Installing(run) => PackCheck::Installing(run),
        crate::pack_install::State::Missing => {
            let info: CheckVersion = api.get(&format!("/modpack/{id}/version/{version}")).await?;
            PackCheck::Missing(PackNeeded { modpack_id: id, version, name: detail.modpack.name, size: info.total_size })
        }
    })
}

/// How entering a host ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Entered {
    /// The game session's id.
    Started(String),
    /// The pack already runs and no duplicate was allowed.
    Duplicate,
    NeedInstall(PackNeeded),
    /// The run id of the install task.
    Installing(String),
    JavaMissing,
}

/// Entering a host as the UI does it, without the UI (the launcher MCP calls it too): Java check,
/// pack check, deps built off the calling thread, then `start`.
pub async fn enter(
    api: &crate::api::Client,
    tasks: &crate::tasks::Manager,
    versions: &Path,
    java: crate::java_runtime::State,
    deps: impl FnOnce() -> RoomDeps + Send + 'static,
    request: RoomStart,
) -> Result<Entered> {
    if java == crate::java_runtime::State::Missing {
        return Ok(Entered::JavaMissing);
    }
    if request.expected.is_none() {
        match pack_check(api, &request.host_id, tasks, versions).await? {
            PackCheck::Installed => {}
            PackCheck::Installing(run) => return Ok(Entered::Installing(run)),
            PackCheck::Missing(pack) => return Ok(Entered::NeedInstall(pack)),
        }
    }
    let deps = tokio::task::spawn_blocking(deps)
        .await
        .map_err(|error| anyhow::anyhow!("准备游玩失败: {error}"))?;
    Ok(match start(&deps, request).await? {
        RoomOutcome::Admitted(Admitted::Started(id)) => Entered::Started(id),
        RoomOutcome::Admitted(Admitted::Duplicate) => Entered::Duplicate,
    })
}

/// Playing an installed RDI pack alone from the 整合包 tab (`rdiPackPlayArgs`).
pub struct SoloStart {
    pub version_id: String,
    pub window: (u32, u32),
    pub allow_duplicate: bool,
}

/// `rdiPackPlayArgs` + `startSession`: the room flow with the RDI core and the room connection, but
/// no room mods, no room start and no host id. The room line of `-Drdi.play` is `test`, port 55555.
pub async fn start_solo(deps: &RoomDeps, request: SoloStart) -> Result<Admitted> {
    if let Some(id) = request.version_id.strip_prefix("v2-") {
        let version = uuid::Uuid::parse_str(id)?;
        let dir = install::main_dir(&deps.install.versions, version);
        ensure!(dir == deps.install.versions.join(&request.version_id), "实例目录不正确");
        let m = install::installed(&dir)?.context("请先安装整合包")?;
        return start_revision(deps, request, &m, None).await;
    }
    let (pack_id, version) = crate::local_packs::remote_name(&request.version_id).context("请选择RDI整合包")?;
    let pack = installed_brief(&deps.install.server, &deps.install.versions, &pack_id, &version).await?;
    prepare_solo(deps, request, pack, None, None).await
}

pub async fn enter_dm(
    api: &crate::api::Client,
    tasks: &crate::tasks::Manager,
    versions: &Path,
    java: crate::java_runtime::State,
    deps: impl FnOnce() -> RoomDeps + Send + 'static,
    request: RoomStart,
) -> Result<Entered> {
    if java == crate::java_runtime::State::Missing {
        return Ok(Entered::JavaMissing);
    }
    let id = uuid::Uuid::parse_str(&request.host_id)?;
    let host = api.dm_host(id).await?;
    ensure!(host.id == id, "DM房间编号与请求不符");
    if let Some(r) = host.revision()? {
        ensure!(request.expected.is_none(), "房间整合包已变化，请重新进入");
        let m = modpack_v2::manifest(api, r, Some(id)).await?;
        check_dm_play(&v2_brief(&m), &host)?;
        let deps = tokio::task::spawn_blocking(deps).await.context("准备游玩失败")?;
        let mut dir = install::select(versions, r, true)?;
        if !install::installed(&dir)?.is_some_and(|local| local.revision == r && local.content == m.content) {
            let key = modpack_v2::dm_task(r);
            if let Some(run) = tasks.active(&key) {
                return Ok(Entered::Installing(run));
            }
            let task = tasks.begin(format!("安装房间整合包 {} Rev{}", m.name, r.rev_id), key)
                .context("正在安装房间整合包")?;
            let result = modpack_v2::install_online(api, &deps.install, &m, Some(id), &task).await;
            task.complete(result.as_ref().map(|_| ()).map_err(|error| anyhow::anyhow!("{error:#}")));
            dir = result?;
        }
        let version_id = dir.file_name().unwrap().to_string_lossy().into_owned();
        let solo = SoloStart { version_id, window: request.window, allow_duplicate: request.allow_duplicate };
        return Ok(match start_revision(&deps, solo, &m, Some((id, host.name))).await? {
            Admitted::Duplicate => Entered::Duplicate,
            Admitted::Started(id) => Entered::Started(id),
        });
    }
    let pack_id = dm_pack_id(&host)?;
    let version = host.pack_ver.clone();
    let pack = installed_brief(api.server(), versions, &pack_id, &version).await?;
    check_dm_play(&pack, &host)?;
    if let Some(expected) = &request.expected {
        expected.check(tasks, &pack_id, &version)?;
    }
    match crate::pack_install::state_in(tasks, versions, &pack_id, &version) {
        crate::pack_install::State::Installed => {}
        crate::pack_install::State::Installing(run) => return Ok(Entered::Installing(run)),
        crate::pack_install::State::Missing => {
            let path = format!("/modpack/{pack_id}/version/{}", crate::pack_install::encode_segment(&version));
            let info: CheckVersion = api.get(&path).await?;
            return Ok(Entered::NeedInstall(PackNeeded { modpack_id: pack_id, version, name: pack.name, size: info.total_size }));
        }
    }
    let deps = tokio::task::spawn_blocking(deps).await.context("准备游玩失败")?;
    let version_id = crate::pack_install::version_id(&pack_id, &version);
    let solo = SoloStart { version_id, window: request.window, allow_duplicate: request.allow_duplicate };
    Ok(match prepare_solo(&deps, solo, pack, Some((host.id, host.name)), None).await? {
        Admitted::Duplicate => Entered::Duplicate,
        Admitted::Started(id) => Entered::Started(id),
    })
}

pub(crate) fn dm_pack_id(host: &Host) -> Result<String> {
    if let Some(r) = host.revision()? { return Ok(r.modpack_id.to_string()); }
    let pack_id = crate::rooms_ui::uuid_object_id(&host.modpack_id.to_string()).context("房间整合包信息有误")?;
    crate::pack_install::check_ids(&pack_id, &host.pack_ver)?;
    Ok(pack_id)
}

pub(crate) async fn pack_brief(server: &ServerApi, pack_id: &str) -> Result<Brief> {
    let packs: Vec<Brief> = server.post("/modpack/infos", &serde_json::json!([pack_id])).await.context("获取整合包信息失败")?;
    packs.into_iter().find(|pack| pack.id.eq_ignore_ascii_case(pack_id)).context("整合包在服务器不存在")
}

pub(crate) async fn installed_brief(server: &ServerApi, versions: &Path, id: &str, version: &str) -> Result<Brief> {
    use crate::pack_install::dm_cache;
    match pack_brief(server, id).await {
        Err(error) if dm_cache::unavailable(&error) => {
            let (versions, id, version) = (versions.to_owned(), id.to_owned(), version.to_owned());
            let source = dm_cache::source(server)?;
            tokio::task::spawn_blocking(move || dm_cache::lookup(&versions, &source, &id, &version).map(|p| p.0)).await?
        }
        result => result,
    }
}

fn check_dm_play(pack: &Brief, host: &Host) -> Result<()> {
    let capabilities = capabilities::for_pack(pack);
    ensure!(capabilities.join, "该整合包的游戏版本或加载器不支持DM房间");
    ensure!(capabilities.can_play(host.state), "房主离线，当前游戏不支持接管DM房间");
    crate::dm::launch::check_backend(capabilities)?;
    Ok(())
}

pub async fn start_dm(deps: &RoomDeps, host: Host, window: (u32, u32), allow_duplicate: bool) -> Result<Admitted> {
    if let Some(r) = host.revision()? {
        let dir = install::select(&deps.install.versions, r, true)?;
        let m = install::installed(&dir)?.context("请先安装房间所需的整合包版本")?;
        ensure!(m.revision == r, "已安装的整合包修订与房间不符");
        check_dm_play(&v2_brief(&m), &host)?;
        let version_id = dir.file_name().unwrap().to_string_lossy().into_owned();
        return start_revision(deps, SoloStart {version_id, window, allow_duplicate}, &m, Some((host.id, host.name))).await;
    }
    let pack_id = dm_pack_id(&host)?;
    let version_id = crate::pack_install::version_id(&pack_id, &host.pack_ver);
    ensure!(deps.install.versions.join(&version_id).is_dir(), "请先安装房间所需的整合包版本");
    let pack = installed_brief(&deps.install.server, &deps.install.versions, &pack_id, &host.pack_ver).await?;
    check_dm_play(&pack, &host)?;
    prepare_solo(deps, SoloStart { version_id, window, allow_duplicate }, pack, Some((host.id, host.name)), None).await
}

pub(crate) fn v2_brief(m: &InstallManifest) -> Brief {
    Brief { id: m.revision.modpack_id.to_string(), name: m.name.clone(), mc_ver: default_mc_ver(), modloader: default_loader(), icon: None }
}

pub(crate) async fn start_revision(deps: &RoomDeps, request: SoloStart, m: &InstallManifest, host: Option<(uuid::Uuid, String)>) -> Result<Admitted> {
    modpack_v2::validate_manifest(m)?;
    let expected = install::select(&deps.install.versions, m.revision, host.is_some())?;
    ensure!(expected.file_name().and_then(|f| f.to_str()) == Some(&request.version_id), "实例与目标修订不符");
    prepare_solo(deps, request, v2_brief(m), host, Some(m)).await
}

async fn prepare_solo(deps: &RoomDeps, request: SoloStart, pack: Brief, dm_host: Option<(uuid::Uuid, String)>, manifest: Option<&InstallManifest>) -> Result<Admitted> {
    let (pack_id, version_name) = match manifest {
        Some(m) => (pack.id.clone(), m.version_name.clone()),
        None => crate::local_packs::remote_name(&request.version_id).context("请选择RDI整合包")?,
    };
    let server = deps.install.server.clone();
    let Some((mc_version, loader)) = supported(&pack) else {
        bail!("暂不支持这个整合包的游戏版本: {} {}", pack.mc_ver, pack.modloader);
    };
    let uuid = deps.install.server.account_uuid()?.to_string();
    let play_arg = play_arg(&server.base(), "127.0.0.1:55667", "test", 55555, &uuid, &deps.account_name);
    let active = if manifest.is_none() && kotlin_migration::supported(mc_version, loader) {
        let path = format!("/modpack/{pack_id}/version/{}", crate::pack_install::encode_segment(&version_name));
        match server.get::<Version>(&path).await {
            Ok(version) => {
                ensure!(version.name == version_name, "整合包版本与请求不匹配");
                if capabilities::for_pack(&pack).join {
                    let root = deps.install.versions.join(&request.version_id);
                    let source = crate::pack_install::dm_cache::source(&server)?;
                    let (p, v) = (pack.clone(), version_name.clone());
                    let mods = version.mods.clone();
                    let result = tokio::task::spawn_blocking(move || crate::pack_install::dm_cache::remember(&root, source, &p, &v, &mods)).await?;
                    if let Err(error) = result {
                        tracing::warn!(%error, "无法保存DM启动记录");
                    }
                }
                version.mods
            }
            Err(error) if capabilities::for_pack(&pack).join && crate::pack_install::dm_cache::unavailable(&error) => {
                use crate::pack_install::dm_cache;
                let versions = deps.install.versions.clone();
                let root = versions.join(&request.version_id);
                let source = dm_cache::source(&server)?;
                let (id, version) = (pack_id.clone(), version_name.clone());
                let sessions = deps.play.sessions.clone();
                let version_id = request.version_id.clone();
                let cached = tokio::task::spawn_blocking(move || -> Result<_> {
                    let (_, installed) = dm_cache::lookup(&versions, &source, &id, &version)?;
                    if crate::zstd_jni::pending(&root)? {
                        let _lease = sessions.reserve_pack_mutation(&[&version_id], super::MutationKind::Repair)?;
                        crate::zstd_jni::recover(&root)?;
                    }
                    dm_cache::verify_mods(&root, &installed)?;
                    Ok(installed.launch_mods)
                }).await?;
                match cached {
                    Ok(mods) => mods,
                    Err(cache_error) if dm_host.is_none() => {
                        tracing::warn!(%cache_error, "未能使用DM启动记录，检查单机历史版本");
                        crate::pack_install::retired_solo_mods(&deps.install, &pack_id, &version_name)
                            .await.with_context(|| format!("获取整合包版本信息失败，{error}"))?
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(error) if dm_host.is_none() => {
                crate::pack_install::retired_solo_mods(&deps.install, &pack_id, &version_name)
                    .await.with_context(|| format!("获取整合包版本信息失败，{error}"))?
            }
            Err(error) => return Err(error.context("获取房间整合包版本信息失败")),
        }
    } else {
        Vec::new()
    };
    let title = dm_host.as_ref().map_or_else(|| format!("单机 - {}", pack.name), |(_, name)| format!("游玩 {name}.dm"));
    let Some(session) = deps.play.sessions.admit_room(&title, &request.version_id, request.allow_duplicate)? else {
        return Ok(Admitted::Duplicate);
    };
    let pending = PendingStart::new(&deps.play.sessions, &session);
    if let Some(m) = manifest {
        let current = install::installed(&deps.install.versions.join(&request.version_id))?.context("请先安装整合包")?;
        ensure!(current.revision == m.revision && current.content == m.content, "整合包修订已变化，请重新启动");
    }
    let relaunch = match dm_host.as_ref() {
        Some((host_id, _)) => super::Relaunch::DmHost { host_id: *host_id },
        None => super::Relaunch::Solo { version_id: request.version_id.clone() },
    };
    deps.play.sessions.set_relaunch(&session, relaunch);
    let prepared = Prepared {
        pinned: manifest.map(|m| m.revision),
        version_dir: deps.install.versions.join(&request.version_id),
        pack,
        room: None,
        dm_host,
        mc_version,
        loader,
        version_id: request.version_id,
        version_name,
        active,
        play_arg,
        overrides: LaunchOverrides::default(),
    };
    spawn_run(deps, &session, title, prepared, request.window);
    pending.hand_off();
    Ok(Admitted::Started(session))
}

/// `SyncProgressFilter`, simplified: a line per 8MiB downloaded, plus the first and the last.
fn progress_lines<'a>(sessions: &'a super::Sessions, id: &'a str, label: &'a str) -> impl Fn(Progress) + Sync + 'a {
    let last = std::sync::Mutex::new(None::<u64>);
    move |p: Progress| {
        let bucket = p.bytes / (8 * 1024 * 1024);
        let done = p.total.is_some_and(|t| p.bytes >= t);
        let mut last = last.lock().unwrap();
        if last.is_none() || *last != Some(bucket) || done {
            if done && *last == Some(u64::MAX) {
                return;
            }
            *last = Some(if done { u64::MAX } else { bucket });
            let total = p.total.map(|t| format!("/{}", crate::packs::human_file_size(t))).unwrap_or_default();
            sessions.append(id, format!("[RDI] {label} · {}{total}", crate::packs::human_file_size(p.bytes)));
        }
    }
}

async fn sync_mods(deps: &RoomDeps, id: &str, mods_dir: &Path, list: Vec<Mod>, extra: bool, label: &str) -> Result<()> {
    if list.is_empty() {
        deps.play.sessions.append(id, format!("[RDI] {}", if extra { "没有附加Mod需要同步" } else { "没有基础Mod需要同步" }));
        return Ok(());
    }
    let install = deps.install.clone();
    let mut requests = tokio::task::spawn_blocking(move || crate::pack_install::mod_download_requests(&install, &list)).await??;
    if extra {
        for r in &mut requests {
            r.relative_path = format!("{}{}", mods_sync::EXTRA_MOD_PREFIX, r.relative_path);
        }
    }
    let cancel = deps.play.sessions.cancel(id).context("该游戏已结束")?;
    let progress = progress_lines(&deps.play.sessions, id, label);
    deps.install.store.materialize(&requests, mods_dir, &cancel, &progress).await
}

// The content store refuses to overwrite a differing file. Verify the entire download
// in a staging directory before replacing any installed file.
async fn restore_mods(deps: &RoomDeps, id: &str, dir: &Path, mods: Vec<Mod>, extra: bool) -> Result<()> {
    if mods.is_empty() { return Ok(()); }
    ensure!(!deps.play.sessions.stop_requested(id), "启动已取消");
    let stage = dir.join(format!(".rdi-restore-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir(&stage)?;
    let result = async {
        sync_mods(deps, id, &stage, mods.clone(), extra, "恢复游戏依赖").await?;
        for m in mods {
            ensure!(!deps.play.sessions.stop_requested(id), "启动已取消");
            let name = if extra { mods_sync::extra_name(&m) } else { m.file_name() };
            ensure!(name != ".." && !name.contains(['/', '\\', ':']), "Mod文件名无效");
            std::fs::rename(stage.join(&name), dir.join(&name))
                .with_context(|| format!("无法恢复{name}，请关闭正在运行的游戏再试"))?;
        }
        Ok(())
    }.await;
    if let Err(error) = std::fs::remove_dir_all(&stage) {
        tracing::warn!(%error, "清理游戏依赖临时目录失败");
    }
    result
}

async fn prepare_kotlin_mods(deps: &RoomDeps, id: &str, p: &Prepared, dir: &Path) -> Result<()> {
    let fabric = p.loader == "Fabric";
    let provider = kotlin_migration::target(&p.active, fabric)?;
    let path = dir.join(provider.file_name());
    if !path.is_file() || crate::mc_install::sha1_file(&path)? != provider.hash {
        restore_mods(deps, id, dir, vec![provider.clone()], false).await?;
    }
    let base = p.active.clone();
    let extra = p.room.as_ref().map(|r| r.extra_mods.clone()).unwrap_or_default();
    let mods = dir.to_owned();
    let cache = deps.tools.join("kotlin-runtime");
    ensure!(!deps.play.sessions.stop_requested(id), "启动已取消");
    let plan = tokio::task::spawn_blocking(move || kotlin_migration::repair(&mods, &cache, &base, &extra, fabric)).await??;
    restore_mods(deps, id, dir, plan.base, false).await?;
    restore_mods(deps, id, dir, plan.extra, true).await
}

/// `syncHostManagedBaseMods` and `syncHostExtraMods` for a room game.
async fn sync_room_mods(deps: &RoomDeps, session: &str, p: &Prepared, room: &Detail, mods_dir: &Path, fabric: bool) -> Result<()> {
    let sessions = &deps.play.sessions;
    let stopped = || sessions.stop_requested(session);
    sessions.append(session, "[RDI] 检查房间基础Mod...");
    let base = mods_sync::base_plan(mods_dir, &p.active, &room.disabled_mods, fabric);
    for name in &base.delete {
        sessions.append(session, format!("[RDI] 移除已禁用基础Mod {name}"));
    }
    ensure!(!stopped(), "启动已取消");
    mods_sync::delete(mods_dir, &base.delete)?;
    sync_mods(deps, session, mods_dir, base.download, false, "下载并同步基础Mod").await?;
    sessions.append(session, "[RDI] 房间基础Mod已同步");
    if stopped() {
        return Ok(());
    }

    sessions.append(session, "[RDI] 检查房间附加Mod...");
    let extra = mods_sync::extra_plan(mods_dir, &room.extra_mods, fabric)?;
    for name in &extra.delete {
        sessions.append(session, format!("[RDI] 移除旧附加Mod {name}"));
    }
    ensure!(!stopped(), "启动已取消");
    mods_sync::delete(mods_dir, &extra.delete)?;
    sync_mods(deps, session, mods_dir, extra.download, true, "下载并同步附加Mod").await?;
    sessions.append(session, "[RDI] 房间附加Mod已同步");
    Ok(())
}

pub(super) fn dm_context(pack: &Brief, version: &str, pinned: Option<Revision>) -> Result<serde_json::Value> {
    Ok(match pinned {
        Some(r) => {
            r.validate()?;
            ensure!(r.modpack_id.to_string() == pack.id, "整合包修订不匹配");
            serde_json::json!({
                "modpackSource": "v2", "modpackId": r.modpack_id, "modpackVersionId": r.version_id,
                "modpackRevId": r.rev_id, "modpackName": pack.name, "packVer": version
            })
        }
        None => serde_json::json!({"modpackId": uuid_of(&pack.id)?, "modpackName": pack.name, "packVer": version}),
    })
}

async fn run(deps: &RoomDeps, session: &str, p: &Prepared, window: (u32, u32)) -> Result<()> {
    let sessions = &deps.play.sessions;
    let stopped = || sessions.stop_requested(session);
    let cancel = sessions.cancel(session).context("该游戏已结束")?;
    let (database, version_id) = (deps.play.database.clone(), p.version_id.clone());
    let mut snapshot = tokio::task::spawn_blocking(move || crate::pack_options::snapshot(&database, &version_id)).await??;
    cancel.check()?;
    ensure!(p.version_dir.exists(), "未找到整合包目录: {}", p.version_dir.display());
    let mods_dir = p.version_dir.join("mods");
    std::fs::create_dir_all(&mods_dir)?;
    let fabric = p.loader == "Fabric";

    if let Some(room) = &p.room {
        sync_room_mods(deps, session, p, room, &mods_dir, fabric).await?;
        if stopped() {
            return Ok(());
        }
    }

    if p.pinned.is_none() && kotlin_migration::supported(p.mc_version, p.loader) {
        cancel.check()?;
        prepare_kotlin_mods(deps, session, p, &mods_dir).await?;
    }

    cancel.check()?;
    if p.pinned.is_none() {
        for name in mods_sync::cleanup_removed(&p.version_dir, fabric)? {
            sessions.append(session, format!("[RDI] 已移除不兼容Mod {name}"));
        }
    }
    let status = |line: String| sessions.append(session, format!("[RDI] {line}"));
    let core_progress = progress_lines(sessions, session, "下载RDI核心");
    let slug = super::core::slug(p.mc_version, p.loader);
    let running = || sessions.0.lock().unwrap().list.iter().any(|s| s.version_id == p.version_id && s.child.is_some());
    super::core::prepare(&deps.install.server, &deps.install.store, &mods_dir, &slug, &cancel, &running, &status, &core_progress).await?;
    sessions.append(session, "[RDI] RDI核心Mod已同步");
    if stopped() {
        return Ok(());
    }

    let jdk = super::game_java(sessions, session, &cancel, &mut snapshot).await?;
    let mut install = deps.play.install.clone();
    install.java = jdk.java();
    sessions.append(session, "[RDI] 检查游戏安装...");
    let log = |line: String| sessions.append(session, format!("[RDI] {line}"));
    let target = crate::mc_install::Target { mc_version: p.mc_version, loader: p.loader, version_id: &p.version_id, version_dir: &p.version_dir };
    let launch = crate::mc_install::prepare_for_launch(&install, &target, &cancel, &log).await?;
    sessions.append(session, "[RDI] 游戏安装已就绪");
    if stopped() {
        return Ok(());
    }
    if let Err(error) = super::clean_early_display(&p.version_dir) {
        tracing::warn!(error = %format!("{error:#}"), version = %p.version_id, "旧版加载界面清理失败");
        sessions.append(session, format!("[RDI] 旧版加载界面清理失败: {error}"));
    }
    let mut window_args = vec![super::window::title_jvm_arg(&p.pack.name, p.dm_host.as_ref().map(|(_, name)| name.as_str()).or_else(|| p.room.as_ref().map(|r| r.name.as_str())), &p.version_name)];
    let http = deps.play.install.downloader.http.clone();
    let icon = super::window::prepare_icon(&p.version_dir, &crate::paths::data_dir(), p.pack.icon.as_deref(), |url| async move {
        crate::images::download(&http, &url).await
    })
    .await;
    match icon {
        Ok(Some(icon)) => window_args.push(super::window::icon_jvm_arg(&icon)),
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), version = %p.version_id, "整合包图标准备失败");
            sessions.append(session, "[RDI] 整合包图标准备失败，将使用游戏默认图标");
        }
    }
    if stopped() {
        return Ok(());
    }

    let runtime = crate::play::runtime::GameRuntime::load(&deps.runtime_dir)?;
    let mut jvm: Vec<String> = snapshot.custom_jvm_args.iter().filter(|a| !is_window_jvm_arg(a)).cloned().collect();
    jvm.extend(p.overrides.extra_jvm_args.iter().filter(|a| !a.starts_with("-Drdi.play=") && !is_window_jvm_arg(a)).cloned());
    jvm.retain(|a| !a.starts_with("-Drdi.ipc."));
    let ipc = has_game_tools(p.mc_version).then_some((p.mc_version, p.loader));
    if ipc.is_some() {
        sessions.ipc_args(session, &mut jvm).await?;
        sessions.with(|inner| {
            if let Some(s) = inner.list.iter_mut().find(|s| s.id == session) {
                s.lifecycle.window = window_args.clone();
            }
        });
    }
    jvm.extend(window_args);
    if let Some(jdwp) = &snapshot.jdwp_jvm_arg {
        jvm.push("-Xlog:os+exit=trace".into());
        jvm.push(jdwp.clone());
    }
    let nodes = deps.endpoint.proxy_nodes(&route::state());
    let lines = sessions.clone();
    let address = route::link::start(nodes, move |line| lines.append_alive(line)).await?;
    let play_arg = with_game_addr(&p.play_arg, &address)?;
    use base64::Engine as _;
    jvm.push(format!("-Drdi.play={}", base64::engine::general_purpose::STANDARD.encode(play_arg.as_bytes())));
    if let Some(room) = &p.room {
        jvm.push(format!("-Drdi.host.id={}", room.id));
    }
    crate::dm::launch::clear_overrides(&mut jvm, &deps.install.server)?;
    let signed_in = deps.install.server.account_uuid().is_ok();
    let local = capabilities::for_game(p.mc_version, p.loader, true);
    let dm = signed_in && p.room.is_none() && p.overrides.account.is_none() && local.join;
    ensure!(p.dm_host.is_none() || dm, "加入房间需要已登录的账号和支持DM的游戏");
    let mut dm_identity = None;
    if dm {
        let mut identity = Identity::new(&deps.install.server)?;
        let host = p.dm_host.as_ref().map(|(id, _)| *id);
        let mut args = vec![dm_jvm_arg(&deps.install.server)?];
        let backend = crate::dm::launch::configure_for_game(
            local, &mut identity, &p.version_dir, mods_dir.join(rdi_update_format::core::FILE), host, &mut args,
        ).await?;
        if let Some(backend) = backend {
            let context = dm_context(&p.pack, &p.version_name, p.pinned)?;
            let context = base64::engine::general_purpose::STANDARD.encode(serde_json::to_vec(&context)?);
            args.push(format!("-Drdi.dm.pack={context}"));
            if let Some(host) = host {
                args.push(format!("-Drdi.dm.open={host}"));
            }
            sessions.append(session, format!("[RDI] DM联机模式为{backend}"));
            dm_identity = Some(identity);
            jvm.extend(args);
        } else {
            sessions.append(session, "[RDI] 此次单机游戏未启用DM联机");
        }
    }
    if stopped() {
        return Ok(());
    }

    let selection = crate::play::runtime::Selection::for_room(p.mc_version, p.loader);
    let natives = if selection.media {
        let (rt, tools) = (runtime.clone(), deps.tools.clone());
        Some(tokio::task::spawn_blocking(move || rt.prepare_media_natives(&tools)).await?.map_err(|e| {
            tracing::error!(error = %format!("{e:#}"), "Minecraft媒体模块不可用");
            anyhow::anyhow!("媒体模块缺失或损坏，请先修复")
        })?)
    } else {
        None
    };
    let dirs = install.directories();
    super::check_launch(&launch, &p.version_dir, &dirs, &install.host).await?;
    let account = match &p.overrides.account {
        Some(account) => account.clone(),
        None => Account {
            name: deps.account_name.clone(),
            uuid: deps.install.server.account_uuid()?.to_string(),
            access_token: "0".into(),
            user_type: "msa".into(),
        },
    };
    let java = jdk.java().to_string_lossy().into_owned();
    let classpath = runtime.classpath_for(selection);
    let free = super::free_memory_mb;
    let command = mc_launch::command(
        &mc_launch::Request {
            mc_version: p.mc_version,
            version_id: &p.version_id,
            version_dir: &p.version_dir,
            manifest: &launch.manifest,
            loader: &launch.loader,
            account: &account,
            window,
            java_override: snapshot.java_path.as_deref(),
            max_memory_override: snapshot.max_memory_mb,
            extra_jvm_args: &jvm,
            extra_game_args: &p.overrides.extra_game_args,
            rdi: Some(mc_launch::RdiRuntime { loader: p.loader, classpath: &classpath, media_natives: natives.as_deref() }),
            gtnh_root: launch.gtnh_root.as_deref(),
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
    )?;
    tracing::info!(command = %mc_launch::mask_secrets(&command).join(" "), "Launch Command");
    if stopped() {
        return Ok(());
    }
    if let Some(identity) = dm_identity {
        sessions.bind_dm(session, identity)?;
    }
    let deduplicate = runtime.deduplicate_zstd(selection);
    ensure!(p.pinned.is_none() || deduplicate, "V2缺少zstd-jni游戏运行库");
    if deduplicate {
        prepare_zstd_mods(sessions, session, &p.version_dir, &cancel).await?;
    }
    let room_port = address.rsplit_once(':').and_then(|(_, port)| port.parse().ok());
    super::spawn_and_watch(sessions, session, &command, &p.version_dir, &p.version_id, room_port, ipc)
}

async fn prepare_zstd_mods(sessions: &super::Sessions, session: &str, game: &Path, cancel: &crate::tasks::Cancellation) -> Result<()> {
    let (dir, lines, id, check) = (game.to_owned(), sessions.clone(), session.to_owned(), cancel.clone());
    let run = tokio::task::spawn_blocking(move || {
        crate::zstd_jni::Run::start(&dir, &check, &|line| lines.append(&id, format!("[RDI] {line}")))
    }).await??;
    let mut inner = sessions.0.lock().unwrap();
    let state = inner.list.iter_mut().find(|s| s.id == session && s.preparing && !s.stop_requested).context("启动已取消")?;
    state.zstd_run = Some(run);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn zstd_jni_is_restored_only_after_the_last_session_exits() -> Result<()> {
        use crate::{tasks::Cancellation, test_dir::TestDir, zstd_jni};
        use std::fs;
        let game = TestDir::new("v2-jni-multi");
        fs::create_dir_all(game.join("mods"))?;
        let cache = game.join("cached");
        let path = game.join("mods/world.jar");
        let original = zstd_jni::test_jar()?;
        fs::write(&cache, &original)?;
        fs::hard_link(&cache, &path)?;
        let sessions = super::super::Sessions::default();
        let solo = sessions.admit_room("singleplayer", "v2-test", false)?.unwrap();
        let dm = sessions.admit_room("dm", "v2-test", true)?.unwrap();
        let cancel = Cancellation::default();
        prepare_zstd_mods(&sessions, &solo, &game, &cancel).await?;
        let stripped = fs::read(&path)?;
        assert_ne!(stripped, original);
        assert_eq!(fs::read(&cache)?, original);
        prepare_zstd_mods(&sessions, &dm, &game, &cancel).await?;
        sessions.mark_exited(&solo, None);
        assert!(zstd_jni::recover(&game).is_err());
        assert_eq!(fs::read(&path)?, stripped);
        sessions.mark_exited(&dm, Some("启动失败".into()));
        assert_eq!(fs::read(&path)?, original);
        assert_eq!(fs::read(cache)?, original);
        assert!(!zstd_jni::pending(&game)?);
        Ok(())
    }

    #[tokio::test]
    async fn dropped_room_start_releases_preparation_before_spawn() {
        let sessions = super::super::Sessions::default();
        let id = sessions.admit_room("test", "version", false).unwrap().unwrap();
        let starting = async {
            let _pending = PendingStart::new(&sessions, &id);
            std::future::pending::<()>().await;
        };
        assert!(tokio::time::timeout(std::time::Duration::from_millis(10), starting).await.is_err());
        assert!(!sessions.session_alive(&id));
        assert!(sessions.admit_room("next", "version", false).unwrap().is_some());
    }

    fn m(slug: &str, side: Side) -> Mod {
        serde_json::from_value(serde_json::json!({"platform":"cf","projectId":format!("p-{slug}"),"slug":slug,"fileId":"1","hash":"h","side":side})).unwrap()
    }

    #[test]
    fn v2_dm_context_preserves_native_revision_only() {
        let r = Revision { modpack_id:uuid::Uuid::now_v7(),version_id:uuid::Uuid::now_v7(),rev_id:27 };
        let mut brief = Brief {id:r.modpack_id.to_string(),name:"中文".into(),mc_ver:default_mc_ver(),modloader:default_loader(),icon:None};
        let v = dm_context(&brief,"1.0",Some(r)).unwrap();
        assert_eq!(v["modpackSource"],"v2");
        assert_eq!(v["modpackId"],r.modpack_id.to_string());
        assert_eq!(v["modpackVersionId"],r.version_id.to_string());
        assert_eq!(v["modpackRevId"],27);
        brief.id = "66c000000000000000000002".to_string();
        assert!(dm_context(&brief,"1.0",Some(r)).is_err());
        let v1 = dm_context(&brief,"1.0",None).unwrap();
        assert!(v1.get("modpackSource").is_none());
        assert_eq!(v1["modpackId"],uuid_of(&brief.id).unwrap());
    }

    #[test]
    fn account_and_play_arguments_follow_kotlin() {
        assert_eq!(uuid_of("66A000000000000000000001").unwrap(), "66a00000-0000-0000-0000-000100000000");
        assert!(uuid_of("xyz").is_err());
        let arg = play_arg("https://rdi.example:65331", "127.0.0.1:55667", "我的房间", 20001, "u", "玩家甲");
        assert_eq!(arg, "https://rdi.example:65331\n127.0.0.1:55667\n我的房间\n20001\nu\n玩家甲");
        assert_eq!(with_game_addr(&arg, "127.0.0.1:61234").unwrap().lines().nth(1), Some("127.0.0.1:61234"));
        assert_eq!(with_game_addr("one line", "x").unwrap_err().to_string(), "RDI参数错误，请重新启动房间");
        let api = crate::api::server::ServerApi::with_token("https://primary.example:65331", "test");
        api.clone().switch_base("https://backup.example:443");
        assert_eq!(api.dm_base().unwrap(), "https://primary.example:15566");
        assert_eq!(dm_jvm_arg(&api).unwrap(), "-Drdi.dm.server=https://primary.example:15566");
        let local = crate::api::server::ServerApi::with_token("http://127.0.0.1:65231", "test");
        assert_eq!(dm_jvm_arg(&local).unwrap(), "-Drdi.dm.server=http://127.0.0.1:15566");
        assert!(has_game_tools("1.21.1") && has_game_tools("1.20.1") && !has_game_tools("1.7.10"));
    }

    #[test]
    fn active_mods_drop_disabled_server_and_unknown() {
        let mods = vec![m("jei", Side::Both), m("oculus", Side::Client), m("dynmap", Side::Server), m("x", Side::Unknown), m("journeymap", Side::Client)];
        let active = active_base_mods(&mods, &[m("journeymap", Side::Both)]);
        let slugs: Vec<&str> = active.iter().map(|m| m.slug.as_str()).collect();
        assert_eq!(slugs, ["jei", "oculus"]);
    }

    #[test]
    fn every_room_version_starts_in_rust() {
        let brief = |mc: &str, loader: &str| -> Brief { serde_json::from_value(serde_json::json!({"id":"a","mcVer":mc,"modloader":loader})).unwrap() };
        assert_eq!(supported(&brief("V201", "forge")), Some(("1.20.1", "forge")));
        assert_eq!(supported(&brief("V211", "neoforge")), Some(("1.21.1", "neoforge")));
        assert_eq!(supported(&brief("V201", "Fabric")), Some(("1.20.1", "Fabric")));
        assert_eq!(supported(&brief("V071", "forge")), Some(("1.7.10", "forge")));
        assert_eq!(supported(&brief("V211", "fabric")), None);
        let defaults: Brief = serde_json::from_value(serde_json::json!({"id":"a"})).unwrap();
        assert_eq!(supported(&defaults), Some(("1.21.1", "neoforge")));
    }
}
