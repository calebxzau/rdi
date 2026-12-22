//! Evidence for one test JVM. Only the launcher's own test child can be probed.
use super::exceptions::Recording;
use super::tester::Proc;
use crate::tasks::Context;
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

type Reports = BTreeMap<PathBuf, (Option<SystemTime>, u64)>;

fn reports(dir: &Path) -> Reports {
    let mut found = Reports::new();
    for folder in ["", "logs", "crash-reports"] {
        let root = dir.join(folder);
        if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !(folder == "crash-reports" && name.ends_with(".txt")
                || name.ends_with(".log")
                    && (name.starts_with("hs_err_pid") || folder == "logs" && (name.contains("error") || name.contains("failure"))))
            {
                continue;
            }
            if let Ok(meta) = path.symlink_metadata()
                && meta.is_file()
            {
                found.insert(path, (meta.modified().ok(), meta.len()));
            }
        }
    }
    found
}

pub(super) fn safe(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if ["accesstoken", "access_token", "authorization", "bearer ", "password", "sessionid"]
        .iter()
        .any(|key| lower.contains(key))
    {
        return "[Sensitive line omitted]".into();
    }
    line.chars().take(500).collect()
}

#[derive(Clone)]
pub(super) struct Monitor(Arc<Mutex<State>>);

#[derive(Default)]
pub(super) struct Observation {
    pub dialog: bool,
    pub stalled: bool,
    pub inconclusive: bool,
    pub actionable: bool,
    pub consulted: bool,
    pub jfr_inspected: bool,
}

#[derive(PartialEq, Eq)]
struct Window {
    display: String,
    dialog: bool,
}

struct State {
    dir: PathBuf,
    jcmd: PathBuf,
    side: &'static str,
    since: Instant,
    last: Instant,
    output: Option<Instant>,
    lines: VecDeque<String>,
    known: Reports,
    files: Vec<String>,
    fatal: Option<String>,
    latest_error: Option<String>,
    next: Instant,
    windows: Vec<Window>,
    cpu: Option<u64>,
    system: Option<sysinfo::System>,
    warning: bool,
    ended: Option<Instant>,
    next_dump: Option<Instant>,
    sample: Option<Sample>,
    pending: bool,
    summary: Option<String>,
    inspected: bool,
    sampled_actionable: bool,
    consulted: bool,
    jfr_inspected: bool,
    pid: Option<u32>,
    recording: Option<Arc<Recording>>,
}

impl Monitor {
    pub fn new(dir: &Path, java: &str, side: &'static str) -> Self {
        let now = Instant::now();
        Self(Arc::new(Mutex::new(State {
            dir: dir.to_owned(),
            jcmd: Path::new(java).with_file_name(if cfg!(windows) { "jcmd.exe" } else { "jcmd" }),
            side,
            since: now,
            last: now,
            output: None,
            lines: VecDeque::new(),
            known: reports(dir),
            files: Vec::new(),
            fatal: None,
            latest_error: None,
            next: now,
            windows: Vec::new(),
            cpu: None,
            system: sysinfo::System::new().ok(),
            warning: false,
            ended: None,
            next_dump: None,
            sample: None,
            pending: false,
            summary: None,
            inspected: false,
            sampled_actionable: false,
            consulted: false,
            jfr_inspected: false,
            pid: None,
            recording: None,
        })))
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn line(&self, line: &str) {
        let mut s = self.lock();
        if let Some(recording) = &s.recording {
            recording.line(line);
        }
        let now = Instant::now();
        s.output = Some(now);
        let text = safe(line);
        // Ignore repeated messages even when the logging prefix includes a timestamp.
        let key = |v: &String| v.split_once("]: ").map(|(_, m)| m).unwrap_or(v).to_owned();
        if !s.lines.iter().rev().take(8).any(|l| key(l) == key(&text)) {
            s.last = now;
        }
        if s.lines.len() == 100 {
            s.lines.pop_front();
        }
        if text.contains("ERROR") || text.contains("Exception") || text.contains("Caused by:") {
            s.latest_error = Some(text.clone());
        }
        if text.contains("DLC early runtime dependency is missing:") {
            s.fatal = Some(text.clone());
        }
        s.lines.push_back(text);
    }
    pub fn finish(&self) {
        let mut state = self.lock();
        if state.ended.is_none() {
            state.ended = Some(Instant::now());
            // A live inspection may precede the logs written during failure and shutdown.
            state.consulted = false;
        }
        state.system = None;
    }
    pub fn stage(&self) {
        let mut s = self.lock();
        s.since = Instant::now();
        s.last = s.since;
        s.warning = false;
        s.windows.clear();
        s.sample = None;
        s.summary = None;
        s.next_dump = None;
        s.inspected = false;
        s.sampled_actionable = false;
        s.consulted = false;
        s.jfr_inspected = false;
    }

    pub fn observation(&self) -> Observation {
        let s = self.lock();
        let dialog = s.windows.iter().any(|w| w.dialog) || s.sample.as_ref().is_some_and(|sample| sample.dialog);
        let actionable = dialog || s.fatal.is_some() || !s.files.is_empty() || s.sampled_actionable
            || s.sample.as_ref().is_some_and(|sample| sample.deadlock);
        let now = s.ended.unwrap_or_else(Instant::now);
        let stalled = s.warning && now.duration_since(s.last) >= Duration::from_secs(60);
        Observation {
            dialog: s.ended.is_none() && dialog,
            stalled: s.ended.is_none() && stalled,
            inconclusive: stalled && s.inspected && !actionable,
            actionable,
            consulted: s.consulted,
            jfr_inspected: s.jfr_inspected,
        }
    }

    #[cfg(test)]
    pub(super) fn simulate_stall(&self) {
        let mut s = self.lock();
        s.warning = true;
        s.last -= Duration::from_secs(70);
        s.summary = Some("Captured a JVM thread sample.".into());
    }

    pub fn failure_evidence(&self) -> Option<String> {
        let s = self.lock();
        s.lines.iter().rev().chain(&s.latest_error).find_map(|line| {
            if line.chars().count() >= 500 {
                return None;
            }
            let line = line.split_once("]: ").map_or(line.as_str(), |(_, msg)| msg).trim();
            line.contains("DLC early runtime dependency is missing:").then(|| line.to_owned())
        })
    }
    pub fn tick(&self, process: &Arc<Proc>, ctx: &Context) -> Option<String> {
        self.tick_join(process, ctx, || {})
    }

    pub fn tick_join(&self, process: &Arc<Proc>, ctx: &Context, publish: impl FnOnce()) -> Option<String> {
        let mut events = Vec::new();
        let mut s = self.lock();
        let now = Instant::now();
        if now < s.next && s.fatal.is_none() {
            drop(s);
            publish();
            return None;
        }
        s.next = now + Duration::from_secs(2);
        let side = s.side;
        let pid = process.pid();
        s.pid = Some(pid);
        let id = sysinfo::Pid::from_u32(pid);
        if let Some(system) = &mut s.system {
            system.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::Some(&[id]),
                true,
                sysinfo::ProcessRefreshKind::nothing().with_cpu(),
            );
            s.cpu = system.process(id).map(|p| p.accumulated_cpu_time());
        }
        let current = reports(&s.dir);
        for (path, stamp) in &current {
            if s.known.get(path) == Some(stamp) || stamp.1 == 0 {
                continue;
            }
            let name = path.display().to_string();
            if !s.files.contains(&name) && s.files.len() < 12 {
                s.files.push(name.clone());
                events.push(format!("The {side} wrote a diagnostic report at {name}."));
            }
            let mut data = Vec::new();
            if let Ok(file) = std::fs::File::open(path)
                && file.take(32768).read_to_end(&mut data).is_ok()
            {
                let report = String::from_utf8_lossy(&data);
                if let Some(reason) = report.lines().find(|l| {
                    l.contains("DLC early runtime dependency is missing:") || l.contains("Caused by:") || l.contains("Exception:")
                }) {
                    s.latest_error = Some(safe(reason));
                }
                if path.ends_with("dlc-bootstrap-error.log")
                    && (report.contains("Game startup has been stopped") || report.contains("DLC early runtime dependency is missing:"))
                {
                    let reason = report
                        .lines()
                        .find(|l| l.contains("DLC early runtime dependency is missing:") || l.contains("Exception:"))
                        .map(safe)
                        .unwrap_or_else(|| "DLC Manager stopped startup".into());
                    s.fatal = Some(format!("{reason} See {name}."));
                }
            }
        }
        s.known = current;
        if let Some(reason) = &s.fatal {
            let reason = reason.clone();
            drop(s);
            publish();
            for event in events {
                ctx.event(event);
            }
            ctx.event(format!("The {side} could not start. {reason}"));
            return Some(reason);
        }
        let windows = windows(pid);
        let dialog = windows.iter().find(|w| w.dialog);
        if let Some(window) = dialog
            && !s.windows.contains(window)
        {
            events.push(format!("A possible input dialog was detected on the {side}. {}", window.display));
        }
        let stalled = dialog.is_some() || now.duration_since(s.last) >= Duration::from_secs(60);
        s.windows = windows;
        if stalled != s.warning {
            s.warning = stalled;
            s.sample = None;
            s.summary = None;
            s.inspected = false;
            s.sampled_actionable = false;
            s.consulted = false;
            s.jfr_inspected = false;
            s.next_dump = stalled.then_some(now);
            events.push(if stalled {
                format!("A possible stall was detected on the {side}. Sampling JVM threads.")
            } else {
                format!("The {side} is making progress again.")
            });
        }
        let next = if !s.pending && s.next_dump.is_some_and(|at| at <= now) {
            s.pending = true;
            s.next_dump = None;
            Some((s.jcmd.clone(), s.cpu, s.since, s.last))
        } else {
            None
        };
        drop(s);
        publish();
        for event in events {
            ctx.event(event);
        }
        if let Some((jcmd, cpu, since, last)) = next {
            let (monitor, process, ctx) = (self.clone(), process.clone(), ctx.clone());
            std::thread::spawn(move || {
                let sample = sample(&process, &jcmd, cpu);
                let mut s = monitor.lock();
                s.pending = false;
                if s.ended.is_some() || !s.warning || s.since != since || s.last != last {
                    return;
                }
                let summary = match sample {
                    Ok(next) => {
                        let summary = next.describe(s.sample.as_ref());
                        if s.sample.is_none() {
                            s.next_dump = Some(now + Duration::from_secs(15));
                        }
                        s.sample = Some(next);
                        summary
                    }
                    Err(error) => format!("Thread sampling unavailable. {error}"),
                };
                s.summary = Some(summary.clone());
                ctx.event(format!("The {side} diagnostic is ready. {summary}"));
            });
        }
        None
    }

    pub fn record_exceptions(&self, recording: Arc<Recording>) {
        self.lock().recording = Some(recording);
    }

    // Only explicit MCP diagnostics run external tools. Draft views hold the test lock.
    pub fn diagnose(&self, tail: usize, process: Option<&Arc<Proc>>, dump: bool) -> String {
        let (recording, since, sampled) = {
            let s = self.lock();
            (s.recording.clone(), s.since, s.summary.is_some())
        };
        let report = recording.map(|r| {
            r.report(process.map(Arc::as_ref)).unwrap_or_else(|error| format!("JFR exception diagnostics unavailable. {error:#}"))
        });
        let (details, actionable) = self.describe_with_sample(tail, process.filter(|_| dump));
        let mut s = self.lock();
        if s.since == since {
            s.consulted = true;
            s.jfr_inspected |= report.is_some();
            if s.warning && (sampled || actionable.is_some()) {
                s.inspected = true;
                s.sampled_actionable |= actionable.unwrap_or(false);
            }
        }
        match report {
            Some(report) => format!("{report}\n{details}"),
            None => details,
        }
    }

    pub fn describe(&self, tail: usize, process: Option<&Arc<Proc>>) -> String {
        self.describe_with_sample(tail, process).0
    }

    fn describe_with_sample(&self, tail: usize, process: Option<&Arc<Proc>>) -> (String, Option<bool>) {
        let s = self.lock();
        let now = s.ended.unwrap_or_else(Instant::now);
        let mut out = format!("The {} test process", s.side);
        if let Some(pid) = s.pid {
            out.push_str(&format!(" (PID {pid})"));
        }
        out.push_str(&format!(
            " spent {}s in this stage. Its last distinct output or stage change was {}s ago.",
            now.duration_since(s.since).as_secs(),
            now.duration_since(s.last).as_secs()
        ));
        if let Some(at) = s.output {
            out.push_str(&format!(" Last output {}s ago.", now.duration_since(at).as_secs()));
        }
        if let Some(cpu) = s.cpu {
            out.push_str(&format!(" CPU time {cpu} ms."));
        }
        if s.warning && s.ended.is_none()
            && (now.duration_since(s.last) >= Duration::from_secs(60) || s.windows.iter().any(|w| w.dialog))
        {
            out.push_str(" Possible stall.");
        }
        for line in s
            .windows
            .iter()
            .map(|w| &w.display)
            .chain(&s.files)
            .chain(&s.latest_error)
            .chain(&s.summary)
            .chain(&s.fatal)
        {
            out.push('\n');
            out.push_str(line);
        }
        let (jcmd, cpu) = (s.jcmd.clone(), s.cpu);
        if let Some(sample) = &s.sample {
            out.push_str(&sample.frames);
        }
        for line in s.lines.iter().skip(s.lines.len().saturating_sub(tail)) {
            out.push('\n');
            out.push_str(line);
        }
        drop(s);
        if let Some(p) = process {
            match sample(p, &jcmd, cpu) {
                Ok(sample) => {
                    out.push('\n');
                    out.push_str(&sample.describe(None));
                    out.push_str(&sample.frames);
                    return (out, Some(sample.deadlock || sample.dialog));
                }
                Err(e) => {
                    out.push_str(&format!("\nThread sampling unavailable. {e}"));
                    return (out, Some(false));
                }
            }
        }
        (out, None)
    }
}

struct Sample {
    frames: String,
    cpu: Option<u64>,
    deadlock: bool,
    dialog: bool,
}
impl Sample {
    fn describe(&self, first: Option<&Sample>) -> String {
        if self.deadlock {
            return "The JVM reported a Java deadlock.".into();
        }
        if self.dialog {
            return "A JVM thread is displaying a dialog.".into();
        }
        let Some(first) = first else {
            return "Captured a JVM thread sample.".into();
        };
        let frames = if self.frames.is_empty() {
            "No main thread was identified."
        } else if first.frames == self.frames {
            "The selected thread stacks have not changed."
        } else {
            "The selected thread stacks changed."
        };
        match self.cpu.zip(first.cpu) {
            Some((b, a)) => format!("{frames} The process used {} ms of CPU between samples.", b.saturating_sub(a)),
            None => frames.into(),
        }
    }
}
fn sample(proc: &Proc, jcmd: &Path, cpu: Option<u64>) -> anyhow::Result<Sample> {
    anyhow::ensure!(jcmd.is_absolute() && jcmd.is_file(), "This Java installation has no jcmd.");
    anyhow::ensure!(proc.alive(), "The test process has exited.");
    let mut command = std::process::Command::new(jcmd);
    command.arg(proc.pid().to_string()).args(["Thread.print", "-l"]);
    let bytes = run_tool(command, "jcmd", 5, 8 * 1024 * 1024)?;
    Ok(summarize(&String::from_utf8_lossy(&bytes), cpu))
}

pub(super) fn run_tool(mut command: std::process::Command, name: &str, seconds: u64, limit: u64) -> anyhow::Result<Vec<u8>> {
    use std::process::Stdio;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.take(limit).read_to_end(&mut buf).map(|_| buf)
    });
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            anyhow::ensure!(status.success(), "{name} exited with {status}.");
            break;
        }
        if started.elapsed() > Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("{name} timed out.")
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(reader.join().map_err(|_| anyhow::anyhow!("Could not read {name} output."))??)
}
fn summarize(text: &str, cpu: Option<u64>) -> Sample {
    // The JVM lists the actual lock owners after the regular dump, often outside
    // the render/main threads. Preserve the wait cycle and mod frames first.
    if let Some((_, section)) = text.split_once("Java-level deadlock:") {
        let mut frames = String::new();
        for line in section.lines().filter(|l| {
            l.starts_with('"')
                || l.contains("which is held by")
                || l.contains("waiting to lock monitor")
                || (l.trim_start().starts_with("at ") && !l.contains("java.base@"))
        }) {
            if frames.len() >= 10000 {
                break;
            }
            frames.push('\n');
            frames.push_str(&safe(line));
        }
        return Sample { frames, cpu, deadlock: true, dialog: false };
    }
    let mut frames = String::new();
    let mut left = 0;
    for line in text.lines() {
        if line.starts_with('"') {
            let name = line.split('"').nth(1).unwrap_or_default();
            left = if ["main", "Render thread", "Server thread", "Worker-ResourceReload", "Lightspeed-Reload", "modloading-worker", "Worker-Main"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                6
            } else {
                0
            };
            if left > 0 && frames.len() < 4000 {
                frames.push_str(&format!("\n{}:", safe(name)));
            }
        } else if left > 0 && line.trim_start().starts_with("at ") && frames.len() < 4000 {
            frames.push_str(&format!("\n  {}", safe(line.trim())));
            left -= 1;
        }
    }
    Sample {
        frames,
        cpu,
        deadlock: text.contains("Java-level deadlock:"),
        dialog: text.contains("JOptionPane.show") || text.contains("java.awt.Dialog.show"),
    }
}

#[cfg(not(windows))]
fn windows(_: u32) -> Vec<Window> {
    Vec::new()
}

#[cfg(windows)]
fn windows(pid: u32) -> Vec<Window> {
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM},
        UI::WindowsAndMessaging::*,
    };
    struct Search {
        pid: u32,
        found: Vec<Window>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        // EnumWindows calls synchronously, with the pointer supplied below.
        unsafe {
            let search = &mut *(data as *mut Search);
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, &mut owner);
            if owner == search.pid && IsWindowVisible(hwnd) != 0 && search.found.len() < 10 {
                let mut buf = [0u16; 256];
                let len = GetClassNameW(hwnd, buf.as_mut_ptr(), 256);
                let class = String::from_utf16_lossy(&buf[..len as usize]);
                let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
                let title = String::from_utf16_lossy(&buf[..len as usize]);
                let dialog = class == "#32770" || class.contains("Dialog");
                let kind = if dialog { "Dialog" } else { "Window" };
                search.found.push(Window { dialog, display: format!("{kind} {} ({class})", safe(&title)) });
            }
        }
        1
    }
    let mut search = Search { pid, found: Vec::new() };
    unsafe {
        EnumWindows(Some(visit), &mut search as *mut Search as LPARAM);
    }
    search.found
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_reports_and_noise_do_not_fail_a_living_client() {
        let root = crate::test_dir::TestDir::new("test-monitored-client");
        std::fs::create_dir_all(root.join("logs")).unwrap();
        let report = root.join("logs/dlc-bootstrap-error.log");
        std::fs::write(&report, "Game startup has been stopped").unwrap();
        let monitor = Monitor::new(&root, "java", "client");
        let process = Arc::new(Proc::new(crate::upload::tester_tests::sleeper(), false));
        let ctx = crate::tasks::Manager::default().test_context();
        monitor.line("[12:00:00 ERROR]: An optional mod is absent");
        monitor.lock().last -= Duration::from_secs(70);
        monitor.line("[12:01:10 ERROR]: An optional mod is absent");
        assert!(monitor.tick(&process, &ctx).is_none());
        assert!(monitor.describe(10, None).contains("Possible stall."));
        assert!(process.alive());
        monitor.line("Loading textures");
        monitor.lock().next = Instant::now();
        assert!(monitor.tick(&process, &ctx).is_none());
        assert!(!monitor.describe(1, None).contains("Possible stall."));
        std::fs::write(
            &report,
            "Game startup has been stopped.\nDLC early runtime dependency is missing: kotlin-stdlib.jar",
        )
        .unwrap();
        monitor.lock().next = Instant::now();
        let error = monitor.tick(&process, &ctx).unwrap();
        process.stop().unwrap();
        assert!(error.contains("kotlin-stdlib.jar") && error.contains("dlc-bootstrap-error.log"));
    }
    #[test]
    #[ignore = "requires a local JDK with jcmd in JAVA_HOME"]
    fn live_jvm_sample() {
        let root = crate::test_dir::TestDir::new("rdi-diagnose-jvm");
        let bin = PathBuf::from(std::env::var_os("JAVA_HOME").unwrap()).join("bin");
        let java = bin.join(format!("java{}", std::env::consts::EXE_SUFFIX));
        let jcmd = bin.join(format!("jcmd{}", std::env::consts::EXE_SUFFIX));
        let source = root.join("Probe.java");
        std::fs::write(
            &source,
            r#"class Probe {
            public static void main(String[] args) throws Exception {
                System.out.println("ready");
                Thread.sleep(30000);
            }
        }"#,
        )
        .unwrap();
        let mut child = std::process::Command::new(java)
            .arg(source)
            .current_dir(&root)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut ready).unwrap();
        let proc = Proc::new(child, false);
        let result = sample(&proc, &jcmd, None);
        proc.stop().unwrap();
        assert_eq!(ready.trim(), "ready");
        let frames = result.unwrap().frames;
        assert!(frames.contains("Probe.main"), "{frames}");
    }

    #[test]
    fn identifies_all_deadlocked_workers_and_redacts_secrets() {
        let sample = summarize(
            "Found one Java-level deadlock:\n\"loading-a\":\n  which is held by \"loading-b\"\n\"loading-b\":\n  at my.mod.Registry.wait(Registry.java:5)\n  at password=secret",
            None,
        );
        assert!(sample.deadlock && sample.frames.contains("loading-a") && sample.frames.contains("loading-b"));
        assert!(sample.frames.contains("Registry.wait") && !sample.frames.contains("secret"));
    }
    #[test]
    fn dialog_and_deadlock_evidence_prevent_an_inconclusive_stall() {
        let root = crate::test_dir::TestDir::new("rdi-diagnose-blocked");
        for (stack, dialog) in [("at javax.swing.JOptionPane.showMessageDialog", true), ("Found one Java-level deadlock:", false)] {
            let client = Monitor::new(&root, "java", "client");
            client.simulate_stall();
            client.lock().sample = Some(summarize(stack, None));
            client.diagnose(0, None, false);
            let observed = client.observation();
            assert_eq!(observed.dialog, dialog);
            assert!(observed.actionable && !observed.inconclusive);
            client.stage();
            let clean = client.observation();
            assert!(!clean.dialog && !clean.stalled && !clean.consulted && !clean.actionable);
        }
    }

    #[test]
    fn distinguishes_dialog_and_changing_stacks() {
        let a = summarize("\"Render thread\" #1\n  at Recipe.load()\n", Some(100));
        let b = summarize("\"Render thread\" #1\n  at Recipe.process()\n", Some(180));
        assert!(b.describe(Some(&a)).contains("changed. The process used 80 ms"));
        assert!(a.describe(Some(&a)).contains("not changed"));
        assert!(summarize("at javax.swing.JOptionPane.showMessageDialog", None).dialog);
        assert!(summarize("Found one Java-level deadlock:", None).deadlock);
        assert!(!safe("--accessToken secret").contains("secret"));
    }
}
