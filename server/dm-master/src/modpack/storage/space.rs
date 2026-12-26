use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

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

fn check_budget(free: u64, min_free: u64, outstanding: u64, bytes: u64) -> io::Result<()> {
    let budget = free.saturating_sub(min_free).saturating_sub(outstanding);
    if bytes > budget {
        return Err(io::Error::new(
            io::ErrorKind::StorageFull,
            "insufficient modpack storage space",
        ));
    }
    Ok(())
}

pub(super) struct Space {
    root: PathBuf,
    min_free: u64,
    outstanding: Mutex<u64>,
}

impl Space {
    pub fn new(root: PathBuf, min_free: u64) -> Arc<Self> {
        Arc::new(Self {
            root,
            min_free,
            outstanding: Mutex::new(0),
        })
    }

    pub fn reserve(self: &Arc<Self>, bytes: u64) -> io::Result<Reservation> {
        let mut reservation = Reservation {
            space: self.clone(),
            remaining: 0,
        };
        reservation.grow(bytes)?;
        Ok(reservation)
    }
}

pub(super) struct Reservation {
    space: Arc<Space>,
    remaining: u64,
}

impl Reservation {
    fn grow(&mut self, bytes: u64) -> io::Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        let mut outstanding = self.space.outstanding.lock().unwrap();
        let free = available(&self.space.root)?;
        check_budget(free, self.space.min_free, *outstanding, bytes)?;
        *outstanding += bytes;
        self.remaining += bytes;
        Ok(())
    }

    pub fn writer<W: Write>(self, output: W, limit: u64) -> BoundedWriter<W> {
        BoundedWriter {
            output,
            reservation: self,
            limit,
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        *self.space.outstanding.lock().unwrap() -= self.remaining;
    }
}

pub(super) struct BoundedWriter<W> {
    output: W,
    reservation: Reservation,
    limit: u64,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let bytes = buf.len() as u64;
        if bytes > self.limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "modpack output exceeds its declared limit",
            ));
        }
        // STORE size can be unknown until decompression. Reserve before every expansion.
        self.reservation
            .grow(bytes.saturating_sub(self.reservation.remaining))?;
        let n = self.output.write(buf)?;
        self.limit -= n as u64;
        self.reservation.remaining -= n as u64;
        *self.reservation.space.outstanding.lock().unwrap() -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservations_respect_threshold_and_release_unused_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let space = Space::new(dir.path().into(), 0);
        let first = space.reserve(100).unwrap();
        let second = space.reserve(30).unwrap();
        let pending = *space.outstanding.lock().unwrap();
        assert_eq!(pending, 130);
        assert!(check_budget(250, 100, pending, 20).is_ok());
        assert_eq!(
            check_budget(250, 100, pending, 21).unwrap_err().kind(),
            io::ErrorKind::StorageFull
        );
        drop(first);
        drop(second);
        assert_eq!(*space.outstanding.lock().unwrap(), 0);
    }
}
