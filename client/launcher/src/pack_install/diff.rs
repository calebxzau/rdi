//! First decide what belongs in the resulting pack. Only then choose download sources.
use super::*;
use crate::{
    content::records::{self, ContentType, Record},
    digests::{self, Digest},
    tasks::Cancellation,
    upload::jar_meta,
};
use policy::{Ownership::*, classify};
use std::fs;

pub(super) const BASELINE: &str = ".rdi/installed-manifest.json";
pub(super) const BACKUPS: &str = ".rdi/update-backups";
const MENU: &str = "config/fancymenu/options.txt";
const USER_DIRS: &[&str] = &["screenshots", "schematics", "litematica", "blueprints", "replay_recordings"];

impl Update {
    pub(super) fn validate(&self, id: &str, version: &str) -> Result<()> {
        ensure!(!self.remove_old_version || self.migrate_user_data, "回收旧版前必须保留个人数据");
        ensure!(
            !self.repair || (!self.remove_old_version && self.from_version.is_none() && !self.migrate_user_data),
            "修复不能同时迁移旧版"
        );
        ensure!(!self.migrate_user_data || self.from_version.is_some(), "请选择需要迁移的旧版本");
        if let Some(old) = &self.from_version {
            check_ids(id, old)?;
            ensure!(old.to_lowercase() != version.to_lowercase(), "相同版本请使用修复");
        }
        Ok(())
    }
}

pub(super) fn data(versions: &Path) -> Result<&Path> {
    versions.parent().and_then(Path::parent).context("整合包目录无效")
}

/// Applies also to hidden metadata and journal paths. Reject junctions at every level.
pub(super) fn safe(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in std::iter::once("").chain(rel.split('/')) {
        if !part.is_empty() {
            ensure!(!matches!(part, "." | "..") && !part.contains(['\\', ':', '\0']), "文件路径无效");
            path.push(part);
        }
        match fs::symlink_metadata(&path) {
            Ok(m) => ensure!(!sources::linked(&m), "整合包内不能使用链接 {}", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}

pub(super) type Tree = BTreeMap<String, Option<String>>;

pub(super) fn inventory(root: &Path, cancel: &Cancellation) -> Result<Tree> {
    let mut result = Tree::new();
    let mut pending = children(root, "")?;
    while let Some(p) = pending.pop() {
        cancel.check()?;
        let path = safe(root, &p)?;
        let hash = if path.is_dir() {
            pending.extend(children(root, &p)?);
            None
        } else {
            ensure!(path.is_file(), "无法核对特殊文件 {p}");
            Some(digests::hash(&path, Algorithm::Sha256, cancel)?)
        };
        result.insert(p, hash);
    }
    Ok(result)
}

// Only the installer writes receipts, outside every extractable version tree.
fn receipt(versions: &Path, id: &str, version: &str) -> Result<PathBuf> {
    check_ids(id, version)?;
    safe(
        versions.parent().context("整合包目录无效")?,
        &format!(".rdi-receipts/{}.json", version_id(id, version)),
    )
}
pub(super) fn register(versions: &Path, baseline: &InstalledManifest) -> Result<()> {
    use sha2::Digest as _;
    let hash = format!("{:x}", sha2::Sha256::digest(serde_json::to_vec(baseline)?));
    tx::atomic(&receipt(versions, &baseline.modpack_id, &baseline.version)?, &hash)
}
pub(super) fn exact(root: &Path, id: &str, version: &str) -> Result<Option<InstalledManifest>> {
    let path = safe(root, BASELINE)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let result = (|| -> Result<_> {
        let receipt = receipt(root.parent().context("整合包目录无效")?, id, version)?;
        let bytes = fs::read(&path)?;
        use sha2::Digest as _;
        let expected: String = serde_json::from_slice(&fs::read(receipt)?)?;
        ensure!(
            format!("{:x}", sha2::Sha256::digest(&bytes)) == expected,
            "安装记录与本机登记不一致"
        );
        let base: InstalledManifest = serde_json::from_slice(&bytes)?;
        base.validate(id, version)?;
        Ok(base)
    })();
    match result {
        Ok(b) => Ok(Some(b)),
        Err(error) => {
            tracing::warn!(%error,"本地版本记录不可用，保守迁移");
            Ok(None)
        }
    }
}

#[derive(Default)]
struct Base {
    exact: bool,
    missing: bool,
    names: BTreeMap<String, String>,
    files: BTreeMap<String, Digest>,
}
fn base(deps: &Deps, root: &Path, id: &str, version: &str, repair: bool) -> Result<Base> {
    let mut b = Base::default();
    let files = if let Some(local) = exact(root, id, version)? {
        b.exact = true;
        for f in local.official_mods.into_iter().chain(local.official_extras) {
            b.names.insert(f.relative_path.to_lowercase(), f.relative_path.clone());
            b.files.insert(f.relative_path.to_lowercase(), Digest::new(f.algorithm, &f.digest)?);
        }
        local.official_client_files
    } else {
        ensure!(!repair, "缺少可信的安装记录，已保留原目录。请备份并移走目录后重新安装");
        let old = match migration_snapshot(deps, id, version).and_then(|s| remote_plan(s, true)) {
            Ok(old) => old,
            Err(error) => {
                tracing::warn!(%error,"旧版本快照不可用，仅迁移已知个人文件");
                b.missing = true;
                return Ok(b);
            }
        };
        for m in old.mods {
            b.files.insert(format!("mods/{}", m.file_name()).to_lowercase(), m.digest()?);
        }
        for e in old.extras {
            b.files.insert(e.target()?.to_lowercase(), extras::fallback_mod(&e).digest()?);
        }
        old.snapshot.unwrap().manifest.files
    };
    for f in files {
        b.names.insert(f.path.to_lowercase(), f.path.clone());
        b.files.insert(f.path.to_lowercase(), Digest::new(Algorithm::Sha1, &f.sha1)?);
    }
    Ok(b)
}

pub(super) fn markings(versions: &Path, root: &Path) -> Result<HashSet<String>> {
    let normalize = |p: &Path| -> Result<String> {
        let path = if p.try_exists()? {
            p.canonicalize()?
        } else {
            std::path::absolute(p)?
        };
        Ok(path.to_string_lossy().replace('\\', "/").trim_start_matches("//?/").to_lowercase())
    };
    let prefix = format!("{}/", normalize(root)?);
    let mut paths = HashSet::new();
    for mark in crate::save_import::marking::MarkingService::new(data(versions)?).records()? {
        for p in std::iter::once(mark.copy_path).chain(mark.identity_backup_path) {
            if let Some(rel) = normalize(Path::new(&p))?.strip_prefix(&prefix) {
                paths.insert(rel.to_owned());
            }
        }
    }
    Ok(paths)
}

pub(super) fn records_in(root: &Path) -> Result<BTreeMap<String, Record>> {
    safe(root, ".rdi/content-installations.json")?;
    let mut map = BTreeMap::new();
    for r in records::read(root)? {
        let dir = match r.kind {
            ContentType::Mod => "mods",
            ContentType::ResourcePack => "resourcepacks",
            ContentType::ShaderPack => "shaderpacks",
        };
        if r.file_name.contains(['/', '\\']) {
            continue;
        }
        let path = format!("{dir}/{}", r.file_name);
        manifest::check_paths(std::iter::once(path.as_str()))?;
        map.insert(path.to_lowercase(), r);
    }
    Ok(map)
}

pub(super) fn movable(rel: &str) -> bool {
    let p = rel.to_lowercase();
    if let Some(world) = p.strip_prefix("saves/") {
        return !world.is_empty() && !world.contains('/');
    }
    !p.contains('/') && (USER_DIRS.contains(&p.as_str()) || classify(&p, false) == Some(UserExplorationDir))
}

#[derive(Default)]
pub(super) struct Decisions {
    pub old: Option<PathBuf>,
    pub source_tree: Option<Tree>,
    pub moves: Vec<String>,
    // Missing keys use the original archive path. None suppresses extraction.
    outputs: BTreeMap<String, Option<String>>,
    copies: Vec<(String, String)>,
    dirs: Vec<String>,
    pub remove: Vec<String>,
    pub preserved: HashSet<String>,
    pub unchanged: HashSet<String>,
    records: BTreeMap<String, Record>,
    pub backup: String,
}
impl Decisions {
    pub(super) fn recovery(root: &Path, snapshot: &InstallSnapshot, missing: &HashSet<String>) -> Self {
        let mut d = Self::default();
        d.old = Some(root.to_owned());
        for file in &snapshot.manifest.files {
            if !missing.contains(&file.path) {
                d.outputs.insert(file.path.clone(), None);
            }
        }
        d
    }

    pub fn output<'a>(&'a self, path: &'a str) -> Option<&'a str> {
        self.outputs.get(path).map_or(Some(path), |p| p.as_deref())
    }
    pub fn backups(&self) -> impl Iterator<Item = &str> {
        self.copies.iter().filter_map(|(_, p)| p.strip_prefix(".rdi/update-backups/"))
    }
    fn backup(&mut self, rel: &str) {
        self.copies.push((rel.to_owned(), format!("{BACKUPS}/{}/{rel}", self.backup)));
    }
    pub fn copy(&mut self, staging: &Path, cancel: &Cancellation) -> Result<()> {
        let mut ids = HashSet::new();
        if staging.join("mods").is_dir() {
            for entry in fs::read_dir(staging.join("mods"))? {
                cancel.check()?;
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if jar(&format!("mods/{name}")) {
                    ensure!(claim_jar(&mut ids, &entry.path()), "官方模组重复 {name}");
                }
            }
        }
        let Some(old) = self.old.as_ref() else { return Ok(()) };
        for dir in &self.dirs {
            fs::create_dir_all(safe(staging, dir)?)?;
        }
        let mut migrated = vec![];
        for (src, dest) in &self.copies {
            cancel.check()?;
            let input = safe(old, src)?;
            let duplicate = jar(dest) && !claim_jar(&mut ids, &input);
            let out = if duplicate {
                safe(staging, &format!("{BACKUPS}/{}/{src}", self.backup))?
            } else {
                safe(staging, dest)?
            };
            fs::create_dir_all(out.parent().unwrap())?;
            require_absent(&out)?;
            fs::copy(input, out)?;
            if !duplicate && let Some(record) = self.records.get(&dest.to_lowercase()) {
                migrated.push(record.clone());
            }
        }
        if !self.backup.is_empty() {
            for group in children(staging, BACKUPS)? {
                let src = safe(old, &group)?;
                if src.is_dir() {
                    let file = safe(staging, &group)?;
                    filetime::set_file_mtime(&file, filetime::FileTime::from_last_modification_time(&src.metadata()?))?;
                }
            }
            rotate(staging, &self.backup)?;
        }
        if !migrated.is_empty() {
            records::replace(staging, &migrated)?;
        }
        Ok(())
    }
}
pub(super) fn project_conflict(key: &str, recorded: Option<&Record>, plan: &Plan) -> bool {
    plan.mods.iter().any(|m| {
        if let Some(r) = recorded {
            return r.project_id == m.project_id && r.source.eq_ignore_ascii_case(&m.platform);
        }
        let Some((prefix, _)) = key
            .strip_prefix("mods/")
            .and_then(|s| s.strip_suffix(".jar"))
            .and_then(|s| s.rsplit_once('_'))
        else {
            return false;
        };
        let Some((slug, platform)) = prefix.rsplit_once('_') else {
            return false;
        };
        platform.eq_ignore_ascii_case(&m.platform) && (slug == m.normalized_slug() || slug.eq_ignore_ascii_case(&m.file_slug()))
    })
}

pub(super) fn rotate(root: &Path, current: &str) -> Result<()> {
    let group = format!("{BACKUPS}/{current}");
    if !safe(root, &group)?.is_dir() {
        return Ok(());
    }
    let mut history = children(root, BACKUPS)?
        .into_iter()
        .filter(|p| p != &group)
        .map(|p| -> Result<_> { Ok((safe(root, &p)?.metadata()?.modified()?, p)) })
        .collect::<Result<Vec<_>>>()?;
    history.sort();
    for (_, p) in history.into_iter().rev().skip(4) {
        remove_tree(&safe(root, &p)?)?;
    }
    Ok(())
}
// Reject the whole jar on any conflict. A rejected bundle must not claim its other IDs.
pub(super) fn claim_jar(ids: &mut HashSet<String>, path: &Path) -> bool {
    let Some(meta) = jar_meta::read(path) else { return true };
    if meta.mod_ids.iter().any(|id| ids.contains(id)) {
        return false;
    }
    ids.extend(meta.mod_ids);
    true
}

fn jar(path: &str) -> bool {
    let p = path.to_lowercase();
    p.starts_with("mods/") && p.ends_with(".jar")
}
fn allowed(key: &str, records: &BTreeMap<String, Record>) -> bool {
    let root = key.split('/').next().unwrap();
    matches!(classify(key, false), Some(WorldDirectory | UserExplorationDir | PersonalPreference))
        || USER_DIRS.contains(&root)
        || key == "hotbar.nbt"
        || records.contains_key(key)
        || matches!(key, "mods" | "config" | "resourcepacks" | "shaderpacks")
}
fn children(root: &Path, rel: &str) -> Result<Vec<String>> {
    let dir = safe(root, rel)?;
    if !dir.try_exists()? {
        return Ok(vec![]);
    }
    fs::read_dir(dir)?
        .map(|e| {
            let name = e?.file_name().into_string().map_err(|_| anyhow::anyhow!("无法读取文件名"))?;
            Ok(if rel.is_empty() { name } else { format!("{rel}/{name}") })
        })
        .collect()
}
pub(super) fn matches(path: &Path, d: &Digest, cancel: &Cancellation) -> Result<bool> {
    Ok(path.is_file() && digests::hash(path, d.algorithm, cancel)? == d.value)
}
fn official(plan: &Plan) -> Result<BTreeMap<String, (String, Digest)>> {
    let mut out = BTreeMap::new();
    for e in &plan.extras {
        let p = e.target()?;
        out.insert(p.to_lowercase(), (p, extras::fallback_mod(e).digest()?));
    }
    for m in &plan.mods {
        let p = format!("mods/{}", m.file_name());
        out.insert(p.to_lowercase(), (p, m.digest()?));
    }
    for f in &plan.snapshot.as_ref().unwrap().manifest.files {
        out.insert(f.path.to_lowercase(), (f.path.clone(), Digest::new(Algorithm::Sha1, &f.sha1)?));
    }
    Ok(out)
}

pub(super) fn decide_content(deps: &Deps, plan: &Plan, cancel: &Cancellation) -> Result<Decisions> {
    let update = &plan.update;
    let mut d = Decisions::default();
    let id = &plan.modpack_id;
    let version = if update.repair {
        &plan.version
    } else if let Some(v) = &update.from_version {
        v
    } else {
        return Ok(d);
    };
    let root = safe(&deps.versions, &version_id(id, version))?;
    ensure!(safe(&root, "mods")?.is_dir(), "旧版本未安装");
    // A previous launch may have stopped before restoring the installed JARs.
    crate::zstd_jni::recover(&root)?;
    d.old = Some(root.clone());
    if !update.migrate_user_data && !update.repair {
        return Ok(d);
    }
    if update.repair {
        ensure!(crate::local_packs::installed_version(&root), "本地版本不完整或已停用，请备份并移走目录后重新安装");
    }
    let b = base(deps, &root, id, version, update.repair)?;
    let marks = if update.repair {
        HashSet::new()
    } else {
        markings(&deps.versions, &root)?
    };
    ensure!(
        !update.remove_old_version || b.exact && marks.is_empty(),
        "旧版没有完整安装记录或有正在导入的存档，请保留旧版"
    );
    if update.remove_old_version {
        d.source_tree = Some(inventory(&root, cancel)?);
    }
    d.records = records_in(&root)?;
    d.backup = version.clone();
    if safe(&root, &format!("{BACKUPS}/{version}"))?.try_exists()? {
        d.backup = format!("{version}-{}", uuid::Uuid::now_v7());
    }
    let mut targets = official(plan)?;
    let mut todo = vec![];
    if update.repair {
        // Only inspect paths in the two official manifests. Never walk player worlds.
        for (key, (p, _)) in &targets {
            if key == MENU || classify(key, true) == Some(WorldDirectory) {
                // The launcher always supplies FancyMenu. Repair must not fetch the
                // original just to overwrite it, or inspect any installed worlds.
                d.outputs.insert(p.clone(), None);
                continue;
            }
            if safe(&root, p)?.is_file() {
                todo.push(p.clone());
            }
        }
        if !targets.contains_key("options.txt") && safe(&root, "options.txt")?.is_file() {
            todo.push("options.txt".into());
        }
        for key in b.files.keys() {
            if targets.contains_key(key) || classify(key, true) == Some(WorldDirectory) || key == MENU || key == "options.txt" {
                continue;
            }
            let Some(p) = b.names.get(key).cloned() else { continue };
            if safe(&root, &p)?.is_file() {
                todo.push(p);
            }
        }
    } else {
        todo = children(&root, "")?;
        let mut history = children(&root, BACKUPS)?
            .into_iter()
            .map(|p| -> Result<_> { Ok((safe(&root, &p)?.metadata()?.modified()?, p)) })
            .collect::<Result<Vec<_>>>()?;
        history.sort();
        for (_, p) in history.into_iter().rev().take(5) {
            todo.push(p);
        }
        let mut worlds = HashSet::new();
        for key in targets.keys().filter(|p| p.starts_with("saves/")) {
            worlds.insert(key.split('/').nth(1).unwrap().to_owned());
        }
        if update.copy_saves || update.remove_old_version {
            let saves = children(&root, "saves")?;
            for p in &saves {
                worlds.insert(p[6..].to_lowercase());
            }
            for p in saves {
                let key = p.to_lowercase();
                if marks.contains(&key) || !safe(&root, &p)?.is_dir() {
                    continue;
                }
                let prefix = format!("{key}/");
                let conflict = targets.keys().any(|k| k.starts_with(&prefix));
                if !conflict {
                    continue;
                }
                let base = format!("{} (版本{}预置)", &p[6..], plan.version);
                let mut name = base.clone();
                let mut n = 2;
                while !worlds.insert(name.to_lowercase()) {
                    name = format!("{base} {n}");
                    n += 1;
                }
                for (k, (path, _)) in &mut targets {
                    if k.starts_with(&prefix) {
                        let new = format!("saves/{name}/{}", path.splitn(3, '/').nth(2).unwrap());
                        d.outputs.insert(path.clone(), Some(new.clone()));
                        *path = new;
                    }
                }
            }
        }
    }
    let mut bytes = 0u64;
    let mut count = 0usize;
    while let Some(p) = todo.pop() {
        cancel.check()?;
        let key = p.to_lowercase();
        let history = key.starts_with(".rdi/update-backups/");
        let world = classify(&key, false) == Some(WorldDirectory);
        if world && (!(update.copy_saves || update.remove_old_version) || marks.contains(&key)) {
            continue;
        }
        if !history && (classify(&key, false).is_none() || b.missing && !allowed(&key, &d.records)) {
            continue;
        }
        let src = safe(&root, &p)?;
        let meta = src.metadata()?;
        if meta.is_dir() {
            if update.remove_old_version
                && movable(&p)
                && !targets
                    .values()
                    .any(|(path, _)| path.to_lowercase().starts_with(&format!("{key}/")))
            {
                // Validate the entire subtree before one rename can transfer it.
                let mut inspect = children(&root, &p)?;
                while let Some(child) = inspect.pop() {
                    cancel.check()?;
                    let m = safe(&root, &child)?.metadata()?;
                    ensure!(m.is_dir() || m.is_file(), "无法迁移特殊文件 {child}");
                    if m.is_dir() {
                        inspect.extend(children(&root, &child)?);
                    }
                }
                d.moves.push(p);
                continue;
            }
            if world || history || !b.missing {
                d.dirs.push(p.clone());
            }
            todo.extend(children(&root, &p)?);
            continue;
        }
        ensure!(meta.is_file(), "无法迁移特殊文件 {p}");
        count += 1;
        bytes = bytes.checked_add(meta.len()).context("文件总大小无效")?;
        ensure!(
            count <= archive::MODPACK_LIMITS.entries
                && meta.len() <= archive::MODPACK_LIMITS.entry
                && bytes <= archive::MODPACK_LIMITS.total,
            "迁移文件超出限制"
        );
        if history || world {
            d.copies.push((p.clone(), p));
            continue;
        }
        let before = b.files.get(&key);
        let after = targets.get(&key);
        let kind = classify(&key, after.is_some() || before.is_some());
        let recorded = d.records.get(&key);
        if key == MENU {
            continue;
        }
        if matches!(kind, Some(PersonalPreference | UserExplorationDir)) {
            let dest = after
                .map(|t| t.0.clone())
                .unwrap_or_else(|| if key == "options.txt" { key.clone() } else { p.clone() });
            d.outputs.insert(dest.clone(), None);
            d.preserved.insert(dest.clone());
            d.copies.push((p, dest));
            continue;
        }
        if let Some((dest, new)) = after {
            if matches(&src, new, cancel)? {
                if update.repair {
                    d.outputs.insert(dest.clone(), None);
                    d.unchanged.insert(dest.clone());
                }
                continue;
            }
            if kind == Some(OfficialImmutableBinary) {
                if before.is_none() || recorded.is_some() {
                    d.backup(&p);
                }
                continue;
            }
            if let Some(old) = before {
                if matches(&src, old, cancel)? {
                    continue;
                }
                if old == new {
                    d.outputs.insert(dest.clone(), None);
                    d.preserved.insert(dest.clone());
                    d.copies.push((p, dest.clone()));
                    continue;
                }
            }
            d.backup(&p);
        } else if let Some(old) = before.filter(|_| recorded.is_none()) {
            if kind == Some(OfficialManagedConfig) && !matches(&src, old, cancel)? {
                d.backup(&p);
            }
            if update.repair && b.exact {
                d.remove.push(p);
            }
        } else if !update.repair {
            if jar(&p) && !b.exact && recorded.is_none() {
                continue;
            }
            let conflict = jar(&p) && project_conflict(&key, recorded, plan);
            if conflict {
                d.backup(&p);
            } else {
                d.copies.push((p.clone(), p));
            }
        }
    }
    let mut paths = targets
        .values()
        .filter(|(p, _)| d.output(p).is_some())
        .map(|(p, _)| p.clone())
        .collect::<Vec<_>>();
    paths.extend(d.copies.iter().filter(|(_, p)| !p.starts_with(".rdi/")).map(|(_, p)| p.clone()));
    for path in [MENU, "options.txt"] {
        if !paths.iter().any(|p| p == path) {
            paths.push(path.into());
        }
    }
    manifest::check_paths(paths.iter().map(String::as_str).chain(d.moves.iter().map(String::as_str)))?;
    if !update.repair && d.copies.iter().any(|(_, p)| p.starts_with(&format!("{BACKUPS}/{}/", d.backup))) {
        let mut history = children(&root, BACKUPS)?
            .into_iter()
            .map(|p| -> Result<_> { Ok((safe(&root, &p)?.metadata()?.modified()?, p)) })
            .collect::<Result<Vec<_>>>()?;
        history.sort();
        for (_, old) in history.iter().rev().skip(4) {
            d.copies.retain(|(_, p)| !Path::new(p).starts_with(old));
            d.dirs.retain(|p| !Path::new(p).starts_with(old));
        }
    }
    manifest::check_paths(d.copies.iter().filter_map(|(_, p)| p.strip_prefix(".rdi/update-backups/")))?;
    Ok(d)
}
