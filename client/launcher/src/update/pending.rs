//! `runtime/update-pending.json`: after the launcher or `dxcompiler.dll` was swapped, the next
//! starts count up very early (before GPU init). Once the main window shows, the backups and the
//! marker go. A launcher that fails 3 starts in a row is replaced by its backup, which then skips
//! that release by version; a fixed release always has a new version (J6-PLAN.md section 6).
//!
//! `runtime/update-skip.json`: a release whose new launcher failed its self-check. It is skipped
//! the same way, so it is not downloaded and checked again at every start. A separate file,
//! because the marker above may still guard the launcher that runs now.
use super::local::{Install, remove_own, write_atomic};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const PENDING: &str = "runtime/update-pending.json";
/// The third start of a new launcher that never showed its window restores the old one.
pub const MAX_STARTS: u32 = 3;
pub const SKIP: &str = "runtime/update-skip.json";

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct Skip {
    pub version: String,
    /// Why, for the log and for whoever looks at the folder.
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    /// The release that was applied; skipped after a rollback.
    pub version: String,
    pub starts: u32,
    /// Relative paths: the swapped file and its backup.
    pub swaps: Vec<Swap>,
    pub rolled_back: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Swap {
    pub target: String,
    pub backup: String,
}

pub fn read(install: &Install) -> Option<Pending> {
    let path = install.root.join(PENDING);
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<Pending>(&bytes) {
            Ok(pending) => {
                if validate_pending(install, &pending) {
                    Some(pending)
                } else {
                    tracing::warn!("update-pending.json包含非法平台或路径，已忽略");
                    None
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "update-pending.json无效，已忽略");
                None
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(error = %error, "读取update-pending.json失败");
            None
        }
    }
}

fn validate_pending(install: &Install, pending: &Pending) -> bool {
    if rdi_update_format::compare_versions(&pending.version, &pending.version).is_err() {
        return false;
    }
    pending.swaps.iter().all(|swap| install.platform.is_allowed_backup_path(&swap.target, &swap.backup))
}

pub fn write(install: &Install, pending: &Pending) -> Result<()> {
    write_atomic(&install.root.join(PENDING), &serde_json::to_vec_pretty(pending)?)
}

/// What the start should do.
#[derive(Debug, PartialEq)]
pub enum OnStart {
    Continue,
    /// The old launcher is back in place; start it and exit.
    RolledBack { launcher: PathBuf },
}

/// Very early in startup: counts the start of a new launcher and rolls back on the third.
pub fn on_start(install: &Install) -> Result<OnStart> {
    let Some(mut pending) = read(install) else { return Ok(OnStart::Continue) };
    if pending.rolled_back {
        return Ok(OnStart::Continue);
    }
    pending.starts += 1;
    write(install, &pending).context("记录启动次数失败")?;
    if pending.starts < MAX_STARTS {
        return Ok(OnStart::Continue);
    }
    tracing::error!(version = %pending.version, starts = pending.starts, "新版启动器多次没能打开窗口，恢复旧版");
    let stamp = super::now_ms();
    for swap in &pending.swaps {
        let target = install.root.join(&swap.target);
        let backup = install.root.join(&swap.backup);
        if !backup.is_file() {
            tracing::error!(backup = %swap.backup, "旧版文件不见了，无法恢复");
            continue;
        }
        // The running exe can be renamed, not deleted (checked in the J6 spike).
        let failed = install.root.join(format!("{}.failed-{stamp}", swap.target));
        std::fs::rename(&target, &failed).with_context(|| format!("移开{}失败", swap.target))?;
        std::fs::rename(&backup, &target).with_context(|| format!("恢复{}失败", swap.target))?;
    }
    pending.rolled_back = true;
    write(install, &pending)?;
    Ok(OnStart::RolledBack { launcher: install.root.join("start.exe") })
}

/// After the main window showed: the new launcher works, so backups and the marker go. After a
/// rollback, only the failed files go; the marker stays so that release is skipped.
pub fn confirm(install: &Install) {
    let Some(pending) = read(install) else { return };
    if pending.rolled_back {
        remove_failed(&install.root);
        return;
    }
    for swap in &pending.swaps {
        remove_own(&install.root.join(&swap.backup));
    }
    remove_own(&install.root.join(PENDING));
    tracing::info!(version = %pending.version, "新版启动器已正常打开");
}

/// `*.failed-<ms>` beside the exe, left by a rollback; deleted once the process that ran them
/// has gone.
fn remove_failed(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".failed-") && (name.starts_with("start.exe") || name.starts_with("dxcompiler.dll")) {
            remove_own(&entry.path());
        }
    }
}

/// The release this marker says failed, so the check skips it.
pub fn skipped_version(install: &Install) -> Option<String> {
    read(install).filter(|p| p.rolled_back).map(|p| p.version)
}

/// Remembers a release whose new launcher failed its self-check; replaces an older one.
pub fn skip(install: &Install, version: &str, reason: &str) -> Result<()> {
    let skip = Skip { version: version.to_owned(), reason: reason.to_owned() };
    write_atomic(&install.root.join(SKIP), &serde_json::to_vec_pretty(&skip)?).context("记录跳过的版本失败")
}

fn read_skip(install: &Install) -> Option<Skip> {
    let path = install.root.join(SKIP);
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(skip) => Some(skip),
            Err(error) => {
                tracing::warn!(error = %error, "update-skip.json无效，已忽略");
                None
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(error = %error, "读取update-skip.json失败");
            None
        }
    }
}

/// `version` was rolled back or its launcher failed the self-check.
pub fn is_skipped(install: &Install, version: &str) -> bool {
    skipped_version(install).as_deref() == Some(version) || read_skip(install).is_some_and(|s| s.version == version)
}
