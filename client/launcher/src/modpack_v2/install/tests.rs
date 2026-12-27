use super::*;
use crate::test_dir::TestDir;
use rdi_modpack::{Content, FileEntry};
use sha1::{Digest as _, Sha1};

pub(super) fn revision() -> Revision {
    Revision {
        modpack_id: Uuid::now_v7(),
        version_id: Uuid::now_v7(),
        rev_id: 1,
    }
}

pub(super) fn manifest(revision: Revision, files: &[(&str, &[u8], Policy)]) -> InstallManifest {
    InstallManifest {
        revision,
        name: "test".into(),
        version_name: "1".into(),
        content: Content {
            mc_version: "1.21.1".into(),
            loader: "neoforge".into(),
            loader_version: "21.1.265".into(),
            items: vec![],
            files: files
                .iter()
                .map(|(path, bytes, policy)| FileEntry {
                    path: (*path).into(),
                    sha1: format!("{:x}", Sha1::digest(bytes)),
                    raw_size: bytes.len() as u64,
                    policy: *policy,
                })
                .collect(),
        },
    }
}

pub(super) fn put(root: &Path, path: &str, data: &[u8]) -> Result<()> {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, data)?;
    Ok(())
}

#[test]
fn v2_zstd_jni_keeps_pinned_dm_and_export_originals() -> Result<()> {
    use crate::modpack_v2::zstd_jni;
    let root = TestDir::new("v2-jni-pin");
    let stage = root.join("stage");
    let rev = revision();
    let file = "mods/structures.jar";
    let bytes = zstd_jni::test_jar()?;
    let first = manifest(rev, &[(file, &bytes, Policy::Managed)]);
    put(&stage, file, &bytes)?;
    let main = install(&root, &first, &stage, false, &[])?;
    let cancel = Cancellation::default();
    {
        let _active = zstd_jni::Run::start(&main, &cancel, &|_| {})?;
        assert_ne!(fs::read(main.join(file))?, bytes);
        assert!(install(&root, &first, &stage, false, &[]).is_err());
    }
    let next = manifest(
        Revision { rev_id: 2, ..rev },
        &[(file, b"new", Policy::Managed)],
    );
    put(&stage, file, b"new")?;
    install(&root, &next, &stage, false, &[rev])?;
    let dm = select(&root, rev, true)?;
    assert_ne!(dm, main);
    {
        let _active = zstd_jni::Run::start(&dm, &cancel, &|_| {})?;
        assert_ne!(fs::read(dm.join(file))?, bytes);
        assert_eq!(fs::read(main.join(file))?, b"new");
    }
    assert_eq!(fs::read(dm.join(file))?, bytes);
    crate::rdipack3::preview_export(&first, &dm, None, &cancel)?;
    Ok(())
}

#[test]
fn update_preserves_whole_world_and_pinned_copy() -> Result<()> {
    let root = TestDir::new("modpack-v2-upgrade");
    let stage = root.join("stage");
    let old = revision();
    let next = Revision { rev_id: 2, ..old };
    let first = manifest(
        old,
        &[
            ("mods/a.jar", b"v1", Policy::Managed),
            ("config/player.txt", b"original", Policy::IfMissing),
            ("saves/World/level.dat", b"world", Policy::IfMissing),
        ],
    );
    put(&stage, "mods/a.jar", b"v1")?;
    put(&stage, "config/player.txt", b"original")?;
    put(&stage, "saves/World/level.dat", b"world")?;
    let main = install(&root, &first, &stage, false, &[])?;
    assert_eq!(select(&root, old, true)?, main);
    put(&main, "config/player.txt", b"player")?;
    put(&main, "saves/World/level.dat", b"played")?;
    let update = manifest(
        next,
        &[
            ("mods/a.jar", b"v2", Policy::Managed),
            ("config/player.txt", b"changed", Policy::IfMissing),
            ("saves/World/level.dat", b"world", Policy::IfMissing),
            ("saves/World/new.dat", b"world", Policy::IfMissing),
        ],
    );
    put(&stage, "mods/a.jar", b"v2")?;
    assert_eq!(install(&root, &update, &stage, false, &[old])?, main);
    assert_eq!(fs::read(main.join("config/player.txt"))?, b"player");
    assert_eq!(fs::read(main.join("saves/World/level.dat"))?, b"played");
    assert!(!main.join("saves/World/new.dat").exists());
    let copy = select(&root, old, true)?;
    assert_eq!(copy, dm_dir(&root, old));
    assert_eq!(fs::read(copy.join("mods/a.jar"))?, b"v1");
    assert!(!copy.join("saves").exists());
    assert!(!copy.join("config/player.txt").exists());
    put(&copy, "mods/a.jar", b"independent")?;
    assert_eq!(fs::read(main.join("mods/a.jar"))?, b"v2");
    Ok(())
}

#[test]
fn failed_prepare_keeps_old_revision_and_repair_backs_up_modifications() -> Result<()> {
    let root = TestDir::new("modpack-v2-repair");
    let stage = root.join("stage");
    let old = revision();
    let first = manifest(old, &[("mods/a.jar", b"v1", Policy::Managed)]);
    put(&stage, "mods/a.jar", b"v1")?;
    let main = install(&root, &first, &stage, false, &[])?;
    put(&main, "mods/a.jar", b"local")?;
    put(&main, "mods/other.jar", b"player")?;
    let next = manifest(
        Revision { rev_id: 2, ..old },
        &[
            ("mods/a.jar", b"v2", Policy::Managed),
            ("mods/missing.jar", b"missing", Policy::Managed),
        ],
    );
    put(&stage, "mods/a.jar", b"v2")?;
    assert!(install(&root, &next, &stage, false, &[]).is_err());
    assert_eq!(installed(&main)?, Some(first));
    assert_eq!(fs::read(main.join("mods/a.jar"))?, b"local");
    put(&stage, "mods/missing.jar", b"missing")?;
    install(&root, &next, &stage, false, &[])?;
    let backup = fs::read_dir(main.join(".rdi/v2-backups"))?
        .next()
        .unwrap()?
        .path();
    assert_eq!(fs::read(backup.join("mods/a.jar"))?, b"local");
    assert_eq!(fs::read(main.join("mods/other.jar"))?, b"player");
    let third = manifest(
        Revision { rev_id: 3, ..old },
        &[("mods/a.jar", b"v2", Policy::Managed)],
    );
    remove(&stage.join("mods/a.jar"))?;
    install(&root, &third, &stage, false, &[])?;
    assert!(!main.join("mods/missing.jar").exists());
    assert_eq!(installed(&main)?, Some(third));
    Ok(())
}

#[test]
fn dm_gc_requires_complete_online_recheck_and_only_removes_matching_managed_files() -> Result<()> {
    let root = TestDir::new("modpack-v2-gc");
    let rev = revision();
    let manifest = manifest(
        rev,
        &[
            ("mods/a.jar", b"managed", Policy::Managed),
            ("mods/b.jar", b"managed", Policy::Managed),
        ],
    );
    let stage = root.join("stage");
    put(&stage, "mods/a.jar", b"managed")?;
    put(&stage, "mods/b.jar", b"managed")?;
    let dir = install(&root, &manifest, &stage, true, &[])?;
    put(&dir, "mods/b.jar", b"custom")?;
    put(&dir, "saves/World/level.dat", b"played")?;
    let sessions = Sessions::default();
    let collect =
        |now, bound, recheck| collect_dm(&sessions, &root, rev, now, bound, || Ok(recheck));
    assert!(!collect(1, Some(false), None)?);
    assert!(!collect(1 + RETENTION_SECONDS, None, Some(false))?);
    assert!(!collect(1 + RETENTION_SECONDS, Some(false), Some(true))?);
    assert!(!collect(2 + RETENTION_SECONDS, Some(false), Some(false))?);
    assert!(!collect(
        1 + 2 * RETENTION_SECONDS,
        Some(false),
        Some(false)
    )?);
    assert!(collect(
        2 + 2 * RETENTION_SECONDS,
        Some(false),
        Some(false)
    )?);
    assert!(installed(&dir)?.is_none());
    assert!(!dir.join("mods/a.jar").exists());
    assert_eq!(fs::read(dir.join("mods/b.jar"))?, b"custom");
    assert_eq!(fs::read(dir.join("saves/World/level.dat"))?, b"played");
    Ok(())
}

#[test]
fn lease_prevents_concurrent_updates() -> Result<()> {
    let root = TestDir::new("modpack-v2-lock");
    let rev = revision();
    let manifest = manifest(rev, &[]);
    let sessions = Sessions::default();
    let main = main_dir(&root, rev.version_id);
    let id = main.file_name().unwrap().to_str().unwrap();
    let _lease = sessions.reserve_pack_mutation(&[id], MutationKind::Install)?;
    assert!(install_with_sessions(&sessions, &root, &manifest, &root, false, &[]).is_err());
    let _lock = lock(&root, rev.version_id)?;
    assert!(install(&root, &manifest, &root, false, &[]).is_err());
    Ok(())
}

#[test]
fn import_cannot_replace_an_existing_instance() -> Result<()> {
    let root = TestDir::new("mpv2-import-no-replace");
    let versions = root.join("versions");
    let staging = root.join("staging");
    let rev = revision();
    let m = manifest(rev, &[("config/settings.txt", b"new", Policy::Managed)]);
    put(&staging, "config/settings.txt", b"new")?;
    let sessions = Sessions::default();
    let dir = install_new(&sessions, &versions, &m, &staging)?;
    put(&dir, "config/settings.txt", b"edited")?;
    assert!(install_new(&sessions, &versions, &m, &staging).is_err());
    assert_eq!(fs::read(dir.join("config/settings.txt"))?, b"edited");
    Ok(())
}
