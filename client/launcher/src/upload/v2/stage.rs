use super::maps::Scan;
use crate::digests::{Algorithm, hash};
use crate::pack_install::{Deps, extras, mods};
use crate::tasks::{self, Cancellation, mods::Batch};
use anyhow::{Context, Result, ensure};
use rdi_modpack::{Content, FileEntry, Item, Kind, Platform, Policy};
use rdi_modpack_archive::zip_profile::{self, Normalization};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Input {
    pub id: String,
    pub root: PathBuf,
    pub source: PathBuf,
    pub work: PathBuf,
    items: Vec<Item>,
    pub matched_extras: Vec<super::super::reader::EmbeddedExtra>,
    pub state: super::State,
    pub metadata: Option<rdi_modpack::PackInfo>,
    pub version: String,
}

impl Input {
    pub fn from_draft(draft: &super::super::drafts::Draft) -> Result<Self> {
        let pack = draft.pack.as_ref().context("缺少整合包")?;
        ensure!(pack.server.is_none(), "V2不接受独立服务端包");
        let state = draft.v2.clone().context("缺少V2草稿")?;
        let metadata = matches!(state.target, rdi_modpack::Target::NewPack { .. }).then(|| {
            rdi_modpack::PackInfo {
                name: None,
                summary: Some(draft.form.info.trim().to_owned()),
                icon_url: Some(draft.form.icon_url.trim().to_owned()),
                source_url: Some(draft.form.source_url.trim().to_owned()),
                categories: Some(draft.form.categories.clone()),
            }
        });
        if let Some(info) = &metadata {
            info.check()?;
            if let Some(icon) = &info.icon_url {
                super::super::draft::icon_address(icon)?;
            }
            for link in [&info.source_url, &info.icon_url]
                .into_iter()
                .flatten()
                .filter(|s| !s.is_empty())
            {
                let url = reqwest::Url::parse(link).context("整合包链接无效")?;
                ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none(),
                    "链接必须是无凭据的HTTP或HTTPS地址"
                );
            }
        }
        Ok(Self {
            id: draft.id.clone(),
            root: pack.loaded.source_dir.clone(),
            source: draft.path.clone(),
            work: draft.work_dir.clone(),
            items: Self::platform_items(&pack.mods, &pack.loaded.extras)?,
            matched_extras: pack.loaded.embedded_extras.clone(),
            state,
            metadata,
            version: draft.form.version.clone(),
        })
    }

    // Test and publish consume the same side-free list, including world generation mods.
    pub(super) fn platform_items(
        mods: &[mods::Mod],
        extras: &[extras::Content],
    ) -> Result<Vec<Item>> {
        let mut items = Vec::new();
        for m in mods::v2_mods(mods) {
            items.push(Item {
                platform: platform(&m.platform)?,
                kind: Kind::Mod,
                project_id: m.project_id.clone(),
                file_id: m.file_id.clone(),
                slug: m.slug.clone(),
                hash: m.hash.to_ascii_lowercase(),
                file_size: 0,
                required: true,
                target_path: format!("mods/{}", m.file_name()),
            });
        }
        for extra in extras {
            let platform = match extra.platform {
                extras::Platform::CurseForge => Platform::CurseForge,
                extras::Platform::Modrinth => Platform::Modrinth,
                extras::Platform::GitHub => Platform::GitHub,
            };
            let kind = match extra.kind {
                extras::Kind::Mod => Kind::Mod,
                extras::Kind::ResPack => Kind::Respack,
                extras::Kind::ShaderPack => Kind::Shaderpack,
                _ => anyhow::bail!("请将数据包作为覆盖文件放入草稿"),
            };
            items.push(Item {
                platform,
                kind,
                project_id: extra.project_id.clone(),
                file_id: extra.file_id.clone(),
                slug: extra.slug.clone(),
                hash: extra.hash.to_ascii_lowercase(),
                file_size: 0,
                required: extra.required,
                target_path: extra.target()?,
            });
        }
        Ok(items)
    }

    fn items(&self, deps: &Deps, ctx: &tasks::Context) -> Result<Vec<Item>> {
        let cancel = &ctx.cancel;
        let mut items = self.items.clone();
        ctx.report_progress(format!("检查{}个平台文件的本地缓存", items.len()), None);
        let mut missing = Vec::new();
        for item in &mut items {
            cancel.check()?;
            item.validate()?;
            let digest = crate::digests::Digest::new(algorithm(item.platform), &item.hash)?;
            let cached = crate::content_store::cache_file(&deps.store.root, &digest);
            if cached.is_file() && hash(&cached, digest.algorithm, cancel)? == digest.value {
                item.file_size = cached.metadata()?.len();
                continue;
            }
            let platform = match item.platform {
                Platform::CurseForge => crate::catalog::Platform::CurseForge,
                Platform::Modrinth => crate::catalog::Platform::Modrinth,
                Platform::GitHub => anyhow::bail!("请先提供GitHub原件并完成SHA-256校验"),
            };
            missing.push((
                crate::catalog::FileRef {
                    platform,
                    id: item.file_id.clone(),
                },
                item,
            ));
        }
        if !missing.is_empty() {
            let refs = missing
                .iter()
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            let batch = Batch::new(0);
            batch.phase(format!("查询{}个平台文件的资料", refs.len()));
            let files = deps
                .runtime
                .block_on(batch.watch_files(ctx, deps.catalog.get_files(&refs)))?
                .value;
            for (key, item) in missing {
                let file = files.get(&key).context("缺少平台文件资料")?;
                ensure!(
                    file.project.id == item.project_id
                        && file.digests.iter().any(
                            |d| d.algorithm == algorithm(item.platform) && d.value == item.hash
                        ),
                    "平台文件标识或摘要不符 {}",
                    item.target_path
                );
                item.file_size = file.size;
            }
        }
        Ok(items)
    }

    pub fn build(&self, deps: &Deps, ctx: &tasks::Context) -> Result<Prepared> {
        let cancel = &ctx.cancel;
        ctx.report_progress("校验原始整合包", None);
        let original = super::maps::source_hash(&self.source, cancel)?;
        ensure!(
            self.state.source_hash.as_ref() == Some(&original),
            "原始整合包已改变，请使用新文件重新建草稿和判别地图"
        );
        ctx.report_progress("复核地图和覆盖文件", None);
        let scan = Scan::run(&self.id, &self.root, cancel)?;
        let (worlds, mut files) = scan.select(&self.state.maps)?;
        // Recognised resource and shader packs remain in the private draft for
        // editing. Only their verified platform reference belongs in the Rev.
        let mut matched = std::collections::BTreeSet::new();
        for extra in &self.matched_extras {
            let path = self
                .root
                .join(crate::content_store::relative(&extra.source_relative)?);
            crate::content_store::no_symlink_under(&self.root, &path)?;
            ensure!(
                hash(&path, Algorithm::Sha1, cancel)? == extra.sha1,
                "已识别的平台文件发生变化 {}",
                extra.source_relative
            );
            matched.insert(path);
        }
        files.retain(|(_, path)| !matched.contains(*path));
        ensure!(
            files.len() <= rdi_modpack::MAX_FILES,
            "覆盖文件数量{}超过上限{}",
            files.len(),
            rdi_modpack::MAX_FILES
        );
        let mut stage = Prepared::new(&self.work)?;
        let mut overlays = Vec::new();
        let total = files.len();
        let mut last = std::time::Instant::now();
        ctx.report_progress(format!("准备覆盖文件 0/{total}"), None);
        for (path, file) in files {
            cancel.check()?;
            rdi_modpack::validate_path(path)?;
            let entry = stage.overlay(path, file, cancel)?;
            overlays.push(entry);
            if last.elapsed().as_secs() >= 1 {
                ctx.report_progress(format!("准备覆盖文件 {}/{total}", overlays.len()), None);
                last = std::time::Instant::now();
            }
        }
        let loader = crate::mc_install::meta::loader("1.21.1", "neoforge")?;
        let loader_version = loader
            .dir_name
            .strip_prefix("neoforge-")
            .context("NeoForge版本无效")?;
        let draft = rdi_modpack::Draft {
            target: self.state.target.clone(),
            version_name: self.version.clone(),
            start: self.state.start.clone(),
            worlds,
            content: Content {
                mc_version: "1.21.1".into(),
                loader: "neoforge".into(),
                loader_version: loader_version.into(),
                items: self.items(deps, ctx)?,
                files: overlays,
            },
        };
        // Only the DM master knows whether this exact publication has a higher allowance.
        draft.validate(i64::MAX as u64)?;
        stage.draft = Some(draft);
        Ok(stage)
    }
}

/// Keep approval separate from a submitted publication. Editing an oversized
/// draft before approval must remain possible and bind a new request.
pub(crate) fn oversize_request(
    work: &Path,
    draft: &rdi_modpack::Draft,
    metadata: Option<&rdi_modpack::PackInfo>,
    submitted: Option<uuid::Uuid>,
) -> Result<Option<rdi_modpack::Preflight>> {
    let size = draft
        .content
        .files
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.raw_size))
        .context("覆盖文件总大小溢出")?;
    if size <= rdi_modpack::DEFAULT_BYTES {
        return Ok(None);
    }
    let path = work.join("v2-preflight.json");
    let mut request = draft.preflight(
        submitted.unwrap_or_else(uuid::Uuid::now_v7),
        metadata,
        "",
        "",
    )?;
    if path.try_exists()? {
        let existing: rdi_modpack::Preflight = serde_json::from_reader(File::open(&path)?)?;
        if existing.fingerprint == request.fingerprint
            && existing.publication_id.get_version_num() == 7
            && submitted.is_none_or(|id| id == existing.publication_id)
        {
            request.publication_id = existing.publication_id;
        }
    }
    crate::pack_install::tx::atomic(&path, &request)?;
    Ok(Some(request))
}

fn platform(name: &str) -> Result<Platform> {
    Ok(match name.to_ascii_lowercase().as_str() {
        "cf" | "curseforge" => Platform::CurseForge,
        "mr" | "modrinth" => Platform::Modrinth,
        "github" => Platform::GitHub,
        _ => anyhow::bail!("无效的平台 {name}"),
    })
}

pub fn algorithm(platform: Platform) -> Algorithm {
    match platform {
        Platform::CurseForge => Algorithm::Murmur2,
        Platform::Modrinth => Algorithm::Sha1,
        Platform::GitHub => Algorithm::Sha256,
    }
}

pub struct Prepared {
    root: PathBuf,
    pub files: PathBuf,
    pub game: PathBuf,
    pub draft: Option<rdi_modpack::Draft>,
}

impl Drop for Prepared {
    fn drop(&mut self) {
        super::super::reader::remove_tree(&self.root);
    }
}

fn create(path: &Path) -> Result<File> {
    fs::create_dir_all(path.parent().context("缺少上级目录")?)?;
    Ok(File::create_new(path)?)
}

impl Prepared {
    pub(super) fn new(work: &Path) -> Result<Self> {
        let root = work.join(format!("v2-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("files"))?;
        Ok(Self {
            files: root.join("files"),
            game: root.join("game"),
            root,
            draft: None,
        })
    }

    pub(super) fn overlay(
        &self,
        name: &str,
        source: &Path,
        cancel: &Cancellation,
    ) -> Result<FileEntry> {
        let target = self.game.join(name);
        let wire = self.files.join(name);
        let mut normalized = false;
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".zip") || lower.ends_with(".jar") {
            let store = self.root.join("store.tmp");
            let result = zip_profile::normalize(File::open(source)?, create(&store)?, 2 << 30)?;
            if let Normalization::Stored(_) = result {
                cancel.check()?;
                zip_profile::install(
                    File::open(&store)?,
                    create(&target)?,
                    zip_profile::MAX_STORE_BYTES,
                )?;
                zip_profile::compress(
                    File::open(&store)?,
                    create(&self.files.join(format!("{name}.zst")))?,
                    2 << 30,
                )?;
                normalized = true;
            }
            fs::remove_file(store)?;
        }
        if !normalized {
            std::io::copy(&mut File::open(source)?, &mut create(&wire)?)?;
            std::io::copy(&mut File::open(&wire)?, &mut create(&target)?)?;
        }
        Ok(FileEntry {
            path: name.to_owned(),
            sha1: hash(&target, Algorithm::Sha1, cancel)?,
            raw_size: target.metadata()?.len(),
            policy: if name.starts_with("saves/") {
                Policy::IfMissing
            } else {
                Policy::Managed
            },
        })
    }
}
