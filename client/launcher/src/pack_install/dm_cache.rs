//! DM can reuse a previously confirmed V1 installation while its publisher is
//! unreachable. The game directory itself is not a trusted source of metadata.
use super::{check_ids, diff, manifest::InstalledManifest, mods::Mod, tx, version_id};
use crate::{
    api::server::ServerApi,
    digests::{Algorithm, Digest},
    play::room::Brief,
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Record {
    source: String,
    version: String,
    revision: String,
    pack: Brief,
}

pub(crate) fn unavailable(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(|e| e.is_connect() || e.is_timeout())
}

fn receipt(root: &Path, id: &str, version: &str) -> Result<PathBuf> {
    check_ids(id, version)?;
    let parent = root
        .parent()
        .and_then(Path::parent)
        .context("游戏目录无效")?;
    diff::safe(
        parent,
        &format!(".rdi-receipts/dm/{}.json", version_id(id, version)),
    )
}

pub(crate) fn source(server: &ServerApi) -> Result<String> {
    Ok(format!("{}|{}", server.file_url(""), server.dm_base()?))
}

pub(crate) fn remember(
    root: &Path,
    source: String,
    pack: &Brief,
    version: &str,
    mods: &[Mod],
) -> Result<()> {
    let path = receipt(root, &pack.id, version)?;
    let base = diff::exact(root, &pack.id, version)?;
    // Download mirrors can change without altering the installed files.
    let consistent = base.as_ref().is_some_and(|base| {
        !mods.is_empty()
            && base.launch_mods.len() == mods.len()
            && base.launch_mods.iter().zip(mods).all(|(a, b)| {
                a.platform == b.platform
                    && a.project_id == b.project_id
                    && a.slug == b.slug
                    && a.file_id == b.file_id
                    && a.hash == b.hash
                    && a.side == b.side
                    && a.client_only_override == b.client_only_override
                    && a.client_override_replaced == b.client_override_replaced
            })
    });
    if !consistent {
        if let Err(error) = std::fs::remove_file(&path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        anyhow::bail!("本机安装记录与房间Mod清单不一致");
    }
    tx::atomic(
        &path,
        &Record {
            source,
            version: version.into(),
            revision: base.context("缺少本机安装记录")?.install_revision,
            pack: pack.clone(),
        },
    )
}

pub(crate) fn lookup(
    versions: &Path,
    source: &str,
    id: &str,
    version: &str,
) -> Result<(Brief, InstalledManifest)> {
    check_ids(id, version)?;
    let root = versions.join(version_id(id, version));
    let bytes = std::fs::read(receipt(&root, id, version)?)
        .context("整合包发布端不可用，请在恢复后联网启动该版本一次")?;
    let record: Record = serde_json::from_slice(&bytes)?;
    ensure!(
        record.source == source && record.version == version && record.pack.id == id,
        "本机记录与房间整合包不匹配"
    );
    let base = diff::exact(&root, id, version)?.context("无法验证房间整合包的本机安装记录")?;
    ensure!(
        base.install_revision == record.revision && !base.launch_mods.is_empty(),
        "房间整合包已变化，请联网核对"
    );
    ensure!(
        crate::dm::capabilities::for_pack(&record.pack).join,
        "本机版本不支持DM房间"
    );
    Ok((record.pack, base))
}

pub(crate) fn verify_mods(root: &Path, base: &InstalledManifest) -> Result<()> {
    let cancel = Cancellation::default();
    let check = |path: &str, digest: Digest| -> Result<()> {
        ensure!(
            diff::matches(&diff::safe(root, path)?, &digest, &cancel)?,
            "房间Mod已变化，请联网修复 {path}"
        );
        Ok(())
    };
    for file in &base.official_mods {
        check(
            &file.relative_path,
            Digest::new(file.algorithm, &file.digest)?,
        )?;
    }
    for file in &base.official_client_files {
        if file.path.starts_with("mods/")
            && file.path.ends_with(".jar")
            && !rdi_update_format::core::managed_path(&file.path)
        {
            check(&file.path, Digest::new(Algorithm::Sha1, &file.sha1)?)?;
        }
    }
    Ok(())
}
