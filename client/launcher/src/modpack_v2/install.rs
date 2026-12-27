//! Local Modpack V2 instances. Only verified installation bytes enter the journal.
mod journal;
#[cfg(test)]
mod tests;

use crate::{
    digests::{self, Algorithm},
    pack_install::{linked, tx::atomic},
    play::{MutationKind, Sessions},
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
use rdi_modpack::{InstallManifest, Platform, Policy, Revision};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const RECORD: &str = ".rdi/v2-install.json";
const JOURNAL: &str = ".rdi/v2-journal.json";
const UNREFERENCED: &str = ".rdi/v2-unreferenced.json";
const RETENTION_SECONDS: u64 = 168 * 60 * 60;

pub fn main_dir(versions: &Path, version_id: Uuid) -> PathBuf {
    versions.join(format!("v2-{version_id}"))
}

pub fn dm_dir(versions: &Path, revision: Revision) -> PathBuf {
    versions.join(format!("v2-{}-dm-{}", revision.version_id, revision.rev_id))
}

fn safe(root: &Path, relative: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for component in std::iter::once("").chain(relative.split('/')) {
        if !component.is_empty() {
            ensure!(
                !matches!(component, "." | "..") && !component.contains(['\\', ':', '\0']),
                "安装路径无效"
            );
            path.push(component);
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) => ensure!(!linked(&meta), "整合包内不能使用链接 {}", path.display()),
            Err(err) if err.kind() == ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
    }
    Ok(path)
}

fn lock(versions: &Path, version_id: Uuid) -> Result<File> {
    let path = safe(versions, &format!(".rdi-v2/{version_id}.lock"))?;
    fs::create_dir_all(path.parent().unwrap())?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    file.try_lock().context("整合包正在安装或修复")?;
    Ok(file)
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn world(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("saves/")?;
    let (name, _) = rest.split_once('/')?;
    Some(&path[..6 + name.len()])
}

#[derive(Clone, Copy)]
struct Entry<'a> {
    size: u64,
    hash: &'a str,
    algorithm: Algorithm,
    policy: Policy,
}

impl Entry<'_> {
    fn matches(self, path: &Path) -> Result<bool> {
        if !path.try_exists()? {
            return Ok(false);
        }
        let meta = path.metadata()?;
        ensure!(meta.is_file(), "目标不是普通文件 {}", path.display());
        Ok(meta.len() == self.size
            && digests::hash(path, self.algorithm, &Cancellation::default())? == self.hash)
    }
}

fn entries(manifest: &InstallManifest) -> Result<BTreeMap<&str, Entry<'_>>> {
    manifest.revision.validate()?;
    let content = &manifest.content;
    let worlds = content
        .files
        .iter()
        .filter_map(|file| world(&file.path).map(str::to_owned))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    content.check(u64::MAX, &worlds)?;
    let mut files = BTreeMap::new();
    for item in &content.items {
        let algorithm = match item.platform {
            Platform::CurseForge => Algorithm::Murmur2,
            Platform::Modrinth => Algorithm::Sha1,
            Platform::GitHub => Algorithm::Sha256,
        };
        files.insert(
            item.target_path.as_str(),
            Entry {
                size: item.file_size,
                hash: &item.hash,
                algorithm,
                policy: Policy::Managed,
            },
        );
    }
    for file in &content.files {
        files.insert(
            file.path.as_str(),
            Entry {
                size: file.raw_size,
                hash: &file.sha1,
                algorithm: Algorithm::Sha1,
                policy: file.policy,
            },
        );
    }
    Ok(files)
}

pub fn installed(dir: &Path) -> Result<Option<InstallManifest>> {
    ensure!(
        !safe(dir, JOURNAL)?.try_exists()?,
        "整合包安装中断，需要先恢复"
    );
    let record = safe(dir, RECORD)?;
    if !record.try_exists()? {
        return Ok(None);
    }
    let manifest: InstallManifest = serde_json::from_reader(File::open(&record)?)?;
    entries(&manifest)?;
    let revision = manifest.revision;
    let versions = dir.parent().context("整合包目录无效")?;
    ensure!(
        dir == main_dir(versions, revision.version_id) || dir == dm_dir(versions, revision),
        "整合包记录与目录不符"
    );
    Ok(Some(manifest))
}

pub fn select(versions: &Path, revision: Revision, for_dm: bool) -> Result<PathBuf> {
    revision.validate()?;
    let main = main_dir(versions, revision.version_id);
    if for_dm && !installed(&main)?.is_some_and(|m| m.revision == revision) {
        Ok(dm_dir(versions, revision))
    } else {
        Ok(main)
    }
}

pub fn install_with_sessions(
    sessions: &Sessions,
    versions: &Path,
    manifest: &InstallManifest,
    staging: &Path,
    for_dm: bool,
    pinned: &[Revision],
) -> Result<PathBuf> {
    let revision = manifest.revision;
    let mut ids = vec![
        main_dir(versions, revision.version_id),
        dm_dir(versions, revision),
    ];
    ids.extend(
        pinned
            .iter()
            .filter(|r| r.version_id == revision.version_id)
            .map(|r| dm_dir(versions, *r)),
    );
    let ids: Vec<_> = ids
        .iter()
        .map(|dir| dir.file_name().unwrap().to_str().unwrap())
        .collect();
    let _lease = sessions.reserve_pack_mutation(&ids, MutationKind::Install)?;
    install(versions, manifest, staging, for_dm, pinned)
}

pub fn install(
    versions: &Path,
    manifest: &InstallManifest,
    staging: &Path,
    for_dm: bool,
    pinned: &[Revision],
) -> Result<PathBuf> {
    let revision = manifest.revision;
    entries(manifest)?;
    let _lock = lock(versions, revision.version_id)?;
    let main = main_dir(versions, revision.version_id);
    if !for_dm {
        super::zstd_jni::recover(&main)?;
        journal::recover(&main)?;
    }
    let current = installed(&main)?;
    if let Some(old) = &current {
        ensure!(
            old.revision.modpack_id == revision.modpack_id,
            "整合包标识不符"
        );
        if !for_dm && old.revision != revision && pinned.contains(&old.revision) {
            let copy = dm_dir(versions, old.revision);
            super::zstd_jni::recover(&copy)?;
            journal::recover(&copy)?;
            journal::apply(&copy, old, &[&main], true, true)?;
            remove(&safe(&copy, UNREFERENCED)?)?;
        }
    }
    let target = select(versions, revision, for_dm)?;
    let independent = target != main;
    if for_dm {
        super::zstd_jni::recover(&target)?;
    }
    if independent {
        journal::recover(&target)?;
        remove(&safe(&target, UNREFERENCED)?)?;
    }
    journal::apply(&target, manifest, &[staging, &main], independent, false)?;
    Ok(target)
}

/// A binding query covers all local accounts and offline hosts. None means the
/// list is incomplete. Recheck under the instance lease immediately before deletion.
pub fn collect_dm(
    sessions: &Sessions,
    versions: &Path,
    revision: Revision,
    now: u64,
    bound: Option<bool>,
    recheck: impl FnOnce() -> Result<Option<bool>>,
) -> Result<bool> {
    revision.validate()?;
    let dir = dm_dir(versions, revision);
    let id = dir.file_name().unwrap().to_str().unwrap();
    let _lease = sessions.reserve_pack_mutation(&[id], MutationKind::Remove)?;
    let _lock = lock(versions, revision.version_id)?;
    let Some(manifest) = installed(&dir)? else {
        return Ok(false);
    };
    ensure!(manifest.revision == revision, "DM实例修订不符");
    let timer = safe(&dir, UNREFERENCED)?;
    match bound {
        Some(true) => {
            remove(&timer)?;
            return Ok(false);
        }
        None => return Ok(false),
        Some(false) => (),
    }
    if !timer.try_exists()? {
        atomic(&timer, &now)?;
        return Ok(false);
    }
    let since: u64 = serde_json::from_reader(File::open(&timer)?)?;
    if now.saturating_sub(since) < RETENTION_SECONDS {
        return Ok(false);
    }
    match recheck()? {
        Some(true) => remove(&timer)?,
        None => (),
        Some(false) => {
            let files = entries(&manifest)?;
            super::zstd_jni::recover(&dir)?;
            // Invalidate launch eligibility before deleting any file.
            remove(&safe(&dir, RECORD)?)?;
            for (relative, entry) in files {
                if entry.policy != Policy::Managed {
                    continue;
                }
                let path = safe(&dir, relative)?;
                if entry.matches(&path)? {
                    remove(&path)?;
                }
            }
            remove(&timer)?;
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn install_new(
    sessions: &Sessions,
    versions: &Path,
    manifest: &InstallManifest,
    staging: &Path,
) -> Result<PathBuf> {
    let version = manifest.revision.version_id;
    let main = main_dir(versions, version);
    let id = main.file_name().unwrap().to_str().unwrap();
    let _lease = sessions.reserve_pack_mutation(&[id], MutationKind::Install)?;
    let _lock = lock(versions, version)?;
    safe(versions, id)?;
    ensure!(
        !main.try_exists()?,
        "该版本已安装或目录已存在，导入不会覆盖本地实例"
    );
    journal::apply(&main, manifest, &[staging], false, false)?;
    Ok(main)
}

pub(super) fn recover_main(sessions: &Sessions, versions: &Path, version: Uuid) -> Result<()> {
    let main = main_dir(versions, version);
    if safe(&main, JOURNAL)?.try_exists()? {
        let _lease = sessions.reserve_pack_mutation(
            &[main.file_name().unwrap().to_str().unwrap()],
            MutationKind::Install,
        )?;
        let _lock = lock(versions, version)?;
        journal::recover(&main)?;
    }
    Ok(())
}
