use crate::digests::{Algorithm, hash};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub id: String,
    path: String,
    source: String,
    bytes: u64,
    references: Vec<String>,
    archive_worlds: Vec<String>,
    pub(super) selectable: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub id: String,
    pub evidence: String,
}

pub fn source_hash(source: &Path, cancel: &Cancellation) -> Result<String> {
    if !source.is_dir() {
        return hash(source, Algorithm::Sha256, cancel);
    }
    let mut digest = Sha256::new();
    for file in super::super::reader::walk_files(source)? {
        cancel.check()?;
        crate::content_store::no_symlink_under(source, &file)?;
        let name = super::super::reader::relative(source, &file);
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name.as_bytes());
        digest.update(hash(&file, Algorithm::Sha256, cancel)?.as_bytes());
    }
    Ok(format!("{:x}", digest.finalize()))
}

pub struct Scan {
    pub candidates: Vec<Candidate>,
    files: BTreeMap<String, PathBuf>,
    groups: BTreeMap<String, String>,
}

fn world_dir(path: &str) -> Option<String> {
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() >= 3 && parts[0].eq_ignore_ascii_case("saves") {
        return Some(parts[..2].join("/"));
    }
    let marker = parts.iter().position(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "level.dat" | "level.dat_old" | "session.lock" | "playerdata" | "region"
        )
    });
    if let Some(i) = marker {
        let start = parts[..i]
            .iter()
            .position(|s| s.eq_ignore_ascii_case("saves"));
        if let Some(index) = start
            && index + 1 < i
        {
            return Some(parts[..index + 2].join("/"));
        }
        let world = if i >= 2 && parts[i - 1].starts_with("DIM") {
            i - 1
        } else {
            i
        };
        return Some(parts[..world].join("/"));
    }
    path.to_ascii_lowercase()
        .ends_with(".mca")
        .then(|| parts[..parts.len() - 1].join("/"))
}

fn archive_name(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".zip") || path.ends_with(".jar") || path.ends_with(".mrpack")
}

fn archive_worlds(
    source: impl Read + Seek,
    depth: usize,
    budget: &mut u64,
    cancel: &Cancellation,
) -> Result<BTreeSet<String>> {
    ensure!(depth <= 4, "归档嵌套过深，无法核对地图来源");
    let mut archive = zip::ZipArchive::new(source).context("归档损坏，无法核对地图来源")?;
    let mut worlds = BTreeSet::new();
    for index in 0..archive.len() {
        cancel.check()?;
        let mut file = archive.by_index(index)?;
        let name = file.name().replace('\\', "/");
        if file.is_dir() {
            continue;
        }
        if name.split('/').any(|p| {
            matches!(
                p.to_ascii_lowercase().as_str(),
                "playerdata"
                    | "session.lock"
                    | "stats"
                    | "advancements"
                    | "backups"
                    | "dm"
                    | ".rdi"
            )
        }) {
            worlds.insert("private".to_owned());
        }
        if let Some(world) = world_dir(&name) {
            worlds.insert(world);
        }
        if archive_name(&name) {
            ensure!(file.size() <= *budget, "嵌套归档超过地图分析上限");
            let mut data = Vec::new();
            (&mut file).take(*budget + 1).read_to_end(&mut data)?;
            ensure!(data.len() as u64 <= *budget, "嵌套归档超过地图分析上限");
            *budget -= data.len() as u64;
            for world in archive_worlds(Cursor::new(data), depth + 1, budget, cancel)? {
                worlds.insert(format!("{name}!/{world}"));
            }
        }
    }
    Ok(worlds)
}

fn reference_files(files: &BTreeMap<String, PathBuf>) -> Result<Vec<(String, String)>> {
    let mut references = Vec::new();
    let mut remaining = 2 * 1024 * 1024;
    for (name, path) in files {
        let name_lower = name.to_ascii_lowercase();
        if ![".md", ".txt", ".json", ".toml", ".js", ".snbt", ".cfg"]
            .iter()
            .any(|ext| name_lower.ends_with(ext))
            || world_dir(name).is_some()
            || rdi_modpack::private_path(name)
        {
            continue;
        }
        let size = path.metadata()?.len();
        if size > 128 * 1024 || size > remaining {
            continue;
        }
        remaining -= size;
        if let Ok(text) = String::from_utf8(std::fs::read(path)?) {
            references.push((name.clone(), text.to_lowercase()));
        }
    }
    Ok(references)
}

impl Scan {
    pub fn run(id: &str, root: &Path, cancel: &Cancellation) -> Result<Self> {
        let mut layers = BTreeMap::new();
        for path in super::super::reader::walk_files(root)? {
            cancel.check()?;
            crate::content_store::no_symlink_under(root, &path)?;
            let raw = super::super::reader::relative(root, &path);
            let Some(entry) = super::super::mods::client_entry_path(&raw, true) else {
                continue;
            };
            let name = entry.relative;
            if rdi_update_format::core::managed_path(&name)
                || name.ends_with("/manifest.json")
                || name.ends_with("/modrinth.index.json")
            {
                continue;
            }
            if let Some((existing, _)) = layers.get(&name) {
                ensure!(*existing != entry.priority, "重复的覆盖文件路径 {name}");
                if *existing > entry.priority {
                    continue;
                }
            }
            layers.insert(name, (entry.priority, path));
        }
        let files = layers
            .into_iter()
            .map(|(name, (_, path))| (name, path))
            .collect::<BTreeMap<_, _>>();
        let mut groups = BTreeMap::new();
        let mut archives = BTreeMap::new();
        let mut roots = BTreeSet::new();
        for (name, path) in &files {
            cancel.check()?;
            if let Some(world) = world_dir(name) {
                roots.insert(world);
            } else if archive_name(name) {
                let worlds = archive_worlds(File::open(path)?, 0, &mut (64 * 1024 * 1024), cancel)?;
                if !worlds.is_empty() {
                    archives.insert(name.clone(), worlds.into_iter().collect::<Vec<_>>());
                }
            }
        }
        let refs = reference_files(&files)?;
        let mut candidates = Vec::new();
        let mut members = BTreeMap::<String, Vec<&str>>::new();
        for name in files.keys() {
            let group = name
                .match_indices('/')
                .map(|(i, _)| &name[..i])
                .find(|prefix| roots.contains(*prefix))
                .or_else(|| roots.contains("").then_some(""))
                .or_else(|| archives.contains_key(name).then_some(name.as_str()));
            if let Some(group) = group {
                members.entry(group.to_owned()).or_default().push(name);
                groups.insert(name.clone(), group.to_owned());
            }
        }
        for (path, names) in members {
            let mut digest = Sha256::new();
            digest.update(id.as_bytes());
            let mut bytes = 0u64;
            let mut private = rdi_modpack::private_path(&path);
            for name in &names {
                let src = &files[*name];
                digest.update((name.len() as u64).to_le_bytes());
                digest.update(name.as_bytes());
                digest.update(hash(src, Algorithm::Sha256, cancel)?.as_bytes());
                bytes += src.metadata()?.len();
                private |= name.split('/').any(|p| {
                    matches!(
                        p.to_ascii_lowercase().as_str(),
                        "playerdata"
                            | "session.lock"
                            | "stats"
                            | "advancements"
                            | "backups"
                            | "dm"
                            | ".rdi"
                    )
                });
            }
            let archive_worlds = archives.remove(&path).unwrap_or_default();
            let selectable = !private
                && !archive_worlds
                    .iter()
                    .any(|name| name == "private" || name.ends_with("!/private"))
                && (archive_worlds.len() == 1
                    || (archive_worlds.is_empty()
                        && path.starts_with("saves/")
                        && path.split('/').count() == 2
                        && files.contains_key(&format!("{path}/level.dat"))));
            let needle = path.rsplit('/').next().unwrap_or_default().to_lowercase();
            let references = refs
                .iter()
                .filter(|(_, s)| !needle.is_empty() && s.contains(&needle))
                .take(8)
                .map(|(name, _)| name.clone())
                .collect();
            candidates.push(Candidate {
                id: format!("{:x}", digest.finalize()),
                path,
                bytes,
                references,
                archive_worlds,
                selectable,
                source: super::super::reader::relative(root, &files[names[0]]),
            });
        }
        Ok(Self {
            files,
            groups,
            candidates,
        })
    }

    pub fn excluded_sources(&self) -> BTreeSet<PathBuf> {
        self.groups
            .keys()
            .map(|name| self.files[name].clone())
            .collect()
    }

    pub fn select(&self, selections: &[Selection]) -> Result<(Vec<String>, Vec<(&str, &Path)>)> {
        let mut accepted = BTreeSet::new();
        let mut worlds = Vec::new();
        for selection in selections {
            let candidate = self
                .candidates
                .iter()
                .find(|c| c.id == selection.id)
                .context("地图候选已变化，请重新分析并确认")?;
            ensure!(
                candidate.selectable && !selection.evidence.trim().is_empty(),
                "须确认作者原始地图及来源依据"
            );
            ensure!(accepted.insert(&candidate.path), "重复选择地图");
            if candidate.archive_worlds.is_empty() {
                worlds.push(candidate.path.clone());
            }
        }
        let files = self
            .files
            .iter()
            .filter(|(name, _)| {
                !rdi_modpack::private_path(name)
                    && self
                        .groups
                        .get(*name)
                        .is_none_or(|group| accepted.contains(group))
                    && !name.split('/').any(|p| {
                        matches!(
                            p.to_ascii_lowercase().as_str(),
                            "backups" | "playerdata" | ".rdi" | "session.lock"
                        )
                    })
            })
            .map(|(name, path)| (name.as_str(), path.as_path()))
            .collect();
        Ok((worlds, files))
    }
}
