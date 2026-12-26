use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashSet};

pub const DEFAULT_BYTES: u64 = 1 << 30;
pub const MAX_FILES: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    CurseForge,
    Modrinth,
    GitHub,
}

impl Platform {
    pub fn cache_suffix(self) -> &'static str {
        match self {
            Self::CurseForge => "murmur2",
            Self::Modrinth => "sha1",
            Self::GitHub => "sha256",
        }
    }

    pub fn valid_hash(self, hash: &str) -> bool {
        match self {
            Self::CurseForge => hash.parse::<u32>().is_ok_and(|n| n.to_string() == hash),
            Self::Modrinth => lower_hex(hash, 40),
            Self::GitHub => lower_hex(hash, 64),
        }
    }
}

pub(crate) fn lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mod,
    Respack,
    Shaderpack,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Item {
    pub platform: Platform,
    #[serde(rename = "type")]
    pub kind: Kind,
    pub project_id: String,
    pub file_id: String,
    pub slug: String,
    pub hash: String,
    pub file_size: u64,
    pub required: bool,
    pub target_path: String,
}

impl Item {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.platform.valid_hash(&self.hash),
            "平台摘要无效 {}",
            self.target_path
        );
        ensure!(self.file_size <= i64::MAX as u64, "平台文件过大");
        ensure!(!self.slug.trim().is_empty(), "缺少平台项目名称");
        for id in [&self.project_id, &self.file_id] {
            ensure!(
                !id.trim().is_empty() && id.trim() == id && !id.chars().any(char::is_control),
                "平台项目或文件标识无效"
            );
            if self.platform == Platform::GitHub {
                let (a, b) = id
                    .split_once('/')
                    .ok_or_else(|| anyhow::anyhow!("GitHub项目或文件标识无效"))?;
                for part in [a, b] {
                    ensure!(
                        !matches!(part, "" | "." | "..")
                            && !part.contains(['/', '\\', '?', '#', '%'])
                            && !part.contains(char::is_whitespace),
                        "GitHub项目或文件标识无效"
                    );
                }
            }
        }
        let root = match self.kind {
            Kind::Mod => "mods/",
            Kind::Respack => "resourcepacks/",
            Kind::Shaderpack => "shaderpacks/",
        };
        ensure!(
            self.target_path.starts_with(root),
            "平台文件目录不符 {}",
            self.target_path
        );
        validate_path(&self.target_path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    Managed,
    IfMissing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileEntry {
    pub path: String,
    pub sha1: String,
    pub raw_size: u64,
    pub policy: Policy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Content {
    pub mc_version: String,
    pub loader: String,
    pub loader_version: String,
    pub items: Vec<Item>,
    pub files: Vec<FileEntry>,
}

pub fn validate_path(path: &str) -> Result<()> {
    for s in path.split('/') {
        ensure!(
            !s.is_empty()
                && !s.ends_with(['.', ' '])
                && !s.contains(['\\', ':', '*', '?', '<', '>', '|', '"'])
                && !s.contains(char::is_control),
            "无效的整合包路径 {path:?}"
        );
        let stem = s.split('.').next().unwrap().trim_end().to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "AUX" | "CON" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit();
        ensure!(!device, "不能使用设备名 {path:?}");
    }
    Ok(())
}

pub fn private_path(path: &str) -> bool {
    matches!(
        path.split('/')
            .next()
            .unwrap()
            .to_ascii_lowercase()
            .as_str(),
        "logs"
            | "crash-reports"
            | ".rdi"
            | "screenshots"
            | "backups"
            | "options.txt"
            | "servers.dat"
            | "servers.dat_old"
            | "launcher_accounts.json"
            | "launcher_profiles.json"
            | "usercache.json"
            | "usernamecache.json"
            | "session.lock"
            | "hs_err_pid"
            | "debug"
    )
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedContent {
    pub total_raw_size: u64,
    pub manifest_sha1: String,
}

impl Content {
    /// The caller supplies the authorized size budget and the pre-screened world directories.
    /// The platform snapshot and the file list have independent identities.
    pub fn check(&self, max_bytes: u64, worlds: &[String]) -> Result<CheckedContent> {
        ensure!(
            self.mc_version == "1.21.1"
                && self.loader == "neoforge"
                && !self.loader_version.trim().is_empty(),
            "V2运行环境无效"
        );
        ensure!(
            self.files.len() <= MAX_FILES,
            "覆盖文件数量{}超过上限{MAX_FILES}",
            self.files.len()
        );
        let mut paths = HashSet::new();
        let mut ids = HashSet::new();
        for item in &self.items {
            item.validate()?;
            ensure!(
                ids.insert((item.platform, &item.project_id, &item.file_id)),
                "重复的平台文件"
            );
            ensure!(
                paths.insert(item.target_path.to_lowercase()),
                "重复路径 {}",
                item.target_path
            );
        }
        let mut sizes = BTreeMap::new();
        let mut total = 0u64;
        let mut entries = self.files.iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|e| &e.path);
        let mut allowed = HashSet::new();
        for world in worlds {
            validate_path(world)?;
            ensure!(
                world.starts_with("saves/")
                    && world.split('/').count() == 2
                    && allowed.insert(world.as_str()),
                "预制地图目录无效 {world}"
            );
        }
        let mut seen = HashSet::new();
        for file in &entries {
            validate_path(&file.path)?;
            ensure!(!private_path(&file.path), "不能发布玩家文件 {}", file.path);
            let path = file.path.to_lowercase();
            if path == "saves" || path.starts_with("saves/") {
                let (world, _) = file
                    .path
                    .split_once('/')
                    .and_then(|(root, tail)| {
                        tail.find('/')
                            .map(|i| (&file.path[..root.len() + 1 + i], &tail[i + 1..]))
                    })
                    .ok_or_else(|| anyhow::anyhow!("存档路径无效 {}", file.path))?;
                ensure!(
                    allowed.contains(world) && file.policy == Policy::IfMissing,
                    "存档未确认或同步策略无效 {}",
                    file.path
                );
                seen.insert(world);
            }
            ensure!(paths.insert(path), "重复路径 {}", file.path);
            ensure!(lower_hex(&file.sha1, 40), "覆盖文件摘要无效 {}", file.path);
            if let Some(size) = sizes.insert(&file.sha1, file.raw_size) {
                ensure!(size == file.raw_size, "相同Blob的大小不一致");
            }
            total = total
                .checked_add(file.raw_size)
                .ok_or_else(|| anyhow::anyhow!("覆盖文件总大小溢出"))?;
        }
        ensure!(seen == allowed, "缺少已选择的预制地图");
        ensure!(
            total <= max_bytes && total <= i64::MAX as u64,
            "覆盖文件总大小{total}超过上限{max_bytes}"
        );
        for path in &paths {
            for (idx, _) in path.match_indices('/') {
                ensure!(!paths.contains(&path[..idx]), "文件与目录冲突 {path}");
            }
        }
        Ok(CheckedContent {
            total_raw_size: total,
            manifest_sha1: digest(&entries)?,
        })
    }

    /// Stable test / publication identity, independent of walk order and display metadata.
    pub fn fingerprint(&self) -> Result<String> {
        let mut files = self.files.iter().collect::<Vec<_>>();
        files.sort_unstable_by_key(|e| &e.path);
        let mut items = self.items.iter().collect::<Vec<_>>();
        items.sort_unstable_by_key(|e| &e.target_path);
        digest(&(
            &self.mc_version,
            &self.loader,
            &self.loader_version,
            items,
            files,
        ))
    }
}

pub(crate) fn digest(value: &impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha1::digest(serde_json::to_vec(value)?)))
}
