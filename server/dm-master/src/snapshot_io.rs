//! Durable file writing and publication for world checkpoint data.

use anyhow::{Context, Result};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use uuid::Uuid;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to a sibling temporary file and renames it over `path`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("state path has no parent")?;
    let temp = parent.join(format!(
        ".state.tmp-{}-{}",
        Uuid::now_v7(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        rename_replace(&temp, path, true)?;
        sync_parent(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Forces the already written file to durable storage and renames it into place.
pub fn publish_file(staged: &Path, destination: &Path) -> Result<()> {
    let file = OpenOptions::new().read(true).write(true).open(staged)?;
    file.sync_all()?;
    drop(file);
    rename_replace(staged, destination, false)?;
    if let Some(parent) = destination.parent() {
        sync_parent(parent)?;
    }
    Ok(())
}

fn rename_replace(source: &Path, destination: &Path, replace: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        };
        let source: Vec<u16> = source
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let destination: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut flags = MOVEFILE_WRITE_THROUGH;
        if replace {
            flags |= MOVEFILE_REPLACE_EXISTING;
        }
        if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = replace;
        fs::rename(source, destination).map_err(Into::into)
    }
}

pub fn sync_parent(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(_path)?.sync_all()?;
    }
    Ok(())
}

/// Best-effort removal of a temporary file that is dropped with its owning work item.
pub struct TempFile {
    path: PathBuf,
}

impl TempFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.path);
        cleanup_staging(move || fs::remove_file(path));
    }
}

pub(crate) fn cleanup_staging(remove: impl FnOnce() -> std::io::Result<()> + Send + 'static) {
    let cleanup = move || {
        if let Err(error) = remove()
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "DM staging cleanup failed");
        }
    };
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn_blocking(cleanup);
    } else {
        cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn atomic_write_replaces_existing_state() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("state.json");
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        let leftovers = fs::read_dir(directory.path())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".state.tmp-")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn dropping_temp_file_removes_staged_data() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("staged.upload");
        fs::write(&path, b"data").unwrap();
        drop(TempFile::new(path.clone()));
        assert!(!path.exists());
    }
}
