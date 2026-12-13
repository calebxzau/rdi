//! Moves staged files into place once every file of a release is staged
//! (J6-PLAN.md section 6, N3c "应用" / "Unix替换" / "清理"):
//!
//! 1. game runtime jars and other runtime files: new jars get new sha1 folders, so a running
//!    game keeps its open jars;
//! 2. `game-runtime/manifest.json` by an atomic rename (saving the previous copy for rollback),
//!    so a launch sees old or new jars, never a mix;
//! 3. `mod_catalog.db`: read once at startup; on Windows a live update leaves it for next start;
//! 4. Windows `LICENSE-LLVM.txt` / `dxcompiler.dll`, then the platform launcher (`start.exe` or
//!    `start`) last;
//! 5. `installed.json`, as things are.
//!
//! On Unix, swapping `start` creates a hardlink backup (or verified copy fallback) while `start`
//! stays in place, persists `update-pending.json` first, and atomically replaces `start` with one
//! `rename(2)` on the same filesystem so there is never a gap without a launcher binary.
use super::local::{Hashes, Install, partial, remove_own, sha1_file, sync_dir, write_atomic};
use super::pending::{self, Pending, Swap};
use super::plan::{Plan, Source, Step, staged_path};
use anyhow::{Context, Result, ensure};
use rdi_update_format::{
    HashingWriter, INSTALLED_PATH, INSTALLED_SCHEMA, Installed, InstalledFile, Manifest, Platform, UPDATER_OWNED,
};
use std::collections::HashSet;
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

pub const READY: &str = "runtime/.staging/ready.json";
pub const GAME_RUNTIME_MANIFEST: &str = "runtime/game-runtime/manifest.json";
pub const PREV_RUNTIME_MANIFEST: &str = "runtime/game-runtime/manifest.json.prev";

/// Where an apply stopped.
#[derive(Debug, PartialEq)]
pub struct Applied {
    /// Every file is in place and `installed.json` says so.
    pub complete: bool,
    /// Files left for the next start, such as the catalog held open on Windows.
    pub waiting: Vec<String>,
    /// The launcher, DXC or the catalog changed; they are read once at start.
    pub restart_needed: bool,
}

/// Records the release as ready; call once every file is staged.
pub fn mark_ready(install: &Install, manifest: &Manifest) -> Result<()> {
    write_atomic(&install.root.join(READY), &serde_json::to_vec(manifest)?)
}

pub fn read_ready(install: &Install) -> Option<Manifest> {
    let path = install.root.join(READY);
    let bytes = std::fs::read(&path).ok()?;
    match serde_json::from_slice::<Manifest>(&bytes)
        .map_err(anyhow::Error::from)
        .and_then(|manifest| manifest.validate(install.platform.id()).map(|()| manifest))
    {
        Ok(manifest) => Some(manifest),
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "ready.json无效，已忽略");
            remove_own(&path);
            None
        }
    }
}

fn rank(platform: Platform, path: &str) -> u8 {
    if path == platform.launcher_entry() {
        return 4;
    }
    match path {
        GAME_RUNTIME_MANIFEST => 1,
        "runtime/mod_catalog.db" => 2,
        "LICENSE-LLVM.txt" | "dxcompiler.dll" => 3,
        _ => 0,
    }
}

/// Applies the ready release. A file held open on Windows stays staged (`waiting`) and
/// [`finish_at_start`] completes it; permanent filesystem errors (permissions, read-only FS, disk
/// full, cross-device) fail immediately so they are never mistaken for a retryable busy file.
pub fn apply(install: &Install, manifest: &Manifest) -> Result<Applied> {
    manifest.validate(install.platform.id()).context("待应用的版本清单无效")?;
    let previous_installed = install.read_installed();
    let swapped_files = install.platform.swapped_files();
    let loaded_at_start = install.platform.loaded_at_start_files();
    let mut order: Vec<_> = manifest.files.iter().collect();
    order.sort_by_key(|f| (rank(install.platform, &f.path), f.path.clone()));

    let mut hashes = Hashes::default();
    let mut waiting = vec![];
    let mut swaps = vec![];
    let mut restart_needed = false;

    for file in order {
        let target = install.path(&file.path)?;
        let current_sha1 = hashes.get(&target)?;
        if current_sha1.as_deref() == Some(file.sha1.as_str()) {
            continue;
        }
        restart_needed |= loaded_at_start.contains(&file.path.as_str());
        let step = Step { file: file.clone(), source: Source::Staged };
        let staged = super::stage::verified_staged(install, &step)?;

        if swapped_files.contains(&file.path.as_str()) {
            if install.platform.is_unix() {
                if let Some(swap) = swap_unix(
                    install,
                    &staged,
                    &target,
                    &file.path,
                    current_sha1.as_deref(),
                    &file.sha1,
                    &manifest.version,
                    &swaps,
                    previous_installed.as_ref(),
                )? {
                    swaps.push(swap);
                }
            } else if let Some(backup) = swap_windows(&staged, &target)? {
                swaps.push(Swap {
                    target: file.path.clone(),
                    backup: relative(install, &backup)?,
                    old_sha1: current_sha1.unwrap_or_default(),
                    new_sha1: file.sha1.clone(),
                });
            }
            continue;
        }

        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| classify_fs_error(&file.path, e))?;
        }
        // Keep the previous game-runtime manifest so rollback restores matching jar pointers.
        if file.path == GAME_RUNTIME_MANIFEST && target.is_file() {
            let prev_bytes = std::fs::read(&target).map_err(|e| classify_fs_error(&file.path, e))?;
            write_atomic(&install.root.join(PREV_RUNTIME_MANIFEST), &prev_bytes)?;
        }
        // std::fs::rename replaces the target atomically on Unix; on Windows it fails while
        // another process holds the file open (such as SQLite holding mod_catalog.db).
        if let Err(error) = std::fs::rename(&staged, &target) {
            if is_file_busy(&error, &target) {
                tracing::info!(path = %file.path, error = %error, "文件正在使用，下次启动时更新");
                waiting.push(file.path.clone());
            } else {
                return Err(classify_fs_error(&file.path, error));
            }
        } else if let Some(parent) = target.parent() {
            sync_dir(parent);
        }
    }

    if !swaps.is_empty() {
        pending::write(
            install,
            &Pending {
                version: manifest.version.clone(),
                starts: 0,
                swaps,
                rolled_back: false,
                previous_installed,
            },
        )?;
    }
    write_installed(install, manifest, &waiting)?;
    if waiting.is_empty() {
        remove_own(&install.root.join(READY));
    }
    Ok(Applied { complete: waiting.is_empty(), waiting, restart_needed })
}

/// Before the UI: finishes a release whose files waited, such as the catalog on Windows.
pub fn finish_at_start(install: &Install) -> Result<Option<Applied>> {
    let Some(manifest) = read_ready(install) else { return Ok(None) };
    if pending::is_skipped(install, &manifest.version) {
        tracing::warn!(version = %manifest.version, "跳过已失败版本的未完成更新");
        remove_own(&install.root.join(READY));
        return Ok(None);
    }
    tracing::info!(version = %manifest.version, "继续安装上次没装完的更新");
    apply(install, &manifest).map(Some)
}

/// Windows swap: renames `target` to a backup and moves `staged` in. Works on a running exe and a
/// loaded DLL.
fn swap_windows(staged: &Path, target: &Path) -> Result<Option<PathBuf>> {
    if !target.exists() {
        std::fs::rename(staged, target).map_err(|e| classify_fs_error(&target.display().to_string(), e))?;
        return Ok(None);
    }
    let backup = free_backup(target);
    std::fs::rename(target, &backup).map_err(|e| classify_fs_error(&target.display().to_string(), e))?;
    if let Err(error) = std::fs::rename(staged, target) {
        if let Err(undo) = std::fs::rename(&backup, target) {
            tracing::error!(error = %undo, target = %target.display(), "恢复旧文件失败");
        }
        return Err(classify_fs_error(&target.display().to_string(), error));
    }
    Ok(Some(backup))
}

/// Unix atomic swap:
/// 1. Prepares the new binary beside `target` (same filesystem), verifies sha1, sets 0755, fsyncs;
/// 2. Creates a hardlink backup of the old binary (or verified copy fallback) while `target` stays
///    untouched;
/// 3. Persists `update-pending.json` before replacing `target`;
/// 4. Replaces `target` with a single `rename(2)` + directory fsync (zero gap).
#[allow(clippy::too_many_arguments)]
fn swap_unix(
    install: &Install,
    staged: &Path,
    target: &Path,
    rel_path: &str,
    old_sha1: Option<&str>,
    new_sha1: &str,
    version: &str,
    existing_swaps: &[Swap],
    previous_installed: Option<&Installed>,
) -> Result<Option<Swap>> {
    let stamp = super::now_ms();
    let prepared = install.root.join(format!(".{rel_path}.new-{stamp}"));
    let is_launcher = rel_path == install.platform.launcher_entry();
    prepare_same_fs(staged, &prepared, new_sha1, is_launcher)
        .with_context(|| format!("准备新版本{rel_path}失败"))?;

    if !target.exists() {
        if let Err(error) = std::fs::rename(&prepared, target) {
            remove_own(&prepared);
            return Err(classify_fs_error(rel_path, error));
        }
        sync_dir(&install.root);
        remove_own(staged);
        return Ok(None);
    }

    let old_sha1 = match old_sha1 {
        Some(sha) => sha.to_owned(),
        None => sha1_file(target)?.context("无法计算旧版启动器哈希")?,
    };
    let backup = free_backup(target);
    if let Err(error) = create_unix_backup(target, &backup, &old_sha1, is_launcher) {
        remove_own(&prepared);
        return Err(error.context(format!("备份旧版{rel_path}失败，已保留原程序")));
    }
    sync_dir(&install.root);

    let swap = Swap {
        target: rel_path.to_owned(),
        backup: relative(install, &backup)?,
        old_sha1,
        new_sha1: new_sha1.to_owned(),
    };
    let mut all_swaps = existing_swaps.to_vec();
    all_swaps.push(swap.clone());
    if let Err(error) = pending::write(
        install,
        &Pending {
            version: version.to_owned(),
            starts: 0,
            swaps: all_swaps,
            rolled_back: false,
            previous_installed: previous_installed.cloned(),
        },
    ) {
        remove_own(&prepared);
        remove_own(&backup);
        return Err(error.context("写入切换记录失败，已保留原程序"));
    }

    if let Err(error) = std::fs::rename(&prepared, target) {
        remove_own(&prepared);
        remove_own(&backup);
        if existing_swaps.is_empty() {
            remove_own(&install.root.join(pending::PENDING));
        }
        return Err(classify_fs_error(rel_path, error));
    }
    sync_dir(&install.root);
    remove_own(staged);
    Ok(Some(swap))
}

fn prepare_same_fs(staged: &Path, prepared: &Path, expected_sha1: &str, executable: bool) -> Result<()> {
    let result = (|| -> Result<()> {
        let mut src = File::open(staged).with_context(|| format!("打开暂存文件{}失败", staged.display()))?;
        let mut out = HashingWriter::new(BufWriter::new(
            File::create(prepared).map_err(|e| classify_fs_error(&prepared.display().to_string(), e))?,
        ));
        std::io::copy(&mut src, &mut out).map_err(|e| classify_fs_error(&prepared.display().to_string(), e))?;
        let (writer, sha1, _) = out.finish();
        let file = writer.into_inner().map_err(|e| classify_fs_error(&prepared.display().to_string(), e.into_error()))?;
        file.sync_all().map_err(|e| classify_fs_error(&prepared.display().to_string(), e))?;
        ensure!(sha1 == expected_sha1, "准备替换文件时校验和不一致");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if executable { 0o755 } else { 0o644 };
            std::fs::set_permissions(prepared, std::fs::Permissions::from_mode(mode))
                .with_context(|| format!("设置{}权限失败", prepared.display()))?;
        }
        #[cfg(not(unix))]
        let _ = executable;
        Ok(())
    })();
    if result.is_err() {
        remove_own(prepared);
    }
    result
}

/// Hardlinks `target` to `backup`; when the filesystem does not support hard links, copies
/// `target` into a temp file, verifies sha1, fsyncs and renames into `backup`.
fn create_unix_backup(target: &Path, backup: &Path, expected_sha1: &str, executable: bool) -> Result<()> {
    if std::fs::hard_link(target, backup).is_ok() {
        return Ok(());
    }
    let temp = partial(backup);
    let result = prepare_same_fs(target, &temp, expected_sha1, executable)
        .and_then(|()| std::fs::rename(&temp, backup).map_err(|e| classify_fs_error(&backup.display().to_string(), e)));
    if result.is_err() {
        remove_own(&temp);
    }
    result
}

/// True only when `rename` failed because another process holds `target` open (Windows only).
/// Permanent errors (permission denied, read-only FS, disk full, cross-device) always return false.
fn is_file_busy(error: &std::io::Error, target: &Path) -> bool {
    #[cfg(windows)]
    {
        match error.raw_os_error() {
            Some(32 | 33) => true, // ERROR_SHARING_VIOLATION / ERROR_LOCK_VIOLATION
            Some(5) => target.is_file(), // ERROR_ACCESS_DENIED on an open existing target file
            _ => false,
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (error, target);
        false
    }
}

fn classify_fs_error(path: &str, error: std::io::Error) -> anyhow::Error {
    let reason = match error.kind() {
        std::io::ErrorKind::PermissionDenied => "权限不足",
        std::io::ErrorKind::ReadOnlyFilesystem => "文件系统只读",
        std::io::ErrorKind::StorageFull => "磁盘空间不足",
        std::io::ErrorKind::CrossesDevices => "跨文件系统无法原子替换",
        _ => match error.raw_os_error() {
            Some(28 | 122 | 112) => "磁盘空间不足", // ENOSPC / EDQUOT / ERROR_DISK_FULL
            Some(30 | 19) => "文件系统只读",        // EROFS / ERROR_WRITE_PROTECT
            Some(13 | 1) => "权限不足",             // EACCES / EPERM
            Some(18) => "跨文件系统无法原子替换",   // EXDEV
            _ => "写入或替换文件失败",
        },
    };
    anyhow::Error::new(error).context(format!("更新{path}失败（{reason}）"))
}

/// `<target>.old`, or `<target>.old-<ms>` while an older backup is still held by a process.
fn free_backup(target: &Path) -> PathBuf {
    let old = PathBuf::from(format!("{}.old", target.display()));
    match std::fs::remove_file(&old) {
        Ok(()) => old,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => old,
        Err(_) => PathBuf::from(format!("{}.old-{}", target.display(), super::now_ms())),
    }
}

fn relative(install: &Install, path: &Path) -> Result<String> {
    Ok(path.strip_prefix(&install.root).context("备份不在安装目录里")?.to_string_lossy().replace('\\', "/"))
}

/// The release's files, except the waiting ones, which keep their previous entry.
fn write_installed(install: &Install, manifest: &Manifest, waiting: &[String]) -> Result<()> {
    let previous = install.read_installed();
    let mut files = vec![];
    for file in &manifest.files {
        if waiting.contains(&file.path) {
            if let Some(old) = previous.as_ref().and_then(|p| p.files.iter().find(|f| f.slot == file.slot)) {
                files.push(old.clone());
            }
            continue;
        }
        files.push(InstalledFile { path: file.path.clone(), slot: file.slot.clone(), sha1: file.sha1.clone(), size: file.size });
    }
    install.write_installed(&Installed {
        schema: INSTALLED_SCHEMA,
        version: manifest.version.clone(),
        platform: manifest.platform.clone(),
        files,
    })
}

/// At start, cleans up unreferenced updater-managed files under `runtime/` when safe.
/// Never deletes files needed by a pending/rollbackable release or a running game; defers
/// runtime jar cleanup whenever running-game state cannot be read.
pub fn remove_orphans(install: &Install) -> Result<usize> {
    remove_orphans_with_games(install, &crate::play::recovery::path())
}

pub(crate) fn remove_orphans_with_games(install: &Install, running_games_path: &Path) -> Result<usize> {
    if install.root.join(READY).exists() {
        return Ok(0);
    }
    let pending = pending::read(install);
    if pending.as_ref().is_some_and(|p| !p.rolled_back) {
        // An update is still pending confirmation or rollback: keep all old runtime files intact.
        return Ok(0);
    }
    let Some(installed) = install.read_installed() else { return Ok(0) };

    // On Unix unlinking an open jar succeeds, so we must check running game state explicitly
    // and defer whenever any game is alive or the journal cannot be read.
    let defer_game_runtime = match crate::play::recovery::read(running_games_path) {
        Ok(games) => games.iter().any(crate::play::recovery::matches),
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "无法确认运行中的游戏状态，延后清理旧运行库");
            true
        }
    };

    let runtime = install.runtime();
    let game_runtime_dir = runtime.join("game-runtime");
    let mut keep: HashSet<PathBuf> = installed.files.iter().map(|f| install.root.join(&f.path)).collect();
    if let Some(prev) = pending.as_ref().and_then(|p| p.previous_installed.as_ref()) {
        for file in &prev.files {
            keep.insert(install.root.join(&file.path));
        }
    }
    for manifest_rel in [GAME_RUNTIME_MANIFEST, PREV_RUNTIME_MANIFEST] {
        let manifest_path = install.root.join(manifest_rel);
        collect_runtime_manifest_jars(&game_runtime_dir, &manifest_path, &mut keep);
    }

    let mut removed = 0;
    let mut visit = vec![runtime.clone()];
    while let Some(dir) = visit.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if dir == runtime {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == ".staging" {
                    removed += clear_staging(&path);
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                if UPDATER_OWNED.contains(&lower.as_str())
                    || lower.starts_with('.')
                    || lower.starts_with("update-")
                    || format!("runtime/{name}") == INSTALLED_PATH
                {
                    continue;
                }
            }
            if defer_game_runtime && path.starts_with(&game_runtime_dir) {
                continue;
            }
            if kind.is_dir() {
                visit.push(path);
            } else if !keep.contains(&path) {
                // Only remove files in updater-managed runtime areas (e.g., old game-runtime jars
                // or obsolete prev manifest once no pending update exists).
                match std::fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(error) => tracing::info!(path = %path.display(), error = %error, "旧文件暂时删不掉，下次再试"),
                }
            }
        }
    }
    remove_empty_dirs(&runtime);
    Ok(removed)
}

fn collect_runtime_manifest_jars(game_runtime_dir: &Path, manifest_path: &Path, keep: &mut HashSet<PathBuf>) {
    let Ok(text) = std::fs::read_to_string(manifest_path) else { return };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else { return };
    for key in ["kotlin", "zstd", "media"] {
        if let Some(arr) = value.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(rel) = item.as_str() {
                    keep.insert(game_runtime_dir.join(rel));
                }
            }
        }
    }
    for key in ["mediaNative", "forgeguard"] {
        if let Some(rel) = value.get(key).and_then(|v| v.as_str()) {
            keep.insert(game_runtime_dir.join(rel));
        }
    }
}

fn clear_staging(staging: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(staging) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|k| k.is_file()) && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Empty folders below `dir`, such as an old jar's sha1 folder; `dir` itself stays.
fn remove_empty_dirs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|k| k.is_dir()) {
            let path = entry.path();
            remove_empty_dirs(&path);
            // Fails, as wanted, when the folder is not empty.
            let _ = std::fs::remove_dir(&path);
        }
    }
}

/// Every staged file of the plan is in the staging folder; used before marking ready.
pub fn all_staged(install: &Install, plan: &Plan) -> Result<()> {
    for step in &plan.steps {
        if step.source != Source::Keep {
            let staged = staged_path(install, &step.file);
            ensure!(staged.is_file(), "{}没有下载完", step.file.path);
        }
    }
    Ok(())
}
