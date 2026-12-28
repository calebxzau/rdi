//! Probe JDK 25 candidates in parallel, then provision a private JDK only when needed.
mod portable;

use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::api::java_discovery;

pub const MISSING_MESSAGE: &str = "准备Java25失败，请查看下载任务并重新启动游戏";

#[derive(Clone, Debug, PartialEq)]
pub struct Jdk {
    pub java_home: PathBuf,
    pub version_text: String,
    path_score: i32,
}

impl Jdk {
    pub fn java(&self) -> PathBuf {
        self.java_home.join("bin").join(if cfg!(windows) { "java.exe" } else { "java" })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Searching,
    Found(Jdk),
    Missing,
}

static STATE: LazyLock<(Mutex<State>, tokio::sync::Notify)> = LazyLock::new(|| (Mutex::new(State::Missing), tokio::sync::Notify::new()));

fn set(state: State) {
    *STATE.0.lock().unwrap() = state;
    STATE.1.notify_waiters();
}

pub fn state() -> State {
    STATE.0.lock().unwrap().clone()
}

/// Startup and subsequent play requests share one search/download. A failed
/// or cancelled attempt can be retried by starting the game again.
pub fn start(runtime: &tokio::runtime::Handle, tasks: crate::tasks::Manager) {
    let mut state = STATE.0.lock().unwrap();
    if *state != State::Missing {
        return;
    }
    *state = State::Searching;
    drop(state);
    runtime.spawn(async move {
        match prepare(tasks).await {
            Ok(jdk) => {
                tracing::info!(home = %jdk.java_home.display(), version = %jdk.version_text, "找到支持分代Shenandoah的Java25");
                set(State::Found(jdk));
            }
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "{MISSING_MESSAGE}");
                set(State::Missing);
            }
        }
    });
}

async fn prepare(tasks: crate::tasks::Manager) -> Result<Jdk> {
    let runtime = crate::paths::runtime_dir().unwrap_or_else(|| crate::paths::data_dir().join(crate::paths::RUNTIME_DIR));
    let home = runtime.join("jdk25");
    if let Some(jdk) = tokio::task::spawn_blocking(move || find_best(&launcher_root(), &home)).await? {
        return Ok(jdk);
    }
    let task = tasks.begin("下载免安装版Java25".into(), "java25-install".into()).context("Java25正在下载")?;
    let result = portable::install(&runtime, &task).await;
    task.complete(result.as_ref().map(|_| ()).map_err(|error| anyhow!("{error:#}")));
    result
}

/// Waits for a running search; `None` when no JDK 25 was found.
pub async fn resolved() -> Option<Jdk> {
    loop {
        let notified = STATE.1.notified();
        match state() {
            State::Found(jdk) => return Some(jdk),
            State::Missing => return None,
            State::Searching => notified.await,
        }
    }
}

/// The directory holding the launcher executable; the updater keeps `available_jdks.txt` there.
fn launcher_root() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

fn exe(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

/// Check local and cached JDKs before the full search, which refreshes the cache.
fn find_best(root: &Path, portable: &Path) -> Option<Jdk> {
    let cache = root.join("available_jdks.txt");
    let mut candidates = vec![portable.join("bin").join(exe("java"))];
    #[cfg(windows)]
    java_discovery::scan_launcher_jdks(root, &mut candidates);
    if let Ok(text) = std::fs::read_to_string(&cache) {
        candidates.extend(candidates_from_homes(text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|l| !l.is_empty())));
    }
    let mut seen = HashSet::new();
    let mut unique = |path: &PathBuf| seen.insert(plain_path(path).to_string_lossy().to_ascii_lowercase());
    candidates.retain(&mut unique);
    if let Some(best) = select_best(validate_all(&candidates)) {
        return Some(best);
    }
    let candidates: Vec<_> = java_discovery::candidate_paths().into_iter()
        .chain(unix_candidates()).filter(unique).collect();
    let valid = validate_all(&candidates);
    if let Err(error) = write_cache(&cache, &valid) {
        tracing::warn!(error = %format!("{error:#}"), "保存Java缓存失败");
    }
    select_best(valid)
}

fn candidates_from_homes<'a>(homes: impl Iterator<Item = &'a str>) -> Vec<PathBuf> {
    let mut out = vec![];
    for home in homes {
        let home = Path::new(home);
        for javac in [home.join(exe("javac")), home.join("bin").join(exe("javac"))] {
            if javac.is_file() {
                out.push(javac.with_file_name(exe("java")));
            }
        }
    }
    out
}

/// Common system and per-user Java installations.
fn unix_candidates() -> Vec<PathBuf> {
    if cfg!(windows) {
        return vec![];
    }
    let mut homes: Vec<PathBuf> = ["JAVA_HOME", "JDK_HOME"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    if let Some(path) = std::env::var_os("PATH") {
        homes.extend(std::env::split_paths(&path).filter_map(|d| d.parent().map(Path::to_path_buf)));
    }
    for (root, suffix) in [("/usr/lib/jvm", ""), ("/opt", ""), ("/Library/Java/JavaVirtualMachines", "Contents/Home")] {
        if let Ok(entries) = std::fs::read_dir(root) {
            homes.extend(entries.flatten().map(|e| e.path().join(suffix)));
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        for (relative, suffix) in [(".jdks", ""), (".sdkman/candidates/java", ""), ("Library/Java/JavaVirtualMachines", "Contents/Home")] {
            if let Ok(entries) = std::fs::read_dir(Path::new(&home).join(relative)) {
                homes.extend(entries.flatten().map(|e| e.path().join(suffix)));
            }
        }
    }
    homes.into_iter().map(|h| h.join("bin").join("java")).filter(|j| j.is_file()).collect()
}

fn write_cache(cache: &Path, valid: &[Jdk]) -> Result<()> {
    let mut homes: Vec<String> = valid.iter().map(|j| j.java_home.to_string_lossy().into_owned()).collect();
    homes.sort_by_key(|h| h.to_ascii_lowercase());
    homes.dedup_by_key(|h| h.to_ascii_lowercase());
    std::fs::write(cache, homes.join("\n") + "\n")?;
    Ok(())
}

fn validate_all(candidates: &[PathBuf]) -> Vec<Jdk> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let found = Mutex::new(vec![]);
    std::thread::scope(|s| {
        for _ in 0..8.min(candidates.len()) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(java) = candidates.get(i) else { break };
                if let Some(jdk) = test_candidate(java) {
                    found.lock().unwrap().push(jdk);
                }
            });
        }
    });
    found.into_inner().unwrap()
}

fn release_field(text: &str, field: &str) -> Option<String> {
    text.lines().find_map(|l| Some(l.strip_prefix(field)?.trim().strip_prefix('"')?.strip_suffix('"')?.to_owned()))
}

/// `fs::canonicalize` gives `\\?\C:\...` on Windows; the game and its mods get the plain form.
fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// `parse_java_major_version`.
pub fn major(version: &str) -> Option<i32> {
    let v = version.strip_prefix("1.").unwrap_or(version);
    v.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()
}

fn is_64_bit(arch: &str) -> bool {
    matches!(arch.to_ascii_lowercase().as_str(), "amd64" | "x86_64" | "aarch64" | "arm64")
}

/// `test_java_candidate`: a full 64-bit JDK 25 whose `java` and `javac` both answer.
fn test_candidate(java: &Path) -> Option<Jdk> {
    if !java.is_file() {
        return None;
    }
    let home = plain_path(java.parent()?.parent()?);
    let javac = home.join("bin").join(exe("javac"));
    if !javac.is_file() || (cfg!(windows) && !home.join("bin").join("javaw.exe").is_file()) {
        return None;
    }
    let release = std::fs::read_to_string(home.join("release")).ok()?;
    let version = release_field(&release, "JAVA_VERSION=")?;
    let arch = release_field(&release, "OS_ARCH=")?;
    if major(&version) != Some(25) || !is_64_bit(&arch) {
        return None;
    }
    let probe = (|| -> Result<String> {
        let java_output = probe_shenandoah(java)?;
        let compiler_output = run_probe(&javac, &["-version"])?;
        validate_probe(&java_output, &compiler_output)
    })();
    match probe {
        Ok(version_text) => Some(Jdk { path_score: path_score(java, &launcher_root()), java_home: home, version_text }),
        Err(error) => {
            tracing::info!(java = %java.display(), error = %format!("{error:#}"), "跳过不可用的JDK");
            None
        }
    }
}

/// Keep older per-pack runtimes and explicitly selected alternative collectors.
/// A JDK 25 override using the launcher's defaults needs the same check as discovery.
pub(crate) async fn usable_override(path: &str, extra: &[String]) -> Result<bool> {
    if crate::mc_launch::selected_collector(extra).is_some_and(|gc| gc != "-XX:+UseShenandoahGC") {
        return Ok(true);
    }
    let java = PathBuf::from(path.trim());
    Ok(tokio::task::spawn_blocking(move || {
        crate::mc_launch::release_major(&java) != Some(25) || test_candidate(&java).is_some()
    }).await?)
}

fn probe_shenandoah(java: &Path) -> Result<String> {
    let flags = crate::mc_launch::shenandoah_probe_args();
    let args: Vec<_> = flags.iter().map(String::as_str).collect();
    let output = run_probe(java, &args).context("JDK不支持游戏所需的分代Shenandoah参数")?;
    if !output.contains("Using Shenandoah") {
        bail!("JDK未启用Shenandoah");
    }
    Ok(output)
}

fn run_probe(executable: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = Command::new(executable);
    command.args(arguments).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().with_context(|| format!("无法运行{}", executable.display()))?;
    // Read both pipes while waiting: -XshowSettings output can exceed a pipe buffer.
    let readers: Vec<_> = [child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>)]
        .into_iter()
        .flatten()
        .map(|mut pipe| {
            std::thread::spawn(move || {
                let mut bytes = vec![];
                let _ = std::io::Read::read_to_end(&mut std::io::Read::take(pipe.as_mut(), 64 * 1024 + 1), &mut bytes);
                bytes
            })
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("Java探测超过10秒：{}", executable.display());
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    if !status.success() {
        bail!("Java探测失败，退出码：{:?}，路径：{}", status.code(), executable.display());
    }
    let mut output = String::new();
    for reader in readers {
        let bytes = reader.join().map_err(|_| anyhow!("读取Java探测输出失败"))?;
        if bytes.len() > 64 * 1024 {
            bail!("Java探测输出超过64KiB");
        }
        output.push_str(&String::from_utf8_lossy(&bytes));
        output.push('\n');
    }
    Ok(output)
}

/// `validate_jdk25_probe`.
pub fn validate_probe(java_output: &str, compiler_output: &str) -> Result<String> {
    let property = |name: &str| {
        java_output.lines().find_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            (key.trim() == name).then(|| value.trim())
        })
    };
    let version = property("java.version").ok_or_else(|| anyhow!("Java未返回版本"))?;
    let arch = property("os.arch").ok_or_else(|| anyhow!("Java未返回架构"))?;
    if major(version) != Some(25) || !is_64_bit(arch) {
        bail!("需要64位JDK25，实际Java版本：{version}，架构：{arch}");
    }
    let compiler = compiler_output
        .lines()
        .find_map(|line| {
            let mut words = line.split_whitespace();
            (words.next()? == "javac").then(|| words.next()).flatten()
        })
        .ok_or_else(|| anyhow!("javac未返回版本"))?;
    if major(compiler) != Some(25) {
        bail!("需要JDK25编译器，实际javac版本：{compiler}");
    }
    Ok(format!("Java={version}，javac={compiler}，架构={arch}"))
}

/// `path_score`; the updater compares Windows paths, so separators are normalized first.
fn path_score(java: &Path, root: &Path) -> i32 {
    let path = java.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    let root = root.to_string_lossy().to_ascii_lowercase().replace('/', "\\");
    let mut score = 0;
    if !root.is_empty() && path.starts_with(&root) {
        score += 5000;
    }
    for (needle, points) in [("\\.jdks\\", 1000), ("\\program files\\", 600), ("\\users\\", 300)] {
        if path.contains(needle) {
            score += points;
        }
    }
    if path.contains("jdk-25") || path.contains("jdk25") {
        score += 400;
    }
    for (needle, points) in [("temurin", 120), ("microsoft", 100), ("oracle", 80)] {
        if path.contains(needle) {
            score += points;
        }
    }
    score
}

/// `select_best_jdk25_candidate`: highest score, then the shortest home, then by path.
fn select_best(mut candidates: Vec<Jdk>) -> Option<Jdk> {
    let mut seen = HashSet::new();
    candidates.retain(|c| seen.insert(c.java_home.to_string_lossy().to_ascii_lowercase()));
    candidates.sort_by(|a, b| {
        b.path_score
            .cmp(&a.path_score)
            .then_with(|| a.java_home.to_string_lossy().len().cmp(&b.java_home.to_string_lossy().len()))
            .then_with(|| a.java_home.cmp(&b.java_home))
    });
    candidates.into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probes_follow_the_updater() {
        let java = "    java.version = 25.0.1\n    os.arch = amd64\n";
        assert_eq!(validate_probe(java, "javac 25.0.1").unwrap(), "Java=25.0.1，javac=25.0.1，架构=amd64");
        assert!(validate_probe("java.version = 21.0.2\nos.arch = amd64", "javac 21").is_err());
        assert!(validate_probe(java, "javac 17.0.1").is_err());
        assert!(validate_probe("java.version = 25\nos.arch = x86", "javac 25").is_err());
        assert_eq!(major("1.8.0_392"), Some(8));
        assert_eq!(major("25-ea"), Some(25));
    }

    #[test]
    fn best_candidate_prefers_the_updater_scores() {
        let root = Path::new(r"C:\rdi");
        let a = Jdk { java_home: r"C:\Program Files\Eclipse Adoptium\jdk-25.0.1".into(), version_text: String::new(), path_score: path_score(Path::new(r"C:\Program Files\Eclipse Adoptium\jdk-25.0.1\bin\java.exe"), root) };
        let b = Jdk { java_home: r"C:\Users\me\.jdks\temurin-25".into(), version_text: String::new(), path_score: path_score(Path::new(r"C:\Users\me\.jdks\temurin-25\bin\java.exe"), root) };
        let c = Jdk { java_home: r"C:\rdi\jre".into(), version_text: String::new(), path_score: path_score(Path::new(r"C:\rdi\jre\bin\java.exe"), root) };
        assert_eq!(a.path_score, 600 + 400);
        assert_eq!(b.path_score, 1000 + 300 + 120);
        assert_eq!(select_best(vec![a.clone(), b.clone()]).unwrap(), b);
        assert_eq!(select_best(vec![a, b, c.clone()]).unwrap(), c);
        assert_eq!(plain_path(Path::new(r"\\?\C:\jdk")), PathBuf::from(r"C:\jdk"));
        assert_eq!(plain_path(Path::new(r"\\?\UNC\srv\jdk")), PathBuf::from(r"\\srv\jdk"));
        assert_eq!(plain_path(Path::new(r"C:\jdk")), PathBuf::from(r"C:\jdk"));
    }
}
