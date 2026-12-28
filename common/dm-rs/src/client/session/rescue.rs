//! Explicit offline export and pruning under the same locks as installation.
use super::{Evidence, WorldPool, fs, install};
use anyhow::{Context, Result, ensure};
use rdi_anvilrw::SaveSnapshot;
use std::path::{Path, PathBuf};

pub struct CopyInfo {
    pub name: String,
    pub bytes: u64,
    pub age_days: u64,
    pub pending: bool,
    pub duplicate_of: Option<String>,
}

fn source(pool: &WorldPool, name: &str) -> Result<(PathBuf, bool)> {
    pool.active()?;
    let paths = pool.paths();
    let host = paths.host().to_string();
    ensure!(
        name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && (name == host || name.starts_with(&format!("{host}-"))),
        "invalid rescue name"
    );
    let dir = paths.dm().join("rescue").join(name);
    ensure!(
        fs::checked_chain(paths.dm(), &dir, false)?,
        "missing rescue"
    );
    let mut local = paths.clone();
    local.hosting = dir.clone();
    let meta = local.read_session_meta()?.context("unidentified rescue")?;
    let pending = meta.pending_upload.is_some() || fs::checked_dir(&dir.join("pending-upload"))?;
    ensure!(
        fs::plain_file(&dir.join("session.lock"))?.is_none(),
        "unexpected root lock"
    );
    Ok((dir, pending))
}

pub fn list(pool: &WorldPool) -> Result<Vec<CopyInfo>> {
    install::ensure_idle(pool)?;
    let dir = pool.paths().dm().join("rescue");
    if !fs::checked_dir(&dir)? {
        return Ok(vec![]);
    }
    let mut known = Vec::new();
    let mut result = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid rescue path"))?;
        if !name.starts_with(&pool.paths().host().to_string()) || name.contains("-orphan-") {
            continue;
        }
        let (root, pending) = match source(pool, &name) {
            Ok(source) => source,
            Err(error) => {
                eprintln!("DM rescue {name} skipped: {error:#}");
                continue;
            }
        };
        let snapshot = SaveSnapshot::take(&root)?;
        let evidence = Evidence::at(pool, &root, false)?;
        let duplicate_of = known.iter().find_map(|(hash, prior): &(Evidence, String)| {
            (*hash == evidence).then(|| prior.clone())
        });
        known.push((evidence, name.clone()));
        result.push(CopyInfo {
            name,
            bytes: snapshot.total_bytes(),
            age_days: entry
                .metadata()?
                .modified()?
                .elapsed()
                .unwrap_or_default()
                .as_secs()
                / 86400,
            pending,
            duplicate_of,
        });
    }
    Ok(result)
}

/// Export to a new directory outside DM. Removal requires the selected name,
/// a verified independent copy, no pending upload and an unchanged source.
pub fn export(pool: &WorldPool, name: &str, parent: &Path, remove: bool) -> Result<PathBuf> {
    install::ensure_idle(pool)?;
    let (root, pending) = source(pool, name)?;
    ensure!(!remove || !pending, "cannot remove a pending rescue");
    let parent = parent.canonicalize()?;
    ensure!(
        !parent.starts_with(pool.paths().dm()),
        "export outside DM storage"
    );
    let destination = parent.join(name);
    let lock = install::world_lock(&root)?.context("missing rescue world")?;
    let before = Evidence::at(pool, &root, false)?;
    let snapshot = SaveSnapshot::take(&root)?;
    let tmp = super::super::layout::private_dir(&parent, "export-")?;
    let copy = tmp.path().join("copy");
    // The snapshot root also contains metadata, so its nested world lock is
    // not filtered by SaveSnapshot. Windows forbids reading the held lock.
    std::fs::create_dir(&copy)?;
    for directory in snapshot.directories() {
        std::fs::create_dir_all(copy.join(directory))?;
    }
    for name in snapshot.files().keys() {
        pool.active()?;
        if name != "world/session.lock" {
            snapshot.copy_file(name, &copy.join(name), &mut |_| {})?;
        }
    }
    snapshot.verify()?;
    ensure!(
        Evidence::at(pool, &copy, true)? == before,
        "export mismatch"
    );
    fs::move_directory(&copy, &destination)?;
    if remove {
        ensure!(!source(pool, name)?.1, "cannot remove a pending rescue");
        snapshot.verify()?;
        ensure!(
            Evidence::at(pool, &root, false)? == before
                && Evidence::at(pool, &destination, false)? == before,
            "rescue changed"
        );
        pool.active()?;
        drop(lock);
        std::fs::remove_dir_all(&root)?;
        fs::sync_dir(root.parent().unwrap())?;
    }
    Ok(destination)
}
