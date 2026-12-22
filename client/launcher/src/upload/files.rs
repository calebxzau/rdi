//! Access only the private file trees of a ready upload draft.
use super::{drafts::Draft, server_pack};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

enum Scope {
    Pack,
    Server,
}

fn ordinary(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_file() || meta.is_dir()
}

fn root(draft: &mut Draft, scope: Scope) -> Result<PathBuf> {
    let work = draft.work_dir.clone();
    let pack = draft.pack_mut()?;
    let root = match scope {
        Scope::Pack => &pack.loaded.source_dir,
        Scope::Server => {
            &pack
                .server
                .as_ref()
                .context("草稿尚未附加服务端整合包")?
                .loaded
                .files_root
        }
    };
    ensure!(root.parent() == Some(work.as_path()), "草稿目录无效");
    for dir in [&work, root] {
        let meta = fs::symlink_metadata(dir)?;
        ensure!(ordinary(&meta) && meta.is_dir(), "草稿目录无效");
    }
    Ok(root.clone())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exec {
    command: String,
    #[serde(default = "read_only")]
    read_only: bool,
}

fn read_only() -> bool {
    true
}

type Tree = std::collections::BTreeMap<PathBuf, Option<u64>>;
fn snapshot(
    dir: &std::path::Path,
    base: &std::path::Path,
    copy: Option<&std::path::Path>,
    tree: &mut Tree,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        ensure!(ordinary(&meta), "草稿包含链接或特殊文件");
        let key = path.strip_prefix(base)?.to_owned();
        if meta.is_dir() {
            if let Some(copy) = copy {
                fs::create_dir(copy.join(&key))?;
            }
            tree.insert(key, None);
            snapshot(&path, base, copy, tree)?;
        } else {
            if let Some(copy) = copy {
                fs::copy(&path, copy.join(&key))?;
            }
            tree.insert(key, Some(meta.len()));
        }
    }
    Ok(())
}

struct Stage {
    original: PathBuf,
    copy: PathBuf,
    backup: PathBuf,
    before: Tree,
}
impl Drop for Stage {
    fn drop(&mut self) {
        super::reader::remove_tree(&self.copy);
    }
}
impl Stage {
    fn new(original: PathBuf) -> Result<Self> {
        let mut s = Self {
            copy: original.with_file_name(format!("edit-{}", uuid::Uuid::now_v7())),
            backup: original.with_file_name(format!("backup-{}", uuid::Uuid::now_v7())),
            original,
            before: Tree::new(),
        };
        fs::create_dir(&s.copy)?;
        snapshot(&s.original, &s.original, Some(&s.copy), &mut s.before)?;
        Ok(s)
    }
    fn changed(&self) -> Result<bool> {
        let mut after = Tree::new();
        snapshot(&self.copy, &self.copy, None, &mut after)?;
        if self.before != after {
            return Ok(true);
        }
        // Most edits change a size or a name. Read bytes only when all metadata matches.
        for (path, size) in after {
            if size.is_some()
                && !super::testrun::same_content(&self.original.join(&path), &self.copy.join(path))?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn commit(draft: &mut Draft, stages: &[Stage]) -> Result<bool> {
    let mut swapped: Vec<&Stage> = vec![];
    let result = (|| -> Result<()> {
        for stage in stages {
            if !stage.changed()? {
                continue;
            }
            fs::rename(&stage.original, &stage.backup)?;
            swapped.push(stage);
            fs::rename(&stage.copy, &stage.original)?;
        }
        if !swapped.is_empty() {
            refresh(draft)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        for stage in swapped.iter().rev() {
            if stage.original.exists() {
                fs::rename(&stage.original, &stage.copy)?;
            }
            fs::rename(&stage.backup, &stage.original)?;
        }
        return Err(error);
    }
    if swapped.is_empty() {
        return Ok(false);
    }
    draft.tests.clear_warm();
    draft.invalidate();
    for stage in swapped {
        super::reader::remove_tree(&stage.backup);
    }
    Ok(true)
}

/// Hold the draft lock across execution and metadata refresh. Only mount the two
/// private source trees. Test directories contain links into shared libraries.
pub fn exec(draft: &mut Draft, request: Exec) -> Result<Value> {
    use bashkit::{Bash, ExecutionLimits, PosixFs, RealFs, RealFsMode};
    use std::{sync::Arc, time::Duration};

    ensure!(!request.command.trim().is_empty(), "缺少命令");
    ensure!(
        request.read_only || !draft.tests.busy(),
        "测试进行中，请等测试结束后再修改文件"
    );
    let mut mounts = vec![("/pack", root(draft, Scope::Pack)?)];
    if draft.pack_mut()?.server.is_some() {
        mounts.push(("/server", root(draft, Scope::Server)?));
    }
    let mode = if request.read_only {
        RealFsMode::ReadOnly
    } else {
        RealFsMode::ReadWrite
    };
    let limits = ExecutionLimits::new()
        .max_background_jobs(0)
        .timeout(Duration::from_secs(30))
        .max_stdout_bytes(128 * 1024)
        .max_stderr_bytes(128 * 1024);
    let mut bash = Bash::builder()
        .cwd("/pack")
        .limits(limits)
        .builtin_filter(|name| !matches!(name, "ln" | "chmod"))
        .build();
    let runtime = tokio::runtime::Handle::current();
    let mut stages = Vec::new();
    for (name, mut dir) in mounts {
        if !request.read_only {
            let stage = Stage::new(dir)?;
            dir = stage.copy.clone();
            stages.push(stage);
        }
        let backend = runtime
            .block_on(RealFs::open(dir, mode))
            .context("打开草稿目录失败")?;
        bash.mount(name, Arc::new(PosixFs::new(backend)))?;
    }
    let result = runtime
        .block_on(bash.exec(&request.command))
        .context("草稿命令执行失败")?;
    drop(bash);
    let changed = result.exit_code == 0 && !request.read_only && commit(draft, &stages)?;
    Ok(json!({
        "changed":changed,
        "exit_code": result.exit_code,
        "stdout": result.stdout.to_string(),
        "stderr": result.stderr.to_string(),
        "truncated": result.stdout_truncated || result.stderr_truncated
    }))
}

fn refresh(draft: &mut Draft) -> Result<()> {
    let pack = draft.pack_mut()?;
    let server_files = if let Some(server) = &pack.server {
        let loaded = &server.loaded;
        Some(server_pack::collect_extras(&loaded.files_root, &[])?)
    } else {
        None
    };
    let loaded = &mut pack.loaded;
    let mut detached = Vec::new();
    for extra in &loaded.embedded_extras {
        let path = loaded.source_dir.join(&extra.source_relative);
        if !path.try_exists()?
            || !crate::digests::hash(&path, crate::digests::Algorithm::Sha1, &Default::default())?
                .eq_ignore_ascii_case(&extra.sha1)
        {
            detached.push(extra.content.clone());
        }
    }
    loaded
        .embedded_extras
        .retain(|extra| !detached.contains(&extra.content));
    loaded.extras.retain(|entry| !detached.contains(entry));
    if let (Some(s), Some(files)) = (&mut pack.server, server_files) {
        (s.loaded.extras, s.loaded.contains_mca) = files;
    }
    Ok(())
}
