//! J6a: process-level startup. One launcher per data folder, a log file in the release layout
//! (the Windows release build has no console), and fatal errors shown in a dialog there.
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};

const LOCK_FILE: &str = "launcher.lock";
const LOG_DIR: &str = "logs";
pub(crate) const LOG_FILE: &str = "launcher.log";
const PREVIOUS_LOG_FILE: &str = "launcher.1.log";

/// Holds the data folder's lock for the life of the process; the OS releases it on exit or crash.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// Another launcher already runs on this data folder.
#[derive(Debug)]
pub struct AlreadyRunning {
    pub data: PathBuf,
}

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RDI启动器已经在运行（数据目录{}）", self.data.display())
    }
}

impl std::error::Error for AlreadyRunning {}

/// Locks `<data>/launcher.lock`. Two launchers on one data folder would both write `data.db`,
/// `config.toml` and, from J6c on, the launcher's own files.
pub fn lock_instance(data: &Path) -> Result<InstanceLock> {
    std::fs::create_dir_all(data).with_context(|| format!("创建数据目录失败: {}", data.display()))?;
    let path = data.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("打开启动器锁文件失败: {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(InstanceLock { _file: file }),
        Err(TryLockError::WouldBlock) => Err(AlreadyRunning { data: data.to_path_buf() }.into()),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("锁定启动器锁文件失败: {}", path.display()))
        }
    }
}

/// The console in dev builds; `<data>/logs/launcher.log` in the release layout, keeping the
/// previous run's log as `launcher.1.log`. Call after [`lock_instance`], so a second launcher
/// never rotates the first one's log.
pub fn init_logging(filter: &str, data: &Path) -> Result<()> {
    let builder = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_target(false);
    if !cfg!(feature = "release-layout") {
        builder.init();
        return Ok(());
    }
    let (file, rotation) = open_log(&data.join(LOG_DIR))?;
    builder.with_ansi(false).with_writer(std::sync::Mutex::new(file)).init();
    if let Err(error) = rotation {
        tracing::warn!(error = %format!("{error:#}"), "Previous launcher log was not kept");
    }
    #[cfg(windows)]
    if let Err(error) = redirect_stderr(&data.join(LOG_DIR)) {
        tracing::warn!(error = %format!("{error:#}"), "Launcher stderr is not kept");
    }
    install_panic_log();
    Ok(())
}

/// The log folder the crash dialog reads: only the release layout logs to files.
pub fn log_dir(data: &Path) -> Option<PathBuf> {
    cfg!(feature = "release-layout").then(|| data.join(LOG_DIR))
}

/// The Windows release build has no console: Rust's own messages (a stack overflow, the panic
/// location) go to `logs/launcher-stderr.log` for the crash dialog (`crash_watch`).
#[cfg(windows)]
fn redirect_stderr(dir: &Path) -> Result<()> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};
    let path = dir.join(crate::crash_watch::STDERR_FILE);
    let file = File::create(&path).with_context(|| format!("创建错误输出文件失败: {}", path.display()))?;
    // Never closed: it stays the process's stderr until exit.
    let handle = file.into_raw_handle();
    // SAFETY: `handle` is an open file handle owned by nobody else from here on.
    if unsafe { SetStdHandle(STD_ERROR_HANDLE, handle as _) } == 0 {
        return Err(std::io::Error::last_os_error()).context("设置错误输出失败");
    }
    Ok(())
}

/// Opens a fresh log file. A failed rotation is returned for logging, not raised: the old log
/// is then overwritten.
fn open_log(dir: &Path) -> Result<(File, Result<()>)> {
    std::fs::create_dir_all(dir).with_context(|| format!("创建日志目录失败: {}", dir.display()))?;
    let path = dir.join(LOG_FILE);
    let rotation = if path.exists() {
        std::fs::rename(&path, dir.join(PREVIOUS_LOG_FILE)).context("保留上次的启动器日志失败")
    } else {
        Ok(())
    };
    let file = File::create(&path).with_context(|| format!("创建启动器日志失败: {}", path.display()))?;
    Ok((file, rotation))
}

/// The release build aborts on panic with no console, so the message goes to the log first.
fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(panic = %info, "Launcher panicked");
        default(info);
    }));
}

/// Reports an error that ends the launcher: the log, stderr in dev builds, and the crash dialog
/// (`crash_watch`, on in the release layout, which has no console on Windows). Returns whether
/// the dialog was shown, so the crash watcher does not show a second one.
pub fn report_fatal(error: &anyhow::Error) -> bool {
    if let Some(running) = error.downcast_ref::<AlreadyRunning>() {
        tracing::warn!(data = %running.data.display(), "Another launcher runs on this data folder");
        if cfg!(feature = "release-layout") {
            show_dialog(rfd::MessageLevel::Info, "RDI启动器已经在运行了。");
        } else {
            eprintln!("{running}");
        }
        return false;
    }
    tracing::error!(error = %format!("{error:#}"), "Launcher failed");
    if !cfg!(feature = "release-layout") {
        eprintln!("Error: {error:?}");
    }
    if crate::crash_watch::enabled() {
        crate::crash_watch::show(&crate::crash_watch::fatal_message(error));
        return true;
    }
    false
}

fn show_dialog(level: rfd::MessageLevel, text: &str) {
    rfd::MessageDialog::new()
        .set_level(level)
        .set_title("RDI启动器")
        .set_description(text)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_on_one_data_folder_is_refused_until_the_first_is_dropped() {
        let dir = crate::test_dir::TestDir::new("startup-lock");
        let first = lock_instance(&dir).unwrap();
        let second = lock_instance(&dir).unwrap_err();
        assert!(second.downcast_ref::<AlreadyRunning>().is_some(), "{second:#}");
        drop(first);
        lock_instance(&dir).unwrap();
    }

    #[test]
    fn other_data_folders_are_independent() {
        let a = crate::test_dir::TestDir::new("startup-lock-a");
        let b = crate::test_dir::TestDir::new("startup-lock-b");
        let _a = lock_instance(&a).unwrap();
        let _b = lock_instance(&b).unwrap();
    }

    #[test]
    fn log_keeps_one_previous_run() {
        let dir = crate::test_dir::TestDir::new("startup-log");
        let logs = dir.join(LOG_DIR);
        for run in ["first", "second", "third"] {
            let (mut file, rotation) = open_log(&logs).unwrap();
            rotation.unwrap();
            std::io::Write::write_all(&mut file, run.as_bytes()).unwrap();
        }
        assert_eq!(std::fs::read_to_string(logs.join(LOG_FILE)).unwrap(), "third");
        assert_eq!(std::fs::read_to_string(logs.join(PREVIOUS_LOG_FILE)).unwrap(), "second");
    }
}
