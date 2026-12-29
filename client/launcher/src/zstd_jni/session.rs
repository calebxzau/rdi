//! Forge and NeoForge open mods/*.jar by name. Keep the original until the last game using
//! the instance exits. The journal also covers a launcher crash during replacement.
use crate::{
    content_store::no_symlink_under,
    digests::{Algorithm, hash},
    pack_install::tx::atomic,
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// Keep the original journal and lock names for recovery across launcher updates.
const RECORD: &str = ".rdi/v2-zstd.json";

#[derive(Serialize, Deserialize)]
struct Backup {
    name: String,
    original: String,
    runtime: String,
}

#[derive(Serialize, Deserialize)]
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

    fn save(&mut self, game: &Path, path: &Path, temp: &Path, cancel: &Cancellation) -> Result<()> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Mod文件名无效")?;
        let backup = self.backup(game, name)?;
        let runtime = hash(temp, Algorithm::Sha256, cancel)?;
        fs::create_dir_all(backup.parent().unwrap())?;
        // A separate directory entry preserves the original even when mods/ links to dlc.
        let mut copy = if fs::hard_link(path, &backup).is_ok() {
            None
        } else {
            Some(File::create_new(&backup)?)
        };
        let result = (|| -> Result<()> {
            if let Some(mut out) = copy.take() {
                std::io::copy(&mut File::open(path)?, &mut out)?;
                out.sync_all()?;
            }
            let original = hash(&backup, Algorithm::Sha256, cancel)?;
            ensure!(
                hash(path, Algorithm::Sha256, cancel)? == original,
                "准备期间Mod已改变 {name}"
            );
            self.files.push(Backup {
                name: name.into(),
                original,
                runtime,
            });
            atomic(&checked(game, RECORD)?, self)
        })();
        if result.is_err()
            && let Err(error) = fs::remove_file(&backup)
        {
            tracing::warn!(%error, path = %backup.display(), "清理未启用的Mod备份失败");
        }
        result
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
    fs::create_dir_all(path.parent().unwrap())?;
    Ok(File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

// Serialize first-user preparation and last-user restoration, including the
// transition from an exclusive to a shared lock on Windows.
fn gate(game: &Path) -> Result<File> {
    let gate = lock_file(game, ".rdi/v2-zstd.lock")?;
    gate.lock()?;
    Ok(gate)
}

fn users(game: &Path) -> Result<File> {
    lock_file(game, ".rdi/v2-zstd-users.lock")
}

fn exclusive(file: &File) -> Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Call under the instance mutation lease, before consuming installed bytes.
pub(crate) fn recover(game: &Path) -> Result<()> {
    if pending(game)? {
        let _gate = gate(game)?;
        let users = users(game)?;
        ensure!(exclusive(&users)?, "请先退出正在使用整合包的游戏");
        restore(game)?;
    }
    Ok(())
}

#[must_use]
pub(crate) struct Run {
    game: PathBuf,
    users: File,
}

impl Run {
    pub(crate) fn start(
        game: &Path,
        cancel: &Cancellation,
        report: &dyn Fn(String),
    ) -> Result<Self> {
        let _gate = gate(game)?;
        cancel.check()?;
        let users = users(game)?;
        if exclusive(&users)? {
            restore(game)?;
            let mut log = Journal {
                id: Uuid::now_v7(),
                files: Vec::new(),
            };
            let result = super::prepare(game, cancel, report, |path, temp| {
                log.save(game, path, temp, cancel)
            })
            .and_then(|count| {
                if count > 0 {
                    report(format!(
                        "已移除{count}个Mod中重复的zstd-jni，退出游戏后恢复原件"
                    ));
                }
                cancel.check()?;
                users.unlock()?;
                users.lock_shared()?;
                Ok(())
            });
            if let Err(error) = result {
                restore(game)
                    .with_context(|| format!("启动准备失败且未能恢复Mod原件：{error:#}"))?;
                return Err(error);
            }
        } else {
            users.lock_shared()?;
        }
        Ok(Self {
            game: game.to_owned(),
            users,
        })
    }

    fn finish(&self) -> Result<()> {
        let _gate = gate(&self.game)?;
        self.users.unlock()?;
        let last = users(&self.game)?;
        if exclusive(&last)? {
            restore(&self.game)?;
        }
        Ok(())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            tracing::error!(error = %format!("{error:#}"), game = %self.game.display(), "恢复Mod原件失败，下次使用实例时重试");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{zstd_jni, test_dir::TestDir};

    #[test]
    fn interrupted_run_preserves_manual_changes_and_recovers_other_jars() -> Result<()> {
        let game = TestDir::new("jni-interrupted");
        fs::create_dir_all(game.join("mods"))?;
        let jar = zstd_jni::test_jar()?;
        let edited = game.join("mods/edited.jar");
        let deleted = game.join("mods/deleted.jar");
        let normal = game.join("mods/normal.jar");
        for path in [&edited, &deleted, &normal] {
            fs::write(path, &jar)?;
        }
        let mut log = Journal {
            id: Uuid::now_v7(),
            files: Vec::new(),
        };
        let cancel = Cancellation::default();
        zstd_jni::prepare(&game, &cancel, &|_| {}, |path, temp| {
            log.save(&game, path, temp, &cancel)
        })?;
        assert_ne!(fs::read(&normal)?, jar);
        fs::write(&edited, b"changed")?;
        fs::remove_file(&deleted)?;
        recover(&game)?;
        recover(&game)?;
        assert_eq!(fs::read(&normal)?, jar);
        assert_eq!(fs::read(edited)?, b"changed");
        assert!(!deleted.exists());
        assert_eq!(fs::read(log.backup(&game, "edited.jar")?)?, jar);
        assert_eq!(fs::read(log.backup(&game, "deleted.jar")?)?, jar);
        assert!(!pending(&game)?);
        Ok(())
    }

    #[test]
    fn cancellation_after_strip_restores_the_original_and_skips_core() -> Result<()> {
        let game = TestDir::new("jni-cancel");
        fs::create_dir_all(game.join("mods"))?;
        let jar = zstd_jni::test_jar()?;
        let path = game.join("mods/mod.jar");
        let core = game.join("mods").join(rdi_update_format::core::FILE);
        fs::write(&path, &jar)?;
        fs::write(&core, b"core")?;
        let cancel = Cancellation::default();
        assert!(
            Run::start(&game, &cancel, &|_| {
                if pending(&game).unwrap() {
                    cancel.cancel();
                }
            })
            .is_err()
        );
        assert!(cancel.cancelled());
        assert!(!pending(&game)?);
        assert_eq!(fs::read(path)?, jar);
        assert_eq!(fs::read(core)?, b"core");
        Ok(())
    }
}
