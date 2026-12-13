//! J6c: the launcher updates itself from `/update2` (J6-PLAN.md section 6). Only the release
//! layout on Windows x64 updates; dev builds never touch their own files.
//!
//! - Before the UI: [`at_start`] counts starts of a new launcher (rollback after 3 failed ones),
//!   finishes files that waited for a restart, and removes old runtime files.
//! - Then [`start`] checks on its own thread, so a release that breaks the UI can still be
//!   replaced: manifest → plan → download and decode into `runtime/.staging` → self-check of a
//!   new launcher → apply. Any failure leaves the install as it was and the launcher runs on.
//! - Once the window showed: [`pending::confirm`].
mod apply;
mod fetch;
mod local;
pub mod pending;
mod plan;
mod stage;
#[cfg(test)]
mod tests;

pub use local::Install;

use anyhow::{Context, Result, ensure};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The platform this build asks the master for; Unix self-update turns on in N3c.
pub const PLATFORM: Option<rdi_update_format::Platform> =
    if cfg!(all(windows, target_arch = "x86_64")) { Some(rdi_update_format::Platform::WindowsX64) } else { None };
/// The argument a staged launcher is started with before it replaces the running one.
pub const SELF_CHECK_ARG: &str = "--self-check";
/// After [`SELF_CHECK_ARG`]: the running launcher is in 兼容模式显示, so the check creates no GPU device.
pub const SELF_CHECK_SOFTWARE: &str = "--software";
const SELF_CHECK_TIMEOUT: Duration = Duration::from_secs(60);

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
    /// Installed. `restart`: some files (the launcher, the catalog) take effect from the next start.
    Updated { version: String, restart: bool },
    Failed(String),
}

#[derive(Clone, Default)]
pub struct Status(Arc<Mutex<State>>);

impl Status {
    pub fn get(&self) -> State {
        self.0.lock().unwrap().clone()
    }

    fn set(&self, state: State) {
        *self.0.lock().unwrap() = state;
    }

    /// For builds that never update (dev builds, other platforms): settled from the start.
    pub fn disabled() -> Self {
        Self(Arc::new(Mutex::new(State::UpToDate)))
    }

    /// The check has ended, one way or another.
    pub fn settled(&self) -> bool {
        matches!(self.get(), State::UpToDate | State::Updated { .. } | State::Failed(_))
    }
}

/// Before the UI. `Some(launcher)`: the old launcher is back in place; the caller releases the
/// instance lock, starts it (see [`relaunch`]) and exits.
pub fn at_start(install: &Install) -> Option<std::path::PathBuf> {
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
pub fn relaunch(launcher: &std::path::Path) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = launcher.parent().unwrap_or(launcher);
    if let Err(error) = std::process::Command::new(launcher).args(&args).current_dir(dir).spawn() {
        tracing::error!(error = %error, launcher = %launcher.display(), "启动新的启动器进程失败");
    }
}

/// Checks and installs on its own thread; the returned status is for the UI. `software`: this
/// launcher runs in 兼容模式显示, and so will the staged one.
pub fn start(install: Install, endpoint: crate::route::Endpoint, http: reqwest::Client, software: bool) -> Status {
    let Some(platform) = PLATFORM else { return Status::disabled() };
    let status = Status::default();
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
    install_latest(install, platform, &server, status, &|exe| self_check(exe, software)).await
}

/// `self_check` runs a staged launcher; tests pass their own.
async fn install_latest(
    install: &Install,
    platform: &str,
    server: &fetch::Server,
    status: &Status,
    self_check: &dyn Fn(&std::path::Path) -> Result<()>,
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
    if let Some(step) = plan.steps.iter().find(|s| s.file.path == "start.exe" && s.source != plan::Source::Keep)
        && let Err(error) = self_check(&plan::staged_path(install, &step.file))
    {
        // Remembered, so the next starts do not download and check this release again.
        if let Err(skip_error) = pending::skip(install, &version, &format!("{error:#}")) {
            tracing::error!(error = %format!("{skip_error:#}"), "记录自检失败的版本失败");
        }
        return Err(error.context("新版启动器自检没有通过，未安装"));
    }
    apply::mark_ready(install, &plan.manifest)?;
    let applied = apply::apply(install, &plan.manifest)?;
    tracing::info!(version = %version, complete = applied.complete, waiting = ?applied.waiting, restart = applied.restart_needed, "启动器更新已安装");
    status.set(State::Updated { version, restart: applied.restart_needed || !applied.complete });
    Ok(())
}

/// Starts the staged launcher with [`SELF_CHECK_ARG`]: it creates the GPU device without a
/// window and exits 0. Anything else, or no answer within a minute, keeps the old launcher.
fn self_check(exe: &std::path::Path, software: bool) -> Result<()> {
    let mut child = std::process::Command::new(exe)
        .arg(SELF_CHECK_ARG)
        .args(software.then_some(SELF_CHECK_SOFTWARE))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("无法运行{}", exe.display()))?;
    let started = std::time::Instant::now();
    loop {
        if let Some(code) = child.try_wait()? {
            ensure!(code.success(), "自检退出码{code}");
            tracing::info!(elapsed_ms = started.elapsed().as_millis(), "新版启动器自检通过");
            return Ok(());
        }
        if started.elapsed() > SELF_CHECK_TIMEOUT {
            if let Err(error) = child.kill() {
                tracing::warn!(error = %error, "结束自检进程失败");
            }
            anyhow::bail!("自检超时");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
