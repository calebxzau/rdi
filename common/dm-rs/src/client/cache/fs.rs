use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

pub(super) fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub(super) fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            ensure!(!is_link(&meta), "link in DM storage at {}", path.display());
            Ok(Some(meta))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("inspect {}", path.display())),
    }
}

pub(in crate::client) fn checked_dir(path: &Path) -> Result<bool> {
    let Some(meta) = metadata(path)? else {
        return Ok(false);
    };
    ensure!(meta.is_dir(), "not a directory at {}", path.display());
    Ok(true)
}

pub(in crate::client) fn create_dir(path: &Path) -> Result<()> {
    if !checked_dir(path)? {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists && checked_dir(path)? => {}
            Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
        }
        if let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

pub(in crate::client) fn checked_chain(base: &Path, path: &Path, create: bool) -> Result<bool> {
    let mut current = PathBuf::from(base);
    for part in path.strip_prefix(base)?.components() {
        ensure!(
            matches!(part, std::path::Component::Normal(_)),
            "noncanonical DM path"
        );
        current.push(part);
        if create {
            create_dir(&current)?;
        } else if !checked_dir(&current)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(in crate::client) fn plain_file(path: &Path) -> Result<Option<Metadata>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    ensure!(meta.is_file(), "not a regular file at {}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(meta.nlink() == 1, "hard link at {}", path.display());
    }
    Ok(Some(meta))
}

pub(in crate::client) fn no_follow(options: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(OPEN_REPARSE_POINT);
    }
    options
}

pub(in crate::client) fn check_file_handle(file: &File, path: &Path) -> Result<()> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "not a regular file at {}",
        path.display()
    );
    #[cfg(windows)]
    {
        use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // The handle is live and the output points to storage for file information.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("inspect file handle {}", path.display()));
        }
        ensure!(
            unsafe { info.assume_init() }.nNumberOfLinks == 1,
            "hard link at {}",
            path.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(metadata.nlink() == 1, "hard link at {}", path.display());
    }
    Ok(())
}

pub(in crate::client) enum Bounded {
    Missing,
    InvalidSize,
    Bytes(Vec<u8>),
}

pub(in crate::client) fn read_bounded(path: &Path, min: usize, max: usize) -> Result<Bounded> {
    let Some(meta) = plain_file(path)? else {
        return Ok(Bounded::Missing);
    };
    if !(min as u64..=max as u64).contains(&meta.len()) {
        return Ok(Bounded::InvalidSize);
    }
    let file = no_follow(OpenOptions::new().read(true))
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    check_file_handle(&file, path)?;
    let mut result = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut result)
        .with_context(|| format!("read {}", path.display()))?;
    if !(min..=max).contains(&result.len()) {
        return Ok(Bounded::InvalidSize);
    }
    Ok(Bounded::Bytes(result))
}

pub(in crate::client) fn remove_file(path: &Path) -> Result<()> {
    if plain_file(path)?.is_some() {
        fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

pub(in crate::client) fn publish(
    path: &Path,
    bytes: &[u8],
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    publish_stream(path, check, |writer| Ok(writer.write_all(bytes)?))
}

pub(in crate::client) fn publish_stream(
    path: &Path,
    check: impl Fn() -> Result<()>,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let parent = path.parent().context("missing DM file directory")?;
    let mut staging = tempfile::Builder::new()
        .prefix("publish-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    write(staging.as_file_mut())?;
    staging.as_file().sync_all()?;
    let staging = staging.into_temp_path();
    publish_staged(
        || {
            plain_file(path)?;
            check()
        },
        || replace(&staging, path),
    )?;
    sync_dir(parent)
}

pub(in crate::client) fn open_file(path: &Path) -> Result<File> {
    plain_file(path)?.with_context(|| format!("missing {}", path.display()))?;
    let file = no_follow(OpenOptions::new().read(true)).open(path)?;
    check_file_handle(&file, path)?;
    Ok(file)
}

pub(in crate::client) fn copy_stream(
    input: &mut impl Read,
    output: &mut impl Write,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check()?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        output.write_all(&buffer[..count])?;
    }
}

#[cfg(windows)]
fn replace(source: &Path, destination: &Path) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING;
    move_windows(source, destination, MOVEFILE_REPLACE_EXISTING)
}

#[cfg(windows)]
fn move_windows(source: &Path, destination: &Path, flags: u32) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let from = wide(source);
    let to = wide(destination);
    // Both paths are null-terminated and remain allocated throughout the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| {
            format!(
                "move DM path {} to {}",
                source.display(),
                destination.display()
            )
        });
    }
    Ok(())
}

#[cfg(windows)]
pub(in crate::client) fn transient_move_error(error: &anyhow::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
    };
    let code = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error)
        .map(|code| code as u32);
    matches!(
        code,
        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
    )
}

/// Only for private, unpublished staging paths. Live worlds need the lock and
/// evidence checks in session::install::move_session on every retry.
pub(in crate::client) fn publish_staged(
    check: impl Fn() -> Result<()>,
    rename: impl Fn() -> Result<()>,
) -> Result<()> {
    #[cfg(windows)]
    for delay in [25, 75, 200] {
        check()?;
        match rename() {
            Err(error) if transient_move_error(&error) => {
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    check()?;
    rename()
}

#[cfg(not(windows))]
fn replace(source: &Path, destination: &Path) -> Result<()> {
    fs::rename(source, destination).with_context(|| format!("publish {}", destination.display()))
}

/// Move an entire session without ever replacing another directory, even an empty one.
pub(in crate::client) fn move_directory(source: &Path, destination: &Path) -> Result<()> {
    ensure!(checked_dir(source)?, "missing session directory");
    ensure!(
        !checked_dir(destination)?,
        "session destination already exists"
    );
    #[cfg(windows)]
    move_windows(source, destination, 0)?;
    #[cfg(unix)]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let from = CString::new(source.as_os_str().as_bytes())?;
        let to = CString::new(destination.as_os_str().as_bytes())?;
        // Both path strings are null-terminated and remain live for the call.
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        #[cfg(target_os = "macos")]
        let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result = -1;
        if result != 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| {
                format!(
                    "move DM session {} to {}",
                    source.display(),
                    destination.display()
                )
            });
        }
    }
    sync_dir(
        destination
            .parent()
            .context("missing DM session destination parent")?,
    )?;
    sync_dir(
        source
            .parent()
            .context("missing DM session source parent")?,
    )
}

pub(in crate::client) fn sync_dir(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(_path)?.sync_all()?;
    Ok(())
}

#[cfg(unix)]
pub(super) fn available_space(path: &Path) -> Result<u64> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut result = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // Both arguments point to valid storage and result is initialized on success.
    if unsafe { libc::statvfs(path.as_ptr(), result.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("read DM available space");
    }
    let result = unsafe { result.assume_init() };
    Ok((result.f_bavail as u64).saturating_mul(result.f_frsize as u64))
}

#[cfg(windows)]
pub(super) fn available_space(path: &Path) -> Result<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut available = 0;
    // The path is null-terminated and the first output points to a u64.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("read DM available space");
    }
    Ok(available)
}

pub(in crate::client) fn clean_object_parts(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|name| {
            (name.starts_with("publish-") || name.starts_with("object-")) && name.ends_with(".tmp")
        }) {
            remove_file(&entry.path())?;
        }
    }
    Ok(())
}
