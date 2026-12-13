//! J6c unit tests with temp folders and an in-process `/update2` server (J6-PLAN.md J6c step 4).
use super::apply::{self, READY};
use super::fetch::{Latest, Server};
use super::local::{Hashes, Install};
use super::pending::{self, OnStart, PENDING, Pending, Swap};
use super::plan::{self, Source};
use super::stage::{self, Progress};
use crate::test_dir::TestDir;
use rdi_update_format::{
    INSTALLED_PATH, Manifest, ManifestFile, PLATFORM_WINDOWS_X64, Patch, Platform, encode_blob, encode_patch, sha1_hex,
};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone)]
enum Reply {
    Body(Vec<u8>),
    /// Says the full length, sends `n` bytes, then closes: a cut download.
    Cut(Vec<u8>, usize),
    Status(u16),
}

struct Mock {
    base: String,
    replies: Arc<Mutex<HashMap<String, Reply>>>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Mock {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let replies: Arc<Mutex<HashMap<String, Reply>>> = Arc::default();
        let requests: Arc<Mutex<Vec<String>>> = Arc::default();
        let (r, q) = (replies.clone(), requests.clone());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (r, q) = (r.clone(), q.clone());
                tokio::spawn(async move {
                    let mut head = vec![];
                    let mut byte = [0u8];
                    while !head.ends_with(b"\r\n\r\n") && socket.read(&mut byte).await.unwrap_or(0) == 1 {
                        head.push(byte[0]);
                    }
                    let line = String::from_utf8_lossy(&head).lines().next().unwrap_or_default().to_owned();
                    let path = line.split(' ').nth(1).unwrap_or_default().split('?').next().unwrap_or_default().to_owned();
                    q.lock().unwrap().push(path.clone());
                    let reply = r.lock().unwrap().get(&path).cloned().unwrap_or(Reply::Status(404));
                    let (status, body, send) = match reply {
                        Reply::Body(body) => (200, body.clone(), body.len()),
                        Reply::Cut(body, n) => (200, body, n),
                        Reply::Status(code) => (code, b"error".to_vec(), 5),
                    };
                    let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&body[..send]).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self { base, replies, requests }
    }

    fn server(&self) -> Server {
        Server { http: reqwest::Client::new(), bases: vec![self.base.clone()] }
    }

    fn reply(&self, path: &str, reply: Reply) {
        self.replies.lock().unwrap().insert(path.to_owned(), reply);
    }

    fn requests(&self) -> Vec<String> {
        std::mem::take(&mut *self.requests.lock().unwrap())
    }

    /// Serves a release; `bases` are older contents per path to make patches from.
    fn publish(&self, version: &str, files: &[(&str, &str, Vec<u8>)], bases: &[(&str, Vec<u8>)]) -> Manifest {
        let mut entries = vec![];
        for (path, slot, content) in files {
            let sha1 = sha1_hex(content);
            let blob = encode_blob(content.as_slice(), Vec::new()).unwrap();
            let mut patches = vec![];
            for (_, old) in bases.iter().filter(|(p, _)| p == path) {
                let from = sha1_hex(old);
                let patch = encode_patch(old, content, Vec::new()).unwrap();
                patches.push(Patch { from: from.clone(), size: patch.len() as u64 });
                self.reply(&format!("/update2/patch/{from}-{sha1}"), Reply::Body(patch));
            }
            entries.push(ManifestFile {
                path: (*path).into(),
                slot: (*slot).into(),
                sha1: sha1.clone(),
                size: content.len() as u64,
                zst_size: blob.len() as u64,
                patches,
            });
            self.reply(&format!("/update2/blob/{sha1}"), Reply::Body(blob));
        }
        let manifest = Manifest { schema: 1, version: version.into(), platform: PLATFORM_WINDOWS_X64.into(), files: entries };
        let envelope = serde_json::json!({"code": 0, "msg": "", "data": manifest});
        self.reply("/update2/windows-x64/latest", Reply::Body(envelope.to_string().into_bytes()));
        manifest
    }
}

/// Noise zstd cannot shrink, with `n` changing a few bytes: build `n` of some file.
fn build(seed: u32, n: u8) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2654435761).wrapping_add(1);
    let mut bytes: Vec<u8> = (0..120_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    bytes[777..790].fill(n);
    bytes
}

fn release(n: u8) -> Vec<(&'static str, &'static str, Vec<u8>)> {
    let jar = format!("runtime/game-runtime/{}/kotlin-stdlib.jar", &sha1_hex(&build(3, 1))[..10]);
    vec![
        ("start.exe", "launcher", build(1, n)),
        ("dxcompiler.dll", "dxcompiler", build(2, 1)),
        ("runtime/mod_catalog.db", "mod-catalog", build(4, n)),
        (Box::leak(jar.into_boxed_str()), "kotlin-stdlib", build(3, 1)),
        ("runtime/game-runtime/manifest.json", "game-runtime-manifest", format!("{{\"n\":{n}}}").into_bytes()),
    ]
}

fn read(install: &Install, path: &str) -> Vec<u8> {
    std::fs::read(install.root.join(path)).unwrap()
}

fn put(install: &Install, path: &str, bytes: &[u8]) {
    let path = install.root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// plan → stage → ready → apply, as `check` does without the self-check.
async fn update(install: &Install, server: &Server, manifest: Manifest) -> anyhow::Result<apply::Applied> {
    let plan = plan::plan(install, manifest, &mut Hashes::default())?;
    let mut last = Progress::default();
    stage::stage(install, server, &plan, &mut |p| last = p).await?;
    assert_eq!(last.done, last.total);
    apply::all_staged(install, &plan)?;
    apply::mark_ready(install, &plan.manifest)?;
    apply::apply(install, &plan.manifest)
}

fn assert_installed(install: &Install, manifest: &Manifest) {
    for file in &manifest.files {
        assert_eq!(sha1_hex(&read(install, &file.path)), file.sha1, "{}", file.path);
    }
    let installed = install.read_installed().unwrap();
    assert_eq!(installed.version, manifest.version);
    assert_eq!(installed.files.len(), manifest.files.len());
    assert!(!install.root.join(READY).exists());
}

#[tokio::test]
async fn empty_runtime_downloads_every_file() {
    let dir = TestDir::new("update-fresh");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    // A Compose install: data, but no runtime folder yet (decision D5).
    put(&install, "config.toml", b"x");
    assert_eq!(super::at_start(&install), None);
    let mock = Mock::start().await;
    let manifest = mock.publish("6.8.0", &release(1), &[]);
    let plan = plan::plan(&install, manifest.clone(), &mut Hashes::default()).unwrap();
    assert!(plan.steps.iter().all(|s| matches!(s.source, Source::Blob { .. })));
    let applied = update(&install, &mock.server(), manifest.clone()).await.unwrap();
    assert!(applied.complete && applied.waiting.is_empty());
    // The catalog, the DLL and the launcher are read at start, so a restart helps; nothing was
    // replaced, so there is no backup and no rollback marker.
    assert!(applied.restart_needed && !install.root.join(PENDING).exists());
    assert_installed(&install, &manifest);
    assert_eq!(read(&install, "config.toml"), b"x");
    assert!(plan::plan(&install, manifest, &mut Hashes::default()).unwrap().up_to_date());
}

#[tokio::test]
async fn changed_files_come_as_patches_and_the_launcher_is_swapped() {
    let dir = TestDir::new("update-patch");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    let first = mock.publish("6.8.0", &release(1), &[]);
    update(&install, &mock.server(), first).await.unwrap();
    mock.requests();

    let old = release(1);
    let bases: Vec<(&str, Vec<u8>)> = old.iter().map(|(p, _, c)| (*p, c.clone())).collect();
    let second = mock.publish("6.8.1", &release(2), &bases);
    let plan = plan::plan(&install, second.clone(), &mut Hashes::default()).unwrap();
    let sources: HashMap<&str, &Source> = plan.steps.iter().map(|s| (s.file.path.as_str(), &s.source)).collect();
    assert!(matches!(sources["start.exe"], Source::Patch { .. }));
    assert!(matches!(sources["runtime/mod_catalog.db"], Source::Patch { .. }));
    assert_eq!(sources["dxcompiler.dll"], &Source::Keep);
    assert!(plan.download_bytes() * 10 < plan.whole_bytes(), "{} vs {}", plan.download_bytes(), plan.whole_bytes());

    let applied = update(&install, &mock.server(), second.clone()).await.unwrap();
    assert!(mock.requests().iter().all(|r| !r.starts_with("/update2/blob/")), "no whole file was needed");
    assert!(applied.complete && applied.restart_needed);
    assert_installed(&install, &second);
    assert_eq!(read(&install, "start.exe.old"), build(1, 1));
    let marker = pending::read(&install).unwrap();
    assert_eq!(marker.version, "6.8.1");
    assert_eq!(marker.swaps, [Swap { target: "start.exe".into(), backup: "start.exe.old".into() }]);
}

#[tokio::test]
async fn a_broken_patch_or_a_changed_base_falls_back_to_the_whole_file() {
    let dir = TestDir::new("update-fallback");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    update(&install, &mock.server(), mock.publish("6.8.0", &release(1), &[])).await.unwrap();
    let bases: Vec<(&str, Vec<u8>)> = release(1).iter().map(|(p, _, c)| (*p, c.clone())).collect();
    let second = mock.publish("6.8.1", &release(2), &bases);
    let exe = second.files.iter().find(|f| f.path == "start.exe").unwrap();
    // The patch for the launcher is garbage.
    mock.reply(&format!("/update2/patch/{}-{}", exe.patches[0].from, exe.sha1), Reply::Body(b"not zstd".to_vec()));
    let plan = plan::plan(&install, second.clone(), &mut Hashes::default()).unwrap();
    // The catalog changes on disk after the plan, so its patch base is wrong.
    put(&install, "runtime/mod_catalog.db", b"changed by hand");
    mock.requests();
    stage::stage(&install, &mock.server(), &plan, &mut |_| {}).await.unwrap();
    let requests = mock.requests();
    assert!(requests.contains(&format!("/update2/blob/{}", exe.sha1)), "{requests:?}");
    let catalog = second.files.iter().find(|f| f.path == "runtime/mod_catalog.db").unwrap();
    assert!(requests.contains(&format!("/update2/blob/{}", catalog.sha1)), "{requests:?}");
    apply::mark_ready(&install, &second).unwrap();
    apply::apply(&install, &second).unwrap();
    assert_installed(&install, &second);
}

#[tokio::test]
async fn a_cut_download_fails_and_the_next_check_finishes_it() {
    let dir = TestDir::new("update-cut");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    let manifest = mock.publish("6.8.0", &release(1), &[]);
    let catalog = manifest.files.iter().find(|f| f.path == "runtime/mod_catalog.db").unwrap().clone();
    let path = format!("/update2/blob/{}", catalog.sha1);
    let Reply::Body(blob) = mock.replies.lock().unwrap()[&path].clone() else { unreachable!() };
    mock.reply(&path, Reply::Cut(blob.clone(), blob.len() / 2));
    let error = update(&install, &mock.server(), manifest.clone()).await.unwrap_err();
    assert!(format!("{error:#}").contains("mod_catalog.db"), "{error:#}");
    // Nothing moved into the install folder.
    assert!(!install.root.join("start.exe").exists() && !install.root.join(INSTALLED_PATH).exists());

    mock.reply(&path, Reply::Body(blob));
    let plan = plan::plan(&install, manifest.clone(), &mut Hashes::default()).unwrap();
    let staged = plan.steps.iter().filter(|s| s.source == Source::Staged).count();
    assert!(staged >= 1, "files finished before the cut are reused");
    update(&install, &mock.server(), manifest.clone()).await.unwrap();
    assert_installed(&install, &manifest);
}

#[tokio::test]
async fn a_moved_file_with_the_same_content_is_copied_not_downloaded() {
    let dir = TestDir::new("update-local");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    update(&install, &mock.server(), mock.publish("6.8.0", &release(1), &[])).await.unwrap();
    // 6.8.1 puts the unchanged jar under another path, as 6.8.0 did with the sha1 folders.
    let mut files = release(1);
    files[3].0 = "runtime/game-runtime/kotlin-stdlib.jar";
    let manifest = mock.publish("6.8.1", &files, &[]);
    let plan = plan::plan(&install, manifest.clone(), &mut Hashes::default()).unwrap();
    let jar = plan.steps.iter().find(|s| s.file.slot == "kotlin-stdlib").unwrap();
    assert!(matches!(jar.source, Source::Local { .. }), "{:?}", jar.source);
    assert_eq!(plan.download_bytes(), 0);
    mock.requests();
    update(&install, &mock.server(), manifest.clone()).await.unwrap();
    assert!(mock.requests().is_empty());
    assert_installed(&install, &manifest);
}

#[tokio::test]
async fn an_interrupted_apply_finishes_at_the_next_start_and_old_runtime_files_go() {
    let dir = TestDir::new("update-resume");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    update(&install, &mock.server(), mock.publish("6.8.0", &release(1), &[])).await.unwrap();
    let old_jar = install.root.join(release(1)[3].0);
    // 6.8.1 brings another jar; staged and marked ready, then the launcher stopped.
    let mut files = release(1);
    files[3] = ("runtime/game-runtime/0123456789/kotlin-stdlib.jar", "kotlin-stdlib", build(9, 9));
    let manifest = mock.publish("6.8.1", &files, &[]);
    let plan = plan::plan(&install, manifest.clone(), &mut Hashes::default()).unwrap();
    stage::stage(&install, &mock.server(), &plan, &mut |_| {}).await.unwrap();
    apply::mark_ready(&install, &manifest).unwrap();
    put(&install, "runtime/stray.txt", b"left by an old version");
    put(&install, "start.exe.old", b"not a runtime file");

    assert_eq!(super::at_start(&install), None);
    assert_installed(&install, &manifest);
    assert!(!old_jar.exists() && !old_jar.parent().unwrap().exists(), "the old jar and its folder went");
    assert!(!install.root.join("runtime/stray.txt").exists());
    assert!(install.root.join("start.exe.old").exists(), "nothing outside runtime/ is touched");
    let staging_left: Vec<_> = std::fs::read_dir(install.staging()).map(|d| d.flatten().collect()).unwrap_or_default();
    assert!(staging_left.is_empty(), "{staging_left:?}");
}

#[tokio::test]
async fn no_release_or_no_server_leaves_the_install_alone() {
    let mock = Mock::start().await;
    mock.reply("/update2/windows-x64/latest", Reply::Body(r#"{"code":-1,"msg":"该平台暂无启动器版本"}"#.as_bytes().to_vec()));
    assert!(matches!(mock.server().latest(PLATFORM_WINDOWS_X64).await.unwrap(), Latest::None(m) if m.contains("暂无")));
    // A closed port, then the mock: the second address answers.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let server = Server { http: reqwest::Client::new(), bases: vec![dead.clone(), mock.base.clone()] };
    assert!(matches!(server.latest(PLATFORM_WINDOWS_X64).await.unwrap(), Latest::None(_)));
    let only_dead = Server { http: reqwest::Client::new(), bases: vec![dead] };
    assert!(only_dead.latest(PLATFORM_WINDOWS_X64).await.is_err());
    // An address that answers something else (an old master, a proxy page) is skipped too.
    let other = Mock::start().await;
    let server = Server { http: reqwest::Client::new(), bases: vec![other.base.clone(), mock.base.clone()] };
    assert!(matches!(server.latest(PLATFORM_WINDOWS_X64).await.unwrap(), Latest::None(_)));
    assert_eq!(other.requests(), ["/update2/windows-x64/latest"]);
}

#[tokio::test]
async fn only_files_read_at_start_ask_for_a_restart() {
    let dir = TestDir::new("update-restart");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    update(&install, &mock.server(), mock.publish("6.8.0", &release(1), &[])).await.unwrap();
    // 6.8.1 changes only the game runtime manifest.
    let mut files = release(1);
    files[4].2 = b"{\"n\":99}".to_vec();
    let applied = update(&install, &mock.server(), mock.publish("6.8.1", &files, &[])).await.unwrap();
    assert!(applied.complete && !applied.restart_needed);
}

#[test]
fn three_failed_starts_restore_the_old_launcher_and_skip_its_release() {
    let dir = TestDir::new("update-rollback");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    put(&install, "start.exe", b"new");
    put(&install, "start.exe.old", b"old");
    put(&install, "dxcompiler.dll", b"new dll");
    put(&install, "dxcompiler.dll.old", b"old dll");
    let swaps = vec![
        Swap { target: "start.exe".into(), backup: "start.exe.old".into() },
        Swap { target: "dxcompiler.dll".into(), backup: "dxcompiler.dll.old".into() },
    ];
    pending::write(&install, &Pending { version: "6.8.1".into(), starts: 0, swaps, rolled_back: false }).unwrap();
    assert_eq!(pending::on_start(&install).unwrap(), OnStart::Continue);
    assert_eq!(pending::on_start(&install).unwrap(), OnStart::Continue);
    assert_eq!(pending::on_start(&install).unwrap(), OnStart::RolledBack { launcher: install.root.join("start.exe") });
    assert_eq!(read(&install, "start.exe"), b"old");
    assert_eq!(read(&install, "dxcompiler.dll"), b"old dll");
    assert_eq!(pending::skipped_version(&install).as_deref(), Some("6.8.1"));
    // The restored launcher starts: no counting, and the failed files go once it shows.
    assert_eq!(pending::on_start(&install).unwrap(), OnStart::Continue);
    pending::confirm(&install);
    let names: Vec<String> = std::fs::read_dir(&install.root).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.contains(".failed-")), "{names:?}");
    assert!(install.root.join(PENDING).exists(), "the marker stays so 6.8.1 is skipped");
}

#[test]
fn a_new_launcher_that_shows_its_window_keeps_the_update() {
    let dir = TestDir::new("update-confirm");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    put(&install, "start.exe", b"new");
    put(&install, "start.exe.old", b"old");
    let swaps = vec![Swap { target: "start.exe".into(), backup: "start.exe.old".into() }];
    pending::write(&install, &Pending { version: "6.8.1".into(), starts: 0, swaps, rolled_back: false }).unwrap();
    assert_eq!(pending::on_start(&install).unwrap(), OnStart::Continue);
    pending::confirm(&install);
    assert!(!install.root.join("start.exe.old").exists() && !install.root.join(PENDING).exists());
    assert_eq!(read(&install, "start.exe"), b"new");
    assert_eq!(pending::skipped_version(&install), None);
}

#[tokio::test]
async fn a_launcher_that_fails_its_self_check_is_kept_out_and_its_release_skipped() {
    let dir = TestDir::new("update-self-check");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    update(&install, &mock.server(), mock.publish("6.8.0", &release(1), &[])).await.unwrap();
    mock.publish("6.8.1", &release(2), &[]);
    let failing = |_: &std::path::Path| -> anyhow::Result<()> { anyhow::bail!("自检退出码exit code: 2") };
    let error = super::install_latest(&install, PLATFORM_WINDOWS_X64, &mock.server(), &super::Status::default(), &failing)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("自检没有通过"), "{error:#}");
    assert_eq!(read(&install, "start.exe"), build(1, 1));
    assert_eq!(install.read_installed().unwrap().version, "6.8.0");
    assert!(pending::is_skipped(&install, "6.8.1"));
    // The next start clears what was downloaded and does not fetch 6.8.1 again.
    assert_eq!(super::at_start(&install), None);
    assert_eq!(std::fs::read_dir(install.staging()).map_or(0, |d| d.count()), 0);
    mock.requests();
    let never = |_: &std::path::Path| -> anyhow::Result<()> { panic!("6.8.1 is skipped") };
    let status = super::Status::default();
    super::install_latest(&install, PLATFORM_WINDOWS_X64, &mock.server(), &status, &never).await.unwrap();
    assert_eq!(status.get(), super::State::UpToDate);
    assert_eq!(mock.requests(), ["/update2/windows-x64/latest"]);
    // A fixed release has a new version and installs.
    mock.publish("6.8.2", &release(3), &[]);
    let passing = |_: &std::path::Path| -> anyhow::Result<()> { Ok(()) };
    super::install_latest(&install, PLATFORM_WINDOWS_X64, &mock.server(), &status, &passing).await.unwrap();
    assert_eq!(read(&install, "start.exe"), build(1, 3));
    assert!(matches!(status.get(), super::State::Updated { version, restart: true } if version == "6.8.2"));
}

/// GJ6bc: a start right after a killed one could not rename over `update-pending.json`
/// ("Access is denied"), so that start was not counted.
#[cfg(windows)]
#[test]
fn a_marker_held_for_a_moment_is_still_written() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = TestDir::new("update-held");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let marker = install.root.join(PENDING);
    put(&install, PENDING, b"old");
    // Read sharing only, as a scanner or a reader without delete sharing holds a file.
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&marker).unwrap();
    put(&install, "runtime/other", b"x");
    let plain = std::fs::rename(install.root.join("runtime/other"), &marker).unwrap_err();
    assert!(matches!(plain.raw_os_error(), Some(5 | 32)), "{plain:?}");
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        drop(held);
    });
    super::local::write_atomic(&marker, b"new").unwrap();
    release.join().unwrap();
    assert_eq!(read(&install, PENDING), b"new");
}

#[tokio::test]
async fn a_backup_that_cannot_be_removed_gets_a_unique_name() {
    let dir = TestDir::new("update-backup");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    let mock = Mock::start().await;
    update(&install, &mock.server(), mock.publish("6.8.0", &release(1), &[])).await.unwrap();
    // Stands in for a start.exe.old still held by a running process: it cannot be removed.
    put(&install, "start.exe.old/held", b"x");
    update(&install, &mock.server(), mock.publish("6.8.1", &release(2), &[])).await.unwrap();
    let backup = pending::read(&install).unwrap().swaps[0].backup.clone();
    assert!(backup.starts_with("start.exe.old-"), "{backup}");
    assert_eq!(read(&install, &backup), build(1, 1));
    assert_eq!(read(&install, "start.exe"), build(1, 2));
}

#[test]
fn installed_json_and_paths_outside_the_rules_are_refused() {
    let dir = TestDir::new("update-paths");
    let install = Install::new(dir.to_path_buf(), Platform::WindowsX64);
    assert!(install.path("../start.exe").is_err());
    assert!(install.path("config.toml").is_err());
    assert!(install.path("start").is_err());
    assert!(install.path("runtime/installed.json").is_err());
    assert!(install.path("runtime/update-switch.json").is_err());
    assert!(install.path("runtime/mod_catalog.db.old").is_err());
    put(&install, INSTALLED_PATH, br#"{"schema":1,"version":"6.8.0","platform":"windows-x64","files":[{"path":"../evil","slot":"x","sha1":"aa","size":1}]}"#);
    assert!(install.read_installed().is_none());

    // Wrong-platform installed.json is rejected on disk.
    let sha = "a".repeat(40);
    let linux_installed = format!(
        r#"{{"schema":1,"version":"6.8.5","platform":"linux-x64","files":[{{"path":"start","slot":"launcher","sha1":"{sha}","size":1}}]}}"#
    );
    put(&install, INSTALLED_PATH, linux_installed.as_bytes());
    assert!(install.read_installed().is_none());

    // Wrong-platform ready.json is rejected and removed on disk.
    let linux_ready = format!(
        r#"{{"schema":1,"version":"6.8.5","platform":"linux-x64","files":[{{"path":"start","slot":"launcher","sha1":"{sha}","size":1,"zstSize":1,"patches":[]}}]}}"#
    );
    put(&install, READY, linux_ready.as_bytes());
    assert!(apply::read_ready(&install).is_none());
    assert!(!install.root.join(READY).exists());

    // Cross-platform or traversal swaps in update-pending.json are ignored.
    let bad_pending = Pending {
        version: "6.8.5".into(),
        starts: 1,
        swaps: vec![Swap { target: "start".into(), backup: "start.old".into() }],
        rolled_back: false,
    };
    pending::write(&install, &bad_pending).unwrap();
    assert!(pending::read(&install).is_none());

    let traversal_pending = Pending {
        version: "6.8.5".into(),
        starts: 1,
        swaps: vec![Swap { target: "start.exe".into(), backup: "../start.exe.old".into() }],
        rolled_back: false,
    };
    pending::write(&install, &traversal_pending).unwrap();
    assert!(pending::read(&install).is_none());

    let linux_install = Install::new(dir.to_path_buf(), Platform::LinuxX64);
    assert!(linux_install.path("start").is_ok());
    assert!(linux_install.path("start.exe").is_err());
    assert!(linux_install.path("dxcompiler.dll").is_err());
    pending::write(&linux_install, &bad_pending).unwrap();
    assert!(pending::read(&linux_install).is_some());
}
