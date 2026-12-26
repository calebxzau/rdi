use super::*;
use crate::test_dir::TestDir;
use rdi_modpack::{FileEntry, Item, Kind, Policy};
use sha1::Digest as _;

const JAR: &[u8] = b"PK\x03\x04 signed jar";
const ZIP: &[u8] = b"PK\x03\x04 resource pack";

fn put(root: &Path, path: &str, data: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn fixture(root: &Path) -> InstallManifest {
    let mut manifest: InstallManifest = serde_json::from_slice(include_bytes!(
        "../../../../common/modpack-rs/tests/fixtures/installed.json"
    ))
    .unwrap();
    let item = &mut manifest.content.items[0];
    item.hash = digests::murmur2(JAR).to_string();
    item.file_size = JAR.len() as u64;
    put(root, &item.target_path, JAR);
    put(root, "config/a.txt", b"abc");
    put(root, "saves/地图/level.dat", b"world");
    manifest.content.files.push(FileEntry {
        path: "saves/地图/level.dat".into(),
        sha1: format!("{:x}", sha1::Sha1::digest(b"world")),
        raw_size: 5,
        policy: Policy::IfMissing,
    });
    for (platform, kind, path, hash) in [
        (
            Platform::Modrinth,
            Kind::Respack,
            "resourcepacks/材质.zip",
            format!("{:x}", sha1::Sha1::digest(ZIP)),
        ),
        (
            Platform::GitHub,
            Kind::Shaderpack,
            "shaderpacks/光影.zip",
            format!("{:x}", sha2::Sha256::digest(ZIP)),
        ),
    ] {
        put(root, path, ZIP);
        let id = if platform == Platform::GitHub {
            "author/project"
        } else {
            "123"
        };
        manifest.content.items.push(Item {
            platform,
            kind,
            project_id: id.into(),
            file_id: id.into(),
            hash,
            file_size: ZIP.len() as u64,
            target_path: path.into(),
            slug: "test".into(),
            required: true,
        });
    }
    manifest
}

#[test]
fn published_files_only_and_exact_revision_survive_rename() -> Result<()> {
    let root = TestDir::new("rdipack3-published");
    let originals = root.join("originals");
    let mut official = fixture(&originals);
    put(&originals, "saves/玩家/level.dat", b"player");
    put(&originals, "mods/local.jar", b"local");
    put(&originals, "options.txt", b"private");
    let file = root.join("文件.rdipack3");
    let cancel = Cancellation::default();
    let preview = preview_export(&official, &originals, None, &cancel)?;
    assert_eq!(preview.base.len(), 5);
    assert!(preview.local.is_empty());
    assert_eq!(
        export(&official, &originals, None, &file, &cancel)?,
        preview
    );
    assert_eq!(preview_import(&file)?, preview);
    official.name = "改名".into();
    official.content.items.reverse();
    official.content.files.reverse();
    let staging = root.join("staging");
    let cache = root.join("dlc");
    assert_eq!(
        import(&file, &official, &staging, &cache, &cancel)?,
        preview
    );
    assert_eq!(
        fs::read(staging.join("base/saves/地图/level.dat"))?,
        b"world"
    );
    assert!(!staging.join("base/saves/玩家").exists());
    assert!(!staging.join("base/mods/local.jar").exists());
    assert!(!staging.join("base/options.txt").exists());
    assert!(!staging.join("local").exists());
    for item in &official.content.items {
        let path = cache.join(format!("{}.{}", item.hash, item.platform.cache_suffix()));
        assert_eq!(
            fs::read(path)?,
            fs::read(originals.join(&item.target_path))?
        );
    }
    assert!(import(&file, &official, &staging, &cache, &cancel).is_err());
    official.revision.rev_id += 1;
    assert!(import(&file, &official, &root.join("other"), &cache, &cancel).is_err());
    assert!(!root.join("other").exists());
    Ok(())
}

#[test]
fn selected_local_changes_are_separate_and_private_files_are_skipped() -> Result<()> {
    let root = TestDir::new("rdipack3-local");
    let originals = root.join("originals");
    let official = fixture(&originals);
    let local = root.join("local");
    let paths = [
        "config/a.txt",
        "mods/新.jar",
        "saves/玩家/level.dat",
        "options.txt",
        "config/credentials.toml",
        "config/b.toml",
        "config/jei/foo.cfg",
        "logs/test.log",
    ]
    .map(String::from);
    put(&local, &paths[0], b"changed");
    put(&local, &paths[1], b"custom");
    put(&local, &paths[5], b"password=private");
    let selection = LocalSelection {
        root: &local,
        paths: &paths,
    };
    let file = root.join("test.rdipack3");
    let cancel = Cancellation::default();
    let preview = export(&official, &originals, Some(selection), &file, &cancel)?;
    assert_eq!(preview.local.len(), 2);
    assert_eq!(preview.skipped, paths[2..]);
    let staging = root.join("staging");
    let cache = root.join("dlc");
    let result = import(&file, &official, &staging, &cache, &cancel)?;
    assert_eq!(result.local, preview.local);
    assert_eq!(fs::read(staging.join("base/config/a.txt"))?, b"abc");
    assert_eq!(fs::read(staging.join("local/config/a.txt"))?, b"changed");
    assert_eq!(fs::read(staging.join("local/mods/新.jar"))?, b"custom");
    assert!(!staging.join("local/config/b.toml").exists());
    assert_eq!(fs::read_dir(cache)?.count(), 4);
    let paths = ["mods/abc.jar".to_owned()];
    put(&local, &paths[0], b"replace");
    let selection = LocalSelection {
        root: &local,
        paths: &paths,
    };
    assert!(preview_export(&official, &originals, Some(selection), &cancel).is_err());
    Ok(())
}

#[test]
fn invalid_originals_mismatch_and_cancel_do_not_publish() -> Result<()> {
    let root = TestDir::new("rdipack3-fail");
    let originals = root.join("originals");
    let official = fixture(&originals);
    let file = root.join("test.rdipack3");
    let cancel = Cancellation::default();
    put(&originals, "config/a.txt", b"bad");
    fs::remove_file(originals.join("mods/abc.jar"))?;
    let error = export(&official, &originals, None, &file, &cancel)
        .unwrap_err()
        .to_string();
    assert!(error.contains("mods/abc.jar") && error.contains("config/a.txt"));
    assert!(!file.exists());
    fixture(&originals);
    export(&official, &originals, None, &file, &cancel)?;
    let mut other = official.clone();
    other.content.items[0].hash = "0".into();
    let stage = root.join("stage");
    let cache = root.join("cache");
    assert!(import(&file, &other, &stage, &cache, &cancel).is_err());
    cancel.cancel();
    assert!(import(&file, &official, &stage, &cache, &cancel).is_err());
    assert!(!stage.exists() && !cache.exists());
    Ok(())
}

#[test]
fn malformed_or_tampered_archives_never_populate_dlc() -> Result<()> {
    let root = TestDir::new("rdipack3-invalid");
    let originals = root.join("originals");
    let official = fixture(&originals);
    let file = root.join("original.rdipack3");
    let cancel = Cancellation::default();
    export(&official, &originals, None, &file, &cancel)?;
    let pack = open(&file)?;
    let stage = root.join("stage");
    let cache = root.join("cache");
    let bad = root.join("bad.rdipack3");
    for variant in ["unknown", "extra", "modified"] {
        let mut manifest: serde_json::Value = serde_json::from_slice(pack.reader.manifest())?;
        if variant == "unknown" {
            manifest["format_version"] = 2.into();
        }
        let mut writer = Writer::new(
            File::create(&bad)?,
            &serde_json::to_vec(&manifest)?,
            Limits::new(MAX_PAYLOAD),
        )?;
        for (name, payload) in &pack.files {
            if variant == "modified" && name == "base/saves/地图/level.dat" {
                writer.write_file(name, payload.size, &b"other"[..])?;
            } else {
                writer.write_file(name, payload.size, File::open(originals.join(&name[5..]))?)?;
            }
        }
        if variant == "extra" {
            writer.write_file("base/extra", 0, &b""[..])?;
        }
        writer.finish()?;
        assert!(import(&bad, &official, &stage, &cache, &cancel).is_err());
        assert!(!stage.exists() && !cache.exists());
    }
    fs::copy(&file, root.join("bad.rdipack2"))?;
    assert!(preview_import(&root.join("bad.rdipack2")).is_err());
    Ok(())
}
