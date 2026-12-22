//! Opt-in JFR for the join client. No PID, command, file name or JVM options come from MCP.
use super::diagnostics::{run_tool, safe};
use super::tester::Proc;
use anyhow::{Context, Result, ensure};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum JfrStatus {
    Off,
    Pending,
    Recording,
    Available,
    Unavailable,
}

impl JfrStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Pending => "pending",
            Self::Recording => "recording",
            Self::Available => "available",
            Self::Unavailable => "unavailable",
        }
    }
}

pub(super) struct Recording {
    java: PathBuf,
    dir: PathBuf,
    relative: String,
    reading: Mutex<()>,
    started: AtomicBool,
    snapshot_ready: AtomicBool,
}

impl Recording {
    pub fn new(client: &Path, java: &Path) -> Result<Arc<Self>> {
        ensure!(java.is_absolute() && java.is_file(), "JFR requires the test client's JDK.");
        ensure!(jcmd(java).is_file(), "This JDK has no jcmd for JFR snapshots.");
        // Relative JVM paths also work when the installation path contains spaces or commas.
        let relative = format!("rdi-jfr-{}", uuid::Uuid::now_v7().simple());
        let dir = client.join(&relative);
        fs::create_dir(&dir).context("Could not create the client JFR folder.")?;
        Ok(Arc::new(Self {
            java: java.to_owned(),
            dir,
            relative,
            reading: Mutex::new(()),
            started: AtomicBool::new(false),
            snapshot_ready: AtomicBool::new(false),
        }))
    }

    pub fn line(&self, line: &str) {
        if line.contains("[jfr,startup]") && line.contains("Started recording") {
            self.started.store(true, Ordering::Release);
        }
    }

    pub fn status(&self, active: bool) -> JfrStatus {
        if self.snapshot_ready.load(Ordering::Acquire) {
            JfrStatus::Available
        } else if !active {
            JfrStatus::Unavailable
        } else if self.started.load(Ordering::Acquire) {
            JfrStatus::Recording
        } else {
            JfrStatus::Pending
        }
    }

    pub fn jvm_args(&self) -> Vec<String> {
        // Keep the JDK's default disk repository. On Windows a custom non-ASCII
        // repository can yield empty chunks, and an in-memory dump drains earlier events.
        vec![format!(
            "-XX:StartFlightRecording=name=RdiJoin,settings=none,\
                 +jdk.JavaExceptionThrow#enabled=true,+jdk.JavaExceptionThrow#stackTrace=true,\
                 +jdk.JavaErrorThrow#enabled=true,+jdk.JavaErrorThrow#stackTrace=true,\
                 maxsize=80m,dumponexit=true,filename={}/exit.jfr",
            self.relative
        )]
    }

    fn dump(&self, process: &Proc, finish: bool) -> Result<PathBuf> {
        let (action, name) = if finish {
            ("JFR.stop", "final.jfr")
        } else {
            ("JFR.dump", "live.jfr")
        };
        let path = self.dir.join(name);
        if path.try_exists()? {
            fs::remove_file(&path)?;
        }
        let mut command = Command::new(jcmd(&self.java));
        ensure!(process.alive(), "The client exited before the JFR snapshot.");
        command
            .arg(process.pid().to_string())
            .args([action, "name=RdiJoin"])
            .arg(format!("filename={}/{name}", self.relative));
        let output = run_tool(command, action, 5, 8192)?;
        // jcmd may return success even when the diagnostic command failed.
        ensure!(
            has_data(&path),
            "{action} produced no snapshot. {}",
            safe(&String::from_utf8_lossy(&output))
        );
        Ok(path)
    }

    pub fn snapshot(&self, client: &Proc) -> Result<()> {
        let result = if client.alive() {
            self.dump(client, true).map(|_| ())
        } else {
            anyhow::ensure!(has_data(&self.dir.join("exit.jfr")), "The client exited without a JFR recording.");
            Ok(())
        };
        if result.is_ok() {
            self.snapshot_ready.store(true, Ordering::Release);
        }
        result
    }

    pub fn report(&self, client: Option<&Proc>) -> Result<String> {
        let _guard = self
            .reading
            .try_lock()
            .map_err(|_| anyhow::anyhow!("A client JFR report is already running."))?;
        let live = client.filter(|c| c.alive()).map(|client| self.dump(client, false));
        let saved = [
            ("exit.jfr", "client exit"),
            ("final.jfr", "before client shutdown"),
            ("live.jfr", "earlier snapshot only"),
        ];
        let (file, source) = match live {
            Some(Ok(file)) => (file, "live snapshot"),
            _ => match saved
                .into_iter()
                .map(|(name, source)| (self.dir.join(name), source))
                .find(|(file, _)| has_data(file))
            {
                Some(saved) => saved,
                None => {
                    self.snapshot_ready.store(false, Ordering::Release);
                    return Err(live
                        .and_then(Result::err)
                        .unwrap_or_else(|| anyhow::anyhow!("No client exception snapshot survived shutdown.")));
                }
            },
        };
        let report = read_recording(&self.java, &file);
        self.snapshot_ready.store(report.is_ok(), Ordering::Release);
        Ok(format!(
            "Client JFR exceptions ({source}). These may be handled. Check the stack and timing against the failed stage.\n{}",
            report?
        ))
    }
}

fn jcmd(java: &Path) -> PathBuf {
    java.with_file_name(format!("jcmd{}", std::env::consts::EXE_SUFFIX))
}

fn has_data(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
}

// Use the launcher's own source in a fresh directory, isolated from the game's classpath.
// RecordingFile streams events without sending a large jfr print dump through the launcher.
fn read_recording(java: &Path, file: &Path) -> Result<String> {
    let dir = std::env::temp_dir().join(format!("rdi-jfr-reader-{}", uuid::Uuid::now_v7()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(&dir)?;
    let result = (|| {
        let source = dir.join("JoinExceptions.java");
        fs::write(&source, include_bytes!("JoinExceptions.java"))?;
        let mut command = Command::new(java);
        command
            .current_dir(&dir)
            .env_remove("CLASSPATH")
            .args(["-Xmx192m", "-Dstdout.encoding=UTF-8", "--class-path", "."])
            .arg(source)
            .arg(std::path::absolute(file)?);
        let output = run_tool(command, "JFR reader", 20, 64 * 1024)?;
        let text = std::str::from_utf8(&output)?;
        ensure!(text.starts_with("Scanned "), "JFR reader returned no summary.");
        Ok(text.lines().map(safe).collect::<Vec<_>>().join("\n"))
    })();
    super::reader::remove_tree(&dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use crate::upload::diagnostics::Monitor;
    use std::process::Stdio;

    fn java() -> PathBuf {
        PathBuf::from(std::env::var_os("JAVA_HOME").unwrap())
            .join("bin")
            .join(format!("java{}", std::env::consts::EXE_SUFFIX))
    }

    #[test]
    fn recording_is_opt_in_and_isolated() {
        let root = TestDir::new("rdi-jfr-test");
        let monitor = Monitor::new(&root, "java", "client");
        assert!(!monitor.diagnose(0, None, false).contains("JFR"));
        let java = root.join("java");
        fs::write(&java, b"").unwrap();
        assert!(Recording::new(&root, &java).is_err());
        fs::write(jcmd(&java), b"").unwrap();
        let recording = Recording::new(&root, &java).unwrap();
        let args = recording.jvm_args().join(" ");
        assert!(args.contains("jdk.JavaExceptionThrow#stackTrace=true") && args.contains("jdk.JavaErrorThrow#stackTrace=true"));
        assert!(!args.contains("settings=profile"));
        assert_ne!(recording.dir, Recording::new(&root, &java).unwrap().dir);
        assert_eq!(recording.status(true).name(), "pending");
        monitor.record_exceptions(recording.clone());
        assert!(monitor.diagnose(0, None, false).contains("No client exception snapshot"));
        assert_eq!(recording.status(false).name(), "unavailable");
        assert!(!monitor.describe(0, None).contains("JFR"));
    }

    #[test]
    #[ignore = "requires a local JDK 25 with jcmd in JAVA_HOME"]
    fn live_jfr_diagnosis_before_and_after_stop() -> Result<()> {
        use std::io::{BufRead, BufReader};
        let root = TestDir::new("rdi jfr,测试");
        let java = java();
        let recording = Recording::new(&root, &java)?;
        let monitor = Monitor::new(&root, java.to_str().unwrap(), "client");
        monitor.record_exceptions(recording.clone());
        fs::write(
            root.join("QuickPlay.java"),
            r#"class QuickPlay {
            static void connect() {
                throw new IllegalStateException("Current profile not ended");
            }
            public static void main(String[] args) throws Exception {
                Thread.currentThread().setName("Render thread");
                for (int i = 0; i < 3; i++) {
                    java.util.concurrent.CompletableFuture.completedFuture(1).thenRun(QuickPlay::connect);
                }
                try { throw new AssertionError("access_token=secret"); } catch (AssertionError ignored) {}
                try { throw new ClassNotFoundException("startup noise"); } catch (Exception ignored) {}
                System.out.println("ready");
                Thread.sleep(45000);
            }
        }"#,
        )?;
        let mut child = Command::new(&java)
            .args(recording.jvm_args())
            .arg("QuickPlay.java")
            .current_dir(&root)
            .stdout(Stdio::piped())
            .spawn()?;
        let ready = BufReader::new(child.stdout.take().unwrap()).lines().any(|line| {
            line.is_ok_and(|s| {
                monitor.line(&s);
                s == "ready"
            })
        });
        let started = recording.status(true);
        let client = Arc::new(Proc::new(child, false));
        let live = monitor.diagnose(0, Some(&client), false);
        let saved = recording.snapshot(&client);
        client.stop()?;
        assert!(ready, "{live}");
        assert_eq!(started.name(), "recording");
        saved?;
        assert_eq!(recording.status(false).name(), "available");
        let stopped = monitor.diagnose(0, None, false);
        assert!(
            live.contains("live snapshot") && stopped.contains("before client shutdown"),
            "{live}\n{stopped}"
        );
        for report in [live, stopped] {
            assert!(
                report.contains("Current profile not ended") && report.contains("QuickPlay.connect"),
                "{report}"
            );
            assert!(
                report.contains("IllegalStateException (x3)") && report.contains("AssertionError"),
                "{report}"
            );
            assert!(
                report.contains("Sensitive line omitted") && !report.contains("secret") && !report.contains("startup noise"),
                "{report}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires JDK 25 and the original Nirvana QuickPlay failure recording at RDI_JOIN_JFR"]
    fn replay_join_recording() -> Result<()> {
        let path = PathBuf::from(std::env::var_os("RDI_JOIN_JFR").unwrap());
        let report = read_recording(&java(), &path)?;
        let first = report.lines().skip(1).take(11).collect::<Vec<_>>().join("\n");
        assert!(
            first.contains("Current profile not ended")
                && first.contains("TimerQuery")
                && first.contains("ConnectScreen")
                && first.contains("QuickPlay"),
            "{report}"
        );
        assert!(report.len() <= 16_384);
        Ok(())
    }
}
