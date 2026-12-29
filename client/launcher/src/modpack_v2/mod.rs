//! V2 uses native IDs, the DM player API, and verified platform originals.
use crate::{api::Client, tasks::Cancellation};
use anyhow::{Context, Result, ensure};
use rdi_modpack::{InstallManifest, PreflightResult, Publish, Receipt, Revision, Status, Target};
use reqwest::Method;
use serde_json::json;
use std::{
    collections::HashSet,
    io::{Read, Seek, SeekFrom},
    path::Path,
};
use uuid::Uuid;
pub(crate) mod bindings;
pub(crate) mod catalog;
pub(crate) mod install;
mod platforms;
mod staging;
pub(crate) use platforms::platform_files;
pub(crate) use staging::{install_new_staged, install_online, stage_with_source};

pub(crate) fn dm_task(r: Revision) -> String {
    format!("dm-modpack-v2-{}-{}", r.version_id, r.rev_id)
}

async fn post<T: serde::de::DeserializeOwned>(
    api: &Client,
    path: &str,
    data: &impl serde::Serialize,
) -> Result<T> {
    api.pack_request(Method::POST, path, Some(&serde_json::to_vec(data)?))
        .await
}

pub(crate) async fn check_target(
    api: &Client,
    target: &Target,
    version_name: &str,
) -> Result<rdi_modpack::TargetCheck> {
    target.validate()?;
    post(
        api,
        "/modpacks/check",
        &json!({"target":target,"versionName":version_name}),
    )
    .await
}

pub(crate) fn selection(r: Revision, host: Option<Uuid>) -> String {
    let mut args = format!("versionId={}&revId={}", r.version_id, r.rev_id);
    if let Some(id) = host {
        args.push_str(&format!("&hostId={id}"));
    }
    args
}

pub(crate) async fn manifest(
    api: &Client,
    r: Revision,
    host: Option<Uuid>,
) -> Result<InstallManifest> {
    r.validate()?;
    let path = format!("/modpacks/{}/manifest?{}", r.modpack_id, selection(r, host));
    let m: InstallManifest = api.pack_request(Method::GET, &path, None).await?;
    ensure!(m.revision == r, "服务端返回了其他整合包修订");
    validate_manifest(&m)?;
    Ok(m)
}

pub(crate) fn validate_manifest(m: &InstallManifest) -> Result<()> {
    m.revision.validate()?;
    let worlds = m
        .content
        .files
        .iter()
        .filter_map(|f| {
            f.path
                .strip_prefix("saves/")?
                .split_once('/')
                .map(|(world, _)| format!("saves/{world}"))
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    m.content.check(i64::MAX as u64, &worlds)?;
    let loader = crate::mc_install::meta::loader(&m.content.mc_version, &m.content.loader)?;
    ensure!(
        loader.dir_name.strip_prefix("neoforge-") == Some(m.content.loader_version.as_str()),
        "当前启动器不支持此修订要求的NeoForge版本{}",
        m.content.loader_version
    );
    Ok(())
}

pub(crate) async fn check_allowance(api: &Client, request: &rdi_modpack::Preflight) -> Result<()> {
    let response: PreflightResult = post(api, "/modpacks/preflight", request).await?;
    ensure!(
        matches!(response, PreflightResult::Upload { .. }),
        "此发布已有回执，请先核对状态"
    );
    Ok(())
}

/// One publication UUID is reused for recovery, including a lost commit reply.
pub(crate) async fn publish(
    api: &Client,
    request: &Publish,
    files: &Path,
    cancel: &Cancellation,
) -> Result<Receipt> {
    cancel.check()?;
    request.check_for_player(i64::MAX as u64, api.is_dav())?;
    let pre = request.preflight()?;
    let missing = match post::<PreflightResult>(api, "/modpacks/preflight", &pre).await? {
        PreflightResult::Submitted { receipt } => {
            return poll(api, request.publication_id, receipt, cancel).await;
        }
        PreflightResult::Upload { missing } => missing,
    };
    let mut remaining = missing.iter().collect::<HashSet<_>>();
    let paths = request
        .draft
        .content
        .files
        .iter()
        .map(|f| f.path.to_lowercase())
        .collect::<HashSet<_>>();
    for file in &request.draft.content.files {
        if !remaining.remove(&file.sha1) {
            continue;
        }
        cancel.check()?;
        let endpoint = format!(
            "/modpacks/publications/{}/blobs/{}",
            request.publication_id, file.sha1
        );
        let mut offset: u64 = api.pack_request(Method::GET, &endpoint, None).await?;
        let raw = files.join(&file.path);
        let transport = files.join(format!("{}.zst", file.path));
        let profile = file.path.to_ascii_lowercase().ends_with(".jar")
            || file.path.to_ascii_lowercase().ends_with(".zip");
        let zipped = profile
            && transport.try_exists()?
            && !paths.contains(&format!("{}.zst", file.path.to_lowercase()));
        let path = if zipped { &transport } else { &raw };
        crate::content_store::no_symlink_under(files, path)?;
        let mut input = std::fs::File::open(path)
            .with_context(|| format!("缺少待上传的覆盖文件 {}", file.path))?;
        let size = input.metadata()?.len();
        ensure!(offset <= size, "暂存文件已改变，请重新预检");
        input.seek(SeekFrom::Start(offset))?;
        let mut bytes = vec![0; (4 << 20).min(size as usize)];
        while offset < size || size == 0 {
            cancel.check()?;
            let n = bytes.len().min((size - offset) as usize);
            input.read_exact(&mut bytes[..n])?;
            let url = format!(
                "{endpoint}?offset={offset}&wireSize={size}{}",
                if zipped { "&zipProfile=1" } else { "" }
            );
            let received: u64 = api
                .pack_request(Method::PUT, &url, Some(&bytes[..n]))
                .await?;
            ensure!(received == offset + n as u64, "上传进度不一致，请重新预检");
            offset = received;
            if size == 0 {
                break;
            }
        }
        let mut finish = json!({"path":file.path});
        if file.raw_size > 8 << 20
            && let Target::Revision {
                modpack_id,
                version_id,
                base_rev: Some(rev_id),
                ..
            } = request.draft.target
        {
            finish["baseline"] = json!(Revision {
                modpack_id,
                version_id,
                rev_id
            });
            finish["preflight"] = json!(pre);
        }
        let _: bool = post(api, &endpoint, &finish).await?;
    }
    ensure!(remaining.is_empty(), "预检返回了未知文件");
    cancel.check()?;
    let receipt = match post(api, "/modpacks/publish", request).await {
        Ok(r) => r,
        Err(submit) => {
            // Match the exact payload before accepting a recovered receipt.
            match post::<PreflightResult>(api, "/modpacks/preflight", &pre).await {
                Ok(PreflightResult::Submitted { receipt }) => receipt,
                Ok(PreflightResult::Upload { .. }) => return Err(submit),
                Err(lookup) => {
                    return Err(submit.context(format!(
                        "发布回执查询失败（{lookup}），保留原发布标识{}",
                        request.publication_id
                    )));
                }
            }
        }
    };
    poll(api, request.publication_id, receipt, cancel).await
}

async fn poll(
    api: &Client,
    id: Uuid,
    mut receipt: Receipt,
    cancel: &Cancellation,
) -> Result<Receipt> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(16 * 60);
    loop {
        ensure!(receipt.publication_id == id, "发布回执标识不符");
        match receipt.status {
            Status::Building => {}
            _ => return Ok(receipt),
        }
        cancel.check()?;
        ensure!(
            tokio::time::Instant::now() < deadline,
            "校验仍在进行，请凭原发布标识{id}查询结果"
        );
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        receipt = api
            .pack_request(Method::GET, &format!("/modpacks/publications/{id}"), None)
            .await?;
    }
}
