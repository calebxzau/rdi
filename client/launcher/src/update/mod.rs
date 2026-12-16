//! J6c/N3c: the launcher updates itself from `/update2` on Windows x64, Linux x64 and macOS ARM64.
//! Only release-layout builds update; dev builds and unsupported architectures never touch their
//! own files.
//!
//! - Before the UI: [`at_start`] recovers interrupted swaps by actual file hash, counts starts of
//!   a new launcher (rollback after 3 failed starts), finishes files that waited for a restart,
//!   and removes unreferenced old runtime files when safe.
//! - Then [`start`] checks on its own thread, so a release that breaks the UI can still be
//!   replaced: manifest → plan → download and decode into `runtime/.staging` → self-check of a
//!   new launcher against the combined new+old runtime view → apply.
//! - Once the window of the actually running pending new launcher shows: [`pending::confirm`].
mod apply;
mod compose_cleanup;
mod fetch;
pub mod local;
pub mod pending;
mod plan;
mod stage;
#[cfg(unix)]
mod unix_scripts;
#[cfg(test)]
mod tests;

pub use local::Install;

use anyhow::{Context, Result, bail, ensure};
use rdi_update_format::Platform;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The platform this build asks the master for; unsupported targets stay disabled.
pub const PLATFORM: Option<Platform> = Platform::current();
/// The argument a staged launcher is started with before it replaces the running one.
pub const SELF_CHECK_ARG: &str = "--self-check";
/// After [`SELF_CHECK_ARG`]: the running launcher is in 兼容模式显示, so the check creates no GPU device.
pub const SELF_CHECK_SOFTWARE: &str = "--software";
/// After [`SELF_CHECK_ARG`]: path to a temporary JSON describing the combined staged+installed view.
pub const SELF_CHECK_PLAN_ARG: &str = "--check-plan";
/// After [`SELF_CHECK_ARG`]: require `runtime/` next to the binary to be present and valid.
pub const SELF_CHECK_REQUIRE_RUNTIME: &str = "--require-runtime";
const SELF_CHECK_TIMEOUT: Duration = Duration::from_secs(60);
const SELF_CHECK_PLAN_FILE: &str = "self-check-plan.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfCheckPlan {
    pub platform: String,
    pub files: BTreeMap<String, PathBuf>,
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

/// What the player sees of an update.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    Downloading { version: String, done: u64, total: u64 },
    UpToDate,
    /// Installed. `restart`: some files (the launcher, DXC, the catalog) take effect from the next start.
    Updated { version: String, restart: bool },
    Failed(String),
}

#[derive(Clone, Default)]
pub struct Status(Arc<Mutex<State>>, Option<std::sync::mpsc::Sender<()>>);

impl Status {
    pub fn get(&self) -> State {
        self.0.lock().unwrap().clone()
    }

    fn set(&self, state: State) {
        *self.0.lock().unwrap() = state;
    }

    /// For builds that never update (dev builds, unsupported platforms): settled from the start.
    pub fn disabled() -> Self {
        Self(Arc::new(Mutex::new(State::UpToDate)), None)
    }

    /// The check has ended, one way or another.
    pub fn settled(&self) -> bool {
        matches!(self.get(), State::UpToDate | State::Updated { .. } | State::Failed(_))
    }
}

/// Before the UI. `Some(launcher)`: the old launcher is back in place; the caller releases the
/// instance lock, starts it (see [`relaunch`]) and exits.
pub fn at_start(install: &Install) -> Option<PathBuf> {
    match pending::on_start(install) {
        Ok(pending::OnStart::Continue) => {}
        Ok(pending::OnStart::RolledBack { launcher }) => return Some(launcher),
        Err(error) => tracing::error!(error = %format!("{error:#}"), "检查上次更新失败"),
    }
    match apply::finish_at_start(install) {
        Ok(Some(applied)) => tracing::info!(complete = applied.complete, waiting = ?applied.waiting, "上次的更新已继续安装"),
        Ok(None) => {}
        Err(error) => tracing::error!(error = %format!("{error:#}"), "继续安装上次的更新失败"),
    }
    match apply::remove_orphans(install) {
        Ok(0) => {}
        Ok(removed) => tracing::info!(removed, "已删除旧的运行库文件"),
        Err(error) => tracing::warn!(error = %format!("{error:#}"), "清理旧的运行库文件失败"),
    }
    None
}

/// Starts `launcher` with this process's arguments, from the install folder. Call after the
/// instance lock is released, or the new process finds the launcher still running.
pub fn relaunch(launcher: &Path) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = launcher.parent().unwrap_or(launcher);
    if let Err(error) = std::process::Command::new(launcher).args(&args).current_dir(dir).spawn() {
        tracing::error!(error = %error, launcher = %launcher.display(), "启动新的启动器进程失败");
    }
}

/// Runs inside `--self-check`: proves the binary starts on this architecture, passes GPU setup on
/// Windows (unless `--software`), and validates the game runtime manifest and jars from either
/// `--check-plan <json>` (combined staged+installed view) or `<exe_dir>/runtime`.
/// Touches no player data and makes no network requests.
pub fn run_self_check(args: &[String]) -> Result<()> {
    let mut software = false;
    let mut require_runtime = false;
    let mut plan_path: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            SELF_CHECK_SOFTWARE => software = true,
            SELF_CHECK_REQUIRE_RUNTIME => require_runtime = true,
            SELF_CHECK_PLAN_ARG => {
                index += 1;
                let value = args.get(index).context("--check-plan缺少路径")?;
                plan_path = Some(PathBuf::from(value));
            }
            other => bail!("--self-check不支持的参数: {other}"),
        }
        index += 1;
    }

    crate::gpu_setup::self_check(software)?;
    let platform = Platform::current().context("当前运行平台不受启动器更新支持")?;

    if let Some(plan_path) = plan_path {
        let bytes = std::fs::read(&plan_path)
            .with_context(|| format!("读取自检清单失败: {}", plan_path.display()))?;
        let plan: SelfCheckPlan = serde_json::from_slice(&bytes)
            .with_context(|| format!("自检清单格式无效: {}", plan_path.display()))?;
        verify_self_check_plan(platform, &plan)?;
        return Ok(());
    }

    let exe = std::env::current_exe().context("无法确定启动器路径")?;
    let exe_dir = exe.parent().context("无法确定启动器目录")?;
    let runtime_dir = exe_dir.join(crate::paths::RUNTIME_DIR);
    let manifest_path = runtime_dir.join("game-runtime/manifest.json");
    if require_runtime || manifest_path.is_file() {
        verify_installed_runtime(platform, &runtime_dir)?;
    }
    Ok(())
}

/// Validates the combined staged+installed file view without touching player data or network.
pub fn verify_self_check_plan(platform: Platform, plan: &SelfCheckPlan) -> Result<()> {
    ensure!(plan.platform == platform.id(), "自检平台不匹配: {} != {}", plan.platform, platform.id());
    for required in ["runtime/LICENSE.txt", "runtime/mod_catalog.db", apply::GAME_RUNTIME_MANIFEST] {
        let path = plan.files.get(required).with_context(|| format!("更新计划缺少{required}"))?;
        let meta = std::fs::metadata(path).with_context(|| format!("自检缺少文件{required}: {}", path.display()))?;
        ensure!(meta.is_file() && meta.len() > 0, "自检文件缺失或为空: {required}");
    }
    let manifest_path = &plan.files[apply::GAME_RUNTIME_MANIFEST];
    verify_game_runtime_manifest(platform, manifest_path, |jar| {
        let key = format!("runtime/game-runtime/{jar}");
        plan.files
            .get(&key)
            .cloned()
            .with_context(|| format!("更新计划缺少游戏运行库文件: {key}"))
    })
}

fn verify_installed_runtime(platform: Platform, runtime_dir: &Path) -> Result<()> {
    for required in ["LICENSE.txt", "mod_catalog.db", "game-runtime/manifest.json"] {
        let path = runtime_dir.join(required);
        let meta = std::fs::metadata(&path).with_context(|| format!("缺少运行库文件: {}", path.display()))?;
        ensure!(meta.is_file() && meta.len() > 0, "运行库文件缺失或为空: {required}");
    }
    let game_runtime_dir = runtime_dir.join("game-runtime");
    let loaded = crate::play::runtime::GameRuntime::load(&game_runtime_dir)?;
    ensure!(
        loaded.media_platform == platform.media_platform(),
        "游戏运行库平台不匹配: {} != {}",
        loaded.media_platform,
        platform.media_platform()
    );
    verify_game_runtime_manifest(platform, &game_runtime_dir.join("manifest.json"), |jar| {
        Ok(game_runtime_dir.join(jar))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckRuntimeManifest {
    schema: u32,
    zstd: Vec<String>,
    media: Vec<String>,
    media_native: String,
    media_abi: u32,
    media_platform: String,
    forgeguard: Option<String>,
}

fn verify_game_runtime_manifest(
    platform: Platform,
    manifest_path: &Path,
    resolve: impl Fn(&str) -> Result<PathBuf>,
) -> Result<()> {
    let text = std::fs::read_to_string(manifest_path)
        .with_context(|| format!("读取游戏运行库清单失败: {}", manifest_path.display()))?;
    let manifest: CheckRuntimeManifest = serde_json::from_str(&text).context("游戏运行库清单格式无效")?;
    ensure!(manifest.schema == crate::play::runtime::SCHEMA, "游戏运行库清单schema无效: {}", manifest.schema);
    ensure!(
        manifest.media_platform == platform.media_platform(),
        "游戏运行库mediaPlatform是{}，当前平台要求{}",
        manifest.media_platform,
        platform.media_platform()
    );
    ensure!(manifest.media.len() == 1 && manifest.media[0] == manifest.media_native && manifest.media_abi == 2, "游戏运行库媒体文件或版本不匹配");
    ensure!(
        manifest.media_native.contains(platform.media_platform()),
        "游戏运行库mediaNative({})不匹配当前平台",
        manifest.media_native
    );
    let zstd_suffix = format!("-{}.jar", platform.zstd_classifier());
    ensure!(!manifest.zstd.is_empty(), "游戏运行库清单缺少zstd库");
    for jar in &manifest.zstd {
        ensure!(jar.ends_with(&zstd_suffix), "zstd库({jar})不匹配当前平台({zstd_suffix})");
    }
    for jar in manifest.zstd.iter()
        .chain(&manifest.media)
        .chain(std::iter::once(&manifest.media_native))
        .chain(manifest.forgeguard.iter())
    {
        let disk = resolve(jar)?;
        let meta = std::fs::metadata(&disk).with_context(|| format!("缺少游戏运行库依赖: {jar}"))?;
        ensure!(meta.is_file() && meta.len() > 0, "游戏运行库依赖为空: {jar}");
    }
    Ok(())
}

/// Checks and installs on its own thread; the returned status is for the UI. `software`: this
/// launcher runs in 兼容模式显示, and so will the staged one.
pub fn start(install: Install, endpoint: crate::route::Endpoint, http: reqwest::Client, software: bool) -> Status {
    let Some(platform) = PLATFORM else { return Status::disabled() };
    let (frame, shown) = std::sync::mpsc::channel();
    let status = Status(Default::default(), Some(frame));
    let shared = status.clone();
    let spawned = std::thread::Builder::new().name("launcher-update".into()).spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::error!(error = %error, "启动器更新无法开始");
                shared.set(State::Failed("启动器更新无法开始".into()));
                return;
            }
        };
        let started = std::time::Instant::now();
        if let Err(error) = runtime.block_on(check(&install, platform.id(), &endpoint, http, &shared, software)) {
            tracing::error!(error = %format!("{error:#}"), "启动器更新失败");
            shared.set(State::Failed(format!("{error:#}")));
        }
        tracing::info!(state = ?shared.get(), elapsed_ms = started.elapsed().as_millis(), "启动器更新检查结束");
        drop(runtime);
        // Either the check or the first frame can finish first. Only the worker waits.
        if matches!(shared.get(), State::UpToDate | State::Updated { restart: false, .. })
            && shown.recv_timeout(Duration::from_secs(60)).is_ok()
            && let Err(error) = compose_cleanup::run(&install, compose_cleanup::recycle)
        {
            tracing::warn!(error = %format!("{error:#}"), "旧版启动器清理未完成，下次启动时重试");
        }
    });
    if let Err(error) = spawned {
        tracing::error!(error = %error, "启动器更新线程无法启动");
        status.set(State::Failed("启动器更新无法开始".into()));
    }
    status
}

async fn check(install: &Install, platform: &str, endpoint: &crate::route::Endpoint, http: reqwest::Client, status: &Status, software: bool) -> Result<()> {
    status.set(State::Checking);
    let server = fetch::Server::discover(http, endpoint).await;
    install_latest(install, platform, &server, status, &|exe, plan| self_check(install, exe, plan, software)).await
}

fn build_self_check_plan(install: &Install, plan: &plan::Plan) -> SelfCheckPlan {
    let mut files = BTreeMap::new();
    for step in &plan.steps {
        let disk = if step.source == plan::Source::Keep {
            install.root.join(&step.file.path)
        } else {
            plan::staged_path(install, &step.file)
        };
        files.insert(step.file.path.clone(), disk);
    }
    SelfCheckPlan { platform: install.platform.id().to_owned(), files }
}

/// `self_check` runs a staged launcher; tests pass their own.
async fn install_latest(
    install: &Install,
    platform: &str,
    server: &fetch::Server,
    status: &Status,
    self_check: &dyn Fn(&Path, &plan::Plan) -> Result<()>,
) -> Result<()> {
    let manifest = match server.latest(platform).await? {
        fetch::Latest::Release(manifest) => manifest,
        fetch::Latest::None(message) => {
            tracing::info!(message, "服务器没有启动器更新");
            status.set(State::UpToDate);
            return Ok(());
        }
    };
    manifest.validate(platform).context("服务器的启动器版本清单无效")?;
    if pending::is_skipped(install, &manifest.version) {
        tracing::warn!(version = %manifest.version, "这个版本上次没能打开或没通过自检，不再安装");
        status.set(State::UpToDate);
        return Ok(());
    }
    let version = manifest.version.clone();
    let plan = plan::plan(install, manifest, &mut local::Hashes::default())?;
    if plan.up_to_date() {
        tracing::info!(version = %version, "启动器已是最新");
        status.set(State::UpToDate);
        return Ok(());
    }
    tracing::info!(
        version = %version,
        download = plan.download_bytes(),
        whole = plan.whole_bytes(),
        files = plan.changed_files(),
        "开始更新启动器"
    );
    status.set(State::Downloading { version: version.clone(), done: 0, total: plan.download_bytes() });
    stage::stage(install, server, &plan, &mut |p| {
        status.set(State::Downloading { version: version.clone(), done: p.done, total: p.total });
    })
    .await?;
    apply::all_staged(install, &plan)?;
    let entry = install.platform.launcher_entry();
    if let Some(step) = plan.steps.iter().find(|s| s.file.path == entry && s.source != plan::Source::Keep) {
        stage::ensure_launcher_executable(install, &step.file)?;
        if let Err(error) = self_check(&plan::staged_path(install, &step.file), &plan) {
            // Remembered, so the next starts do not download and check this release again.
            if let Err(skip_error) = pending::skip(install, &version, &format!("{error:#}")) {
                tracing::error!(error = %format!("{skip_error:#}"), "记录自检失败的版本失败");
            }
            return Err(error.context("新版启动器自检没有通过，未安装"));
        }
    }
    apply::mark_ready(install, &plan.manifest)?;
    let applied = apply::apply(install, &plan.manifest)?;
    tracing::info!(version = %version, complete = applied.complete, waiting = ?applied.waiting, restart = applied.restart_needed, "启动器更新已安装");
    status.set(State::Updated { version, restart: applied.restart_needed || !applied.complete });
    Ok(())
}

/// Starts the staged launcher with [`SELF_CHECK_ARG`] and `--check-plan`: it verifies GPU setup on
/// Windows (unless `--software`) and validates the combined new+old runtime view without a window,
/// player data access or network access. Anything else, or no answer within a minute, keeps the
/// old launcher.
fn self_check(install: &Install, exe: &Path, plan: &plan::Plan, software: bool) -> Result<()> {
    let check_plan = build_self_check_plan(install, plan);
    let plan_file = install.staging().join(SELF_CHECK_PLAN_FILE);
    local::write_atomic(&plan_file, &serde_json::to_vec(&check_plan)?)?;

    let mut command = std::process::Command::new(exe);
    command
        .arg(SELF_CHECK_ARG)
        .args(software.then_some(SELF_CHECK_SOFTWARE));
    // Only pass --check-plan when the release includes runtime/game-runtime/manifest.json
    // (normal full releases always do; minimal test fixtures may omit runtime).
    if check_plan.files.contains_key(apply::GAME_RUNTIME_MANIFEST) {
        command.arg(SELF_CHECK_PLAN_ARG).arg(&plan_file);
    }
    let result = (|| -> Result<()> {
        let mut child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .with_context(|| format!("无法运行{}", exe.display()))?;
        let started = std::time::Instant::now();
        loop {
            if let Some(code) = child.try_wait()? {
                let mut stderr_text = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    use std::io::Read;
                    let _ = stderr.read_to_string(&mut stderr_text);
                }
                if !code.success() {
                    let detail = stderr_text.trim();
                    if detail.is_empty() {
                        bail!("自检退出码{code}");
                    }
                    bail!("自检退出码{code}: {detail}");
                }
                tracing::info!(elapsed_ms = started.elapsed().as_millis(), "新版启动器自检通过");
                return Ok(());
            }
            if started.elapsed() > SELF_CHECK_TIMEOUT {
                if let Err(error) = child.kill() {
                    tracing::warn!(error = %error, "结束自检进程失败");
                }
                let _ = child.wait();
                bail!("自检超时");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    })();
    local::remove_own(&plan_file);
    result
}

/// Shared by the GPU and software renderers, including launches without a pending update.
pub fn first_frame(install: &Install, running_exe_sha1: Option<&str>, status: &Status) {
    pending::confirm(install, running_exe_sha1);
    #[cfg(unix)]
    if let Err(error) = unix_scripts::replace_once(&install.root) {
        tracing::warn!(%error, "启动脚本替换失败，下次启动时重试");
        return;
    }
    if let Some(frame) = &status.1 {
        let _ = frame.send(());
    }
}
