//! N4f-5. Only the release updater calls this, after first_frame and a successful check.
use super::{Install, apply, pending, verify_installed_runtime};
use anyhow::{Result, ensure};
use std::{fs, io, path::Path};

#[cfg(test)]
mod tests;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(super) use windows::recycle;

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn ordinary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes junctions and mount points, even when is_symlink() is false.
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}

pub(super) fn run(install: &Install, recycle: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let root = &install.root;
    let runtime = install.runtime();
    let done = runtime.join(".n4f5-cleaned");
    if !metadata(&runtime)?.is_some_and(|m| ordinary(&m) && m.is_dir())
        || metadata(&done)?.is_some()
    {
        return Ok(());
    }
    for path in [
        pending::PENDING,
        apply::READY,
        ".rdi-update.lock",
        "runtime/.n4-pending",
        "runtime/.n4-attempted",
        "runtime/.n4-start",
    ] {
        if metadata(&root.join(path))?.is_some() {
            return Ok(());
        }
    }
    let lib = root.join("lib");
    let started = runtime.join(".n4f5-cleaning");
    let interrupted = metadata(&started)?;
    if let Some(meta) = &interrupted {
        ensure!(
            ordinary(meta) && meta.is_file() && meta.len() == 0,
            "旧版清理标记异常"
        );
    }
    let Some(dir) = metadata(&lib)? else {
        // Interrupted after the move but before recording completion.
        if interrupted.is_some() {
            fs::rename(started, done)?;
        }
        return Ok(());
    };
    if !ordinary(&dir) || !dir.is_dir() {
        return Ok(());
    }
    let mut recognized = false;
    for name in ["rdi-ui.jar", "rdi-5-ui.jar"] {
        if let Some(meta) = metadata(&lib.join(name))? {
            if !ordinary(&meta) {
                return Ok(());
            }
            recognized |= meta.is_file();
        }
    }
    if !recognized || install.read_installed().is_none() {
        return Ok(());
    }
    verify_installed_runtime(install.platform, &runtime)?;
    if interrupted.is_none() {
        fs::File::create_new(&started)?;
    }
    recycle(&lib)?;
    ensure!(metadata(&lib)?.is_none(), "旧版lib目录仍存在");
    fs::rename(started, done)?;
    tracing::info!(path = %lib.display(), "旧版启动器运行库已移入回收站");
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn recycle(path: &Path) -> Result<()> {
    // gio trash refuses unsupported volumes. Never copy and recursively unlink across devices.
    let output = std::process::Command::new("/usr/bin/gio")
        .args(["trash", "--"])
        .arg(path)
        .output()?;
    ensure!(
        output.status.success(),
        "gio trash失败: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn recycle(path: &Path) -> Result<()> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    let mut context = trash::TrashContext::new();
    context.set_delete_method(DeleteMethod::NsFileManager);
    context.delete(path)?;
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(super) fn recycle(_: &Path) -> Result<()> {
    anyhow::bail!("当前平台不支持回收站")
}
