//! `runtime/update-pending.json`: after the launcher (or `dxcompiler.dll` on Windows) is swapped,
//! the next starts count up very early (before GPU init). Once the main window of the actually
//! running new launcher shows, the backups and marker go. A launcher that fails 3 starts in a row
//! is replaced by its backup, which then skips that release by version; a fixed release always has
//! a new version (J6-PLAN.md section 6, N3c).
//!
//! `runtime/update-skip.json`: a release whose new launcher failed its self-check. It is skipped
//! the same way, so it is not downloaded and checked again at every start.
use super::apply::{PREV_RUNTIME_MANIFEST, READY, read_ready};
use super::local::{Install, remove_own, sha1_file, sync_dir, write_atomic};
use anyhow::{Context, Result};
use rdi_update_format::{INSTALLED_SCHEMA, Installed, InstalledFile, is_sha1};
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
    /// Snapshot of `installed.json` before this update, used to reconcile on rollback and to keep
    /// rollback runtime files protected from orphan cleanup.
    #[serde(default)]
    pub previous_installed: Option<Installed>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Swap {
    pub target: String,
    pub backup: String,
    #[serde(default)]
    pub old_sha1: String,
    #[serde(default)]
    pub new_sha1: String,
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
    if let Some(prev) = &pending.previous_installed
        && prev.validate_for(install.platform).is_err()
    {
        return false;
    }
    pending.swaps.iter().all(|swap| {
        install.platform.is_allowed_backup_path(&swap.target, &swap.backup)
            && (swap.old_sha1.is_empty() || is_sha1(&swap.old_sha1))
            && (swap.new_sha1.is_empty() || is_sha1(&swap.new_sha1))
    })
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

/// Older Windows updaters can finish replacing the files before recording their backups.
/// Recover this window only when the ready release and previous installed hashes identify both sides.
fn recover_unrecorded_windows_swap(install: &Install) -> Result<Option<Pending>> {
    if !install.platform.is_windows() || install.root.join(PENDING).exists() {
        return Ok(None);
    }
    let Some(next) = read_ready(install) else { return Ok(None) };
    let Some(previous) = install.read_installed() else { return Ok(None) };
    if previous.version == next.version || is_skipped(install, &next.version) {
        return Ok(None);
    }

    let mut swaps = Vec::new();
    for &target in install.platform.swapped_files().iter().rev() {
        let Some(old) = previous.files.iter().find(|f| f.path == target) else { continue };
        let Some(new) = next.files.iter().find(|f| f.path == target) else { continue };
        if old.sha1 == new.sha1 {
            continue;
        }
        if sha1_file(&install.root.join(target))?.as_deref() != Some(new.sha1.as_str()) {
            return Ok(None);
        }
        let Some(backup) = find_matching_backup(install, target, &old.sha1)? else { return Ok(None) };
        swaps.push(Swap {
            target: target.to_owned(),
            backup,
            old_sha1: old.sha1.clone(),
            new_sha1: new.sha1.clone(),
        });
    }
    if !swaps.iter().any(|swap| swap.target == install.platform.launcher_entry()) {
        return Ok(None);
    }
    tracing::info!(version = %next.version, "已根据校验和恢复上次更新的回滚记录");
    Ok(Some(Pending { version: next.version, swaps, previous_installed: Some(previous), ..Pending::default() }))
}

fn find_matching_backup(install: &Install, target: &str, old_sha1: &str) -> Result<Option<String>> {
    for entry in std::fs::read_dir(&install.root)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else { continue };
        if install.platform.is_allowed_backup_path(target, &name)
            && entry.file_type()?.is_file()
            && sha1_file(&entry.path())?.as_deref() == Some(old_sha1)
        {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// Very early in startup: recognizes actual on-disk swap state by hash, counts starts of a new
/// launcher, and rolls back on the third failed start. Idempotent across crashes.
pub fn on_start(install: &Install) -> Result<OnStart> {
    let mut pending = match read(install) {
        Some(pending) => pending,
        None => match recover_unrecorded_windows_swap(install)? {
            Some(pending) => pending,
            None => return Ok(OnStart::Continue),
        },
    };
    if pending.rolled_back {
        // Ensure a leftover ready.json can never re-apply a rolled-back release.
        remove_own(&install.root.join(READY));
        return Ok(OnStart::Continue);
    }

    // Hash-based crash recovery when old/new sha1s were recorded for the launcher entry.
    let entry = install.platform.launcher_entry();
    if let Some(launcher_swap) = pending.swaps.iter().find(|s| s.target == entry)
        && !launcher_swap.old_sha1.is_empty()
        && !launcher_swap.new_sha1.is_empty()
        && launcher_swap.old_sha1 != launcher_swap.new_sha1
    {
        let target_path = install.root.join(&launcher_swap.target);
        let backup_path = install.root.join(&launcher_swap.backup);
        let target_sha1 = sha1_file(&target_path)?;
        match target_sha1.as_deref() {
            // Switch was never finalized (crash after persisting pending + backup, before rename).
            Some(sha) if sha == launcher_swap.old_sha1 => {
                remove_temp_prepared(&install.root, entry);
                if pending.starts >= MAX_STARTS {
                    // Rollback already placed the old binary back before crashing.
                    restore_previous_runtime(install);
                    remove_own(&install.root.join(READY));
                    reconcile_installed_after_rollback(install, &pending);
                    pending.rolled_back = true;
                    write(install, &pending)?;
                    return Ok(OnStart::Continue);
                }
                tracing::info!(version = %pending.version, "上次启动器切换未完成，清理未生效记录并继续");
                for swap in &pending.swaps {
                    let t = install.root.join(&swap.target);
                    if sha1_file(&t)?.as_deref() == Some(swap.old_sha1.as_str()) {
                        remove_own(&install.root.join(&swap.backup));
                    }
                }
                remove_own(&install.root.join(PENDING));
                return Ok(OnStart::Continue);
            }
            // Target binary disappeared mid-swap while backup is intact: restore backup immediately.
            None if backup_path.is_file() => {
                tracing::error!(version = %pending.version, "启动器入口缺失，从备份恢复旧版");
                return perform_rollback(install, &mut pending);
            }
            _ => {}
        }
    }

    pending.starts += 1;
    write(install, &pending).context("记录启动次数失败")?;
    if pending.starts < MAX_STARTS {
        return Ok(OnStart::Continue);
    }
    tracing::error!(version = %pending.version, starts = pending.starts, "新版启动器多次没能打开窗口，恢复旧版");
    perform_rollback(install, &mut pending)
}

fn perform_rollback(install: &Install, pending: &mut Pending) -> Result<OnStart> {
    let stamp = super::now_ms();
    let entry = install.platform.launcher_entry();
    for swap in &pending.swaps {
        let target = install.root.join(&swap.target);
        let backup = install.root.join(&swap.backup);
        if !backup.is_file() {
            tracing::error!(backup = %swap.backup, "旧版文件不见了，无法恢复");
            continue;
        }
        if install.platform.is_unix() {
            #[cfg(unix)]
            if swap.target == entry {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o755));
            }
            // Single atomic rename on Unix: zero gap where `start` does not exist.
            std::fs::rename(&backup, &target).with_context(|| format!("恢复{}失败", swap.target))?;
            sync_dir(&install.root);
        } else {
            // The running exe on Windows can be renamed, not deleted (checked in the J6 spike).
            if target.exists() {
                let failed = install.root.join(format!("{}.failed-{stamp}", swap.target));
                std::fs::rename(&target, &failed).with_context(|| format!("移开{}失败", swap.target))?;
            }
            std::fs::rename(&backup, &target).with_context(|| format!("恢复{}失败", swap.target))?;
        }
    }
    remove_temp_prepared(&install.root, entry);
    restore_previous_runtime(install);
    // Remove any leftover ready.json so finish_at_start cannot re-apply the failed version.
    remove_own(&install.root.join(READY));
    reconcile_installed_after_rollback(install, pending);
    pending.rolled_back = true;
    write(install, pending)?;
    Ok(OnStart::RolledBack { launcher: install.launcher_path() })
}

fn restore_previous_runtime(install: &Install) {
    let prev = install.root.join(PREV_RUNTIME_MANIFEST);
    let current = install.root.join("runtime/game-runtime/manifest.json");
    if prev.is_file() {
        if let Err(error) = std::fs::rename(&prev, &current) {
            tracing::warn!(error = %error, "恢复旧版游戏运行库清单失败");
        } else if let Some(dir) = current.parent() {
            sync_dir(dir);
        }
    }
}

/// Reconciles `runtime/installed.json` against actual files on disk after a rollback so the
/// updater knows the real installed hashes and will not loop or misreport state.
fn reconcile_installed_after_rollback(install: &Install, pending: &Pending) {
    if let Some(prev) = &pending.previous_installed {
        let mut reconciled = Vec::with_capacity(prev.files.len());
        for file in &prev.files {
            let path = install.root.join(&file.path);
            if let Ok(Some(actual_sha1)) = sha1_file(&path)
                && let Ok(meta) = std::fs::metadata(&path)
            {
                reconciled.push(InstalledFile {
                    path: file.path.clone(),
                    slot: file.slot.clone(),
                    sha1: actual_sha1,
                    size: meta.len(),
                });
            }
        }
        let candidate = Installed {
            schema: INSTALLED_SCHEMA,
            version: prev.version.clone(),
            platform: install.platform.id().to_owned(),
            files: reconciled,
        };
        if let Err(error) = install.write_installed(&candidate) {
            tracing::warn!(error = %format!("{error:#}"), "回滚后校正installed.json失败");
        }
        return;
    }
    // Fallback when no previous_installed snapshot was saved (e.g. legacy pending marker):
    // update any swapped file entries to match their actual hashes on disk.
    if let Some(mut installed) = install.read_installed() {
        for file in &mut installed.files {
            let path = install.root.join(&file.path);
            if let Ok(Some(actual_sha1)) = sha1_file(&path)
                && let Ok(meta) = std::fs::metadata(&path)
            {
                file.sha1 = actual_sha1;
                file.size = meta.len();
            }
        }
        if let Err(error) = install.write_installed(&installed) {
            tracing::warn!(error = %format!("{error:#}"), "回滚后更新installed.json失败");
        }
    }
}

/// After the main window showed: the new launcher works, so backups and the marker go.
/// Must be called by the actually running pending new version (`starts > 0` and matching binary
/// sha1 when recorded), so an old process's first frame can never delete a fresh update's backup.
pub fn confirm(install: &Install, running_exe_sha1: Option<&str>) {
    let Some(pending) = read(install) else { return };
    if pending.rolled_back {
        remove_failed(install);
        return;
    }
    if pending.starts == 0 {
        tracing::debug!(version = %pending.version, "待确认新版尚未启动，当前旧进程不确认更新");
        return;
    }
    let entry = install.platform.launcher_entry();
    if let Some(running_sha1) = running_exe_sha1
        && let Some(launcher_swap) = pending.swaps.iter().find(|s| s.target == entry)
        && !launcher_swap.new_sha1.is_empty()
        && launcher_swap.new_sha1 != running_sha1
    {
        tracing::warn!(
            version = %pending.version,
            running = %running_sha1,
            expected = %launcher_swap.new_sha1,
            "当前运行进程不是待确认的新版，跳过确认以保留备份"
        );
        return;
    }
    for swap in &pending.swaps {
        remove_own(&install.root.join(&swap.backup));
    }
    remove_own(&install.root.join(PREV_RUNTIME_MANIFEST));
    remove_own(&install.root.join(PENDING));
    tracing::info!(version = %pending.version, "新版启动器已正常打开");
}

/// `*.failed-<ms>` beside the binary, left by a Windows rollback; deleted once the process that
/// ran them has gone.
fn remove_failed(install: &Install) {
    let Ok(entries) = std::fs::read_dir(&install.root) else { return };
    let swapped = install.platform.swapped_files();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".failed-") && swapped.iter().any(|s| name.starts_with(s)) {
            remove_own(&entry.path());
        }
    }
}

/// Cleans up leftover `.<entry>.new-*` staging files beside the binary after an interrupted swap.
pub(crate) fn remove_temp_prepared(root: &Path, entry: &str) {
    let prefix = format!(".{entry}.new-");
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for item in entries.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) {
            remove_own(&item.path());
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
