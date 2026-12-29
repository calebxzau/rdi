//! J6b: `rdi-release publish` turns an install package into update files in a local mirror of the
//! master's `client-libs/launcher/` (`J6-PLAN.md` section 5, decisions D7 and D10):
//!
//! ```text
//! <mirror>/<platform>/<version>.json, latest.txt
//! <mirror>/blobs/<sha1>.zst
//! <mirror>/patches/<from>-<to>.zst
//! <mirror>/../launcher-archive/<published version>/...    what retention moved out
//! <updater dir>/updater.exe.zst, updater.exe.sha1         with --updater, from the switch on
//! ```
//!
//! Every file is written to a temporary name and renamed; `latest.txt` comes last, so a mirror
//! synced halfway never offers a release whose files are missing. Nothing is ever deleted.
use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use rdi_update_format::{
    HashingWriter, INSTALLED_PATH, Installed, InstalledFile, MANIFEST_SCHEMA, Manifest, ManifestFile, PATCH_BASES,
    PATCH_KEEP_RATIO, Patch, Platform, compare_versions, decode_blob, decode_patch, encode_blob, encode_patch, is_sha1,
    sha1_hex,
};
use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Keep one platform history window for the next round of direct patches.
pub const KEEP_VERSIONS: usize = PATCH_BASES;
pub const BLOBS_DIR: &str = "blobs";
pub const PATCHES_DIR: &str = "patches";
pub const LATEST_FILE: &str = "latest.txt";
pub const ARCHIVE_DIR: &str = "launcher-archive";
/// The master's `client-libs/updaters/` files behind `/update/updater` and `/update/updater/hash`.
pub const UPDATER_ZST: &str = "updater.exe.zst";
pub const UPDATER_SHA1: &str = "updater.exe.sha1";
pub const UPDATER_ARCHIVE_DIR: &str = "archive";

#[derive(Debug)]
pub struct Report {
    pub manifest: Manifest,
    pub new_blobs: Vec<String>,
    pub patches: Vec<PatchNote>,
    /// Where retention moved files to.
    pub archived: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct PatchNote {
    pub path: String,
    pub from: String,
    pub outcome: PatchOutcome,
}

#[derive(Debug, PartialEq)]
pub enum PatchOutcome {
    Made(u64),
    Reused(u64),
    /// Not under 80% of the blob, so not kept.
    TooLarge { patch: u64, blob: u64 },
    /// The base's blob was archived.
    BaseMissing,
}

mod candidate;
pub mod server;
pub use candidate::{prepare, prepare_batch, publish_package, publish_prepared};

fn build(package: &Path, installed: &Installed, mirror: &Path, out: &Path, previous: &[Manifest]) -> Result<Report> {
    let mut report = Report { manifest: empty_manifest(installed), new_blobs: vec![], patches: vec![], archived: vec![] };
    // Keep the tar reader sequential and bound the uncompressed targets held by each platform.
    // A SHA-1 can appear in several slots. Keep those writes in different batches so even the
    // temporary paths for a blob or a (base, target) patch have only one writer at a time.
    const BATCH_BYTES: usize = 256 * 1024 * 1024;
    let mut pending = Vec::new();
    let mut hashes = HashSet::new();
    let mut pending_bytes = 0;
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::new(File::open(package)?)?);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().replace('\\', "/");
        if name == INSTALLED_PATH {
            continue;
        }
        let file = installed.files.iter().find(|f| f.path == name).with_context(|| format!("installed.json缺少{name}"))?;
        let mut bytes = Vec::with_capacity(file.size as usize);
        entry.read_to_end(&mut bytes)?;
        ensure!(sha1_hex(&bytes) == file.sha1, "{name}与installed.json不符");

        if pending_bytes >= BATCH_BYTES || hashes.contains(&file.sha1) {
            build_files(mirror, out, previous, &mut pending, &mut report)?;
            hashes.clear();
            pending_bytes = 0;
        }
        hashes.insert(&file.sha1);
        pending_bytes += bytes.len();
        pending.push((file, bytes));
    }
    build_files(mirror, out, previous, &mut pending, &mut report)?;
    let files = &mut report.manifest.files;
    ensure!(files.len() == installed.files.len(), "安装包有{}个文件，installed.json有{}个", files.len(), installed.files.len());
    files.sort_by(|a, b| a.path.cmp(&b.path));
    report.manifest.validate(&installed.platform)?;
    Ok(report)
}

fn build_files(
    mirror: &Path,
    out: &Path,
    previous: &[Manifest],
    pending: &mut Vec<(&InstalledFile, Vec<u8>)>,
    report: &mut Report,
) -> Result<()> {
    let results = pending
        .par_drain(..)
        .map(|(file, bytes)| {
            let rel = PathBuf::from(BLOBS_DIR).join(format!("{}.zst", file.sha1));
            let blob = if mirror.join(&rel).is_file() { mirror.join(&rel) } else { out.join(&rel) };
            let new_blob = !blob.is_file();
            if new_blob {
                write_atomic(&blob, |out| encode_blob(bytes.as_slice(), out).map(drop))?;
            }
            let zst_size = std::fs::metadata(&blob)?.len();
            let mut notes = Vec::new();
            let patches = make_patches(mirror, out, previous, file, &bytes, zst_size, &mut notes)?;
            let entry = ManifestFile {
                path: file.path.clone(),
                slot: file.slot.clone(),
                sha1: file.sha1.clone(),
                size: file.size,
                zst_size,
                patches,
            };
            Ok((entry, new_blob, notes))
        })
        .collect::<Result<Vec<_>>>()?;
    for (entry, new_blob, notes) in results {
        if new_blob {
            report.new_blobs.push(entry.path.clone());
        }
        report.patches.extend(notes);
        report.manifest.files.push(entry);
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub struct UpdaterReport {
    pub sha1: String,
    /// Where the pair it replaced was copied; `None` when there was none or it held this launcher.
    pub archived: Option<PathBuf>,
}

/// J6d C1: `/update/updater` serves `updater.exe.zst` and its sha1 to Compose's `UpdaterUpdater`,
/// which replaces `start.exe` with it; from the switch on every release puts its launcher there.
/// The `.zst` is written first and the sha1 last: a Compose launcher that read the old sha1 and
/// then gets the new file fails its check and tries again at its next start.
pub fn write_updater(mirror: &Path, manifest: &Manifest, dir: &Path) -> Result<UpdaterReport> {
    let platform = Platform::parse(&manifest.platform)?;
    ensure!(platform.is_windows(), "--updater只支持Windows平台，不能用于{platform}");
    let launcher = manifest.files.iter().find(|f| f.path == "start.exe").context("版本清单里没有start.exe")?;
    let blob = std::path::absolute(mirror)?.join(BLOBS_DIR).join(format!("{}.zst", launcher.sha1));
    // Compose unpacks with zstd-jni's default window limit (2^27), which is this decoder's default too.
    let mut check = HashingWriter::new(std::io::sink());
    std::io::copy(&mut zstd::stream::read::Decoder::new(File::open(&blob)?)?, &mut check)
        .with_context(|| format!("用默认窗口上限解压{}失败", blob.display()))?;
    let (_, sha1, _) = check.finish();
    ensure!(sha1 == launcher.sha1, "{}的内容与文件名不符", blob.display());

    let zst = dir.join(UPDATER_ZST);
    let sha1_file = dir.join(UPDATER_SHA1);
    let archived = archive_updater(dir, &zst, &sha1_file, &launcher.sha1)?;
    write_atomic(&zst, |out| std::io::copy(&mut File::open(&blob)?, out).map(drop))?;
    write_atomic(&sha1_file, |out| out.write_all(launcher.sha1.as_bytes()))?;
    Ok(UpdaterReport { sha1: launcher.sha1.clone(), archived })
}

/// Copies the pair served now to `<dir>/archive/<its sha1>/`, so the Compose-era `start.exe`
/// stays for a rollback. Copied, not moved, so `/update/updater` never lacks a file in between.
fn archive_updater(dir: &Path, zst: &Path, sha1_file: &Path, new_sha1: &str) -> Result<Option<PathBuf>> {
    let old = match std::fs::read_to_string(sha1_file) {
        Ok(text) => text.trim().to_ascii_lowercase(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("读取{}失败", sha1_file.display())),
    };
    if old == new_sha1 {
        return Ok(None);
    }
    ensure!(is_sha1(&old), "{}里不是sha1: {old}", sha1_file.display());
    ensure!(zst.is_file(), "有{}却没有{}", sha1_file.display(), zst.display());
    let target = dir.join(UPDATER_ARCHIVE_DIR).join(&old);
    // The sha1 names the exe inside, so an archived pair under this name already holds it.
    if !target.join(UPDATER_SHA1).is_file() {
        write_atomic(&target.join(UPDATER_ZST), |out| std::io::copy(&mut File::open(zst)?, out).map(drop))?;
        write_atomic(&target.join(UPDATER_SHA1), |out| out.write_all(old.as_bytes()))?;
    }
    Ok(Some(target))
}

fn empty_manifest(installed: &rdi_update_format::Installed) -> Manifest {
    Manifest {
        schema: MANIFEST_SCHEMA,
        version: installed.version.clone(),
        platform: installed.platform.clone(),
        files: vec![],
    }
}

/// Patches against the last [`PATCH_BASES`] distinct contents of the file's slot, newest first.
fn make_patches(
    mirror: &Path,
    out: &Path,
    previous: &[Manifest],
    file: &InstalledFile,
    target: &[u8],
    zst_size: u64,
    notes: &mut Vec<PatchNote>,
) -> Result<Vec<Patch>> {
    let mut bases: Vec<&str> = vec![];
    for manifest in previous {
        if let Some(old) = manifest.files.iter().find(|f| f.slot == file.slot)
            && old.sha1 != file.sha1
            && !bases.contains(&old.sha1.as_str())
        {
            bases.push(&old.sha1);
            if bases.len() == PATCH_BASES {
                break;
            }
        }
    }
    // Nested Rayon iterators share the same pool across platforms, files and bases.
    let outcomes = bases
        .par_iter()
        .map(|base| make_patch(mirror, out, file, target, zst_size, base))
        .collect::<Result<Vec<_>>>()?;

    // Preserve newest-first order regardless of which worker finished first.
    let mut patches = vec![];
    for (base, outcome) in bases.into_iter().zip(outcomes) {
        if let PatchOutcome::Made(size) | PatchOutcome::Reused(size) = outcome {
            patches.push(Patch { from: base.to_owned(), size });
        }
        notes.push(PatchNote { path: file.path.clone(), from: base.to_owned(), outcome });
    }
    Ok(patches)
}

fn make_patch(mirror: &Path, out: &Path, file: &InstalledFile, target: &[u8], zst_size: u64, base: &str) -> Result<PatchOutcome> {
    let limit = (zst_size as f64 * PATCH_KEEP_RATIO) as u64;
    let rel = PathBuf::from(PATCHES_DIR).join(format!("{base}-{}.zst", file.sha1));
    let path = if mirror.join(&rel).is_file() { mirror.join(&rel) } else { out.join(&rel) };
    if path.is_file() {
        let size = std::fs::metadata(&path)?.len();
        return Ok(if size < limit {
            PatchOutcome::Reused(size)
        } else {
            PatchOutcome::TooLarge { patch: size, blob: zst_size }
        });
    }
    let base_blob = mirror.join(BLOBS_DIR).join(format!("{base}.zst"));
    if !base_blob.is_file() {
        return Ok(PatchOutcome::BaseMissing);
    }
    let mut base_bytes = Vec::new();
    decode_blob(File::open(&base_blob)?, &mut base_bytes).with_context(|| format!("解压{}失败", base_blob.display()))?;
    ensure!(sha1_hex(&base_bytes) == base, "{}的内容与文件名不符", base_blob.display());
    let patch = encode_patch(&base_bytes, target, Vec::new())?;
    let size = patch.len() as u64;
    if size >= limit {
        return Ok(PatchOutcome::TooLarge { patch: size, blob: zst_size });
    }
    // The candidate check decodes every patch, including reused ones.
    write_atomic(&path, |out| out.write_all(&patch))?;
    Ok(PatchOutcome::Made(size))
}

/// Every `<version>.json` of a platform folder, newest first.
fn read_manifests(platform_dir: &Path, platform: &str) -> Result<Vec<Manifest>> {
    let mut manifests = vec![];
    let entries = match std::fs::read_dir(platform_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(manifests),
        Err(error) => return Err(error).with_context(|| format!("读取{}失败", platform_dir.display())),
    };
    for entry in entries {
        let path = entry?.path();
        let Some(version) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix(".json")) else {
            continue;
        };
        let manifest: Manifest = serde_json::from_slice(&std::fs::read(&path)?)
            .with_context(|| format!("版本清单格式无效: {}", path.display()))?;
        ensure!(manifest.version == version, "{}里的版本是{}", path.display(), manifest.version);
        manifest.validate(platform).with_context(|| format!("版本清单无效: {}", path.display()))?;
        manifests.push(manifest);
    }
    let mut failed = None;
    manifests.sort_by(|a, b| {
        compare_versions(&b.version, &a.version).unwrap_or_else(|error| {
            failed.get_or_insert(error);
            Ordering::Equal
        })
    });
    if let Some(error) = failed {
        return Err(error);
    }
    Ok(manifests)
}

/// Decision D10: keeps the newest `keep` versions of every platform, and the one `latest.txt`
/// names. Older manifests, and every blob and patch no kept manifest names, move to
/// `<mirror>/../launcher-archive/<published>/` with their relative paths.
pub fn retain(mirror: &Path, published: &str, keep: usize) -> Result<Vec<PathBuf>> {
    let archive = mirror.parent().context("镜像目录没有上级目录")?.join(ARCHIVE_DIR).join(published);
    let mut moved = vec![];
    let mut blobs = HashSet::new();
    let mut patches = HashSet::new();
    for entry in std::fs::read_dir(mirror)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type()?.is_dir() || name == BLOBS_DIR || name == PATCHES_DIR {
            continue;
        }
        let latest = match std::fs::read_to_string(entry.path().join(LATEST_FILE)) {
            Ok(text) => Some(text.trim().to_owned()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error).context("读取latest.txt失败"),
        };
        for (index, manifest) in read_manifests(&entry.path(), &name)?.into_iter().enumerate() {
            if index < keep || latest.as_deref() == Some(manifest.version.as_str()) {
                for file in &manifest.files {
                    blobs.insert(format!("{}.zst", file.sha1));
                    for patch in &file.patches {
                        patches.insert(format!("{}-{}.zst", patch.from, file.sha1));
                    }
                }
            } else {
                let file = format!("{}.json", manifest.version);
                moved.push(move_unique(&entry.path().join(&file), &archive.join(&name).join(&file))?);
            }
        }
    }
    for (dir, referenced) in [(BLOBS_DIR, &blobs), (PATCHES_DIR, &patches)] {
        let entries = match std::fs::read_dir(mirror.join(dir)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !referenced.contains(&name) {
                moved.push(move_unique(&entry.path(), &archive.join(dir).join(&name))?);
            }
        }
    }
    Ok(moved)
}

/// Moves `from` to `to`, or to `to.1`, `to.2`, ... when `to` exists. Never overwrites.
fn move_unique(from: &Path, to: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(to.parent().context("归档路径没有上级目录")?)?;
    let mut target = to.to_path_buf();
    let mut n = 0;
    while target.exists() {
        n += 1;
        target = PathBuf::from(format!("{}.{n}", to.display()));
    }
    std::fs::rename(from, &target).with_context(|| format!("归档{}失败", from.display()))?;
    Ok(target)
}

/// Writes `path` through `.<name>.partial` beside it and a rename.
fn write_atomic(path: &Path, write: impl FnOnce(&mut std::io::BufWriter<File>) -> std::io::Result<()>) -> Result<()> {
    let dir = path.parent().context("没有上级目录")?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().context("没有文件名")?.to_string_lossy();
    let temp = dir.join(format!(".{name}.partial"));
    let result = (|| -> Result<()> {
        let mut out = std::io::BufWriter::new(File::create(&temp)?);
        write(&mut out)?;
        out.into_inner().map_err(|error| error.into_error())?.sync_all()?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = std::fs::remove_file(&temp)
            && cleanup.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("清理临时文件失败 {}: {cleanup}", temp.display());
        }
        bail!("写入{}失败: {error:#}", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
