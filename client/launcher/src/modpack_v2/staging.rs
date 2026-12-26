use super::*;
use crate::{
    content_store::no_symlink_under,
    digests::{Algorithm, hash},
    pack_install::Deps,
};
use anyhow::bail;
use rdi_modpack::{FileEntry, Policy};
use rdi_modpack_archive::zip_profile;
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%e,"could not remove temporary Modpack V2 files");
        }
    }
}

fn matches(path: &Path, file: &FileEntry, cancel: &Cancellation) -> Result<bool> {
    Ok(path.try_exists()?
        && path.is_file()
        && path.metadata()?.len() == file.raw_size
        && hash(path, Algorithm::Sha1, cancel)? == file.sha1)
}

async fn download(
    api: &Client,
    file: &FileEntry,
    r: Revision,
    host: Option<Uuid>,
    path: &Path,
    temp: &Path,
    cancel: &Cancellation,
) -> Result<()> {
    let url = format!(
        "/modpacks/{}/blobs/{}?{}",
        r.modpack_id,
        file.sha1,
        selection(r, host)
    );
    let mut res = api.pack_transfer(Method::GET, &url, None).await?;
    ensure!(
        res.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .is_some_and(|v| v == "application/octet-stream"),
        "无法获取覆盖文件 {}",
        file.path
    );
    let is_zip = match res.headers().get("x-rdi-zip-profile") {
        None => false,
        Some(h) if h == "1" => true,
        _ => bail!("不支持的ZIP规则版本"),
    };
    let max = if is_zip {
        zip_profile::MAX_STORE_BYTES + 64 * 1024 * 1024
    } else {
        file.raw_size
    };
    let wire = temp.join("transfer");
    let mut out = File::create_new(if is_zip { &wire } else { path })?;
    let mut size = 0u64;
    while let Some(bytes) = res.chunk().await? {
        cancel.check()?;
        size += bytes.len() as u64;
        ensure!(size <= max, "覆盖文件超出清单大小 {}", file.path);
        out.write_all(&bytes)?;
    }
    drop(out);
    let (path, temp, file, c) = (
        path.to_owned(),
        temp.to_owned(),
        file.clone(),
        cancel.clone(),
    );
    tokio::task::spawn_blocking(move || {
        c.check()?;
        if is_zip {
            let store = temp.join("store");
            zip_profile::decompress(
                File::open(&wire)?,
                File::create_new(&store)?,
                zip_profile::MAX_STORE_BYTES,
            )?;
            fs::remove_file(wire)?;
            zip_profile::install(File::open(&store)?, File::create_new(&path)?, file.raw_size)?;
            fs::remove_file(store)?;
        }
        ensure!(matches(&path, &file, &c)?, "覆盖文件校验失败 {}", file.path);
        Ok(())
    })
    .await?
}

pub(crate) async fn stage(
    api: &Client,
    m: &InstallManifest,
    dest: &Path,
    host: Option<Uuid>,
    cancel: &Cancellation,
) -> Result<()> {
    stage_with_source(api, m, dest, host, cancel, None).await
}

async fn stage_with_source(
    api: &Client,
    m: &InstallManifest,
    dest: &Path,
    host: Option<Uuid>,
    cancel: &Cancellation,
    source: Option<&Path>,
) -> Result<()> {
    validate_manifest(m)?;
    cancel.check()?;
    fs::create_dir_all(dest)?;
    no_symlink_under(dest, dest)?;
    ensure!(fs::read_dir(dest)?.next().is_none(), "整合包暂存目录非空");
    let temp = dest.join(format!(".rdi-stage-{}", Uuid::now_v7()));
    fs::create_dir(&temp)?;
    let temp = Temp(temp);
    let mut missing = m.content.items.clone();
    if let Some(root) = source {
        let (root, target, check) = (root.to_owned(), dest.to_owned(), cancel.clone());
        missing = tokio::task::spawn_blocking(move || {
            let mut download = vec![];
            for item in missing {
                check.check()?;
                let from = root.join(&item.target_path);
                no_symlink_under(&root, &from)?;
                if from.is_file()
                    && from.metadata()?.len() == item.file_size
                    && hash(&from, super::platforms::digest(&item)?.algorithm, &check)? == item.hash
                {
                    let path = target.join(&item.target_path);
                    no_symlink_under(&target, &path)?;
                    fs::create_dir_all(path.parent().context("平台文件路径无效")?)?;
                    fs::copy(from, &path)?;
                } else {
                    download.push(item);
                }
            }
            Ok::<_, anyhow::Error>(download)
        })
        .await??;
    }
    platform_files(api, &missing, dest, cancel).await?;
    let mut verified = std::collections::HashMap::<&str, PathBuf>::new();
    for file in &m.content.files {
        cancel.check()?;
        let path = dest.join(&file.path);
        no_symlink_under(dest, &path)?;
        fs::create_dir_all(path.parent().context("整合包路径无效")?)?;
        if let Some(other) = verified.get(file.sha1.as_str()) {
            fs::copy(other, &path)?;
            continue;
        }
        let mut copied = false;
        if let Some(root) = source
            && file.policy == Policy::Managed
        {
            let old = root.join(&file.path);
            no_symlink_under(root, &old)?;
            if matches(&old, file, cancel)? {
                fs::copy(&old, &path)?;
                copied = true;
            }
        }
        if !copied {
            download(api, file, m.revision, host, &path, &temp.0, cancel).await?;
        }
        verified.insert(&file.sha1, path);
    }
    Ok(())
}

pub(crate) async fn install_staged(
    api: &Client,
    deps: &Deps,
    m: &InstallManifest,
    staging: &Path,
    for_dm: bool,
) -> Result<PathBuf> {
    validate_manifest(m)?;
    let main = install::main_dir(&deps.versions, m.revision.version_id);
    let mut pinned = vec![];
    if !for_dm
        && let Some(old) = install::installed(&main)?
        && old.revision != m.revision
    {
        // A missing binding must never be inferred from an incomplete list.
        let hosts = api.dm_hosts().await?;
        pinned = super::bindings::pinned(&deps.versions, api.uid()?, &hosts)?;
    }
    let (sessions, versions, m, staging) = (
        deps.sessions.clone(),
        deps.versions.clone(),
        m.clone(),
        staging.to_owned(),
    );
    tokio::task::spawn_blocking(move || {
        install::install_with_sessions(&sessions, &versions, &m, &staging, for_dm, &pinned)
    })
    .await?
}

pub(crate) async fn install_online(
    api: &Client,
    deps: &Deps,
    m: &InstallManifest,
    host: Option<Uuid>,
    cancel: &Cancellation,
) -> Result<PathBuf> {
    validate_manifest(m)?;
    install::recover_main(&deps.sessions, &deps.versions, m.revision.version_id)?;
    let dir = install::select(&deps.versions, m.revision, host.is_some())?;
    let temp = deps.versions.join(format!(".rdi-v2-{}", Uuid::now_v7()));
    fs::create_dir_all(&deps.versions)?;
    fs::create_dir(&temp)?;
    let stage = Temp(temp);
    stage_with_source(api, m, &stage.0, host, cancel, Some(&dir)).await?;
    cancel.check()?;
    install_staged(api, deps, m, &stage.0, host.is_some()).await
}

pub(crate) async fn install_new_staged(
    deps: &Deps,
    m: &InstallManifest,
    staging: &Path,
) -> Result<PathBuf> {
    validate_manifest(m)?;
    let (sessions, versions, m, staging) = (
        deps.sessions.clone(),
        deps.versions.clone(),
        m.clone(),
        staging.to_owned(),
    );
    tokio::task::spawn_blocking(move || install::install_new(&sessions, &versions, &m, &staging))
        .await?
}
