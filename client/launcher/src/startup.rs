//! J6a: process-level startup. One launcher per data folder, a log file in the release layout
//! (the Windows release build has no console), and fatal errors shown in a dialog there.
use anyhow::{Context, Result};
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const LOCK_FILE: &str = "launcher.lock";
/// Written by a launcher that began closing (`closing`): one started meanwhile waits for its lock.
const CLOSING_FILE: &str = "launcher.closing";
/// A closing launcher keeps the lock while games end, background work stops (up to 3s) and its
/// async runtime shuts down (up to 2s); a launcher started meanwhile waits this long for it.
const CLOSING_WAIT: Duration = Duration::from_secs(8);
/// A mark this old is left by a launcher that died while closing, not one closing now.
const CLOSING_STALE: Duration = Duration::from_secs(30);
const LOG_DIR: &str = "logs";
pub(crate) const LOG_FILE: &str = "launcher.log";
const PREVIOUS_LOG_FILE: &str = "launcher.1.log";

/// Holds the data folder's lock for the life of the process; the OS releases it on exit or crash.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
    /// How long this launcher waited for a closing one to let go; zero when the lock was free.
    pub waited: Duration,
    /// The previous launcher's closing mark could not be removed; logged once logging runs.
    pub mark_left: Option<std::io::Error>,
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
/// `config.toml` and, from J6c on, the launcher's own files. While the holder says it is closing
/// (`mark_closing`), this waits for it instead of reporting that the launcher already runs.
pub fn lock_instance(data: &Path) -> Result<InstanceLock> {
    lock_instance_waiting(data, CLOSING_WAIT, CLOSING_STALE)
}

/// Tells launchers started from now on that this one is closing; see `lock_instance`. Whoever
/// takes the lock next removes the mark.
pub fn mark_closing(data: &Path) -> Result<()> {
    let path = data.join(CLOSING_FILE);
    File::create(&path).with_context(|| format!("写入启动器关闭标记失败: {}", path.display()))?;
    Ok(())
}

fn closing_now(data: &Path, stale: Duration) -> bool {
    let Ok(modified) = std::fs::metadata(data.join(CLOSING_FILE)).and_then(|m| m.modified()) else {
        return false;
    };
    // A mark from the future (clock change) counts as fresh; waiting ends after `CLOSING_WAIT` anyway.
    SystemTime::now().duration_since(modified).map_or(true, |age| age < stale)
}

fn lock_instance_waiting(data: &Path, wait: Duration, stale: Duration) -> Result<InstanceLock> {
    std::fs::create_dir_all(data).with_context(|| format!("创建数据目录失败: {}", data.display()))?;
    let path = data.join(LOCK_FILE);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("打开启动器锁文件失败: {}", path.display()))?;
    let started = Instant::now();
    let mut waited = false;
    loop {
        match file.try_lock() {
            Ok(()) => {
                let mark_left = match std::fs::remove_file(data.join(CLOSING_FILE)) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => Some(error),
                    _ => None,
                };
                let waited = if waited { started.elapsed() } else { Duration::ZERO };
                return Ok(InstanceLock { _file: file, waited, mark_left });
            }
            Err(TryLockError::WouldBlock) if started.elapsed() < wait && closing_now(data, stale) => {
                waited = true;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(TryLockError::WouldBlock) => return Err(AlreadyRunning { data: data.to_path_buf() }.into()),
            Err(TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("锁定启动器锁文件失败: {}", path.display()));
            }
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
        assert_eq!(first.waited, Duration::ZERO, "a free lock is not waited for");
        let second = lock_instance(&dir).unwrap_err();
        assert!(second.downcast_ref::<AlreadyRunning>().is_some(), "{second:#}");
        drop(first);
        lock_instance(&dir).unwrap();
    }

    #[test]
    fn a_launcher_started_while_another_closes_waits_for_it() {
        let dir = crate::test_dir::TestDir::new("startup-lock-closing");
        let first = lock_instance(&dir).unwrap();
        mark_closing(&dir).unwrap();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(first);
        });
        let second = lock_instance_waiting(&dir, Duration::from_secs(10), CLOSING_STALE).unwrap();
        closer.join().unwrap();
        assert!(second.waited >= Duration::from_millis(200), "{:?}", second.waited);
        assert!(second.mark_left.is_none());
        assert!(!dir.join(CLOSING_FILE).exists(), "the next launcher removes the mark");
    }

    #[test]
    fn a_launcher_that_stays_closing_too_long_counts_as_running() {
        let dir = crate::test_dir::TestDir::new("startup-lock-closing-long");
        let _first = lock_instance(&dir).unwrap();
        mark_closing(&dir).unwrap();
        let started = Instant::now();
        let error = lock_instance_waiting(&dir, Duration::from_millis(300), CLOSING_STALE).unwrap_err();
        assert!(error.downcast_ref::<AlreadyRunning>().is_some(), "{error:#}");
        assert!(started.elapsed() >= Duration::from_millis(300));
    }

    #[test]
    fn an_old_closing_mark_does_not_delay_the_running_answer() {
        let dir = crate::test_dir::TestDir::new("startup-lock-closing-stale");
        let _first = lock_instance(&dir).unwrap();
        mark_closing(&dir).unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        File::options().write(true).open(dir.join(CLOSING_FILE)).unwrap().set_modified(old).unwrap();
        let started = Instant::now();
        let error = lock_instance_waiting(&dir, Duration::from_secs(10), CLOSING_STALE).unwrap_err();
        assert!(error.downcast_ref::<AlreadyRunning>().is_some(), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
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
