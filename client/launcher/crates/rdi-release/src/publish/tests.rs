use super::*;
use crate::pack::{self, Item, Source, write_package};

fn publish(package: &Path, mirror: &Path, keep: usize) -> Result<Report> {
    publish_package(package, &pack::verify(package)?, mirror, keep)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("rdi-publish-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("测试临时目录清理失败 {}: {error}", self.0.display());
        }
    }
}

/// Bytes zstd cannot shrink, so a patch is far smaller than the blob only when the base helps.
fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(2654435761).wrapping_add(1);
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

/// The launcher of build `n`: the same noise with a few changed bytes.
fn launcher(n: u8) -> Vec<u8> {
    let mut bytes = noise(7, 200_000);
    bytes[5000..5010].fill(n);
    bytes.extend_from_slice(&[n; 16]);
    bytes
}

fn package_for(dir: &Path, platform: Platform, version: &str, exe: Vec<u8>, catalog: &[u8]) -> PathBuf {
    let items = vec![
        Item { path: "runtime/mod_catalog.db".into(), slot: "mod-catalog".into(), source: Source::Bytes(catalog.to_vec()) },
        Item { path: platform.launcher_entry().into(), slot: "launcher".into(), source: Source::Bytes(exe) },
    ];
    let out = dir.join(format!("pkg/{platform}/{version}/client.tar.zst"));
    write_package(&items, platform, version, &out).unwrap();
    out
}

fn package(dir: &Path, version: &str, exe: Vec<u8>, catalog: &[u8]) -> PathBuf {
    package_for(dir, Platform::WindowsX64, version, exe, catalog)
}

fn read_manifest_for(mirror: &Path, platform: Platform, version: &str) -> Manifest {
    serde_json::from_slice(&std::fs::read(mirror.join(format!("{platform}/{version}.json"))).unwrap()).unwrap()
}

fn read_manifest(mirror: &Path, version: &str) -> Manifest {
    read_manifest_for(mirror, Platform::WindowsX64, version)
}

fn file<'a>(manifest: &'a Manifest, path: &str) -> &'a ManifestFile {
    manifest.files.iter().find(|f| f.path == path).unwrap()
}

#[test]
fn first_release_has_blobs_and_no_patches() {
    let dir = TempDir::new("first");
    let mirror = dir.0.join("launcher");
    let report = publish(&package(&dir.0, "6.8.0", launcher(1), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    assert_eq!(report.new_blobs.len(), 2);
    assert!(report.patches.is_empty() && report.archived.is_empty());
    assert_eq!(std::fs::read_to_string(mirror.join("windows-x64/latest.txt")).unwrap(), "6.8.0\n");
    let manifest = read_manifest(&mirror, "6.8.0");
    assert_eq!(manifest, report.manifest);
    for f in &manifest.files {
        let blob = mirror.join(format!("blobs/{}.zst", f.sha1));
        assert_eq!(std::fs::metadata(&blob).unwrap().len(), f.zst_size);
        let mut out = HashingWriter::new(std::io::sink());
        decode_blob(File::open(&blob).unwrap(), &mut out).unwrap();
        assert_eq!(out.finish().1, f.sha1);
    }
    let leftovers: Vec<_> = walk(&mirror).into_iter().filter(|p| p.to_string_lossy().ends_with(".partial")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn next_release_patches_changed_files_and_reuses_unchanged_blobs() {
    let dir = TempDir::new("next");
    let mirror = dir.0.join("launcher");
    publish(&package(&dir.0, "6.8.0", launcher(1), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    let report = publish(&package(&dir.0, "6.8.1", launcher(2), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    assert_eq!(report.new_blobs, ["start.exe"]);
    let old = file(&read_manifest(&mirror, "6.8.0"), "start.exe").clone();
    let manifest = read_manifest(&mirror, "6.8.1");
    let exe = file(&manifest, "start.exe");
    assert_eq!(exe.patches.len(), 1);
    assert_eq!(exe.patches[0].from, old.sha1);
    assert!(exe.patches[0].size * 10 < exe.zst_size, "{} vs {}", exe.patches[0].size, exe.zst_size);
    assert!(file(&manifest, "runtime/mod_catalog.db").patches.is_empty());

    let patch = mirror.join(format!("patches/{}-{}.zst", old.sha1, exe.sha1));
    let mut out = Vec::new();
    decode_patch(&launcher(1), File::open(patch).unwrap(), &mut out).unwrap();
    assert_eq!(out, launcher(2));
    assert_eq!(std::fs::read_to_string(mirror.join("windows-x64/latest.txt")).unwrap(), "6.8.1\n");
}

#[test]
fn matching_content_in_two_slots_shares_blob_and_patch() -> Result<()> {
    let dir = TempDir::new("same-content");
    let mirror = dir.0.join("launcher");
    publish(&package(&dir.0, "6.8.0", launcher(0), &launcher(0)), &mirror, KEEP_VERSIONS)?;
    let report = publish(&package(&dir.0, "6.8.1", launcher(1), &launcher(1)), &mirror, KEEP_VERSIONS)?;
    assert_eq!(report.new_blobs, ["runtime/mod_catalog.db"]);
    assert!(matches!(report.patches[0].outcome, PatchOutcome::Made(_)));
    assert!(matches!(report.patches[1].outcome, PatchOutcome::Reused(_)));
    assert_eq!(report.manifest.files[0].patches, report.manifest.files[1].patches);
    assert_eq!(walk(&mirror.join(PATCHES_DIR)).len(), 1);
    Ok(())
}

#[test]
fn versions_must_grow() {
    let dir = TempDir::new("grow");
    let mirror = dir.0.join("launcher");
    publish(&package(&dir.0, "6.8.1", launcher(1), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    for version in ["6.8.1", "6.8.0"] {
        let error = publish(&package(&dir.0, version, launcher(2), b"catalog"), &mirror, KEEP_VERSIONS).unwrap_err();
        assert!(format!("{error:#}").contains("不高于"), "{error:#}");
    }
    assert_eq!(std::fs::read_to_string(mirror.join("windows-x64/latest.txt")).unwrap(), "6.8.1\n");
}

#[test]
fn a_patch_not_under_80_percent_is_dropped() {
    let dir = TempDir::new("large");
    let mirror = dir.0.join("launcher");
    publish(&package(&dir.0, "6.8.0", noise(1, 100_000), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    let report = publish(&package(&dir.0, "6.8.1", noise(2, 100_000), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    assert!(matches!(report.patches[0].outcome, PatchOutcome::TooLarge { .. }));
    assert!(file(&read_manifest(&mirror, "6.8.1"), "start.exe").patches.is_empty());
    assert!(!mirror.join("patches").exists() || std::fs::read_dir(mirror.join("patches")).unwrap().next().is_none());
}

#[test]
fn patches_cover_distinct_contents_beyond_three_releases() {
    let dir = TempDir::new("bases");
    let mirror = dir.0.join("launcher");
    // 6.8.2 repeats 6.8.1's launcher, so 6.8.5 has four distinct bases.
    for (version, n) in [("6.8.0", 0), ("6.8.1", 1), ("6.8.2", 1), ("6.8.3", 2), ("6.8.4", 3), ("6.8.5", 4)] {
        publish(&package(&dir.0, version, launcher(n), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    }
    let sha1 = |n| sha1_hex(&launcher(n));
    let froms: Vec<String> = file(&read_manifest(&mirror, "6.8.5"), "start.exe").patches.iter().map(|p| p.from.clone()).collect();
    assert_eq!(froms, [sha1(3), sha1(2), sha1(1), sha1(0)]);
    // An unchanged launcher still names the patch from the build before, for players on 6.8.0.
    let same: Vec<String> = file(&read_manifest(&mirror, "6.8.2"), "start.exe").patches.iter().map(|p| p.from.clone()).collect();
    assert_eq!(same, [sha1(0)]);
}

#[test]
fn corrupt_parallel_base_leaves_no_candidate_or_partial_patch() -> Result<()> {
    let dir = TempDir::new("bad-base");
    let mirror = dir.0.join("launcher");
    for n in 0..3 {
        publish(&package(&dir.0, &format!("6.8.{n}"), launcher(n), b"catalog"), &mirror, KEEP_VERSIONS)?;
    }
    let base = sha1_hex(&launcher(1));
    std::fs::write(mirror.join(BLOBS_DIR).join(format!("{base}.zst")), b"broken")?;
    let pkg = package(&dir.0, "6.8.3", launcher(3), b"catalog");
    let before = snapshot(&dir.0);
    let out = dir.0.join("prepared");
    let err = prepare(&pkg, &pack::verify(&pkg)?, &mirror, &out, Platform::WindowsX64, "6.8.3").unwrap_err();
    assert!(format!("{err:#}").contains(&base));
    assert!(!out.exists());
    assert_eq!(snapshot(&dir.0), before);
    Ok(())
}

#[test]
fn retention_archives_old_versions_and_unreferenced_files() {
    let dir = TempDir::new("retain");
    let mirror = dir.0.join("launcher");
    for (version, n) in [("6.8.0", 0), ("6.8.1", 1), ("6.8.2", 2)] {
        publish(&package(&dir.0, version, launcher(n), b"catalog"), &mirror, 2).unwrap();
    }
    let report = publish(&package(&dir.0, "6.8.3", launcher(3), b"catalog"), &mirror, 2).unwrap();
    let archive = dir.0.join("launcher-archive/6.8.3");
    let sha1 = |n| sha1_hex(&launcher(n));
    // 6.8.1 leaves with its blob and its patch from 6.8.0. 6.8.2 stays, so its patches from 6.8.0
    // and 6.8.1 stay too, although those bases' blobs are gone.
    let mut expected = vec![
        archive.join("windows-x64/6.8.1.json"),
        archive.join(format!("blobs/{}.zst", sha1(1))),
        archive.join(format!("patches/{}-{}.zst", sha1(0), sha1(1))),
    ];
    // 6.8.0 left at 6.8.2 already; its blob too, since no kept manifest named it.
    assert!(dir.0.join("launcher-archive/6.8.2/windows-x64/6.8.0.json").is_file());
    assert!(dir.0.join(format!("launcher-archive/6.8.2/blobs/{}.zst", sha1(0))).is_file());
    assert!(mirror.join(format!("patches/{}-{}.zst", sha1(0), sha1(2))).is_file());
    // 6.8.0 is no longer a base for 6.8.3.
    let froms: Vec<String> = file(&read_manifest(&mirror, "6.8.3"), "start.exe").patches.iter().map(|p| p.from.clone()).collect();
    assert_eq!(froms, [sha1(2), sha1(1)]);
    let mut archived = report.archived.clone();
    archived.sort();
    expected.sort();
    assert_eq!(archived, expected);
    for path in &expected {
        assert!(path.is_file(), "{}", path.display());
    }
    // What stays still serves 6.8.2 and 6.8.3 whole, and every patch they name.
    for version in ["6.8.2", "6.8.3"] {
        for f in &read_manifest(&mirror, version).files {
            assert!(mirror.join(format!("blobs/{}.zst", f.sha1)).is_file());
        }
    }
    for patch in &file(&read_manifest(&mirror, "6.8.3"), "start.exe").patches {
        assert!(mirror.join(format!("patches/{}-{}.zst", patch.from, sha1(3))).is_file());
    }
}

#[test]
fn retention_keeps_the_version_latest_txt_names() {
    let dir = TempDir::new("rollback");
    let mirror = dir.0.join("launcher");
    for (version, n) in [("6.8.0", 0), ("6.8.1", 1), ("6.8.2", 2)] {
        publish(&package(&dir.0, version, launcher(n), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    }
    // The owner rolled players back to 6.8.0 by hand.
    std::fs::write(mirror.join("windows-x64/latest.txt"), "6.8.0\n").unwrap();
    let archived = retain(&mirror, "test", 1).unwrap();
    assert!(mirror.join("windows-x64/6.8.0.json").is_file());
    assert!(mirror.join("windows-x64/6.8.2.json").is_file());
    assert!(!mirror.join("windows-x64/6.8.1.json").exists());
    assert!(archived.contains(&dir.0.join("launcher-archive/test/windows-x64/6.8.1.json")));
    assert!(mirror.join(format!("blobs/{}.zst", sha1_hex(&launcher(0)))).is_file());
}

#[test]
fn archiving_never_overwrites() {
    let dir = TempDir::new("unique");
    let from = dir.0.join("a.txt");
    let to = dir.0.join("archive/a.txt");
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::fs::write(&to, "old").unwrap();
    std::fs::write(&from, "new").unwrap();
    let moved = move_unique(&from, &to).unwrap();
    assert_eq!(moved, dir.0.join("archive/a.txt.1"));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "old");
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), "new");
}

/// What Compose's `UpdaterUpdater` does with the pair: zstd-jni with its default window limit.
fn served_updater(dir: &Path) -> (Vec<u8>, String) {
    let mut exe = Vec::new();
    std::io::copy(&mut zstd::stream::read::Decoder::new(File::open(dir.join(UPDATER_ZST)).unwrap()).unwrap(), &mut exe)
        .unwrap();
    (exe, std::fs::read_to_string(dir.join(UPDATER_SHA1)).unwrap())
}

#[test]
fn the_updater_pair_is_the_launcher_and_its_sha1() {
    let dir = TempDir::new("updater");
    let mirror = dir.0.join("launcher");
    let updaters = dir.0.join("updaters");
    let report = publish(&package(&dir.0, "6.8.0", launcher(1), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    let written = write_updater(&mirror, &report.manifest, &updaters).unwrap();
    assert_eq!(written, UpdaterReport { sha1: sha1_hex(&launcher(1)), archived: None });
    let (exe, sha1) = served_updater(&updaters);
    assert_eq!(exe, launcher(1));
    assert_eq!(sha1, sha1_hex(&launcher(1)));
    let leftovers: Vec<_> = walk(&updaters).into_iter().filter(|p| p.to_string_lossy().ends_with(".partial")).collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn the_updater_pair_it_replaces_is_kept() {
    let dir = TempDir::new("updater-keep");
    let mirror = dir.0.join("launcher");
    let updaters = dir.0.join("updaters");
    // The Compose-era start.exe, as the master has it today.
    let compose = b"old start.exe".to_vec();
    std::fs::create_dir_all(&updaters).unwrap();
    std::fs::write(updaters.join(UPDATER_ZST), zstd::encode_all(compose.as_slice(), 3).unwrap()).unwrap();
    std::fs::write(updaters.join(UPDATER_SHA1), format!("{}\n", sha1_hex(&compose).to_uppercase())).unwrap();
    let old_zst = std::fs::read(updaters.join(UPDATER_ZST)).unwrap();

    let first = publish(&package(&dir.0, "6.8.0", launcher(1), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    let written = write_updater(&mirror, &first.manifest, &updaters).unwrap();
    let kept = updaters.join(UPDATER_ARCHIVE_DIR).join(sha1_hex(&compose));
    assert_eq!(written.archived.as_deref(), Some(kept.as_path()));
    assert_eq!(std::fs::read(kept.join(UPDATER_ZST)).unwrap(), old_zst);
    assert_eq!(std::fs::read_to_string(kept.join(UPDATER_SHA1)).unwrap(), sha1_hex(&compose));
    assert_eq!(served_updater(&updaters).0, launcher(1));

    // The same release again keeps nothing new; the next one keeps 6.8.0's launcher.
    assert_eq!(write_updater(&mirror, &first.manifest, &updaters).unwrap().archived, None);
    let second = publish(&package(&dir.0, "6.8.1", launcher(2), b"catalog"), &mirror, KEEP_VERSIONS).unwrap();
    write_updater(&mirror, &second.manifest, &updaters).unwrap();
    assert_eq!(served_updater(&updaters), (launcher(2), sha1_hex(&launcher(2))));
    let mut archived: Vec<_> = std::fs::read_dir(updaters.join(UPDATER_ARCHIVE_DIR))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    archived.sort();
    let mut expected = vec![sha1_hex(&compose), sha1_hex(&launcher(1))];
    expected.sort();
    assert_eq!(archived, expected);
}

#[test]
fn three_platforms_publish_independently_share_blobs_and_restore_patches() {
    let dir = TempDir::new("multi-platform");
    let mirror = dir.0.join("launcher");
    let updaters = dir.0.join("updaters");
    let shared_catalog = b"shared-mod-catalog-v1";
    let updated_catalog = b"shared-mod-catalog-v2";

    let bin = |seed: u32, rev: u8| -> Vec<u8> {
        let mut bytes = noise(seed, 160_000);
        bytes[4096..4112].fill(rev);
        bytes
    };

    // Publish version A (6.8.5) for all 3 platforms: same version across platforms is allowed.
    let win_a = publish(&package_for(&dir.0, Platform::WindowsX64, "6.8.5", bin(11, 1), shared_catalog), &mirror, KEEP_VERSIONS).unwrap();
    write_updater(&mirror, &win_a.manifest, &updaters).unwrap();
    let lin_a = publish(&package_for(&dir.0, Platform::LinuxX64, "6.8.5", bin(22, 1), shared_catalog), &mirror, KEEP_VERSIONS).unwrap();
    let mac_a = publish(&package_for(&dir.0, Platform::MacosArm64, "6.8.5", bin(33, 1), shared_catalog), &mirror, KEEP_VERSIONS).unwrap();

    // Shared catalog blob is written once by Windows, then reused by Linux and macOS.
    assert!(win_a.new_blobs.contains(&"runtime/mod_catalog.db".to_owned()));
    assert_eq!(lin_a.new_blobs, ["start"]);
    assert_eq!(mac_a.new_blobs, ["start"]);

    // Unix packages explicitly reject --updater.
    assert!(write_updater(&mirror, &lin_a.manifest, &updaters).is_err());
    assert!(write_updater(&mirror, &mac_a.manifest, &updaters).is_err());

    // Strict growth within a platform.
    assert!(publish(&package_for(&dir.0, Platform::LinuxX64, "6.8.5", bin(22, 2), shared_catalog), &mirror, KEEP_VERSIONS).is_err());

    // Publish version B (6.8.6) for Linux only: Windows and macOS pointers & Windows updater stay intact.
    let lin_b = publish(&package_for(&dir.0, Platform::LinuxX64, "6.8.6", bin(22, 2), updated_catalog), &mirror, KEEP_VERSIONS).unwrap();
    assert_eq!(std::fs::read_to_string(mirror.join("windows-x64/latest.txt")).unwrap(), "6.8.5\n");
    assert_eq!(std::fs::read_to_string(mirror.join("linux-x64/latest.txt")).unwrap(), "6.8.6\n");
    assert_eq!(std::fs::read_to_string(mirror.join("macos-arm64/latest.txt")).unwrap(), "6.8.5\n");
    assert_eq!(served_updater(&updaters).1, sha1_hex(&bin(11, 1)));

    // Verify Linux patch decodes cleanly from A to B.
    let lin_entry = file(&lin_b.manifest, "start");
    assert_eq!(lin_entry.patches.len(), 1);
    let patch_path = mirror.join(format!("patches/{}-{}.zst", lin_entry.patches[0].from, lin_entry.sha1));
    let mut restored = Vec::new();
    decode_patch(&bin(22, 1), File::open(&patch_path).unwrap(), &mut restored).unwrap();
    assert_eq!(restored, bin(22, 2));

    // Publish version B (6.8.6) for Windows and macOS too and verify patches decode cleanly.
    let win_b = publish(&package_for(&dir.0, Platform::WindowsX64, "6.8.6", bin(11, 2), updated_catalog), &mirror, KEEP_VERSIONS).unwrap();
    let mac_b = publish(&package_for(&dir.0, Platform::MacosArm64, "6.8.6", bin(33, 2), updated_catalog), &mirror, KEEP_VERSIONS).unwrap();
    for (manifest, base, target) in [
        (&win_b.manifest, bin(11, 1), bin(11, 2)),
        (&mac_b.manifest, bin(33, 1), bin(33, 2)),
    ] {
        let entry_name = Platform::parse(&manifest.platform).unwrap().launcher_entry();
        let entry = file(manifest, entry_name);
        assert_eq!(entry.patches.len(), 1);
        let p = mirror.join(format!("patches/{}-{}.zst", entry.patches[0].from, entry.sha1));
        let mut out = Vec::new();
        decode_patch(&base, File::open(&p).unwrap(), &mut out).unwrap();
        assert_eq!(out, target);
    }

    // Cross-platform retention keeps shared blobs still referenced by another platform.
    publish(&package_for(&dir.0, Platform::LinuxX64, "6.8.7", bin(22, 3), updated_catalog), &mirror, 1).unwrap();
    // macOS still keeps 6.8.6 (with updated_catalog); Windows 6.8.5 was archived when keep=1,
    // wait: keep=1 applies per platform, so Linux keeps 6.8.7, Windows keeps 6.8.6, macOS keeps 6.8.6.
    // The shared updated_catalog blob must stay in blobs/ because all 3 platforms still reference it.
    assert!(mirror.join(format!("blobs/{}.zst", sha1_hex(updated_catalog))).is_file());
    assert!(read_manifest_for(&mirror, Platform::LinuxX64, "6.8.7").validate("linux-x64").is_ok());
    assert!(read_manifest_for(&mirror, Platform::MacosArm64, "6.8.6").validate("macos-arm64").is_ok());
    assert!(read_manifest_for(&mirror, Platform::WindowsX64, "6.8.6").validate("windows-x64").is_ok());
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

fn snapshot(root: &Path) -> Vec<(PathBuf, String)> {
    let mut files: Vec<_> = walk(root).into_iter().map(|p| {
        let hash = sha1_hex(&std::fs::read(&p).unwrap());
        (p, hash)
    }).collect();
    files.sort();
    files
}

#[test]
fn preparation_is_repeatable_and_never_mutates_the_source() -> Result<()> {
    let dir = TempDir::new("prepare");
    let mirror = dir.0.join("launcher");
    let out = dir.0.join("候选 1");
    let win = Platform::WindowsX64;
    publish(&package(&dir.0, "6.8.0", launcher(0), b"catalog"), &mirror, KEEP_VERSIONS)?;
    let before = snapshot(&mirror);
    let pkg = package(&dir.0, "6.8.1", launcher(1), b"catalog");
    let installed = pack::verify(&pkg)?;
    assert!(prepare(&pkg, &installed, &mirror, &out, win, "6.8.2").is_err());
    assert!(prepare(&pkg, &installed, &mirror, &out, Platform::LinuxX64, "6.8.1").is_err());
    assert!(prepare(&pkg, &installed, &mirror, &mirror.join("bad"), win, "6.8.1").is_err());
    assert!(!out.exists());
    let m = prepare(&pkg, &installed, &mirror, &out, win, "6.8.1")?;
    assert_eq!(walk(&out.join(BLOBS_DIR)).len(), 1);
    assert_eq!(walk(&out.join(PATCHES_DIR)).len(), 1);
    assert!(!out.join("windows-x64/latest.txt").exists());
    let staged = snapshot(&out);
    assert_eq!(prepare(&pkg, &installed, &mirror, &out, win, "6.8.1")?, m);
    let other = package(&dir.0, "6.8.1", launcher(2), b"catalog");
    assert!(prepare(&other, &pack::verify(&other)?, &mirror, &out, win, "6.8.1").is_err());
    assert_eq!(staged, snapshot(&out));
    assert_eq!(before, snapshot(&mirror));
    std::fs::remove_dir_all(&out)?;
    assert_eq!(before, snapshot(&mirror));
    Ok(())
}

#[test]
fn prepared_publish_checks_the_base_and_every_file_before_copying() -> Result<()> {
    let dir = TempDir::new("preflight");
    let mirror = dir.0.join("launcher");
    let out = dir.0.join("prepared");
    let win = Platform::WindowsX64;
    for n in 0..2 {
        publish(&package(&dir.0, &format!("6.8.{n}"), launcher(n), b"catalog"), &mirror, KEEP_VERSIONS)?;
    }
    let pkg = package(&dir.0, "6.8.2", launcher(2), b"catalog");
    let m = prepare(&pkg, &pack::verify(&pkg)?, &mirror, &out, win, "6.8.2")?;
    let commit = || publish_prepared(&out, &mirror, win, "6.8.2");
    let pointer = mirror.join("windows-x64/latest.txt");
    std::fs::write(&pointer, "6.8.0\n")?;
    let rolled = snapshot(&mirror);
    assert!(commit().is_err());
    assert_eq!(rolled, snapshot(&mirror));
    std::fs::write(&pointer, "6.8.1\n")?;
    let before = snapshot(&mirror);
    for path in walk(&out) {
        let original = std::fs::read(&path)?;
        std::fs::write(&path, vec![0; original.len()])?;
        assert!(commit().is_err(), "{}", path.display());
        assert_eq!(before, snapshot(&mirror));
        std::fs::write(&path, original)?;
    }
    // A prior attempt copied a blob but never switched latest.txt.
    let first = walk(&out.join(BLOBS_DIR)).pop().unwrap();
    std::fs::copy(&first, mirror.join(BLOBS_DIR).join(first.file_name().unwrap()))?;
    assert_eq!(commit()?.manifest, m);
    let after = snapshot(&mirror);
    assert_eq!(commit()?.manifest, m);
    assert_eq!(after, snapshot(&mirror));
    assert_eq!(read_manifest(&mirror, "6.8.2"), m);
    assert_eq!(std::fs::read_to_string(pointer)?, "6.8.2\n");
    std::fs::write(mirror.join(BLOBS_DIR).join(first.file_name().unwrap()), b"bad")?;
    assert!(commit().is_err());
    Ok(())
}

#[test]
fn twenty_bases_survive_the_twenty_first_release_as_direct_patches() -> Result<()> {
    let dir = TempDir::new("twenty");
    let mirror = dir.0.join("launcher");
    let out = dir.0.join("prepared");
    let win = Platform::WindowsX64;
    // Seed independent historical releases without generating every intermediate patch.
    let mut bases = vec![];
    for n in 0..20 {
        let version = format!("6.8.{n}");
        let bytes = launcher(n);
        bases.push(sha1_hex(&bytes));
        let pkg = package(&dir.0, &version, bytes, b"catalog");
        let m = build(&pkg, &pack::verify(&pkg)?, &mirror, &mirror, &[])?.manifest;
        write_atomic(&mirror.join(format!("{win}/{version}.json")), |w| w.write_all(&serde_json::to_vec(&m)?))?;
    }
    std::fs::write(mirror.join("windows-x64/latest.txt"), "6.8.19\n")?;
    let pkg = package(&dir.0, "6.8.20", launcher(20), b"catalog");
    let m = prepare(&pkg, &pack::verify(&pkg)?, &mirror, &out, win, "6.8.20")?;
    let exe = file(&m, "start.exe");
    assert_eq!(exe.patches.len(), 20);
    assert!(exe.patches.iter().map(|p| &p.from).eq(bases.iter().rev()));
    assert!(!dir.0.join(ARCHIVE_DIR).exists());
    let report = publish_prepared(&out, &mirror, win, "6.8.20")?;
    assert_eq!(read_manifests(&mirror.join(win.id()), win.id())?.len(), 20);
    assert!(report.archived.contains(&dir.0.join("launcher-archive/6.8.20/windows-x64/6.8.0.json")));
    assert!(publish_prepared(&out, &mirror, win, "6.8.20")?.archived.is_empty());
    let patch = mirror.join(format!("patches/{}-{}.zst", bases[0], exe.sha1));
    let mut restored = Vec::new();
    decode_patch(&launcher(0), File::open(patch)?, &mut restored)?;
    assert_eq!(restored, launcher(20));
    Ok(())
}
