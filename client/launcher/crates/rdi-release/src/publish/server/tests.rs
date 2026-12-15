use super::*;
use crate::pack::{self, Item, Source};
use tempfile::{TempDir, tempdir};

const WIN: Platform = Platform::WindowsX64;
const LINUX: Platform = Platform::LinuxX64;
const MAC: Platform = Platform::MacosArm64;

struct Site(TempDir);

impl Site {
    fn new() -> Result<Self> {
        let site = Self(tempdir()?);
        for dir in ["server", "mirror", "updater"] {
            fs::create_dir(site.path(dir))?;
        }
        Ok(site)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn request(&self, platform: Platform, n: u8) -> Request {
        Request {
            server: self.path("server"),
            mirror: self.path("mirror"),
            platform,
            updater: platform.is_windows().then(|| self.path("updater")),
            version: format!("6.8.{n}"),
            prepared: None,
            installed: None,
        }
    }

    fn prepare(&self, platform: Platform, n: u8) -> Result<Request> {
        let mut r = self.request(platform, n);
        let pkg = self.path("pkg/client.tar.zst");
        let out = self.path(&format!("candidate-{platform}-{n}"));
        let mut binary: Vec<u8> = (0..4096u32).flat_map(|i| i.wrapping_mul(2654435761).to_le_bytes()).collect();
        binary[0] = n;
        binary[1] = platform as u8;
        let items = [
            Item { path: platform.launcher_entry().into(), slot: "launcher".into(), source: Source::Bytes(binary) },
            Item { path: "runtime/mod_catalog.db".into(), slot: "catalog".into(), source: Source::Bytes(vec![n; 64]) },
        ];
        let installed = pack::write_package(&items, platform, &r.version, &pkg)?;
        candidate::prepare(&pkg, &installed, &r.mirror, &out, platform, &r.version)?;
        r.prepared = Some(out);
        r.installed = Some(installed);
        Ok(r)
    }

    fn deploy(&self, platform: Platform, n: u8) -> Result<()> {
        self.prepare(platform, n)?.run(false)
    }

    fn assert_version(&self, platform: Platform, n: u8) -> Result<()> {
        let v = format!("6.8.{n}");
        for root in ["server", "mirror"] {
            assert_eq!(latest(&self.path(root), platform.id())?, Some(v.clone()));
            verify_release(&self.path(root), &manifest_at(&self.path(root), platform.id(), &v)?)?;
        }
        if platform.is_windows() {
            let m = manifest_at(&self.path("server"), platform.id(), &v)?;
            let entry = m.files.iter().find(|f| f.slot == "launcher").unwrap();
            assert_eq!(fs::read_to_string(self.path("updater/updater.exe.sha1"))?, entry.sha1);
            verify_blob(&self.path("updater/updater.exe.zst"), entry)?;
        }
        Ok(())
    }
}

fn snapshot(root: &Path) -> Result<BTreeMap<PathBuf, String>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.is_dir() {
            files.extend(snapshot(&path)?);
        } else {
            files.insert(path.clone(), sha(&path)?);
        }
    }
    Ok(files)
}

#[test]
fn dry_run_wrong_platform_missing_updater_and_busy_lock_leave_pointers_alone() -> Result<()> {
    let s = Site::new()?;
    let mut r = s.prepare(WIN, 1)?;
    let before = snapshot(s.0.path())?;
    r.run(true)?;
    r.updater = None;
    assert!(r.run(false).is_err());
    r.platform = LINUX;
    assert!(r.run(false).is_err());
    assert_eq!(snapshot(s.0.path())?, before);
    r.platform = WIN;
    r.updater = Some(s.path("updater"));
    let held = lock(&r.server)?;
    assert!(r.run(false).is_err());
    assert_eq!(latest(&r.server, WIN.id())?, None);
    drop(held);
    r.run(false)?;
    s.assert_version(WIN, 1)
}

#[test]
fn post_switch_failure_resumes_updater_mirror_and_rollback() -> Result<()> {
    let s = Site::new()?;
    s.deploy(WIN, 1)?;
    let r = s.prepare(WIN, 2)?;
    let fail = || bail!("模拟断线");
    assert!(r.run_inner(false, fail).is_err());
    assert_eq!(latest(&r.server, WIN.id())?.as_deref(), Some("6.8.2"));
    assert_eq!(latest(&r.mirror, WIN.id())?.as_deref(), Some("6.8.1"));
    assert!(cleanup(&r.server, false).is_err());
    // Simulate process death after the zst rename but before the new sha1.
    fs::write(s.path("updater/updater.exe.zst"), b"broken")?;
    r.run(false)?;
    r.run(false)?;
    s.assert_version(WIN, 2)?;
    let rollback = s.request(WIN, 1);
    assert!(rollback.run_inner(false, fail).is_err());
    rollback.run(false)?;
    rollback.run(false)?;
    s.assert_version(WIN, 1)?;
    assert!(r.run(false).is_err());
    s.deploy(WIN, 3)?;
    assert_eq!(State::read(&r.server)?.platforms[WIN.id()].previous.as_deref(), Some("6.8.1"));
    s.assert_version(WIN, 3)
}

#[test]
fn rollback_preflight_fails_before_any_change() -> Result<()> {
    let s = Site::new()?;
    s.deploy(WIN, 1)?;
    s.deploy(WIN, 2)?;
    let mut r = s.request(WIN, 1);
    r.updater = None;
    let before = snapshot(s.0.path())?;
    assert!(r.run(false).is_err());
    assert_eq!(before, snapshot(s.0.path())?);
    r.updater = Some(s.path("updater"));
    let m = manifest_at(&r.server, WIN.id(), "6.8.1")?;
    let blob = r.server.join(&payloads(&m)[0]);
    fs::write(blob, b"broken")?;
    let before = snapshot(s.0.path())?;
    assert!(r.run(false).is_err());
    assert_eq!(before, snapshot(s.0.path())?);
    s.assert_version(WIN, 2)
}

#[test]
fn stale_and_conflicting_releases_fail_without_writes() -> Result<()> {
    let s = Site::new()?;
    s.deploy(LINUX, 1)?;
    let r = s.prepare(LINUX, 2)?;
    pointer(&r.server, LINUX.id(), "6.8.9")?;
    let before = snapshot(&r.server)?;
    assert!(r.run(false).is_err());
    assert_eq!(before, snapshot(&r.server)?);
    pointer(&r.server, LINUX.id(), "6.8.1")?;
    let (mut m, _) = read_candidate(r.prepared.as_ref().unwrap(), LINUX, "6.8.2")?;
    let path = r.server.join("linux-x64/6.8.2.json");
    m.files[0].size += 1;
    fs::write(&path, serde_json::to_vec_pretty(&m)?)?;
    let before = snapshot(&r.server)?;
    assert!(r.run(false).is_err());
    assert_eq!(before, snapshot(&r.server)?);
    m.files[0].size -= 1;
    // Both server and mirror may already have the manifest when latest.txt failed.
    fs::write(&path, serde_json::to_vec_pretty(&m)?)?;
    fs::copy(&path, r.mirror.join("linux-x64/6.8.2.json"))?;
    r.run(false)?;
    s.assert_version(LINUX, 2)
}

#[test]
fn cleanup_grace_protects_shared_files_and_restarts_after_reuse() -> Result<()> {
    let s = Site::new()?;
    let root = s.path("server");
    s.deploy(WIN, 1)?;
    s.deploy(LINUX, 1)?;
    s.deploy(LINUX, 2)?;
    s.deploy(LINUX, 3)?;
    let shared = format!("blobs/{}.zst", sha1_hex(&[1; 64]));
    let obsolete = "linux-x64/6.8.1.json";
    let since = State::read(&root)?.unused_since[obsolete];
    assert!(!State::read(&root)?.unused_since.contains_key(&shared));
    let unowned = root.join("blobs/readme.txt");
    fs::write(&unowned, b"mine")?;
    const GRACE: u64 = 72 * 3600;
    cleanup::cleanup_at(&root, false, since + GRACE - 1)?;
    let before = snapshot(&root)?;
    cleanup::cleanup_at(&root, true, since + GRACE)?;
    assert_eq!(before, snapshot(&root)?);
    cleanup::cleanup_at(&root, false, since + GRACE)?;
    assert!(!root.join(obsolete).exists());
    assert!(unowned.exists() && root.join(&shared).is_file());
    s.assert_version(WIN, 1)?;
    s.assert_version(LINUX, 3)?;
    assert!(root.join("linux-x64/6.8.2.json").exists());
    s.deploy(WIN, 2)?;
    s.deploy(WIN, 3)?;
    assert!(State::read(&root)?.unused_since.contains_key(&shared));
    s.deploy(MAC, 1)?;
    assert!(!State::read(&root)?.unused_since.contains_key(&shared));
    cleanup::cleanup_at(&root, false, since + GRACE * 2)?;
    s.assert_version(MAC, 1)?;
    s.assert_version(WIN, 3)?;
    for rel in payloads(&manifest_at(&root, LINUX.id(), "6.8.3")?) {
        assert!(root.join(rel).is_file());
    }
    Ok(())
}

#[test]
fn invalid_pointer_or_pending_switch_blocks_cleanup() -> Result<()> {
    let s = Site::new()?;
    s.deploy(LINUX, 1)?;
    let root = s.path("server");
    fs::write(root.join("linux-x64/latest.txt"), "6.9.9")?;
    let before = snapshot(&root)?;
    assert!(cleanup(&root, false).is_err());
    assert_eq!(before, snapshot(&root)?);
    Ok(())
}

#[test]
fn rollback_preserves_an_older_stable_version_and_excludes_withdrawn_builds() -> Result<()> {
    let site = Site::new()?;
    site.deploy(LINUX, 1)?;
    site.deploy(LINUX, 2)?;
    site.deploy(LINUX, 3)?;
    site.request(LINUX, 2).run(false)?;
    let server = site.path("server");
    let state = State::read(&server)?;
    assert_eq!(state.platforms[LINUX.id()].previous.as_deref(), Some("6.8.1"));
    assert!(state.unused_since.contains_key("linux-x64/6.8.3.json"));
    assert!(!state.unused_since.contains_key("linux-x64/6.8.1.json"));
    site.deploy(LINUX, 4)?;
    site.deploy(LINUX, 5)?;
    site.request(LINUX, 4).run(false)?;
    assert_eq!(State::read(&server)?.platforms[LINUX.id()].previous.as_deref(), Some("6.8.2"));
    Ok(())
}

#[test]
fn unrelated_invalid_platform_defers_cleanup_but_not_deployment() -> Result<()> {
    let site = Site::new()?;
    site.deploy(MAC, 1)?;
    let root = site.path("server");
    pointer(&root, MAC.id(), "9.9.9")?;
    site.deploy(LINUX, 1)?;
    site.assert_version(LINUX, 1)?;
    assert!(cleanup(&root, false).is_err());
    assert_eq!(latest(&root, MAC.id())?.as_deref(), Some("9.9.9"));
    Ok(())
}

#[test]
fn deploy_rejects_mismatched_package_before_writing() -> Result<()> {
    let site = Site::new()?;
    let mut r = site.prepare(WIN, 4)?;
    let before = snapshot(&site.path("server"))?;
    let original = r.installed.clone().unwrap();
    for change in 0..7 {
        let mut bad = original.clone();
        match change {
            0 => bad.version = "6.8.3".into(),
            1 => bad.platform = LINUX.id().into(),
            2 => bad.files[0].slot.push('x'),
            3 => bad.files[0].size += 1,
            4 => bad.files[0].sha1 = "0".repeat(40),
            5 => bad.files[0].path.push('x'),
            _ => bad.files.clear(),
        }
        r.installed = Some(bad);
        for dry in [true, false] {
            assert!(r.run(dry).unwrap_err().to_string().contains("候选"));
            assert_eq!(snapshot(&site.path("server"))?, before);
        }
    }
    Ok(())
}
