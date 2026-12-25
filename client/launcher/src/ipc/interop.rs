//! Run with JDK 25 on PATH or RDI_IPC_JDK pointing to its installation.
//! cargo test ipc::interop -- --ignored --nocapture

use super::wire::{Codec, split_json_bin};
use super::{IpcServer, Session};
use anyhow::{Context, Result, ensure};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(10);
const MIB: usize = 1024 * 1024;
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    classes: PathBuf,
    child: Option<Child>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.classes);
    }
}

pub(crate) fn jdk_command(name: &str) -> Command {
    let executable = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    match std::env::var_os("RDI_IPC_JDK").or_else(|| std::env::var_os("JAVA_HOME")) {
        Some(home) => Command::new(PathBuf::from(home).join("bin").join(executable)),
        None => Command::new(executable),
    }
}

pub(crate) fn compile_fixture(classes: &std::path::Path) -> Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sources = root.join("client/mc/common/src/ipc/java/calebxzau/rdi/mc/ipc");
    let mut javac = jdk_command("javac");
    javac
        .args(["--release", "25", "-encoding", "UTF-8", "-d"])
        .arg(classes);
    javac.arg(root.join("common/ipc-vectors/interop/Interop.java"));
    for source in std::fs::read_dir(sources)? {
        let path = source?.path();
        if path.extension().is_some_and(|ext| ext == "java") {
            javac.arg(path);
        }
    }
    ensure!(
        javac.status().context("JDK 25 required")?.success(),
        "javac failed"
    );
    Ok(())
}

impl Fixture {
    fn start(port: u16) -> Result<Self> {
        let classes = std::env::temp_dir().join(format!(
            "rdi-ipc-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&classes)?;
        let mut fixture = Self {
            classes,
            child: None,
        };
        compile_fixture(&fixture.classes)?;
        fixture.child = Some(
            jdk_command("java")
                .arg("-cp")
                .arg(&fixture.classes)
                .arg("Interop")
                .arg(port.to_string())
                .spawn()?,
        );
        Ok(fixture)
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }

    async fn finish(&mut self) -> Result<()> {
        timeout(LIMIT, async {
            loop {
                if let Some(status) = self.child.as_mut().unwrap().try_wait()? {
                    ensure!(status.success(), "Java fixture exited with {status}");
                    return Ok(());
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await?
    }
}

struct Cancellation(Arc<Notify>);
impl Drop for Cancellation {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

async fn start() -> Result<(IpcServer, Session, Fixture)> {
    let server = IpcServer::bind().await?;
    let started = Arc::new(Notify::new());
    let cancelled = Arc::new(Notify::new());
    let done = cancelled.clone();
    let receiver = server.expect_with_handler(
        "interop",
        "1.21.1",
        "neoforge",
        move |method, codec, body| {
            let started = started.clone();
            let cancelled = cancelled.clone();
            async move {
                match method.as_str() {
                    "test.echo" => Ok((codec, body)),
                    "test.wait" => {
                        let _cancel = Cancellation(cancelled);
                        started.notify_one();
                        std::future::pending().await
                    }
                    "test.started" => {
                        started.notified().await;
                        Ok((codec, body))
                    }
                    _ => anyhow::bail!("unexpected RPC {method}"),
                }
            }
        },
    )?;
    let fixture = Fixture::start(server.port())?;
    server.set_pid("interop", fixture.pid());
    let session = timeout(LIMIT, receiver).await??;
    ensure!(
        session.supports("dm.v1") && session.supports("screenshot.v1"),
        "capability mismatch"
    );
    let mut status = session.events();
    timeout(LIMIT, status.wait_for(|s| s.ready || s.closed)).await??;
    ensure!(
        status.borrow().ready,
        "Java fixture disconnected before ready"
    );
    timeout(LIMIT, done.notified())
        .await
        .context("Java cancellation did not reach Rust")?;
    Ok((server, session, fixture))
}

async fn echo(session: &Session, payload: Vec<u8>) -> Result<()> {
    let (codec, result) = session
        .call("test.echo", Codec::Raw, payload.clone(), LIMIT)
        .await?;
    ensure!(codec == Codec::Raw && result == payload, "echo mismatch");
    Ok(())
}

async fn screenshot(session: &Session, size: usize) -> Result<()> {
    let (codec, body) = session
        .call(
            "screenshot.capture",
            Codec::Json,
            size.to_string().into_bytes(),
            LIMIT,
        )
        .await?;
    let (json, image) = split_json_bin(&body)?;
    ensure!(
        codec == Codec::JsonBin
            && json == r#"{"mimeType":"image/png"}"#
            && image.len() == size
            && image.iter().all(|byte| *byte == 0x9a),
        "screenshot mismatch"
    );
    Ok(())
}

async fn sample_memory(pid: u32, stop: Arc<Notify>) -> Result<[u64; 2]> {
    let mut system = System::new()?;
    let pids = [Pid::from_u32(std::process::id()), Pid::from_u32(pid)];
    let mut peaks = [0; 2];
    loop {
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().with_memory(),
        );
        for (index, pid) in pids.iter().enumerate() {
            if let Some(process) = system.process(*pid) {
                peaks[index] = peaks[index].max(process.memory());
            }
        }
        tokio::select! {
            _ = stop.notified() => return Ok(peaks),
            _ = sleep(Duration::from_millis(20)) => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires JDK 25 and loopback TCP"]
async fn java_rust_mixed_load() -> Result<()> {
    let (_server, session, mut fixture) = start().await?;
    let timed = session
        .call(
            "test.wait",
            Codec::Json,
            b"{}".to_vec(),
            Duration::from_millis(200),
        )
        .await;
    ensure!(
        timed.unwrap_err().to_string().contains("TIMEOUT"),
        "expected timeout"
    );
    timeout(LIMIT, async {
        loop {
            let (_, result) = session
                .call("test.cancelled", Codec::Json, b"{}".to_vec(), LIMIT)
                .await?;
            if result == b"true" {
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    tokio::try_join!(
        echo(&session, vec![7; 2 * MIB + 1]),
        echo(&session, vec![8; 3 * MIB])
    )?;
    let stop = Arc::new(Notify::new());
    let sampler = tokio::spawn(sample_memory(fixture.pid(), stop.clone()));
    let mut latencies = Vec::new();
    let mut images = 0;
    let started = Instant::now();
    for batch in 0..10 {
        let bulk = async {
            for size in [2, 3, 4] {
                screenshot(&session, size * MIB).await?;
            }
            Ok::<(), anyhow::Error>(())
        };
        let controls = async {
            for i in 0..100 {
                let before = Instant::now();
                echo(&session, vec![batch, i]).await?;
                latencies.push(before.elapsed().as_micros());
            }
            Ok::<(), anyhow::Error>(())
        };
        tokio::try_join!(bulk, controls)?;
        images += 3;
    }
    stop.notify_one();
    let [rust, java] = sampler.await??;
    let mut queued = session.take_queue_samples();
    ensure!(queued.len() == latencies.len(), "missing queue samples");
    queued.sort_unstable();
    let queue_p99 = queued[(queued.len() * 99).div_ceil(100) - 1];
    latencies.sort_unstable();
    let p99 = latencies[(latencies.len() * 99).div_ceil(100) - 1];
    println!(
        "{images} synthetic screenshots (2-4 MiB), {} control RPCs, elapsed {:?}, queue P99 {queue_p99} us, round-trip P99 {p99} us, max {} us, sampled RSS peaks Rust {:.1} MiB Java {:.1} MiB",
        latencies.len(),
        started.elapsed(),
        latencies.last().unwrap(),
        rust as f64 / MIB as f64,
        java as f64 / MIB as f64
    );
    for size in [16, 32] {
        tokio::try_join!(
            echo(&session, vec![7; size * MIB]),
            echo(&session, vec![8; 32 * MIB])
        )?;
    }
    session.close();
    fixture.finish().await
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires JDK 25 and a Linux process pause"]
async fn paused_jvm_recovers_on_original_connection() -> Result<()> {
    let (_server, session, mut fixture) = start().await?;
    let mut status = session.events();
    let pid = fixture.pid().to_string();
    let signal = |name: &str| -> Result<()> {
        ensure!(
            Command::new("kill")
                .args([name, pid.as_str()])
                .status()?
                .success(),
            "signal failed"
        );
        Ok(())
    };
    signal("-STOP")?;
    let paused = Instant::now();
    let unresponsive =
        timeout(Duration::from_secs(30), status.wait_for(|s| !s.responsive)).await??;
    ensure!(!unresponsive.closed, "IPC disconnected during pause");
    drop(unresponsive);
    ensure!(
        session
            .call("test.echo", Codec::Raw, vec![1], LIMIT)
            .await
            .is_err(),
        "new RPC during pause"
    );
    signal("-CONT")?;
    let resumed = timeout(
        Duration::from_secs(20),
        status.wait_for(|s| s.responsive || s.closed),
    )
    .await??;
    ensure!(
        resumed.responsive && !resumed.closed,
        "IPC failed to recover"
    );
    drop(resumed);
    echo(&session, vec![3]).await?;
    println!(
        "JVM paused for {:?}, IPC recovered on the original connection",
        paused.elapsed()
    );
    session.close();
    fixture.finish().await
}
