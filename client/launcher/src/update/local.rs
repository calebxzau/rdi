//! The install folder as the updater sees it: file paths, sha1s, `installed.json` and the
//! staging folder.
use anyhow::{Context, Result, ensure};
use rdi_update_format::{HashingWriter, INSTALLED_PATH, Installed, Platform};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// `runtime/.staging`: downloads and staged files, owned by the updater.
pub const STAGING: &str = "runtime/.staging";

#[derive(Clone, Debug)]
pub struct Install {
    pub root: PathBuf,
    pub platform: Platform,
}

impl Install {
    pub fn new(root: impl Into<PathBuf>, platform: Platform) -> Self {
        Self { root: root.into(), platform }
    }

    /// A release path (`start.exe`/`start`, `runtime/...`) inside the install folder.
    pub fn path(&self, relative: &str) -> Result<PathBuf> {
        ensure!(self.platform.is_allowed_path(relative), "不允许的更新文件路径: {relative}");
        Ok(self.root.join(relative))
    }

    pub fn launcher_path(&self) -> PathBuf {
        self.root.join(self.platform.launcher_entry())
    }

    pub fn runtime(&self) -> PathBuf {
        self.root.join(crate::paths::RUNTIME_DIR)
    }

    pub fn staging(&self) -> PathBuf {
        self.root.join(STAGING)
    }

    /// `runtime/installed.json`, or `None` when it is missing or unreadable. A broken file only
    /// costs whole downloads, so it is logged and not raised.
    pub fn read_installed(&self) -> Option<Installed> {
        let path = self.root.join(INSTALLED_PATH);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                tracing::warn!(error = %error, "读取installed.json失败");
                return None;
            }
        };
        match serde_json::from_slice::<Installed>(&bytes)
            .map_err(anyhow::Error::from)
            .and_then(|i| i.validate_for(self.platform).map(|()| i))
        {
            Ok(installed) => Some(installed),
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "installed.json无效，按没有记录处理");
                None
            }
        }
    }

    pub fn write_installed(&self, installed: &Installed) -> Result<()> {
        installed.validate_for(self.platform)?;
        write_atomic(&self.root.join(INSTALLED_PATH), &serde_json::to_vec_pretty(installed)?)
    }
}

/// sha1 of every file looked at during one check, so each file is read once.
#[derive(Default)]
pub struct Hashes(HashMap<PathBuf, Option<String>>);

impl Hashes {
    /// The file's sha1, or `None` when it does not exist.
    pub fn get(&mut self, path: &Path) -> Result<Option<String>> {
        if let Some(known) = self.0.get(path) {
            return Ok(known.clone());
        }
        let sha1 = sha1_file(path)?;
        self.0.insert(path.to_path_buf(), sha1.clone());
        Ok(sha1)
    }
}

pub fn sha1_file(path: &Path) -> Result<Option<String>> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("读取{}失败", path.display())),
    };
    let mut writer = HashingWriter::new(std::io::sink());
    std::io::copy(&mut file, &mut writer).with_context(|| format!("读取{}失败", path.display()))?;
    Ok(Some(writer.finish().1))
}

/// Writes through `<name>.partial` beside the target, fsyncs file and parent directory, then renames.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("没有上级目录")?;
    std::fs::create_dir_all(dir)?;
    let temp = partial(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_res {
        remove_own(&temp);
        return Err(error).with_context(|| format!("写入{}失败", temp.display()));
    }
    rename_held(&temp, path).with_context(|| format!("写入{}失败", path.display()))?;
    sync_dir(dir);
    Ok(())
}

/// Best-effort fsync of a directory entry table on Unix so renames survive power loss.
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(file) = std::fs::File::open(dir) {
        let _ = file.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// How long [`rename_held`] keeps trying.
const HELD_FOR: std::time::Duration = std::time::Duration::from_secs(1);

/// `std::fs::rename`, retried for about a second while Windows says the file is in use: a
/// file that was just written or read can be held for a moment (a virus scanner, a process
/// that is still exiting). GJ6bc lost a start count to this, so a crashing launcher would not
/// have been rolled back.
fn rename_held(from: &Path, to: &Path) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + HELD_FOR;
    let mut wait = std::time::Duration::from_millis(10);
    loop {
        match std::fs::rename(from, to) {
            Err(error) if is_held(&error) && std::time::Instant::now() < deadline => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(std::time::Duration::from_millis(200));
            }
            result => return result,
        }
    }
}

/// Access denied (5) or a sharing violation (32): another handle without delete sharing.
fn is_held(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32))
}

/// `<path>.partial`, where a file is written before it is renamed into place.
pub fn partial(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    path.with_file_name(name)
}

/// Removes a file the updater made itself; a failure is only logged.
pub fn remove_own(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %path.display(), error = %error, "删除更新临时文件失败");
    }
}
