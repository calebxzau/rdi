use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    id: Uuid,
    manifest: InstallManifest,
    previous: Option<InstallManifest>,
    files: BTreeMap<String, Change>,
    worlds: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    // Capture the exact local bytes so replay never overwrites a newer edit.
    previous_hash: Option<String>,
    backup: bool,
}

fn sha256(path: &Path) -> Result<String> {
    digests::hash(path, Algorithm::Sha256, &Cancellation::default())
}

fn rename(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to.parent().context("缺少安装目录")?)?;
    fs::rename(from, to)?;
    #[cfg(unix)]
    {
        File::open(to.parent().unwrap())?.sync_all()?;
        File::open(from.parent().unwrap())?.sync_all()?;
    }
    Ok(())
}

fn prepare_file(entry: Entry<'_>, relative: &str, sources: &[&Path], target: &Path) -> Result<()> {
    for source in sources {
        let path = safe(source, relative)?;
        if entry.matches(&path)? {
            fs::create_dir_all(target.parent().unwrap())?;
            let mut output = File::create_new(target)?;
            std::io::copy(&mut File::open(&path)?, &mut output)?;
            output.sync_all()?;
            drop(output);
            ensure!(entry.matches(target)?, "暂存文件校验失败 {relative}");
            return Ok(());
        }
    }
    anyhow::bail!("缺少通过校验的文件 {relative}")
}

impl Journal {
    fn staging(&self, dir: &Path) -> Result<PathBuf> {
        ensure!(self.id.get_version_num() == 7, "安装记录编号无效");
        safe(dir, &format!(".rdi/v2-stage/{}", self.id))
    }

    fn prepare(
        &mut self,
        dir: &Path,
        sources: &[&Path],
        independent: bool,
        preserving: bool,
    ) -> Result<()> {
        let next = entries(&self.manifest)?;
        let old = self
            .previous
            .as_ref()
            .map(entries)
            .transpose()?
            .unwrap_or_default();
        let staging = self.staging(dir)?;
        let next_names: BTreeMap<_, _> = next.keys().map(|p| (p.to_lowercase(), *p)).collect();
        for relative in old.keys() {
            if let Some(new_name) = next_names.get(&relative.to_lowercase()) {
                ensure!(relative == new_name, "升级时文件名大小写冲突 {relative}");
            }
        }
        for (&relative, &entry) in &next {
            if let Some(world) = world(relative) {
                if independent || safe(dir, world)?.try_exists()? {
                    continue;
                }
                self.worlds.insert(world.to_owned());
            } else {
                let target = safe(dir, relative)?;
                if entry.policy == Policy::IfMissing && target.try_exists()?
                    || entry.matches(&target)?
                {
                    continue;
                }
                if preserving
                    && entry.policy == Policy::IfMissing
                    && !entry.matches(&safe(sources[0], relative)?)?
                {
                    continue;
                }
                let previous_hash = target.try_exists()?.then(|| sha256(&target)).transpose()?;
                let unchanged = match old.get(relative) {
                    Some(old) if old.policy == Policy::Managed => old.matches(&target)?,
                    _ => false,
                };
                self.files.insert(
                    relative.to_owned(),
                    Change {
                        backup: previous_hash.is_some() && !unchanged,
                        previous_hash,
                    },
                );
            }
            prepare_file(entry, relative, sources, &safe(&staging, relative)?)?;
        }
        for (&relative, &entry) in &old {
            if entry.policy != Policy::Managed || next.contains_key(relative) {
                continue;
            }
            let target = safe(dir, relative)?;
            if target.try_exists()? {
                self.files.insert(
                    relative.to_owned(),
                    Change {
                        previous_hash: Some(sha256(&target)?),
                        backup: !entry.matches(&target)?,
                    },
                );
            }
        }
        Ok(())
    }

    fn replay(&self, dir: &Path) -> Result<()> {
        let next = entries(&self.manifest)?;
        let old = self
            .previous
            .as_ref()
            .map(entries)
            .transpose()?
            .unwrap_or_default();
        let revision = self.manifest.revision;
        let versions = dir.parent().context("整合包目录无效")?;
        let independent = dir == dm_dir(versions, revision);
        ensure!(
            independent || dir == main_dir(versions, revision.version_id),
            "安装日志与实例不符"
        );
        if let Some(previous) = &self.previous {
            ensure!(
                previous.revision.version_id == revision.version_id
                    && previous.revision.modpack_id == revision.modpack_id,
                "安装日志版本不符"
            );
        }
        let staging = self.staging(dir)?;
        for (relative, change) in &self.files {
            let entry = next.get(relative.as_str());
            ensure!(
                world(relative).is_none()
                    && (entry.is_some()
                        || old
                            .get(relative.as_str())
                            .is_some_and(|e| e.policy == Policy::Managed)),
                "安装日志路径无效 {relative}"
            );
            let target = safe(dir, relative)?;
            let source = safe(&staging, relative)?;
            let backup = safe(dir, &format!(".rdi/v2-backups/{}/{relative}", self.id))?;
            if let Some(entry) = entry {
                if !source.try_exists()? && entry.matches(&target)? {
                    continue;
                }
                ensure!(entry.matches(&source)?, "恢复所需的暂存文件无效 {relative}");
            }
            if target.try_exists()? {
                ensure!(
                    change.previous_hash.as_ref() == Some(&sha256(&target)?),
                    "安装期间文件已修改 {relative}"
                );
                if change.backup {
                    ensure!(!backup.try_exists()?, "备份文件已存在 {relative}");
                    rename(&target, &backup)?;
                } else if entry.is_none() {
                    remove(&target)?;
                }
            } else if change.backup {
                ensure!(
                    backup.try_exists()?
                        && change.previous_hash.as_ref() == Some(&sha256(&backup)?),
                    "缺少冲突备份 {relative}"
                );
            }
            if entry.is_some() {
                rename(&source, &target)?;
            }
        }
        for name in &self.worlds {
            ensure!(
                !independent && next.keys().any(|path| world(path) == Some(name)),
                "预制地图记录无效"
            );
            let target = safe(dir, name)?;
            if target.try_exists()? {
                // A player may already have started the world before recovery.
                continue;
            }
            for (&relative, entry) in &next {
                if world(relative) == Some(name) {
                    ensure!(
                        entry.matches(&safe(&staging, relative)?)?,
                        "预制地图文件校验失败 {relative}"
                    );
                }
            }
            rename(&safe(&staging, name)?, &target)?;
        }
        for (relative, entry) in next {
            if entry.policy == Policy::Managed {
                ensure!(
                    entry.matches(&safe(dir, relative)?)?,
                    "安装校验失败 {relative}"
                );
            }
        }
        atomic(&safe(dir, RECORD)?, &self.manifest)?;
        remove(&safe(dir, JOURNAL)?)?;
        self.clean(dir)
    }

    fn clean(&self, dir: &Path) -> Result<()> {
        let stage = self.staging(dir)?;
        if stage.try_exists()? {
            fs::remove_dir_all(stage)?;
        }
        Ok(())
    }
}

pub(super) fn recover(dir: &Path) -> Result<()> {
    let path = safe(dir, JOURNAL)?;
    if path.try_exists()? {
        let journal: Journal = serde_json::from_reader(File::open(path)?)?;
        journal.replay(dir)?;
    }
    Ok(())
}

pub(super) fn apply(
    dir: &Path,
    manifest: &InstallManifest,
    sources: &[&Path],
    independent: bool,
    preserving: bool,
) -> Result<()> {
    let mut journal = Journal {
        id: Uuid::now_v7(),
        manifest: manifest.clone(),
        previous: installed(dir)?,
        files: BTreeMap::new(),
        worlds: BTreeSet::new(),
    };
    if let Err(error) = journal.prepare(dir, sources, independent, preserving) {
        journal.clean(dir)?;
        return Err(error);
    }
    atomic(&safe(dir, JOURNAL)?, &journal)?;
    journal.replay(dir)
}

#[test]
fn recover_after_interrupted_file_replacement() -> Result<()> {
    use super::tests::{manifest, put, revision};
    use crate::test_dir::TestDir;
    let root = TestDir::new("modpack-v2-resume");
    let rev = revision();
    let dir = main_dir(&root, rev.version_id);
    let source = root.join("source");
    let next = manifest(
        rev,
        &[
            ("mods/a.jar", b"new", Policy::Managed),
            ("mods/b.jar", b"new", Policy::Managed),
        ],
    );
    put(&source, "mods/a.jar", b"new")?;
    put(&source, "mods/b.jar", b"new")?;
    put(&dir, "mods/b.jar", b"custom")?;
    let mut journal = Journal {
        id: Uuid::now_v7(),
        manifest: next.clone(),
        previous: None,
        files: BTreeMap::new(),
        worlds: BTreeSet::new(),
    };
    journal.prepare(&dir, &[&source], false, false)?;
    atomic(&safe(&dir, JOURNAL)?, &journal)?;
    let staging = journal.staging(&dir)?;
    rename(&staging.join("mods/a.jar"), &dir.join("mods/a.jar"))?;
    let backup = dir.join(format!(".rdi/v2-backups/{}/mods/b.jar", journal.id));
    rename(&dir.join("mods/b.jar"), &backup)?;
    assert!(installed(&dir).is_err());
    recover(&dir)?;
    assert_eq!(installed(&dir)?, Some(next));
    assert_eq!(fs::read(dir.join("mods/b.jar"))?, b"new");
    assert_eq!(fs::read(backup)?, b"custom");
    assert!(!staging.exists());
    Ok(())
}
