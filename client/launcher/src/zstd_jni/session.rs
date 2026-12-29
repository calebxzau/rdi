use crate::{
    content_store::no_symlink_under,
    digests::{Algorithm, hash},
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// Keep the original journal and lock names for recovery across launcher updates.
const RECORD: &str = ".rdi/v2-zstd.json";

#[derive(Deserialize)]
struct Backup {
    name: String,
    original: String,
    runtime: String,
}

#[derive(Deserialize)]
struct Journal {
    id: Uuid,
    files: Vec<Backup>,
}

fn checked(game: &Path, relative: &str) -> Result<PathBuf> {
    let path = game.join(relative);
    no_symlink_under(game, &path)?;
    Ok(path)
}

pub(crate) fn pending(game: &Path) -> Result<bool> {
    Ok(checked(game, RECORD)?.try_exists()?)
}

impl Journal {
    fn backup(&self, game: &Path, name: &str) -> Result<PathBuf> {
        ensure!(
            self.id.get_version_num() == 7
                && !name.contains(['/', '\\', ':', '\0'])
                && name.to_ascii_lowercase().ends_with(".jar"),
            "无效的Mod恢复记录"
        );
        checked(game, &format!(".rdi/v2-backups/{}/mods/{name}", self.id))
    }
}

fn restore(game: &Path) -> Result<()> {
    let record = checked(game, RECORD)?;
    if !record.try_exists()? {
        return Ok(());
    }
    let log: Journal = serde_json::from_reader(File::open(&record)?)?;
    let cancel = Cancellation::default();
    for item in &log.files {
        let backup = log.backup(game, &item.name)?;
        let path = checked(game, &format!("mods/{}", item.name))?;
        let current = path
            .try_exists()?
            .then(|| hash(&path, Algorithm::Sha256, &cancel))
            .transpose()?;
        if !backup.try_exists()? {
            ensure!(
                current.as_ref() != Some(&item.runtime),
                "缺少Mod原件 {}",
                item.name
            );
            continue; // Already restored before interruption.
        }
        ensure!(
            hash(&backup, Algorithm::Sha256, &cancel)? == item.original,
            "Mod原件校验失败 {}",
            backup.display()
        );
        if current.as_ref() == Some(&item.runtime) {
            fs::rename(&backup, &path).with_context(|| format!("恢复Mod原件失败 {}", item.name))?;
        } else if current.as_ref() == Some(&item.original) {
            fs::remove_file(&backup)?;
        } else {
            // A manual deletion or replacement takes priority over our old original.
            tracing::warn!(path = %path.display(), original = %backup.display(), "保留玩家对Mod的更改，原件保留在备份目录");
        }
    }
    fs::remove_file(record)?;
    if let Some(item) = log.files.first() {
        let backup = log.backup(game, &item.name)?;
        for dir in backup.ancestors().skip(1).take(2) {
            if let Err(error) = fs::remove_dir(dir)
                && !matches!(
                    error.kind(),
                    ErrorKind::DirectoryNotEmpty | ErrorKind::NotFound
                )
            {
                tracing::warn!(%error, "清理Mod备份目录失败");
            }
        }
    }
    Ok(())
}

fn lock_file(game: &Path, name: &str) -> Result<File> {
    let path = checked(game, name)?;
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

/// Use the legacy gate and user locks only when an interrupted run left a journal.
pub(crate) fn recover(game: &Path) -> Result<()> {
    if !pending(game)? {
        return Ok(());
    }
    let gate = lock_file(game, ".rdi/v2-zstd.lock")?;
    gate.lock()?;
    let users = lock_file(game, ".rdi/v2-zstd-users.lock")?;
    match users.try_lock() {
        Ok(()) => restore(game),
        Err(TryLockError::WouldBlock) => anyhow::bail!("请先退出正在使用整合包的游戏"),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_dir::TestDir, zstd_jni};
    use sha2::{Digest, Sha256};

    fn interrupted(game: &Path, names: &[&str]) -> Result<(PathBuf, Vec<u8>)> {
        let id = Uuid::now_v7();
        let originals = game.join(format!(".rdi/v2-backups/{id}/mods"));
        fs::create_dir_all(&originals)?;
        fs::create_dir_all(game.join("mods"))?;
        let original = zstd_jni::test_jar()?;
        let runtime = b"stripped";
        let mut files = Vec::new();
        for name in names {
            fs::write(originals.join(name), &original)?;
            fs::write(game.join("mods").join(name), runtime)?;
            files.push(serde_json::json!({
                "name": name,
                "original": format!("{:x}", Sha256::digest(&original)),
                "runtime": format!("{:x}", Sha256::digest(runtime)),
            }));
        }
        let record = serde_json::json!({"id": id, "files": files});
        fs::write(game.join(RECORD), serde_json::to_vec(&record)?)?;
        Ok((originals, original))
    }

    #[test]
    fn clean_instance_keeps_originals_and_creates_no_files() -> Result<()> {
        let game = TestDir::new("jni-clean");
        fs::create_dir(game.join("mods"))?;
        let jar = zstd_jni::test_jar()?;
        let path = game.join("mods/mod.jar");
        fs::write(&path, &jar)?;
        recover(&game)?;
        assert_eq!(fs::read(path)?, jar);
        assert!(!game.join(".rdi").exists());
        assert_eq!(fs::read_dir(game.join("mods"))?.count(), 1);
        Ok(())
    }

    #[test]
    fn interrupted_run_preserves_manual_changes_and_recovers_other_jars() -> Result<()> {
        let game = TestDir::new("jni-interrupted");
        let (originals, jar) = interrupted(&game, &["edited.jar", "deleted.jar", "normal.jar"])?;
        let edited = game.join("mods/edited.jar");
        let deleted = game.join("mods/deleted.jar");
        let normal = game.join("mods/normal.jar");
        fs::write(&edited, b"changed")?;
        fs::remove_file(&deleted)?;
        recover(&game)?;
        assert!(!pending(&game)?);
        recover(&game)?;
        assert_eq!(fs::read(&normal)?, jar);
        assert_eq!(fs::read(edited)?, b"changed");
        assert!(!deleted.exists());
        assert_eq!(fs::read(originals.join("edited.jar"))?, jar);
        assert_eq!(fs::read(originals.join("deleted.jar"))?, jar);
        assert!(!originals.join("normal.jar").exists());
        Ok(())
    }

    #[test]
    fn active_legacy_session_blocks_recovery_until_exit() -> Result<()> {
        let game = TestDir::new("jni-active");
        let (_, jar) = interrupted(&game, &["mod.jar"])?;
        let users = lock_file(&game, ".rdi/v2-zstd-users.lock")?;
        users.lock_shared()?;
        assert!(recover(&game).is_err());
        assert!(pending(&game)?);
        assert_eq!(fs::read(game.join("mods/mod.jar"))?, b"stripped");
        drop(users);
        recover(&game)?;
        assert_eq!(fs::read(game.join("mods/mod.jar"))?, jar);
        assert!(!pending(&game)?);
        Ok(())
    }

    #[test]
    fn corrupt_or_missing_backup_blocks_recovery_and_allows_retry() -> Result<()> {
        let game = TestDir::new("jni-retry");
        let (originals, jar) = interrupted(&game, &["first.jar", "second.jar"])?;
        let backup = originals.join("second.jar");
        fs::write(&backup, b"corrupt")?;
        assert!(recover(&game).is_err());
        assert_eq!(fs::read(game.join("mods/second.jar"))?, b"stripped");
        fs::remove_file(&backup)?;
        assert!(recover(&game).is_err());
        assert!(pending(&game)?);
        fs::write(backup, &jar)?;
        recover(&game)?;
        assert_eq!(fs::read(game.join("mods/first.jar"))?, jar);
        assert_eq!(fs::read(game.join("mods/second.jar"))?, jar);
        assert!(!pending(&game)?);
        Ok(())
    }
}
