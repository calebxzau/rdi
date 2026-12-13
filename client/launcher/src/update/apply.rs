//! Moves staged files into place once every file of a release is staged
//! (J6-PLAN.md section 6, "Apply order"):
//!
//! 1. game runtime jars and other runtime files: new jars get new sha1 folders, so a running
//!    game keeps its open jars;
//! 2. `game-runtime/manifest.json` by an atomic rename, so a launch sees old or new jars, never a mix;
//! 3. `mod_catalog.db`: the launcher holds it open, so a live update leaves it for the next start;
//! 4. `dxcompiler.dll` and `start.exe`: a running exe and a loaded DLL can be renamed, so the old
//!    one moves to a backup and the new one takes its name, used from the next start;
//! 5. `installed.json`, as things are.
//!
//! `runtime/.staging/ready.json` holds the release while files wait, so an interrupted apply
//! finishes at the next start, before the UI opens the catalog.
use super::local::{Hashes, Install, remove_own, write_atomic};
use super::pending::{self, Pending, Swap};
use super::plan::{Plan, Source, Step, staged_path};
use anyhow::{Context, Result, ensure};
use rdi_update_format::{INSTALLED_PATH, INSTALLED_SCHEMA, Installed, InstalledFile, Manifest, UPDATER_OWNED};
use std::path::{Path, PathBuf};

pub const READY: &str = "runtime/.staging/ready.json";
const SWAPPED: [&str; 2] = ["start.exe", "dxcompiler.dll"];
/// Read once at start: a change takes effect from the next start.
const LOADED_AT_START: [&str; 3] = ["start.exe", "dxcompiler.dll", "runtime/mod_catalog.db"];

/// Where an apply stopped.
#[derive(Debug, PartialEq)]
pub struct Applied {
    /// Every file is in place and `installed.json` says so.
    pub complete: bool,
    /// Files left for the next start, such as the catalog the launcher holds open.
    pub waiting: Vec<String>,
    /// The launcher, the DLL or the catalog changed; they are read once at start.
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

fn rank(path: &str) -> u8 {
    match path {
        "runtime/game-runtime/manifest.json" => 1,
        "runtime/mod_catalog.db" => 2,
        "LICENSE-LLVM.txt" | "dxcompiler.dll" => 3,
        "start.exe" => 4,
        _ => 0,
    }
}

/// Applies the ready release. A file that cannot be replaced while the launcher runs stays
/// staged; [`finish_at_start`] completes it.
pub fn apply(install: &Install, manifest: &Manifest) -> Result<Applied> {
    let mut order: Vec<_> = manifest.files.iter().collect();
    order.sort_by_key(|f| (rank(&f.path), f.path.clone()));
    let mut hashes = Hashes::default();
    let mut waiting = vec![];
    let mut swaps = vec![];
    let mut restart_needed = false;
    for file in order {
        let target = install.path(&file.path)?;
        if hashes.get(&target)?.as_deref() == Some(file.sha1.as_str()) {
            continue;
        }
        restart_needed |= LOADED_AT_START.contains(&file.path.as_str());
        let step = Step { file: file.clone(), source: Source::Staged };
        let staged = super::stage::verified_staged(install, &step)?;
        if SWAPPED.contains(&file.path.as_str()) {
            if let Some(backup) = swap(&staged, &target)? {
                swaps.push(Swap { target: file.path.clone(), backup: relative(install, &backup)? });
            }
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // std::fs::rename replaces the target, which fails while another process holds it open.
        if let Err(error) = std::fs::rename(&staged, &target) {
            tracing::info!(path = %file.path, error = %error, "文件正在使用，下次启动时更新");
            waiting.push(file.path.clone());
        }
    }
    if !swaps.is_empty() {
        pending::write(install, &Pending { version: manifest.version.clone(), starts: 0, swaps, rolled_back: false })?;
    }
    write_installed(install, manifest, &waiting)?;
    if waiting.is_empty() {
        remove_own(&install.root.join(READY));
    }
    Ok(Applied { complete: waiting.is_empty(), waiting, restart_needed })
}

/// Before the UI: finishes a release whose files waited, such as the catalog.
pub fn finish_at_start(install: &Install) -> Result<Option<Applied>> {
    let Some(manifest) = read_ready(install) else { return Ok(None) };
    tracing::info!(version = %manifest.version, "继续安装上次没装完的更新");
    apply(install, &manifest).map(Some)
}

/// Renames `target` to a backup and moves `staged` in. Works on a running exe and a loaded DLL.
fn swap(staged: &Path, target: &Path) -> Result<Option<PathBuf>> {
    if !target.exists() {
        std::fs::rename(staged, target).with_context(|| format!("安装{}失败", target.display()))?;
        return Ok(None);
    }
    let backup = free_backup(target);
    std::fs::rename(target, &backup).with_context(|| format!("移开{}失败", target.display()))?;
    if let Err(error) = std::fs::rename(staged, target) {
        if let Err(undo) = std::fs::rename(&backup, target) {
            tracing::error!(error = %undo, target = %target.display(), "恢复旧文件失败");
        }
        return Err(error).with_context(|| format!("安装{}失败", target.display()));
    }
    Ok(Some(backup))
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

/// At start, with no release waiting: files under `runtime/` that `installed.json` does not
/// name, and leftovers in the staging folder. Failures (a jar a running game holds) are only
/// logged and retried at the next start. Nothing outside `runtime/` is touched.
pub fn remove_orphans(install: &Install) -> Result<usize> {
    if install.root.join(READY).exists() {
        return Ok(0);
    }
    let Some(installed) = install.read_installed() else { return Ok(0) };
    let runtime = install.runtime();
    let keep: Vec<PathBuf> = installed.files.iter().map(|f| install.root.join(&f.path)).collect();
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
                if UPDATER_OWNED.contains(&name.as_str()) || format!("runtime/{name}") == INSTALLED_PATH {
                    continue;
                }
            }
            if kind.is_dir() {
                visit.push(path);
            } else if !keep.contains(&path) {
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
