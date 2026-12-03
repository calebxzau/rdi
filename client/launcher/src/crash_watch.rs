//! 2026-11-28 (owner): the launcher must never close silently on an error. A crash such as a
//! stack overflow ends the process before any of its own code can run, so a small watcher (this
//! exe started with [`WATCH_ARG`]) waits for the launcher to end. The launcher tells it through a
//! pipe when it ends normally or has already shown its own error dialog; any other end is a crash,
//! and the watcher shows an OS dialog with what it knows (the exit code on Windows, the end of the
//! log) and asks the player to post a screenshot in the group.
//!
//! On in the release layout; dev builds turn it on with `RDI_CRASH_DIALOG=1`. Dev builds also take
//! `RDI_CRASH_TEST=panic|overflow|error` to try it.
use anyhow::{Context, Result};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, ExitCode, Stdio};
use std::sync::Mutex;

pub const WATCH_ARG: &str = "--crash-watch";
const SWITCH: &str = "RDI_CRASH_DIALOG";
pub const TITLE: &str = "RDI启动器出错了";
const HINT: &str = "RDI启动器出错了，已经关闭。\n请截图这个窗口，发到群里报告这个错误。";
/// What the launcher writes before it exits.
const NORMAL: &str = "ok";
const REPORTED: &str = "reported";
/// Log lines in the dialog: the last few, plus the last errors before them.
const LAST_LINES: usize = 12;
const ERROR_LINES: usize = 3;
const MAX_LINE_CHARS: usize = 200;
const TAIL_BYTES: u64 = 64 * 1024;
/// The release layout's stderr file (`startup::init_logging`): Rust prints a stack overflow and
/// the panic location there, which the log never sees.
pub const STDERR_FILE: &str = "launcher-stderr.log";

/// How the launcher ends.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum End {
    Normal,
    /// The launcher showed its own error dialog (`startup::report_fatal`).
    Reported,
}

static WATCHER: Mutex<Option<ChildStdin>> = Mutex::new(None);

/// The crash dialog is on: always in the release layout, with `RDI_CRASH_DIALOG=1` in dev builds.
pub fn enabled() -> bool {
    cfg!(feature = "release-layout") || std::env::var(SWITCH).is_ok_and(|v| v == "1")
}

/// Starts the watcher for this launcher. `logs` is the log folder (release layout only).
pub fn start(logs: Option<&Path>) {
    if !enabled() {
        return;
    }
    match spawn(logs) {
        Ok(stdin) => match WATCHER.lock() {
            Ok(mut watcher) => *watcher = Some(stdin),
            Err(error) => tracing::error!(%error, "崩溃提示进程状态不可用"),
        },
        Err(error) => tracing::error!(error = %format!("{error:#}"), "崩溃提示进程未能启动；崩溃时不会弹出提示"),
    }
}

fn spawn(logs: Option<&Path>) -> Result<ChildStdin> {
    let exe = std::env::current_exe().context("找不到启动器程序路径")?;
    let mut command = Command::new(exe);
    command
        .arg(WATCH_ARG)
        .arg(std::process::id().to_string())
        .arg(logs.map(Path::as_os_str).unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // Not waited for: the watcher outlives this process by design.
    let mut child = command.spawn().context("启动崩溃提示进程失败")?;
    child.stdin.take().context("崩溃提示进程没有输入管道")
}

/// Tells the watcher how the launcher ends; right before the process exits.
pub fn finish(end: End) {
    let Ok(mut watcher) = WATCHER.lock() else { return };
    let Some(mut stdin) = watcher.take() else { return };
    let word = match end {
        End::Normal => NORMAL,
        End::Reported => REPORTED,
    };
    if let Err(error) = writeln!(stdin, "{word}").and_then(|()| stdin.flush()) {
        tracing::warn!(%error, "无法通知崩溃提示进程");
    }
}

/// Dev builds: `RDI_CRASH_TEST` ends the launcher the asked way, to try the dialog.
#[cfg(not(feature = "release-layout"))]
pub fn self_test() -> Result<()> {
    #[allow(unconditional_recursion)]
    fn overflow(depth: u64) -> u64 {
        let frame = std::hint::black_box([depth; 512]);
        overflow(depth + 1) + frame[0]
    }
    match std::env::var("RDI_CRASH_TEST").as_deref() {
        Ok("panic") => panic!("RDI_CRASH_TEST=panic"),
        Ok("overflow") => {
            overflow(0);
            Ok(())
        }
        Ok("error") => anyhow::bail!("RDI_CRASH_TEST=error"),
        _ => Ok(()),
    }
}

/// The watcher: `<launcher pid> <log folder or empty>`. Waits for the launcher to end and shows
/// the crash dialog unless it ended normally or reported its error itself.
pub fn watch(args: &[String]) -> ExitCode {
    let pid = args.first().and_then(|p| p.parse::<u32>().ok());
    let logs = args.get(1).filter(|p| !p.is_empty()).map(PathBuf::from);
    #[cfg(windows)]
    let process = pid.and_then(windows::Process::open);
    #[cfg(not(windows))]
    let _ = pid;
    let mut said = String::new();
    // Returns at end of file: the launcher closed the pipe by exiting.
    let _ = std::io::stdin().read_to_string(&mut said);
    if ended_well(&said) {
        return ExitCode::SUCCESS;
    }
    // Unix cannot read another process's exit code: every unannounced end counts as a crash.
    #[cfg(windows)]
    let code = process.as_ref().and_then(|p| p.exit_code(std::time::Duration::from_secs(5)));
    #[cfg(not(windows))]
    let code: Option<u32> = None;
    if code.is_some_and(|code| !crash_code(code)) {
        return ExitCode::SUCCESS;
    }
    let log = logs.as_deref().map(|dir| tail(&dir.join(crate::startup::LOG_FILE))).unwrap_or_default();
    let stderr = logs.as_deref().map(|dir| tail(&dir.join(STDERR_FILE))).unwrap_or_default();
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    show(&message(&describe(code), &now, &log, &stderr));
    ExitCode::SUCCESS
}

/// The launcher said it ended normally or reported the error itself.
fn ended_well(said: &str) -> bool {
    matches!(said.lines().map(str::trim).filter(|l| !l.is_empty()).last(), Some(NORMAL | REPORTED))
}

/// A Windows exit code that means a crash: an NTSTATUS error (stack overflow, access violation,
/// the fail-fast abort a release-build panic ends in) or a dev-build panic (101). Ctrl+C and
/// 结束任务 are not crashes.
fn crash_code(code: u32) -> bool {
    const CONTROL_C_EXIT: u32 = 0xC000_013A;
    code == 101 || (code & 0xC000_0000 == 0xC000_0000 && code != CONTROL_C_EXIT)
}

fn describe(code: Option<u32>) -> String {
    match code {
        Some(0xC000_00FD) => "栈溢出（0xC00000FD）".into(),
        Some(0xC000_0005) => "内存访问冲突（0xC0000005）".into(),
        Some(0xC000_0409) => "程序中止（0xC0000409）".into(),
        Some(0xC000_001D) => "非法指令（0xC000001D）".into(),
        Some(0xC000_0017) => "内存不足（0xC0000017）".into(),
        Some(101) => "程序panic（101）".into(),
        Some(code) => format!("异常退出（0x{code:08X}）"),
        None => "启动器意外关闭".into(),
    }
}

/// The end of a text file as lines; empty when it cannot be read.
fn tail(path: &Path) -> Vec<String> {
    let read = || -> std::io::Result<String> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let start = len.saturating_sub(TAIL_BYTES);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        // A cut first line is dropped.
        Ok(if start > 0 { text.split_once('\n').map(|(_, rest)| rest.to_owned()).unwrap_or_default() } else { text })
    };
    match read() {
        Ok(text) => text.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}

/// `2026-11-28T00:12:03.123456Z  INFO …` → `00:12:03 INFO …`, cut to a readable length.
fn compact(line: &str) -> String {
    let line = line.trim();
    let line = match line.split_once(char::is_whitespace) {
        Some((stamp, rest)) if stamp.len() >= 19 && stamp.as_bytes()[10] == b'T' && stamp.ends_with('Z') => {
            format!("{} {}", &stamp[11..19], rest.trim_start())
        }
        _ => line.to_owned(),
    };
    if line.chars().count() > MAX_LINE_CHARS {
        format!("{}…", line.chars().take(MAX_LINE_CHARS).collect::<String>())
    } else {
        line
    }
}

/// The lines for the dialog: the last errors before the last lines, then the last lines.
fn log_excerpt(lines: &[String]) -> Vec<String> {
    let last_start = lines.len().saturating_sub(LAST_LINES);
    let mut errors: Vec<&String> =
        lines[..last_start].iter().filter(|l| l.contains(" ERROR ") || l.contains("panicked")).collect();
    errors = errors.split_off(errors.len().saturating_sub(ERROR_LINES));
    let mut out: Vec<String> = errors.into_iter().map(|l| compact(l)).collect();
    if !out.is_empty() {
        out.push("…".into());
    }
    out.extend(lines[last_start..].iter().map(|l| compact(l)));
    out
}

fn message(error: &str, now: &str, log: &[String], stderr: &[String]) -> String {
    let mut text = format!("{HINT}\n\n错误：{error}\n版本：{}　时间：{now}", env!("RDI_APP_VERSION"));
    let stderr: Vec<String> = stderr.iter().rev().take(5).rev().map(|l| compact(l)).collect();
    if !stderr.is_empty() {
        text.push_str("\n\n错误输出：\n");
        text.push_str(&stderr.join("\n"));
    }
    if !log.is_empty() {
        text.push_str("\n\n最后的日志：\n");
        text.push_str(&log_excerpt(log).join("\n"));
    }
    text
}

/// The text of the launcher's own error dialog (`startup::report_fatal`).
pub fn fatal_message(error: &anyhow::Error) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string();
    message(&format!("{error:#}"), &now, &[], &[])
}

/// The OS error dialog with a single close button.
pub fn show(text: &str) {
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(TITLE)
        .set_description(text)
        .set_buttons(rfd::MessageButtons::OkCustom("关闭".into()))
        .show();
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    /// The launcher's process, opened while it still runs so its exit code can be read later.
    pub struct Process(HANDLE);

    impl Process {
        pub fn open(pid: u32) -> Option<Self> {
            // SAFETY: plain Win32 call; a null handle means failure.
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            (!handle.is_null()).then_some(Self(handle))
        }

        /// Waits up to `wait` for the process to end and returns its exit code.
        pub fn exit_code(&self, wait: Duration) -> Option<u32> {
            let millis = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
            // SAFETY: the handle is open for the life of `self`.
            if unsafe { WaitForSingleObject(self.0, millis) } != WAIT_OBJECT_0 {
                return None;
            }
            let mut code = 0u32;
            // SAFETY: as above; `code` is a valid out pointer.
            (unsafe { GetExitCodeProcess(self.0, &mut code) } != 0).then_some(code)
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            // SAFETY: the handle came from OpenProcess and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unannounced_end_is_a_crash() {
        assert!(ended_well("ok\n"));
        assert!(ended_well("reported\n"));
        assert!(!ended_well(""), "the pipe closed without a word");
        assert!(!ended_well("garbage"));
    }

    #[test]
    fn crash_codes() {
        assert!(crash_code(0xC000_00FD), "stack overflow");
        assert!(crash_code(0xC000_0409), "fail-fast abort of a release panic");
        assert!(crash_code(0xC000_0005), "access violation");
        assert!(crash_code(101), "dev panic");
        assert!(!crash_code(0), "clean exit");
        assert!(!crash_code(1), "结束任务 or an error the launcher reported");
        assert!(!crash_code(0xC000_013A), "Ctrl+C");
        assert_eq!(describe(Some(0xC000_00FD)), "栈溢出（0xC00000FD）");
        assert_eq!(describe(Some(0xC000_0142)), "异常退出（0xC0000142）");
        assert_eq!(describe(None), "启动器意外关闭");
    }

    #[test]
    fn log_lines_are_shortened() {
        assert_eq!(
            compact("2026-11-27T16:08:44.397993Z  INFO Startup stage stage=\"app-created\""),
            "16:08:44 INFO Startup stage stage=\"app-created\""
        );
        assert_eq!(compact("thread 'main' has overflowed its stack"), "thread 'main' has overflowed its stack");
        let long = "x".repeat(MAX_LINE_CHARS + 10);
        assert_eq!(compact(&long).chars().count(), MAX_LINE_CHARS + 1);
    }

    #[test]
    fn the_excerpt_keeps_earlier_errors_and_the_last_lines() {
        let mut lines: Vec<String> = (0..30).map(|i| format!("2026-11-27T16:00:{i:02}.0Z  INFO line {i}")).collect();
        lines[3] = "2026-11-27T16:00:03.0Z ERROR 玻璃绘制失败".into();
        let excerpt = log_excerpt(&lines);
        assert_eq!(excerpt[0], "16:00:03 ERROR 玻璃绘制失败");
        assert_eq!(excerpt[1], "…");
        assert_eq!(excerpt.len(), 2 + LAST_LINES);
        assert_eq!(excerpt.last().unwrap(), "16:00:29 INFO line 29");
        // Short logs show every line.
        assert_eq!(log_excerpt(&lines[..5]).len(), 5);
    }

    #[test]
    fn the_message_asks_for_a_screenshot_and_shows_what_is_known() {
        let text = message("栈溢出（0xC00000FD）", "2026-11-28 00:12:03", &["2026-11-27T16:00:01.0Z  INFO a".into()], &[
            "thread 'main' has overflowed its stack".into(),
        ]);
        assert!(text.starts_with(HINT), "{text}");
        assert!(text.contains("请截图这个窗口，发到群里"));
        assert!(text.contains("错误：栈溢出（0xC00000FD）"));
        assert!(text.contains(env!("RDI_APP_VERSION")));
        assert!(text.contains("错误输出：\nthread 'main' has overflowed its stack"));
        assert!(text.contains("最后的日志：\n16:00:01 INFO a"));
        let bare = message("启动器意外关闭", "now", &[], &[]);
        assert!(!bare.contains("最后的日志") && !bare.contains("错误输出"));
    }

    #[test]
    fn the_tail_drops_a_cut_first_line() {
        let dir = crate::test_dir::TestDir::new("crash-tail");
        let path = dir.join("launcher.log");
        let line = format!("{}\n", "y".repeat(100));
        std::fs::write(&path, format!("first\n{}", line.repeat((TAIL_BYTES as usize / 101) + 10))).unwrap();
        let lines = tail(&path);
        assert!(lines.iter().all(|l| l.len() == 100), "only whole lines");
        assert!(tail(&dir.join("missing.log")).is_empty());
    }
}
