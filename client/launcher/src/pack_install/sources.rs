//! All destinations are fresh staging paths. Never link to or modify a previous installation.
use super::{
    Deps, archive, delta,
    manifest::{ClientManifest, FileEntry},
    policy::{Ownership, classify},
};
use crate::{
    content_store::{self, Request},
    digests::{self, Algorithm, Digest},
    download::{Source, cancellable},
    tasks::{Cancellation, Context},
};
use anyhow::{Context as _, Result, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

fn immutable(path: &str) -> bool {
    classify(path, true) == Some(Ownership::OfficialImmutableBinary)
}

fn digest(hash: &str) -> Result<Digest> {
    Digest::new(Algorithm::Sha1, hash)
}

fn request(deps: &Deps, path: &str, hash: &str, size: u64) -> Result<Request> {
    let url = deps.server.file_url(path);
    Ok(Request {
        id: format!("client-{hash}"),
        relative_path: hash.to_owned(),
        size: Some(size),
        digests: vec![digest(hash)?],
        sources: vec![Source {
            server: Some(deps.server.clone()),
            headers: Default::default(),
            url,
        }],
    })
}

fn fetch(deps: &Deps, ctx: &Context, req: &Request) -> Result<content_store::Fetched> {
    deps.runtime.block_on(cancellable(
        &ctx.cancel,
        deps.store.fetch(req, &ctx.cancel, &|p| {
            let (msg, fraction) = super::bytes_message(&p);
            ctx.progress(msg, fraction);
        }),
    ))
}

fn validate(path: &Path, file: &FileEntry, cancel: &Cancellation) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.is_file()
            && fs::metadata(path)?.len() == file.size
            && digests::hash(path, Algorithm::Sha1, cancel)? == file.sha1,
        "客户端文件校验失败: {}",
        file.path
    );
    Ok(())
}

fn target(root: &Path, path: &str) -> Result<PathBuf> {
    let output = crate::import::installer::checked_target(root, Path::new(path))?;
    fs::create_dir_all(output.parent().context("缺少文件目录")?)?;
    Ok(output)
}

#[cfg(test)]
pub(super) fn extract(deps: &Deps, ctx: &Context, archive_path: &Path, manifest: &ClientManifest, root: &Path) -> Result<()> {
    extract_selected(deps, ctx, archive_path, manifest, root, &Default::default())
}

fn extract_selected(
    deps: &Deps,
    ctx: &Context,
    archive_path: &Path,
    manifest: &ClientManifest,
    root: &Path,
    decisions: &super::diff::Decisions,
) -> Result<()> {
    let mut wanted: BTreeMap<_, _> = manifest.files.iter().map(|f| (f.path.as_str(), f)).collect();
    archive::for_each(archive_path, archive::MODPACK_LIMITS, &ctx.cancel, &mut |entry, input| {
        if entry.directory {
            return Ok(());
        }
        let normalized = archive::normalize_safe_path(&entry.path)?;
        let file = wanted.remove(normalized.as_str()).context("压缩包包含清单以外或重复的文件")?;
        ensure!(entry.size == file.size, "压缩包文件大小不符");
        let Some(output) = decisions.output(&file.path) else {
            return Ok(());
        };
        let out = target(root, output)?;
        io::copy(input, &mut fs::File::create_new(&out)?)?;
        validate(&out, file, &ctx.cancel)?;
        if immutable(&file.path) && file.size >= delta::LARGE {
            content_store::adopt(&deps.store.root, &out, &[digest(&file.sha1)?])?;
        }
        Ok(())
    })?;
    ensure!(wanted.is_empty(), "压缩包缺少清单文件");
    Ok(())
}

pub(crate) fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

// The newest available sibling is a read-only optimization. A running game need not block a fresh install.
pub(super) fn previous(deps: &Deps, id: &str) -> Result<Option<(PathBuf, crate::play::PackMutationLease)>> {
    let mut dirs = vec![];
    if !deps.versions.try_exists()? { return Ok(None); }
    for item in fs::read_dir(&deps.versions)? {
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if !crate::local_packs::remote_name(&name).is_some_and(|(pack, _)| pack == id) {
            continue;
        }
        let meta = fs::symlink_metadata(item.path())?;
        if meta.is_dir() && !linked(&meta) && crate::local_packs::installed_version(&item.path()) {
            dirs.push((meta.modified().ok(), name));
        }
    }
    dirs.sort();
    for (_, name) in dirs.into_iter().rev() {
        if let Ok(lease) = deps.sessions.reserve_pack_mutation(&[&name], crate::play::MutationKind::Install) {
            return Ok(Some((deps.versions.join(name), lease)));
        }
    }
    Ok(None)
}

pub(super) fn old_files(root: &Path, files: &[&FileEntry], cancel: &Cancellation) -> Result<BTreeMap<String, PathBuf>> {
    let sizes: HashSet<_> = files.iter().map(|f| f.size).collect();
    let mut needed: HashSet<_> = files.iter().map(|f| f.sha1.as_str()).collect();
    let mut paths = Vec::new();
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries {
            cancel.check()?;
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if linked(&meta) {
                continue;
            }
            if meta.is_dir() {
                if dir != root
                    || !matches!(
                        entry.file_name().to_string_lossy().to_lowercase().as_str(),
                        ".rdi" | "saves" | "logs" | "crash-reports"
                    )
                {
                    dirs.push(path);
                }
            } else if meta.is_file() && sizes.contains(&meta.len()) {
                paths.push(path);
            }
        }
    }
    let preferred: HashSet<_> = files.iter().map(|f| root.join(&f.path)).collect();
    paths.sort_unstable_by_key(|p| !preferred.contains(p));
    let found = std::sync::Mutex::new(BTreeMap::new());
    let queue = std::sync::Mutex::new((paths.into_iter(), &mut needed));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let path = {
                        let mut q = queue.lock().unwrap();
                        if q.1.is_empty() || cancel.cancelled() {
                            break;
                        }
                        let Some(path) = q.0.next() else { break };
                        path
                    };
                    if let Ok(hash) = digests::hash(&path, Algorithm::Sha1, cancel)
                        && queue.lock().unwrap().1.remove(hash.as_str())
                    {
                        found.lock().unwrap().insert(hash, path);
                    }
                }
            });
        }
    });
    cancel.check()?;
    Ok(found.into_inner().unwrap())
}

pub(super) fn materialize(deps: &Deps, ctx: &Context, m: &ClientManifest, root: &Path, decisions: &super::diff::Decisions) -> Result<()> {
    let Some(hash) = &m.client_archive_sha1 else { return Ok(()) };
    if m.files.iter().all(|f| decisions.output(&f.path).is_none()) {
        return Ok(());
    }
    let base = format!("/modpack/{}/version/{}/client", m.modpack_id, super::encode_segment(&m.version));
    let whole = request(deps, &base, hash, m.client_archive_size)?;
    if let Some(path) = deps.store.verified_cache(&whole.digests[0], m.client_archive_size, &ctx.cancel)? {
        ctx.progress("使用已缓存的整合包", None);
        return extract_selected(deps, ctx, &path, m, root, decisions);
    }
    let mut unique = BTreeMap::new();
    for file in m.files.iter().filter(|f| decisions.output(&f.path).is_some()) {
        if let Some(prev) = unique.insert(&file.sha1, file) {
            ensure!(prev.size == file.size, "相同摘要的文件大小不一致");
        }
    }
    let mut cache = BTreeMap::new();
    let mut missing = Vec::new();
    for file in unique.values().copied() {
        ctx.cancel.check()?;
        if let Some(path) = deps.store.verified_cache(&digest(&file.sha1)?, file.size, &ctx.cancel)? {
            cache.insert(file.sha1.clone(), path);
        } else {
            missing.push(file);
        }
    }
    let old = if missing.is_empty() || decisions.old.is_some() {
        None
    } else {
        previous(deps, &m.modpack_id)?
    };
    ctx.progress("正在检查可复用的文件", None);
    let reused = match decisions.old.as_ref().or_else(|| old.as_ref().map(|(p, _)| p)) {
        Some(dir) if !missing.is_empty() => old_files(dir, &missing, &ctx.cancel)?,
        _ => BTreeMap::new(),
    };
    let transfers = delta::plan(missing.into_iter().filter(|f| !reused.contains_key(&f.sha1)), m.client_archive_size);
    if transfers.full {
        drop(old);
        let fetched = fetch(deps, ctx, &whole)?;
        return extract_selected(deps, ctx, &fetched.path, m, root, decisions);
    }
    let mut keep_alive = vec![];
    for file in transfers.blobs {
        let blob = request(deps, &format!("{base}/blob/{}", file.sha1), &file.sha1, file.size)?;
        let fetched = fetch(deps, ctx, &blob)?;
        cache.insert(file.sha1.clone(), fetched.path.clone());
        keep_alive.push(fetched);
    }
    let tmp = root.join(".rdi/downloads");
    fs::create_dir_all(&tmp)?;
    for batch in transfers.batches {
        delta::fetch(deps, &base, &batch, &tmp, &ctx.cancel)?;
        for file in batch {
            cache.insert(file.sha1.clone(), tmp.join(&file.sha1));
        }
    }
    for file in m.files.iter().filter(|f| decisions.output(&f.path).is_some()) {
        ctx.cancel.check()?;
        let Some(output) = decisions.output(&file.path) else { continue };
        let out = target(root, output)?;
        let cached = cache.get(&file.sha1);
        let source = cached.or_else(|| reused.get(&file.sha1)).context("缺少整合包文件")?;
        if cached.is_none() || !immutable(&file.path) || fs::hard_link(source, &out).is_err() {
            fs::copy(source, &out)?;
        }
        validate(&out, file, &ctx.cancel)?;
    }
    super::remove_tree(&tmp)?;
    Ok(())
}
