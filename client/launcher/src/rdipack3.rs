//! Blocking Modpack V2 sharing operations. The caller holds the instance lock and fetches the
//! authoritative revision. Export roots must contain prepared originals and a frozen local selection.
//! Import writes a fresh staging directory with separate base/ and local/ trees.
use crate::{
    content_store,
    digests::{self, Algorithm, Digest},
    pack_install::policy::{self, Ownership},
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
use rdi_modpack::{Content, InstallManifest, Platform, Revision, Source};
use rdi_modpack_archive::rdipack3::{Limits, Reader, Writer};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub(crate) mod share;

const FORMAT_VERSION: u32 = 1;
/// Match the launcher archive expansion budget even for individually approved larger publications.
const MAX_PAYLOAD: u64 = 20 * 1024 * 1024 * 1024;
const MAX_LOCAL_CONFIG: u64 = 2 * 1024 * 1024;

pub struct LocalSelection<'a> {
    pub root: &'a Path,
    pub paths: &'a [String],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileSummary {
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    pub revision: Revision,
    pub base: Vec<FileSummary>,
    pub local: Vec<FileSummary>,
    pub total_bytes: u64,
    pub skipped: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format_version: u32,
    source: Source,
    modpack_id: Uuid,
    version_id: Uuid,
    rev_id: i32,
    include_local: bool,
    base: Content,
    local: Vec<LocalFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalFile {
    path: String,
    size: u64,
    sha1: String,
}

struct Payload {
    size: u64,
    hash: Digest,
    platform: bool,
}

impl Manifest {
    fn revision(&self) -> Revision {
        Revision {
            modpack_id: self.modpack_id,
            version_id: self.version_id,
            rev_id: self.rev_id,
        }
    }

    fn payloads(&self) -> Result<BTreeMap<String, Payload>> {
        ensure!(
            self.format_version == FORMAT_VERSION && self.source == Source::V2,
            "rdipack3格式或来源不符"
        );
        self.revision().validate()?;
        ensure!(
            self.include_local || self.local.is_empty(),
            "rdipack3包含未声明的本地修改"
        );
        let mut files = BTreeMap::new();
        let mut paths = BTreeMap::new();
        let mut worlds = BTreeSet::new();
        for entry in &self.base.files {
            if let Some(tail) = entry.path.strip_prefix("saves/")
                && let Some((world, _)) = tail.split_once('/')
            {
                worlds.insert(format!("saves/{world}"));
            }
            ensure!(
                entry.path.starts_with("saves/") || !crate::rdipack2::excluded(&entry.path, false),
                "不能分享玩家文件 {}",
                entry.path
            );
            paths.insert(entry.path.to_lowercase(), &entry.path);
            files.insert(
                format!("base/{}", entry.path),
                Payload {
                    size: entry.raw_size,
                    hash: Digest::new(Algorithm::Sha1, &entry.sha1)?,
                    platform: false,
                },
            );
        }
        self.base
            .check(MAX_PAYLOAD, &worlds.into_iter().collect::<Vec<_>>())?;
        for item in &self.base.items {
            let algorithm = match item.platform {
                Platform::CurseForge => Algorithm::Murmur2,
                Platform::Modrinth => Algorithm::Sha1,
                Platform::GitHub => Algorithm::Sha256,
            };
            ensure!(
                !crate::rdipack2::excluded(&item.target_path, false),
                "不能分享启动器文件 {}",
                item.target_path
            );
            paths.insert(item.target_path.to_lowercase(), &item.target_path);
            files.insert(
                format!("base/{}", item.target_path),
                Payload {
                    size: item.file_size,
                    hash: Digest::new(algorithm, &item.hash)?,
                    platform: true,
                },
            );
        }
        let mut local = BTreeSet::new();
        for entry in &self.local {
            rdi_modpack::validate_path(&entry.path)?;
            ensure!(
                allowed_local(&entry.path),
                "本地修改路径无效 {}",
                entry.path
            );
            ensure!(
                Platform::Modrinth.valid_hash(&entry.sha1),
                "本地摘要无效 {}",
                entry.path
            );
            let key = entry.path.to_lowercase();
            ensure!(local.insert(key.clone()), "重复本地文件 {}", entry.path);
            if let Some(original) = paths.get(&key) {
                ensure!(
                    entry.path.starts_with("config/") && *original == &entry.path,
                    "本地文件与原件冲突 {}",
                    entry.path
                );
                let base = &files[&format!("base/{}", entry.path)];
                ensure!(base.hash.value != entry.sha1, "配置未修改 {}", entry.path);
            }
            paths.insert(key, &entry.path);
            files.insert(
                format!("local/{}", entry.path),
                Payload {
                    size: entry.size,
                    hash: Digest::new(Algorithm::Sha1, &entry.sha1)?,
                    platform: false,
                },
            );
        }
        let mut directories = BTreeMap::new();
        for (key, path) in &paths {
            for ((at, _), (actual_at, _)) in key.match_indices('/').zip(path.match_indices('/')) {
                ensure!(!paths.contains_key(&key[..at]), "文件与目录冲突 {path}");
                let directory = &path[..actual_at];
                let spelling = directories.entry(&key[..at]).or_insert(directory);
                ensure!(*spelling == directory, "目录大小写冲突 {path}");
            }
        }
        Ok(files)
    }
}

fn allowed_local(path: &str) -> bool {
    if crate::rdipack2::excluded(path, false)
        || rdi_modpack::private_path(path)
        || policy::classify(path, false) != Some(Ownership::UserData)
    {
        return false;
    }
    let lower = path.to_lowercase();
    if path.starts_with("mods/")
        && let Some(mod_name) = lower.strip_prefix("mods/")
    {
        return !mod_name.contains('/') && mod_name.ends_with(".jar");
    }
    path.starts_with("config/")
        && [
            ".cfg",
            ".toml",
            ".json",
            ".json5",
            ".conf",
            ".properties",
            ".yaml",
            ".yml",
            ".ini",
            ".snbt",
            ".txt",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
        && ![
            "account",
            "token",
            "password",
            "credential",
            "secret",
            "private_key",
            "backup",
        ]
        .iter()
        .any(|part| lower.contains(part))
}

fn public_config(path: &Path) -> Result<bool> {
    if fs::metadata(path)?.len() > MAX_LOCAL_CONFIG {
        return Ok(false);
    }
    let mut text = Vec::new();
    File::open(path)?
        .take(MAX_LOCAL_CONFIG + 1)
        .read_to_end(&mut text)?;
    if text.len() as u64 > MAX_LOCAL_CONFIG {
        return Ok(false);
    }
    let Ok(text) = std::str::from_utf8(&text) else {
        return Ok(false);
    };
    let lower = text.to_ascii_lowercase();
    Ok(!lower.contains('\0')
        && ![
            "password",
            "passwd",
            "token",
            "authorization",
            "bearer ",
            "sessionid",
            "account",
            "secret",
            "api_key",
            "apikey",
            "private_key",
            "private key",
            "credential",
            "webhook",
        ]
        .iter()
        .any(|word| lower.contains(word)))
}

fn preview(
    revision: Revision,
    files: &BTreeMap<String, Payload>,
    skipped: Vec<String>,
) -> Result<Preview> {
    let mut result = Preview {
        revision,
        base: Vec::new(),
        local: Vec::new(),
        total_bytes: 0,
        skipped,
    };
    ensure!(
        files.len() <= Limits::new(MAX_PAYLOAD).max_files,
        "rdipack3文件数量超限"
    );
    for (name, data) in files {
        let (group, path) = name.split_once('/').context("rdipack3路径无效")?;
        let target = if group == "base" {
            &mut result.base
        } else {
            &mut result.local
        };
        target.push(FileSummary {
            path: path.into(),
            size: data.size,
        });
        result.total_bytes = result
            .total_bytes
            .checked_add(data.size)
            .context("rdipack3总大小溢出")?;
    }
    ensure!(result.total_bytes <= MAX_PAYLOAD, "rdipack3总大小超限");
    Ok(result)
}

fn file_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = root.join(content_store::relative(relative)?);
    content_store::no_symlink_under(root, &path)?;
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "不是普通文件 {relative}"
    );
    Ok(path)
}

fn verify(path: &Path, payload: &Payload, cancel: &Cancellation) -> Result<()> {
    ensure!(fs::metadata(path)?.len() == payload.size, "文件大小不符");
    ensure!(
        digests::hash(path, payload.hash.algorithm, cancel)? == payload.hash.value,
        "文件摘要不符"
    );
    Ok(())
}

struct Prepared {
    missing: Vec<String>,
    manifest: Manifest,
    files: BTreeMap<String, Payload>,
    preview: Preview,
}

fn prepare(
    official: &InstallManifest,
    originals: &Path,
    selection: Option<LocalSelection<'_>>,
    cancel: &Cancellation,
) -> Result<Prepared> {
    let revision = official.revision;
    let mut manifest = Manifest {
        format_version: FORMAT_VERSION,
        source: Source::V2,
        modpack_id: revision.modpack_id,
        version_id: revision.version_id,
        rev_id: revision.rev_id,
        include_local: selection.is_some(),
        base: official.content.clone(),
        local: Vec::new(),
    };
    let originals_list = manifest.payloads()?;
    let mut missing = Vec::new();
    for (name, payload) in &originals_list {
        cancel.check()?;
        let relative = &name["base/".len()..];
        if let Err(error) =
            file_path(originals, relative).and_then(|path| verify(&path, payload, cancel))
        {
            cancel.check()?;
            missing.push(format!("{relative} {error:#}"));
        }
    }
    let mut skipped = Vec::new();
    if let Some(selection) = selection {
        for relative in selection.paths {
            cancel.check()?;
            rdi_modpack::validate_path(relative)?;
            if !allowed_local(relative) {
                skipped.push(relative.clone());
                continue;
            }
            let path = file_path(selection.root, relative)?;
            if relative.starts_with("config/") && !public_config(&path)? {
                skipped.push(relative.clone());
                continue;
            }
            let sha1 = digests::hash(&path, Algorithm::Sha1, cancel)?;
            if originals_list
                .get(&format!("base/{relative}"))
                .is_some_and(|p| p.hash.value == sha1)
            {
                skipped.push(relative.clone());
                continue;
            }
            manifest.local.push(LocalFile {
                path: relative.clone(),
                size: fs::metadata(&path)?.len(),
                sha1,
            });
        }
    }
    let files = manifest.payloads()?;
    let preview = preview(revision, &files, skipped)?;
    Ok(Prepared {
        missing,
        manifest,
        files,
        preview,
    })
}

pub fn preview_export(
    official: &InstallManifest,
    originals: &Path,
    selection: Option<LocalSelection<'_>>,
    cancel: &Cancellation,
) -> Result<Preview> {
    let prepared = prepare(official, originals, selection, cancel)?;
    prepared.check_originals()?;
    Ok(prepared.preview)
}

impl Prepared {
    fn check_originals(&self) -> Result<()> {
        ensure!(
            self.missing.is_empty(),
            "缺少可分享的原件\n{}",
            self.missing.join("\n")
        );
        Ok(())
    }
}

fn check_extension(file: &Path) -> Result<()> {
    ensure!(
        file.extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("rdipack3")),
        "需要.rdipack3文件"
    );
    Ok(())
}

fn cleanup(path: &Path, directory: bool) {
    let result = if directory {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    if let Err(error) = result {
        tracing::warn!(%error, path = %path.display(), "清理rdipack3临时文件失败");
    }
}

// Recheck the bytes being compressed. CurseForge's Murmur2 needs a separate length pass.
struct CheckedRead<'a> {
    file: File,
    cancel: &'a Cancellation,
    digest: sha1::Sha1,
}

impl Read for CheckedRead<'_> {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        use sha1::Digest as _;
        if self.cancel.cancelled() {
            return Err(io::Error::other("任务已取消"));
        }
        let count = self.file.read(data)?;
        self.digest.update(&data[..count]);
        Ok(count)
    }
}

pub fn export(
    official: &InstallManifest,
    originals: &Path,
    selection: Option<LocalSelection<'_>>,
    output: &Path,
    cancel: &Cancellation,
) -> Result<Preview> {
    use sha1::Digest as _;
    check_extension(output)?;
    let local = selection.as_ref().map(|s| s.root);
    let output_path = std::path::absolute(output)?;
    for root in [Some(originals), local].into_iter().flatten() {
        content_store::no_symlink_under(root, root)?;
        ensure!(
            !output_path.starts_with(std::path::absolute(root)?),
            "导出位置不能位于整合包目录内"
        );
    }
    let prepared = prepare(official, originals, selection, cancel)?;
    prepared.check_originals()?;
    let parent = output_path.parent().context("导出位置无效")?;
    content_store::no_symlink_under(parent, &output_path)?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".rdipack3-{}.tmp", Uuid::now_v7()));
    let file = File::create_new(&temp)?;
    let result = (|| -> Result<()> {
        let manifest = serde_json::to_vec(&prepared.manifest)?;
        let mut writer = Writer::new(file, &manifest, Limits::new(MAX_PAYLOAD))?;
        for (name, payload) in &prepared.files {
            cancel.check()?;
            let (group, relative) = name.split_once('/').context("归档路径无效")?;
            let root = if group == "base" {
                originals
            } else {
                local.context("缺少本地修改目录")?
            };
            let path = file_path(root, relative)?;
            let expected = if payload.hash.algorithm == Algorithm::Sha1 {
                payload.hash.value.clone()
            } else {
                let sha1 = digests::hash(&path, Algorithm::Sha1, cancel)?;
                verify(&path, payload, cancel)?;
                sha1
            };
            let mut reader = CheckedRead {
                file: File::open(&path)?,
                cancel,
                digest: sha1::Sha1::new(),
            };
            writer
                .write_file(name, payload.size, &mut reader)
                .with_context(|| format!("导出文件失败 {relative}"))?;
            ensure!(
                format!("{:x}", reader.digest.finalize()) == expected,
                "导出期间文件已修改 {relative}"
            );
        }
        writer.finish()?.sync_all()?;
        cancel.check()?;
        fs::rename(&temp, &output_path)?;
        Ok(())
    })();
    if result.is_err() {
        cleanup(&temp, false);
    }
    result?;
    Ok(prepared.preview)
}

struct Opened {
    reader: Reader<File>,
    manifest: Manifest,
    files: BTreeMap<String, Payload>,
    preview: Preview,
}

fn open(file: &Path) -> Result<Opened> {
    check_extension(file)?;
    let reader =
        Reader::open(File::open(file)?, Limits::new(MAX_PAYLOAD)).context("rdipack3容器无效")?;
    let manifest: Manifest =
        serde_json::from_slice(reader.manifest()).context("rdipack3清单无效")?;
    let files = manifest.payloads()?;
    reader.check_files(
        files
            .iter()
            .map(|(name, payload)| (name.as_str(), payload.size)),
    )?;
    let preview = preview(manifest.revision(), &files, Vec::new())?;
    Ok(Opened {
        reader,
        manifest,
        files,
        preview,
    })
}

/// Read only the manifest and ZIP metadata before requesting the specified revision from dm-master.
pub fn preview_import(file: &Path) -> Result<Preview> {
    Ok(open(file)?.preview)
}

pub fn import(
    file: &Path,
    official: &InstallManifest,
    staging: &Path,
    cache: &Path,
    cancel: &Cancellation,
) -> Result<Preview> {
    let mut pack = open(file)?;
    verify_official(&mut pack, official)?;
    cancel.check()?;
    let parent = staging.parent().context("暂存目录无效")?;
    content_store::no_symlink_under(parent, staging)?;
    fs::create_dir(staging).context("需要新的rdipack3暂存目录")?;
    let result = (|| -> Result<()> {
        let order = pack
            .reader
            .files()
            .map(|f| f.name.clone())
            .collect::<Vec<_>>();
        for name in order {
            cancel.check()?;
            let path = staging.join(&name);
            fs::create_dir_all(path.parent().context("暂存路径无效")?)?;
            let target = File::create_new(&path)?;
            pack.reader
                .extract(&name, target)
                .with_context(|| format!("解压失败 {name}"))?;
            verify(&path, &pack.files[&name], cancel)
                .with_context(|| format!("校验失败 {name}"))?;
            if name.starts_with("local/config/") {
                ensure!(public_config(&path)?, "本地配置含私人信息或格式无效 {name}");
            }
        }
        cancel.check()?;
        for (name, payload) in &pack.files {
            if payload.platform
                && let Err(error) = content_store::adopt(
                    cache,
                    &staging.join(name),
                    std::slice::from_ref(&payload.hash),
                )
            {
                tracing::warn!(%error, %name, "平台文件缓存失败，使用已校验的暂存文件");
            }
        }
        Ok(())
    })();
    if result.is_err() {
        cleanup(staging, true);
    }
    result?;
    Ok(pack.preview)
}

fn verify_official(pack: &mut Opened, official: &InstallManifest) -> Result<()> {
    ensure!(
        pack.manifest.revision() == official.revision,
        "整合包修订与服务端不符"
    );
    let mut expected = official.content.clone();
    for content in [&mut expected, &mut pack.manifest.base] {
        content.files.sort_by(|a, b| a.path.cmp(&b.path));
        content
            .items
            .sort_by(|a, b| a.target_path.cmp(&b.target_path));
    }
    ensure!(pack.manifest.base == expected, "整合包内容与服务端清单不符");
    Ok(())
}

#[cfg(test)]
mod tests;
