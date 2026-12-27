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
    pub(super) path: String,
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

// Recognize world files, not arbitrary package names such as render/region/*.class
// or assets/minecraft/textures/gui/advancements/*.png. Provenance is reviewed by the agent.
fn world_dir(path: &str) -> Option<&str> {
    let (parent, file) = path.rsplit_once('/').unwrap_or(("", path));
    if file.eq_ignore_ascii_case("level.dat") || file.eq_ignore_ascii_case("level.dat_old") {
        return Some(parent);
    }
    let (world, folder) = parent.rsplit_once('/').unwrap_or(("", parent));
    if folder.eq_ignore_ascii_case("playerdata")
        && let Some(id) = file.strip_suffix(".dat")
        && uuid::Uuid::try_parse(id).is_ok()
    {
        return Some(world);
    }
    if !folder.eq_ignore_ascii_case("region") {
        return None;
    }
    let mut parts = file.split('.');
    if !parts.next()?.eq_ignore_ascii_case("r") {
        return None;
    }
    parts.next()?.parse::<i32>().ok()?;
    parts.next()?.parse::<i32>().ok()?;
    if !parts.next()?.eq_ignore_ascii_case("mca") || parts.next().is_some() {
        return None;
    }
    let (base, dimension) = world.rsplit_once('/').unwrap_or(("", world));
    if dimension
        .strip_prefix("DIM")
        .is_some_and(|id| id.parse::<i32>().is_ok())
    {
        return Some(base);
    }
    if let Some((base, _)) = world.split_once("/dimensions/") {
        return Some(base);
    }
    Some(world)
}

// The manifest requires an explicit selection for everything in saves/<world>/,
// including incomplete saves that no longer have a level.dat.
fn save_dir(path: &str) -> Option<&str> {
    let (top, rest) = path.split_once('/')?;
    let (name, _) = rest.split_once('/')?;
    top.eq_ignore_ascii_case("saves")
        .then_some(&path[..top.len() + 1 + name.len()])
}

// An export can have a world and unrelated mods side by side at its root.
// Only use this list after finding an actual world file at that root.
fn is_root_world_file(name: &str) -> bool {
    if world_dir(name) == Some("") {
        return true;
    }
    let top = name.split('/').next().unwrap_or_default();
    matches!(
        top.to_ascii_lowercase().as_str(),
        "playerdata"
            | "advancements"
            | "stats"
            | "region"
            | "entities"
            | "poi"
            | "dimensions"
            | "dim-1"
            | "dim1"
            | "session.lock"
            | "data"
            | "datapacks"
    )
}

fn archive_name(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".zip") || path.ends_with(".jar") || path.ends_with(".mrpack")
}

const NESTED_LIMIT: u64 = 64 * 1024 * 1024;

fn archive_worlds(
    source: impl Read + Seek,
    path: &str,
    depth: usize,
    used: &mut u64,
    cancel: &Cancellation,
) -> Result<BTreeSet<String>> {
    ensure!(depth <= 4, "地图分析归档嵌套超过4层：{path}");
    let mut archive =
        zip::ZipArchive::new(source).with_context(|| format!("无法读取归档：{path}"))?;
    let jar = path.to_ascii_lowercase().ends_with(".jar");
    let mut worlds = BTreeSet::new();
    for index in 0..archive.len() {
        cancel.check()?;
        let file = archive
            .by_index_raw(index)
            .with_context(|| format!("无法读取{path}第{index}项"))?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().replace('\\', "/");
        if let Some(world) = world_dir(&name) {
            worlds.insert(if world.is_empty() {
                ".".to_owned()
            } else {
                world.to_owned()
            });
        }
        if !archive_name(&name) {
            continue;
        }
        // NeoForge JarJar libraries are runtime dependencies. Keep the outer JAR intact.
        let lower = name.to_ascii_lowercase();
        if jar && lower.starts_with("meta-inf/jarjar/") && lower.ends_with(".jar") {
            continue;
        }
        let nested = format!("{path}!/{name}");
        let remaining = NESTED_LIMIT - *used;
        ensure!(
            file.size() <= remaining,
            "嵌套归档超过地图分析上限：{nested}，条目{}字节，已累计{}字节，上限64MiB（{NESTED_LIMIT}字节）",
            file.size(),
            *used
        );
        drop(file);
        let mut data = Vec::new();
        archive
            .by_index(index)
            .with_context(|| format!("无法打开{nested}"))?
            .take(remaining + 1)
            .read_to_end(&mut data)
            .with_context(|| format!("无法解压{nested}"))?;
        *used += data.len() as u64;
        ensure!(
            *used <= NESTED_LIMIT,
            "嵌套归档超过地图分析上限：{nested}，累计读取至少{}字节，上限64MiB（{NESTED_LIMIT}字节）",
            *used
        );
        for world in archive_worlds(Cursor::new(data), &nested, depth + 1, used, cancel)? {
            worlds.insert(format!("{name}!/{world}"));
        }
    }
    Ok(worlds)
}

#[test]
fn nested_archive_limit_reports_the_full_path_and_cumulative_sizes() {
    use super::super::reader_tests::zip_bytes;
    let inner = zip_bytes(&[("world/level.dat", b"save")]);
    let first = zip_bytes(&[("map.zip", &inner)]);
    let outer = zip_bytes(&[("data/first.zip", &first)]);
    let mut used = NESTED_LIMIT - first.len() as u64;
    let error = archive_worlds(
        Cursor::new(outer),
        "mods/outer.jar",
        0,
        &mut used,
        &Cancellation::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("mods/outer.jar!/data/first.zip!/map.zip"),
        "{error}"
    );
    assert!(
        error.contains(&format!("条目{}字节", inner.len())),
        "{error}"
    );
    assert!(
        error.contains(&format!("已累计{NESTED_LIMIT}字节")) && error.contains("64MiB"),
        "{error}"
    );
}

fn reference_files(
    root: &Path,
    files: &BTreeMap<String, PathBuf>,
    groups: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>> {
    let mut references = Vec::new();
    let mut remaining = 2 * 1024 * 1024;
    for (name, path) in files {
        let name_lower = name.to_ascii_lowercase();
        if ![".md", ".txt", ".json", ".toml", ".js", ".snbt", ".cfg"]
            .iter()
            .any(|ext| name_lower.ends_with(ext))
            || groups.contains_key(name)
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
            // The agent reads from /pack, before the overrides are merged.
            references.push((
                super::super::reader::relative(root, path),
                text.to_lowercase(),
            ));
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
            if let Some(world) = save_dir(name).or_else(|| world_dir(name)) {
                roots.insert(world);
            } else if archive_name(name) {
                let worlds = archive_worlds(
                    File::open(path).with_context(|| format!("无法打开{name}"))?,
                    name,
                    0,
                    &mut 0,
                    cancel,
                )?;
                if !worlds.is_empty() {
                    archives.insert(name.clone(), worlds.into_iter().collect::<Vec<_>>());
                }
            }
        }
        let mut candidates = Vec::new();
        let mut members = BTreeMap::<String, Vec<&str>>::new();
        for name in files.keys() {
            let group = name
                .match_indices('/')
                .map(|(i, _)| &name[..i])
                .find(|prefix| roots.contains(*prefix))
                .or_else(|| (roots.contains("") && is_root_world_file(name)).then_some(""))
                .or_else(|| archives.contains_key(name).then_some(name.as_str()));
            if let Some(group) = group {
                members.entry(group.to_owned()).or_default().push(name);
                groups.insert(name.clone(), group.to_owned());
            }
        }
        let refs = if members.is_empty() {
            Vec::new()
        } else {
            reference_files(root, &files, &groups)?
        };
        for (path, names) in members {
            let mut digest = Sha256::new();
            digest.update(id.as_bytes());
            let mut bytes = 0u64;
            for name in &names {
                let src = &files[*name];
                digest.update((name.len() as u64).to_le_bytes());
                digest.update(name.as_bytes());
                digest.update(hash(src, Algorithm::Sha256, cancel)?.as_bytes());
                bytes += src.metadata()?.len();
            }
            let archive_worlds = archives.remove(&path).unwrap_or_default();
            // Selectability only describes what the installation manifest can represent.
            let selectable = if archive_worlds.is_empty() {
                path.starts_with("saves/")
                    && path.split('/').count() == 2
                    && files.contains_key(&format!("{path}/level.dat"))
            } else {
                !rdi_modpack::private_path(&path)
                    && !path.to_ascii_lowercase().starts_with("saves/")
            };
            let needle = path.rsplit('/').next().unwrap_or_default().to_lowercase();
            let references = refs
                .iter()
                .filter(|(_, s)| !needle.is_empty() && s.contains(&needle))
                .take(8)
                .map(|(name, _)| name.clone())
                .collect();
            let raw = super::super::reader::relative(root, &files[names[0]]);
            let source = raw
                .strip_suffix(&names[0][path.len()..])
                .unwrap_or(&raw)
                .to_owned();
            candidates.push(Candidate {
                id: format!("{:x}", digest.finalize()),
                path: if path.is_empty() { ".".into() } else { path },
                bytes,
                references,
                archive_worlds,
                selectable,
                source,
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
                candidate.selectable,
                "地图路径不支持直接发布：{}",
                candidate.path
            );
            ensure!(
                !selection.evidence.trim().is_empty(),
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
            })
            .map(|(name, path)| (name.as_str(), path.as_path()))
            .collect();
        Ok((worlds, files))
    }
}
