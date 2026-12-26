use super::fs;
use anyhow::{Context, Result};
use std::{
    collections::HashSet,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::SystemTime,
};

static ACTIVE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

#[derive(Debug)]
pub struct LockBusy(pub PathBuf);

impl std::fmt::Display for LockBusy {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "DM storage is already locked at {}", self.0.display())
    }
}

impl std::error::Error for LockBusy {}

struct Reservation(PathBuf);

impl Drop for Reservation {
    fn drop(&mut self) {
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

pub(in crate::client) struct Lock {
    _file: File,
    _reservation: Reservation,
}

impl Lock {
    pub(in crate::client) fn acquire(parent: &Path) -> Result<Self> {
        let path = parent.canonicalize()?.join("lock");
        if !ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path.clone())
        {
            return Err(LockBusy(path).into());
        }
        let reservation = Reservation(path.clone());
        // A second Unix descriptor for this inode would release the process lock when closed.
        fs::plain_file(&path)?;
        let file = fs::no_follow(OpenOptions::new().read(true).write(true).create(true))
            .open(&path)
            .with_context(|| format!("open DM lock at {}", path.display()))?;
        fs::check_file_handle(&file, &path)?;
        acquire_file(&file, &path)?;
        file.set_modified(SystemTime::now())?;
        Ok(Self {
            _file: file,
            _reservation: reservation,
        })
    }
}

#[cfg(unix)]
fn acquire_file(file: &File, path: &Path) -> Result<()> {
    use std::os::fd::AsRawFd;
    // Java FileChannel.tryLock uses a POSIX write lock. Zero length covers all future bytes.
    let mut request: libc::flock = unsafe { std::mem::zeroed() };
    request.l_type = libc::F_WRLCK as _;
    request.l_whence = libc::SEEK_SET as _;
    // The fd is open and request is a valid flock for F_SETLK.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &request) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::EACCES | libc::EAGAIN)) {
        return Err(LockBusy(path.into()).into());
    }
    Err(error).with_context(|| format!("lock {}", path.display()))
}

#[cfg(windows)]
fn acquire_file(file: &File, path: &Path) -> Result<()> {
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(LockBusy(path.into()).into()),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("lock {}", path.display()))
        }
    }
}
