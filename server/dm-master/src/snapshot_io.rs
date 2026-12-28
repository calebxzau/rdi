//! Durable file writing and publication for world checkpoint data.

use anyhow::{Context, Result};
use std::io;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use uuid::Uuid;

#[cfg(unix)]
fn available(path: &Path) -> io::Result<u64> {
    let stats = rustix::fs::statvfs(path)?;
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

#[cfg(windows)]
fn available(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // The path is NUL terminated and free is writable for the duration of the call.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

// Leave room for durable receipts, journal cleanup and other host saves.
pub fn check_space(path: &Path, additional: u64) -> io::Result<()> {
    if available(path)? < additional.saturating_add(256 << 20) {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "insufficient world storage space",
        ));
    }
    Ok(())
}

// Only called before serving. Restrict cleanup to the exact format generated
// by atomic_write. Never follow links or touch journals and committed files.
pub fn clean_temps(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some((id, counter)) = name
            .to_str()
            .and_then(|s| s.strip_prefix(".state.tmp-"))
            .and_then(|s| s.rsplit_once('-'))
            && Uuid::parse_str(id).is_ok_and(|v| v.get_version_num() == 7 && v.to_string() == id)
            && counter
                .parse::<u64>()
                .is_ok_and(|n| n.to_string() == counter)
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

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
        // std::fs handles long paths internally, but MoveFileExW receives the
        // exact strings passed here. Resolve the parent, since the destination
        // may not exist and the final filename must not be dereferenced.
        let wide = |path: &Path| -> Result<Vec<u16>> {
            let parent = path.parent().context("missing DM file parent")?;
            let name = path.file_name().context("missing DM file name")?;
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            Ok(parent
                .canonicalize()?
                .join(name)
                .as_os_str()
                .encode_wide()
                .chain([0])
                .collect())
        };
        let source = wide(source)?;
        let destination = wide(destination)?;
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
        fs::File::open(_path)?.sync_all()?;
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
    #[cfg(windows)]
    fn publishes_long_paths_without_requiring_a_verbatim_prefix() -> Result<()> {
        let directory = tempdir()?;
        let from = directory.path().join("a".repeat(150)).join("b".repeat(130));
        let to = directory.path().join("c".repeat(150)).join("d".repeat(130));
        fs::create_dir_all(&from)?;
        fs::create_dir_all(&to)?;
        let staged = from.join("snapshot.bin");
        atomic_write(&staged, b"before")?;
        atomic_write(&staged, b"after")?;
        let final_path = to.join("manifest.bin");
        publish_file(&staged, &final_path)?;
        assert_eq!(fs::read(final_path)?, b"after");
        assert!(!staged.exists());
        Ok(())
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

#[test]
fn startup_only_removes_generated_temp_files_and_preserves_receipts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let temp = root.join(format!(".state.tmp-{}-9", Uuid::now_v7()));
    fs::write(&temp, b"partial")?;
    let keep = ["state", ".state.tmp-manual-9", "2.dmup", "2.sha1"];
    for name in keep {
        fs::write(root.join(name), b"keep")?;
    }
    clean_temps(root)?;
    assert!(!temp.exists());
    for name in keep {
        assert_eq!(fs::read(root.join(name))?, b"keep");
    }
    Ok(())
}

#[test]
fn rejects_writes_exceeding_remaining_disk_space() -> Result<()> {
    let dir = tempfile::tempdir()?;
    assert_eq!(
        check_space(dir.path(), u64::MAX).unwrap_err().kind(),
        io::ErrorKind::StorageFull
    );
    Ok(())
}
