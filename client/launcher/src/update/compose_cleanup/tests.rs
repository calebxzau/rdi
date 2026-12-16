use super::*;
use crate::test_dir::TestDir;
use rdi_update_format::{Installed, InstalledFile, Platform, sha1_hex};

fn fixture() -> (TestDir, Install) {
    let dir = TestDir::new("rdi-n4f5");
    let platform = Platform::current().unwrap();
    let install = Install::new(&*dir, platform);
    let game = install.runtime().join("game-runtime");
    fs::create_dir_all(&game).unwrap();
    fs::write(install.launcher_path(), b"start").unwrap();
    install
        .write_installed(&Installed {
            schema: 1,
            version: "6.8.6".into(),
            platform: platform.id().into(),
            files: vec![InstalledFile {
                path: platform.launcher_entry().into(),
                slot: "launcher".into(),
                sha1: sha1_hex(b"start"),
                size: 5,
            }],
        })
        .unwrap();
    for file in ["mod_catalog.db", "LICENSE.txt"] {
        fs::write(install.runtime().join(file), b"ok").unwrap();
    }
    let media = format!("rdi-media-{}.jar", platform.media_platform());
    let zstd = format!("zstd-{}.jar", platform.zstd_classifier());
    let manifest = serde_json::json!({
        "schema": 3, "mediaAbi": 2, "media": [media], "mediaNative": media,
        "mediaPlatform": platform.media_platform(), "zstd": [zstd],
    });
    fs::write(game.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(game.join(media), b"media").unwrap();
    fs::write(game.join(zstd), b"zstd").unwrap();
    fs::create_dir(dir.join("lib")).unwrap();
    fs::write(dir.join("lib/rdi-ui.jar"), b"legacy").unwrap();
    (dir, install)
}

fn never(_: &Path) -> Result<()> {
    panic!("unexpected recycle")
}

#[test]
fn retry_then_restore_keeps_custom_contents_and_neighbors() -> Result<()> {
    let (root, install) = fixture();
    let lib = root.join("lib");
    let trash = root.join("trash");
    fs::create_dir(lib.join("custom"))?;
    fs::write(lib.join("custom/file"), b"mine")?;
    for name in ["lib.previous-1", "lib.updating-2", "mc"] {
        fs::create_dir(root.join(name))?;
        fs::write(root.join(name).join("rdi-ui.jar"), b"keep")?;
    }
    assert!(run(&install, |_| anyhow::bail!("trash unavailable")).is_err());
    assert!(lib.is_dir());
    assert!(!install.runtime().join(".n4f5-cleaned").exists());
    run(&install, |path| {
        assert_eq!(path, lib);
        fs::rename(path, &trash)?;
        Ok(())
    })?;
    assert_eq!(fs::read(trash.join("custom/file"))?, b"mine");
    fs::rename(&trash, &lib)?;
    run(&install, never)?;
    for name in ["lib.previous-1", "lib.updating-2", "mc"] {
        assert_eq!(fs::read(root.join(name).join("rdi-ui.jar"))?, b"keep");
    }
    Ok(())
}

#[test]
fn interrupted_after_move_records_success_on_next_start() -> Result<()> {
    let (root, install) = fixture();
    fs::rename(root.join("lib/rdi-ui.jar"), root.join("lib/rdi-5-ui.jar"))?;
    assert!(
        run(&install, |path| {
            fs::rename(path, root.join("trash"))?;
            anyhow::bail!("interrupted")
        })
        .is_err()
    );
    run(&install, never)?;
    assert!(install.runtime().join(".n4f5-cleaned").is_file());
    fs::rename(root.join("trash"), root.join("lib"))?;
    run(&install, never)
}

#[test]
fn incomplete_migration_update_or_runtime_preserves_lib() -> Result<()> {
    let (root, install) = fixture();
    for name in [
        pending::PENDING,
        apply::READY,
        ".rdi-update.lock",
        "runtime/.n4-pending",
        "runtime/.n4-attempted",
        "runtime/.n4-start",
    ] {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(&path, b"pending")?;
        run(&install, never)?;
        fs::remove_file(path)?;
    }
    fs::remove_file(install.runtime().join("mod_catalog.db"))?;
    assert!(run(&install, never).is_err());
    fs::remove_file(install.runtime().join("installed.json"))?;
    run(&install, never)?;
    assert!(root.join("lib/rdi-ui.jar").is_file());
    Ok(())
}

#[test]
fn unrecognized_lib_and_linked_lib_are_skipped() -> Result<()> {
    let (root, install) = fixture();
    let lib = root.join("lib");
    fs::rename(lib.join("rdi-ui.jar"), lib.join("other.jar"))?;
    run(&install, never)?;
    fs::create_dir(lib.join("rdi-ui.jar"))?;
    run(&install, never)?;
    fs::remove_dir(lib.join("rdi-ui.jar"))?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("other.jar", lib.join("rdi-ui.jar"))?;
        run(&install, never)?;
        fs::remove_file(lib.join("rdi-ui.jar"))?;
    }
    fs::rename(lib.join("other.jar"), lib.join("rdi-ui.jar"))?;
    let target = root.join("target");
    fs::rename(&lib, &target)?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &lib)?;
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&lib)
            .arg(&target)
            .status()?
            .success()
    );
    run(&install, never)?;
    assert!(target.join("rdi-ui.jar").is_file());
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "uses the Windows Recycle Bin for a unique temporary fixture"]
fn windows_recycle_and_restore() -> Result<()> {
    let (root, install) = fixture();
    let lib = root.join("lib");
    run(&install, recycle)?;
    assert!(!lib.exists());
    // %TEMP% may use an 8.3 alias while the Shell records the long path.
    let parent = root.canonicalize()?;
    let item = trash::os_limited::list()?
        .into_iter()
        .find(|item| {
            item.name == "lib"
                && item.original_parent.file_name() == root.file_name()
                && item
                    .original_parent
                    .canonicalize()
                    .is_ok_and(|p| p == parent)
        })
        .expect("temporary lib not found in Recycle Bin");
    trash::os_limited::restore_all([item])?;
    assert_eq!(fs::read(lib.join("rdi-ui.jar"))?, b"legacy");
    run(&install, never)
}
