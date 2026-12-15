//! Mark on release, sweep on explicit cleanup. Never use a file's mtime:
//! a years-old blob may have lost its final reference just now.
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

const GRACE: u64 = 72 * 60 * 60;

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn managed(dir: &str, name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".zst") else { return false };
    match dir {
        BLOBS_DIR => is_sha1(stem),
        PATCHES_DIR => stem.split_once('-').is_some_and(|(from, to)| is_sha1(from) && is_sha1(to)),
        _ => false,
    }
}

fn candidates(root: &Path, state: &State) -> Result<HashSet<String>> {
    let mut keep = HashSet::new();
    let mut unused = HashSet::new();
    let mut active = false;
    for id in state.platforms.keys() {
        Platform::parse(id)?;
    }
    for p in Platform::ALL {
        let id = p.id();
        let dir = root.join(id);
        let history = read_manifests(&dir, id)?;
        let track = state.platforms.get(id);
        let Some(current) = latest(root, id)? else {
            ensure!(track.is_none() && history.is_empty(), "{id}缺少当前指针，停止清理");
            continue;
        };
        active = true;
        let previous = if let Some(t) = track {
            ensure!(t.pending_from.is_none(), "{id}尚未完成切换，停止清理");
            ensure!(baseline(root, id)? == format!("{} {}", t.current, t.manifest_sha1), "{id}指针或清单与发布记录不符");
            t.previous.as_deref()
        } else {
            // Existing servers predate the release ledger. Preserve the nearest
            // older version and do not infer a rollback target from a newer one.
            history
                .iter()
                .find(|m| compare_versions(&m.version, &current).is_ok_and(|v| v.is_lt()))
                .map(|m| m.version.as_str())
        };
        for version in [Some(current.as_str()), previous].into_iter().flatten() {
            let m = manifest_at(root, id, version)?;
            for file in &m.files {
                let blob = root.join(BLOBS_DIR).join(format!("{}.zst", file.sha1));
                check_path(&blob, false)?;
                ensure!(fs::metadata(&blob)?.len() == file.zst_size, "受保护版本缺少有效完整文件，停止清理");
            }
            keep.extend(payloads(&m));
        }
        for m in &history {
            if m.version != current && previous != Some(m.version.as_str()) {
                let name = format!("{id}/{}.json", m.version);
                check_path(&root.join(&name), false)?;
                unused.insert(name);
            }
        }
    }
    ensure!(active, "没有可核对的版本指针，停止清理");
    for dir in [BLOBS_DIR, PATCHES_DIR] {
        let path = root.join(dir);
        if !path.try_exists()? {
            continue;
        }
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else { continue };
            if managed(dir, &name) && !keep.contains(&PathBuf::from(dir).join(&name)) {
                check_path(&entry.path(), false)?;
                unused.insert(format!("{dir}/{name}"));
            }
        }
    }
    Ok(unused)
}

fn scan(root: &Path, state: &mut State, time: u64) -> Result<Vec<String>> {
    let unused = candidates(root, state)?;
    state.unused_since.retain(|name, _| unused.contains(name));
    for name in unused {
        state.unused_since.entry(name).or_insert(time);
    }
    Ok(state
        .unused_since
        .iter()
        .filter(|(_, since)| time.saturating_sub(**since) >= GRACE)
        .map(|(name, _)| name.clone())
        .collect())
}

pub(super) fn mark(root: &Path, state: &mut State) -> Result<()> {
    // If any other platform is mid-switch, no previous observation can prove
    // continuous non-use. Restart grace conservatively on the next full scan.
    if state.platforms.values().any(|t| t.pending_from.is_some()) {
        state.unused_since.clear();
    } else if let Err(error) = scan(root, state, now()?) {
        // A broken unrelated platform must not leave a successful release pending.
        state.unused_since.clear();
        eprintln!("已延后历史清理，无法核对所有平台的引用。{error:#}");
    }
    state.save(root)
}

pub fn cleanup(root: &Path, dry: bool) -> Result<()> {
    cleanup_at(root, dry, now()?)
}

pub(super) fn cleanup_at(root: &Path, dry: bool, time: u64) -> Result<()> {
    check_root(root)?;
    let _lock = if dry { None } else { Some(lock(root)?) };
    let mut state = State::read(root)?;
    let eligible = scan(root, &mut state, time)?;
    println!("{}个文件已无引用，{}个已满72小时。", state.unused_since.len(), eligible.len());
    for name in &eligible {
        println!("{} {}", if dry { "预演可清理" } else { "清理" }, name);
        if !dry {
            // Only paths rediscovered by this scan, never arbitrary keys from disk.
            fs::remove_file(root.join(name)).with_context(|| format!("清理{name}失败"))?;
            state.unused_since.remove(name);
        }
    }
    if !dry {
        state.save(root)?;
    }
    Ok(())
}
