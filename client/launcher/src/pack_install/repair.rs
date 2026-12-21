//! Same-version repair installs verified files individually. No operation targets saves/.
use super::{
    diff::{BACKUPS, BASELINE, safe},
    tx::{atomic, checkpoint},
    *,
};
use crate::{
    digests::{self, Digest},
    tasks::Cancellation,
};
use serde::Serialize;
use std::fs;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Phase {
    Preparing,
    Applying,
    Verifying,
    Completed,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Repair {
    schema_version: u8,
    pub tx_id: String,
    pub version_id: String,
    target_install_revision: String,
    include_extras: bool,
    mc_version: String,
    baseline: InstalledManifest,
    replacements: Vec<String>,
    preserved: HashSet<String>,
    backups: Vec<FileEntry>,
    removed: Vec<String>,
    #[serde(default)]
    group: String,
    #[serde(default)]
    conflicts: Vec<String>,
    #[serde(default)]
    payload: BTreeMap<String, String>,
    next: usize,
    phase: Phase,
}

fn world(path: &str) -> bool {
    policy::classify(path, true) == Some(policy::Ownership::WorldDirectory)
}
fn digest(f: &FileEntry) -> Result<Digest> {
    Digest::new(Algorithm::Sha1, &f.sha1)
}
fn requirements(base: &InstalledManifest) -> Result<BTreeMap<String, Digest>> {
    let mut files = BTreeMap::new();
    for f in base.official_client_files.iter().chain(&base.launcher_generated_files) {
        if !world(&f.path) {
            files.insert(f.path.clone(), digest(f)?);
        }
    }
    for f in base.official_mods.iter().chain(&base.official_extras) {
        ensure!(!world(&f.relative_path), "修复记录包含存档");
        files.insert(f.relative_path.clone(), Digest::new(f.algorithm, &f.digest)?);
    }
    Ok(files)
}
fn verify(
    root: &Path,
    prepared: Option<&Path>,
    base: &InstalledManifest,
    mc: &str,
    preserved: &HashSet<String>,
    cancel: &Cancellation,
) -> Result<()> {
    for (p, d) in requirements(base)? {
        cancel.check()?;
        let path = match prepared {
            Some(stage) if safe(stage, &p)?.try_exists()? => safe(stage, &p)?,
            _ => safe(root, &p)?,
        };
        let ok = if p == "options.txt" || p == "config/fancymenu/options.txt" {
            policy::verify_generated(&p, &fs::read(path)?, mc) == Some(true)
        } else if preserved.contains(&p)
            && policy::classify(&p, true) != Some(policy::Ownership::OfficialImmutableBinary)
            && !base.official_extras.iter().any(|e| e.relative_path == p)
        {
            path.is_file()
        } else {
            diff::matches(&path, &d, cancel)?
        };
        ensure!(ok, "修复校验失败 {p}");
    }
    Ok(())
}

pub(super) fn stage(versions: &Path, id: &str, tx: &str) -> Result<PathBuf> {
    safe(versions, &format!("{id}/.rdi/repair-{tx}"))
}

fn replace(src: &Path, dest: &Path, tx: &str) -> Result<()> {
    let parent = dest.parent().context("修复目录无效")?;
    fs::create_dir_all(parent)?;
    let temp = safe(parent, &format!(".rdi-{tx}.tmp"))?;
    if temp.try_exists()? {
        fs::remove_file(&temp)?;
    }
    let mut file = fs::File::create_new(&temp)?;
    std::io::copy(&mut fs::File::open(src)?, &mut file)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, dest)?;
    Ok(())
}

fn jar_ids(
    root: &Path,
    prepared: Option<&Path>,
    files: &BTreeMap<String, Digest>,
    removed: &[String],
    plan: Option<&Plan>,
) -> Result<Vec<String>> {
    let mut ids = HashSet::new();
    let mut official = HashSet::new();
    let is_jar = |p: &str| p.to_lowercase().starts_with("mods/") && p.to_lowercase().ends_with(".jar") && p.matches('/').count() == 1;
    for p in files.keys().filter(|p| is_jar(p)) {
        official.insert(p.to_lowercase());
        let path = match prepared {
            Some(s) if safe(s, p)?.is_file() => safe(s, p)?,
            _ => safe(root, p)?,
        };
        ensure!(diff::claim_jar(&mut ids, &path), "官方模组重复 {p}");
    }
    let records = diff::records_in(root)?;
    let mut conflicts = vec![];
    let mut names = fs::read_dir(safe(root, "mods")?)?
        .map(|e| Ok(e?.file_name().into_string().map_err(|_| anyhow::anyhow!("模组名称无效"))?))
        .collect::<Result<Vec<String>>>()?;
    names.sort();
    for name in names {
        let p = format!("mods/{name}");
        let key = p.to_lowercase();
        if rdi_update_format::core::managed(&name) || !is_jar(&key) || official.contains(&key) || removed.iter().any(|r| r.eq_ignore_ascii_case(&p)) {
            continue;
        }
        let path = safe(root, &p)?;
        if path.is_file()
            && (plan.is_some_and(|plan| diff::project_conflict(&key, records.get(&key), plan))
                || !diff::claim_jar(&mut ids, &path))
        {
            conflicts.push(p);
        }
    }
    Ok(conflicts)
}

impl Repair {
    // Capture the actual file by rename, including edits made after planning or a crash.
    fn preserve(&self, root: &Path, rel: &str) -> Result<()> {
        let src = safe(root, rel)?;
        if !src.try_exists()? {
            return Ok(());
        }
        ensure!(src.is_file(), "无法替换目录 {rel}");
        let mut dst = safe(root, &format!("{BACKUPS}/{}/{rel}", self.group))?;
        if dst.try_exists()? {
            dst = safe(root, &format!("{BACKUPS}/{}/late-{}/{rel}", self.group, uuid::Uuid::now_v7()))?;
        }
        fs::create_dir_all(dst.parent().unwrap())?;
        require_absent(&dst)?;
        fs::rename(src, dst)?;
        Ok(())
    }

    fn restore_payload(&self, root: &Path, prepared: &Path, cancel: &Cancellation) -> Result<()> {
        for (rel, hash) in &self.payload {
            let expected = Digest::new(Algorithm::Sha256, hash)?;
            let path = safe(prepared, rel)?;
            if diff::matches(&path, &expected, cancel)? {
                continue;
            }
            let spare = safe(root, &format!(".rdi/repair-copy-{}/{rel}", self.tx_id))?;
            ensure!(diff::matches(&spare, &expected, cancel)?, "修复副本损坏 {rel}");
            replace(&spare, &path, &self.tx_id)?;
        }
        Ok(())
    }

    fn log(&self, root: &Path) -> Result<PathBuf> {
        safe(root, &format!("{}/repair-{}.json", tx::LOGS, self.tx_id))
    }
    fn save(&self, root: &Path) -> Result<()> {
        atomic(&self.log(root)?, self)
    }
    pub fn validate(&self, root: &Path, log: &Path) -> Result<()> {
        tx::validate_tx(&self.tx_id)?;
        let (id, ver) = tx::validate_id(&self.version_id)?;
        self.baseline.validate(&id, &ver)?;
        ensure!(
            self.log(root)? == log
                && self.schema_version == 1
                && self.baseline.install_revision == self.target_install_revision
                && self.baseline.include_extras == self.include_extras
                && self.next <= self.replacements.len(),
            "修复记录无效"
        );
        let files = requirements(&self.baseline)?;
        manifest::check_paths(files.keys().chain(self.removed.iter()).map(String::as_str))?;
        manifest::check_paths(self.replacements.iter().map(String::as_str))?;
        ensure!(
            self.replacements.iter().all(|p| files.contains_key(p))
                && self.removed.iter().all(|p| !world(p)
                    && !matches!(
                        policy::classify(p, true),
                        Some(policy::Ownership::PersonalPreference | policy::Ownership::UserExplorationDir)
                    )),
            "修复记录包含非官方文件"
        );
        ensure!(
            self.preserved
                .iter()
                .all(|p| files.contains_key(p) && policy::classify(p, true) != Some(policy::Ownership::OfficialImmutableBinary)),
            "修复保留清单无效"
        );
        manifest::check_files(&self.backups)?;
        if !self.group.is_empty() {
            ensure!(!self.group.contains('/') && self.group != "." && self.group != "..", "备份目录无效");
            manifest::check_paths(self.conflicts.iter().map(String::as_str))?;
            ensure!(
                self.conflicts.iter().all(|p| p.starts_with("mods/")
                    && p.matches('/').count() == 1
                    && p.to_lowercase().ends_with(".jar")
                    && !files.contains_key(p)),
                "模组冲突记录无效"
            );
            ensure!(
                self.payload.len() == self.replacements.len() + self.backups.len()
                    && self.replacements.iter().all(|p| self.payload.contains_key(p))
                    && self
                        .backups
                        .iter()
                        .all(|b| self.payload.contains_key(&format!("{BACKUPS}/{}", b.path))),
                "修复副本清单无效"
            );
        }
        Ok(())
    }
    pub fn resume(&mut self, versions: &Path, cancel: &Cancellation) -> Result<()> {
        let root = safe(versions, &self.version_id)?;
        let prepared = stage(versions, &self.version_id, &self.tx_id)?;
        if self.phase != Phase::Completed {
            ensure!(!self.group.is_empty(), "旧修复记录缺少安全副本，已保留现场");
            self.restore_payload(&root, &prepared, cancel)?;
            if self.phase == Phase::Verifying || self.next > 0 {
                for (i, p) in self.replacements.iter().enumerate().take(self.next) {
                    if !diff::matches(&safe(&root, p)?, &Digest::new(Algorithm::Sha256, &self.payload[p])?, cancel)? {
                        self.next = i;
                        self.phase = Phase::Applying;
                        break;
                    }
                }
            }
            if self.phase != Phase::Verifying {
                verify(&root, Some(&prepared), &self.baseline, &self.mc_version, &self.preserved, cancel)?;
                if !self.removed.is_empty() {
                    let (id, ver) = tx::validate_id(&self.version_id)?;
                    let old = diff::exact(&root, &id, &ver)?.context("无法确认旧版官方文件")?;
                    let allowed = requirements(&old)?;
                    ensure!(self.removed.iter().all(|p| allowed.contains_key(p)), "修复删除清单无效");
                }
                self.phase = Phase::Applying;
                self.save(versions)?;
                for f in &self.backups {
                    let rel = format!("{BACKUPS}/{}", f.path);
                    let src = safe(&prepared, &rel)?;
                    let dst = safe(&root, &rel)?;
                    let d = digest(f)?;
                    ensure!(diff::matches(&src, &d, cancel)?, "备份内容损坏");
                    if !dst.try_exists()? {
                        fs::create_dir_all(dst.parent().unwrap())?;
                        let mut output = fs::File::create_new(&dst)?;
                        std::io::copy(&mut fs::File::open(src)?, &mut output)?;
                        output.sync_all()?;
                    }
                    ensure!(diff::matches(&dst, &d, cancel)?, "备份文件已变化");
                }
                while self.next < self.replacements.len() {
                    cancel.check()?;
                    let p = &self.replacements[self.next];
                    let dst = safe(&root, p)?;
                    if !diff::matches(&dst, &Digest::new(Algorithm::Sha256, &self.payload[p])?, cancel)? {
                        self.preserve(&root, p)?;
                        let src = safe(&prepared, p)?;
                        // Never overwrite a file recreated between the rename and publication.
                        fs::create_dir_all(dst.parent().unwrap())?;
                        let mut file = fs::File::create_new(&dst)?;
                        std::io::copy(&mut fs::File::open(src)?, &mut file)?;
                        file.sync_all()?;
                    }
                    self.next += 1;
                    checkpoint(&format!("repair-{}", self.next));
                    if self.next.is_multiple_of(10) {
                        self.save(versions)?;
                    }
                }
                for p in self.removed.iter().chain(&self.conflicts) {
                    self.preserve(&root, p)?;
                }
                self.phase = Phase::Verifying;
                self.save(versions)?;
            }
            verify(&root, None, &self.baseline, &self.mc_version, &self.preserved, cancel)?;
            ensure!(
                jar_ids(&root, None, &requirements(&self.baseline)?, &[], None)?.is_empty(),
                "修复后仍有重复模组"
            );
            for p in self.removed.iter().chain(&self.conflicts) {
                require_absent(&safe(&root, p)?)?;
            }
            // An official replacement must no longer be managed as a player-installed
            // mod. Derive this from the verified result so a retry is idempotent.
            let mut records = diff::records_in(&root)?;
            let before = records.len();
            for path in requirements(&self.baseline)?.keys().chain(&self.conflicts).chain(&self.removed) {
                records.remove(&path.to_lowercase());
            }
            if records.len() != before {
                let entries = records.into_values().collect::<Vec<_>>();
                atomic(&safe(&root, ".rdi/content-installations.json")?, &json!({ "entries": entries }))?;
            }
            atomic(&safe(&root, BASELINE)?, &self.baseline)?;
            diff::register(versions, &self.baseline)?;
            self.phase = Phase::Completed;
            self.save(versions)?;
        }
        if !self.group.is_empty() {
            diff::rotate(&root, &self.group)?;
        }
        remove_tree(&safe(&root, &format!(".rdi/repair-copy-{}", self.tx_id))?)?;
        remove_tree(&prepared)?;
        fs::remove_file(self.log(versions)?)?;
        Ok(())
    }
}

pub(super) fn commit(
    deps: &Deps,
    plan: &Plan,
    d: &diff::Decisions,
    tx: &str,
    cancel: &Cancellation,
    baseline: InstalledManifest,
) -> Result<()> {
    let _lock = COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let id = version_id(&plan.modpack_id, &plan.version);
    let root = safe(&deps.versions, &id)?;
    let prepared = stage(&deps.versions, &id, tx)?;
    baseline.validate(&plan.modpack_id, &plan.version)?;
    verify(&root, Some(&prepared), &baseline, &plan.mc_version, &d.preserved, cancel)?;
    let mut replacements = vec![];
    for (p, digest) in requirements(&baseline)? {
        let current = safe(&root, &p)?;
        if !d.preserved.contains(&p) || p == "options.txt" {
            if !diff::matches(&current, &digest, cancel)? {
                replacements.push(p);
            }
        }
    }
    let mut backups = vec![];
    for rel in d.backups() {
        let path = safe(&prepared, &format!("{BACKUPS}/{rel}"))?;
        backups.push(FileEntry {
            path: rel.into(),
            size: path.metadata()?.len(),
            sha1: digests::hash(&path, Algorithm::Sha1, cancel)?,
            side: None,
        });
    }
    let requirements_set: HashSet<_> = requirements(&baseline)?.into_keys().collect();
    let conflicts = jar_ids(&root, Some(&prepared), &requirements(&baseline)?, &d.remove, Some(plan))?;
    let mut payload = BTreeMap::new();
    let backup_paths = backups.iter().map(|b| format!("{BACKUPS}/{}", b.path)).collect::<Vec<_>>();
    for p in replacements.iter().chain(&backup_paths) {
        let src = safe(&prepared, p)?;
        let spare = safe(&root, &format!(".rdi/repair-copy-{tx}/{p}"))?;
        let hash = digests::hash(&src, Algorithm::Sha256, cancel)?;
        replace(&src, &spare, tx)?;
        ensure!(digests::hash(&spare, Algorithm::Sha256, cancel)? == hash, "无法保留修复副本");
        payload.insert(p.clone(), hash);
    }
    let mut op = Repair {
        payload,
        group: if backups.is_empty() && d.remove.is_empty() && conflicts.is_empty() {
            format!("{}-{tx}", d.backup)
        } else {
            d.backup.clone()
        },
        conflicts,
        schema_version: 1,
        tx_id: tx.into(),
        version_id: id.clone(),
        include_extras: plan.include_extras,
        target_install_revision: baseline.install_revision.clone(),
        mc_version: plan.mc_version.clone(),
        baseline,
        replacements,
        preserved: d.preserved.iter().filter(|p| requirements_set.contains(*p)).cloned().collect(),
        backups,
        removed: d.remove.clone(),
        next: 0,
        phase: Phase::Preparing,
    };
    op.validate(&deps.versions, &op.log(&deps.versions)?)?;
    cancel.check()?;
    deps.sessions.block_versions(&[&id], tx, "请继续修复整合包")?;
    if let Err(e) = op.save(&deps.versions) {
        if matches!(op.log(&deps.versions)?.try_exists(), Ok(false)) {
            deps.sessions.clear_blocks(tx);
        }
        return Err(e);
    }
    op.resume(&deps.versions, cancel)?;
    deps.sessions.clear_blocks(tx);
    Ok(())
}
