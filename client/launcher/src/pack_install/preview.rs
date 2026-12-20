use super::*;
use std::fs;

#[derive(Default)]
pub(crate) struct Estimate {
    pub description: String,
    pub disabled_reason: String,
    pub saves: String,
    pub installed_extras: bool,
}

pub(crate) fn installed_extras(root: &Path, id: &str, version: &str) -> bool {
    match diff::exact(root, id, version) {
        Ok(Some(base)) => base.include_extras,
        Ok(None) => true,
        Err(error) => {
            tracing::warn!(%error,"无法读取材质光影安装记录，默认保留");
            true
        }
    }
}
#[cfg(test)]
pub(crate) fn estimate(
    deps: &Deps,
    id: &str,
    version: &str,
    from: Option<&str>,
    repair: bool,
    cancel: &tasks::Cancellation,
) -> Result<Estimate> {
    estimate_update(
        deps,
        id,
        version,
        Update {
            from_version: from.map(str::to_owned),
            migrate_user_data: from.is_some(),
            repair,
            ..Default::default()
        },
        cancel,
    )
}
pub(crate) fn estimate_update(deps: &Deps, id: &str, version: &str, update: Update, cancel: &tasks::Cancellation) -> Result<Estimate> {
    let repair = update.repair;
    let from = update.from_version.as_deref();
    check_ids(id, version)?;
    let mut result = Estimate::default();
    let mut source = None;
    let mut lease = None;
    if let Some(old) = from.or(repair.then_some(version)) {
        check_ids(id, old)?;
        let name = version_id(id, old);
        lease = Some(deps.sessions.reserve_pack_mutation(&[&name], crate::play::MutationKind::Install)?);
        let dir = diff::safe(&deps.versions, &name)?;
        if repair {
            result.installed_extras = installed_extras(&dir, id, old);
        } else {
            let marks = diff::markings(&deps.versions, &dir)?;
            result.disabled_reason = if !marks.is_empty() {
                "旧版有正在导入的存档，请保留旧版".into()
            } else if diff::exact(&dir, id, old)?.is_none() {
                "旧版缺少完整安装记录，请保留旧版".into()
            } else {
                String::new()
            };
            let saves = diff::safe(&dir, "saves")?;
            if saves.is_dir() {
                let mut bytes = 0u64;
                let mut stack = vec![saves];
                while let Some(path) = stack.pop() {
                    for child in fs::read_dir(path)? {
                        cancel.check()?;
                        let path = child?.path();
                        if marks.contains(&path.strip_prefix(&dir)?.to_string_lossy().replace('\\', "/").to_lowercase()) {
                            continue;
                        }
                        let meta = path.symlink_metadata()?;
                        if sources::linked(&meta) {
                            continue;
                        }
                        if meta.is_dir() {
                            stack.push(path);
                        } else {
                            bytes = bytes.saturating_add(meta.len());
                        }
                    }
                }
                result.saves = format!("同时复制单人存档（约{}，跳过导入标记副本）", human_file_size(bytes));
            }
        }
        source = Some(dir);
    }
    let mut plan = remote_plan(snapshot(deps, id, version)?, result.installed_extras)?;
    plan.update = update;
    let decisions = diff::decide_content(deps, &plan, cancel)?;
    let m = &plan.snapshot.as_ref().context("缺少安装快照")?.manifest;
    cancel.check()?;
    let wanted = m.files.iter().filter(|f| decisions.output(&f.path).is_some());
    if wanted.clone().next().is_none() {
        result.description = "无需下载客户端包，仅同步模组与设置".into();
        return Ok(result);
    }
    let hash = m.client_archive_sha1.as_deref().context("客户端包信息不完整")?;
    if deps
        .store
        .verified_cache(&crate::digests::Digest::new(Algorithm::Sha1, hash)?, m.client_archive_size, cancel)?
        .is_some()
    {
        result.description = "客户端包已缓存，仅同步所需模组与设置".into();
        return Ok(result);
    }
    let mut seen = HashSet::new();
    let mut missing = vec![];
    let mut bytes = 0;
    for f in wanted {
        cancel.check()?;
        if !seen.insert(&f.sha1) {
            continue;
        }
        bytes += f.size;
        if deps
            .store
            .verified_cache(&crate::digests::Digest::new(Algorithm::Sha1, &f.sha1)?, f.size, cancel)?
            .is_none()
        {
            missing.push(f);
        }
    }
    if !missing.is_empty() && source.is_none() {
        if let Some((dir, guard)) = sources::previous(deps, id)? {
            source = Some(dir);
            lease = Some(guard);
        }
    }
    missing.sort_by_key(|file| &file.sha1);
    let reused = match source {
        Some(dir) if !missing.is_empty() => sources::old_files(&dir, &missing, cancel)?,
        _ => Default::default(),
    };
    drop(lease);
    missing.retain(|f| !reused.contains_key(&f.sha1));
    let transfers = delta::plan(missing.iter().copied(), m.client_archive_size);
    let bytes = bytes - missing.iter().map(|f| f.size).sum::<u64>();
    result.description = if transfers.full {
        format!("改动较大，预计下载完整客户端包约{}", human_file_size(m.client_archive_size))
    } else {
        format!(
            "客户端包预计下载约{}，复用本地约{}。平台模组和可选内容另计",
            human_file_size(transfers.estimate),
            human_file_size(bytes)
        )
    };
    Ok(result)
}
