//! Shared task boundary for the native file chooser and launcher MCP.
use super::{FileSummary, LocalSelection, Preview, cleanup};
use crate::{
    api::Client,
    content_store, modpack_v2,
    pack_install::Deps,
    play::MutationKind,
    tasks::{Cancellation, Context},
};
use anyhow::{Context as _, Result, ensure};
use rdi_modpack::InstallManifest;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub enum Request {
    Import {
        path: PathBuf,
        local_paths: Vec<String>,
    },
    Export {
        instance_id: String,
        path: Option<PathBuf>,
        local_paths: Vec<String>,
    },
}

#[derive(Serialize)]
pub struct Summary {
    pub preview: Preview,
    pub missing_originals: Vec<String>,
}

fn installed(versions: &Path, id: &str) -> Result<(PathBuf, InstallManifest)> {
    rdi_modpack::validate_path(id)?;
    ensure!(!id.contains('/'), "无效的整合包实例标识");
    let path = versions.join(id);
    content_store::no_symlink_under(versions, &path)?;
    let manifest = modpack_v2::install::installed(&path)?.context("仅支持已安装的V2整合包")?;
    modpack_v2::zstd_jni::recover(&path)?;
    Ok((path, manifest))
}

fn selection<'a>(root: &'a Path, paths: &'a [String]) -> Option<LocalSelection<'a>> {
    (!paths.is_empty()).then_some(LocalSelection { root, paths })
}

fn check_selection(local: &[FileSummary], selected: &[String]) -> Result<()> {
    let choices = local
        .iter()
        .map(|f| f.path.as_str())
        .collect::<BTreeSet<_>>();
    let mut seen = BTreeSet::new();
    for path in selected {
        ensure!(
            choices.contains(path.as_str()) && seen.insert(path),
            "无效或重复的本地修改 {path}"
        );
    }
    Ok(())
}

pub fn preview(
    api: &Client,
    deps: &Deps,
    request: &Request,
    cancel: &Cancellation,
) -> Result<Summary> {
    match request {
        Request::Import { path, local_paths } => {
            let mut pack = super::open(path)?;
            let official =
                deps.runtime
                    .block_on(modpack_v2::manifest(api, pack.preview.revision, None))?;
            super::verify_official(&mut pack, &official)?;
            check_selection(&pack.preview.local, local_paths)?;
            Ok(Summary {
                preview: pack.preview,
                missing_originals: Vec::new(),
            })
        }
        Request::Export {
            instance_id,
            local_paths,
            ..
        } => {
            let _lease = deps
                .sessions
                .reserve_pack_mutation(&[instance_id], MutationKind::Archive)?;
            let (root, installed) = installed(&deps.versions, instance_id)?;
            let official =
                deps.runtime
                    .block_on(modpack_v2::manifest(api, installed.revision, None))?;
            ensure!(
                official.revision == installed.revision,
                "整合包修订与服务端不符"
            );
            let prepared = super::prepare(&official, &root, selection(&root, local_paths), cancel)?;
            Ok(Summary {
                preview: prepared.preview,
                missing_originals: prepared.missing,
            })
        }
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(versions: &Path) -> Result<Self> {
        content_store::no_symlink_under(versions, versions)?;
        fs::create_dir_all(versions)?;
        let path = versions.join(format!(".rdipack3-{}", Uuid::now_v7()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        cleanup(&self.0, true);
    }
}

pub fn start(api: Client, deps: Deps, request: Request) -> Result<String> {
    let (title, key) = match &request {
        Request::Import { path, .. } => {
            ("导入整合包", format!("rdipack3-import:{}", path.display()))
        }
        Request::Export {
            instance_id, path, ..
        } => {
            ensure!(path.is_some(), "缺少导出位置");
            ("导出整合包", format!("rdipack3-export:{instance_id}"))
        }
    };
    let tasks = deps.tasks.clone();
    let runtime = deps.runtime.clone();
    Ok(
        tasks.submit(&runtime, title.into(), key, move |ctx| match request {
            Request::Import { path, local_paths } => import(&api, &deps, &ctx, &path, &local_paths),
            Request::Export {
                instance_id,
                path,
                local_paths,
            } => export(
                &api,
                &deps,
                &ctx,
                &instance_id,
                &path.context("缺少导出位置")?,
                &local_paths,
            ),
        }),
    )
}

fn export(
    api: &Client,
    deps: &Deps,
    ctx: &Context,
    id: &str,
    output: &Path,
    local_paths: &[String],
) -> Result<()> {
    let _lease = deps
        .sessions
        .reserve_pack_mutation(&[id], MutationKind::Archive)?;
    let (root, installed) = installed(&deps.versions, id)?;
    super::check_extension(output)?;
    ensure!(!output.try_exists()?, "导出文件已存在，请选择新位置");
    ensure!(!output.starts_with(&root), "导出位置不能位于整合包目录内");
    let official = deps
        .runtime
        .block_on(modpack_v2::manifest(api, installed.revision, None))?;
    ensure!(
        official.revision == installed.revision,
        "整合包修订与服务端不符"
    );
    ctx.progress("正在检查发布原件", None);
    let prepared = super::prepare(&official, &root, selection(&root, local_paths), &ctx.cancel)?;
    let scratch = Scratch::new(&deps.versions)?;
    let originals = if prepared.missing.is_empty() {
        root.clone()
    } else {
        ctx.progress("正在获取缺少的原件", None);
        let path = scratch.0.join("base");
        deps.runtime
            .block_on(modpack_v2::stage_with_source(api, &official, &path, None, ctx, Some(&root)))
            .with_context(|| format!("无法取得原件\n{}", prepared.missing.join("\n")))?;
        path
    };
    ctx.progress("正在压缩整合包", None);
    let result = super::export(
        &official,
        &originals,
        selection(&root, local_paths),
        output,
        &ctx.cancel,
    )?;
    ctx.finish(format!(
        "已导出到{}，{}个原件，{}个本地修改",
        output.display(),
        result.base.len(),
        result.local.len()
    ));
    Ok(())
}

fn import(
    api: &Client,
    deps: &Deps,
    ctx: &Context,
    file: &Path,
    selected: &[String],
) -> Result<()> {
    ctx.progress("正在核对整合包修订", None);
    let preview = super::preview_import(file)?;
    check_selection(&preview.local, selected)?;
    let official = deps
        .runtime
        .block_on(modpack_v2::manifest(api, preview.revision, None))?;
    let target = modpack_v2::install::main_dir(&deps.versions, official.revision.version_id);
    ensure!(!target.try_exists()?, "目标整合包已存在");
    let scratch = Scratch::new(&deps.versions)?;
    let stage = scratch.0.join("share");
    ctx.progress("正在校验并解压文件", None);
    let actual = super::import(file, &official, &stage, &deps.store.root, &ctx.cancel)?;
    ensure!(actual == preview, "导入期间整合包已改变");
    ctx.cancel.begin_commit()?;
    let root = deps.runtime.block_on(modpack_v2::install_new_staged(
        deps,
        &official,
        &stage.join("base"),
    ))?;
    if !selected.is_empty() {
        let id = root
            .file_name()
            .and_then(|s| s.to_str())
            .context("安装目录无效")?;
        let _lease = deps
            .sessions
            .reserve_pack_mutation(&[id], MutationKind::Archive)
            .context("原版已安装，本地修改尚未应用")?;
        let confirmed = modpack_v2::install::installed(&root)?.context("无法读取刚安装的整合包")?;
        ensure!(
            confirmed.revision == official.revision,
            "已安装修订改变，无法应用本地修改"
        );
        apply_local(&root, &stage.join("local"), selected)
            .context("原版已安装，本地修改未能全部应用")?;
    }
    ctx.finish(format!(
        "已安装{}，应用{}个本地修改",
        root.display(),
        selected.len()
    ));
    Ok(())
}

fn apply_local(root: &Path, local: &Path, selected: &[String]) -> Result<()> {
    let backup_dir = root
        .join(".rdi/update-backups")
        .join(format!("rdipack3-{}", Uuid::now_v7()));
    let mut pending = Vec::new();
    for relative in selected {
        ensure!(
            super::allowed_local(relative),
            "不可应用本地文件 {relative}"
        );
        let source = super::file_path(local, relative)?;
        let target = root.join(content_store::relative(relative)?);
        content_store::no_symlink_under(root, &target)?;
        let existed = target.try_exists()?;
        if existed {
            ensure!(
                relative.starts_with("config/") && target.is_file(),
                "本地文件冲突 {relative}"
            );
        }
        pending.push((relative, source, target, existed));
    }
    for (relative, source, target, existed) in pending {
        fs::create_dir_all(target.parent().context("本地文件路径无效")?)?;
        if existed {
            let backup = backup_dir.join(relative);
            content_store::no_symlink_under(root, &backup)?;
            fs::create_dir_all(backup.parent().context("配置备份路径无效")?)?;
            fs::hard_link(&target, &backup).with_context(|| format!("备份配置失败 {relative}"))?;
            fs::rename(&source, &target).with_context(|| format!("替换配置失败 {relative}"))?;
        } else {
            // Atomic create without replacing a concurrently added file.
            fs::hard_link(&source, &target)
                .with_context(|| format!("添加本地文件失败 {relative}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;

    #[test]
    fn selected_config_is_backed_up_and_mod_collisions_leave_everything_untouched() -> Result<()> {
        let dir = TestDir::new("rdipack3-local-apply");
        let root = dir.join("pack");
        let local = dir.join("local");
        for path in [&root, &local] {
            fs::create_dir_all(path.join("config"))?;
            fs::create_dir_all(path.join("mods"))?;
        }
        fs::write(root.join("config/a.toml"), b"original")?;
        fs::write(local.join("config/a.toml"), b"changed")?;
        fs::write(root.join("mods/a.jar"), b"original")?;
        fs::write(local.join("mods/a.jar"), b"new")?;
        let selected = ["config/a.toml".to_owned(), "mods/a.jar".to_owned()];
        assert!(apply_local(&root, &local, &selected).is_err());
        assert_eq!(fs::read(root.join("config/a.toml"))?, b"original");
        assert_eq!(fs::read(root.join("mods/a.jar"))?, b"original");
        fs::remove_file(root.join("mods/a.jar"))?;
        apply_local(&root, &local, &selected)?;
        assert_eq!(fs::read(root.join("config/a.toml"))?, b"changed");
        assert_eq!(fs::read(root.join("mods/a.jar"))?, b"new");
        let backup = fs::read_dir(root.join(".rdi/update-backups"))?
            .next()
            .unwrap()?
            .path();
        assert_eq!(fs::read(backup.join("config/a.toml"))?, b"original");
        Ok(())
    }

    #[test]
    fn selection_is_explicit_and_never_uses_unlisted_paths() -> Result<()> {
        let local = [FileSummary {
            path: "config/test.toml".into(),
            size: 2,
        }];
        check_selection(&local, &[])?;
        check_selection(&local, &[local[0].path.clone()])?;
        assert!(check_selection(&local, &["saves/test/level.dat".into()]).is_err());
        assert!(check_selection(&local, &[local[0].path.clone(), local[0].path.clone()]).is_err());
        Ok(())
    }
}
