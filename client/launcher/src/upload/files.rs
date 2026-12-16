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
        Scope::Server => &pack.server.as_ref().context("草稿尚未附加服务端整合包")?.loaded.files_root,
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
    #[serde(default)]
    read_only: bool,
}

/// Hold the draft lock across execution and metadata refresh. Only mount the two
/// private source trees. Test directories contain links into shared libraries.
pub fn exec(draft: &mut Draft, request: Exec) -> Result<Value> {
    use bashkit::{Bash, ExecutionLimits, PosixFs, RealFs, RealFsMode};
    use std::{sync::Arc, time::Duration};

    ensure!(!request.command.trim().is_empty(), "缺少命令");
    ensure!(request.read_only || !draft.tests.busy(), "测试进行中，请等测试结束后再修改文件");
    let mut mounts = vec![("/pack", root(draft, Scope::Pack)?)];
    if draft.pack_mut()?.server.is_some() {
        mounts.push(("/server", root(draft, Scope::Server)?));
    }
    let mode = if request.read_only { RealFsMode::ReadOnly } else { RealFsMode::ReadWrite };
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
    for (name, dir) in mounts {
        let backend = runtime.block_on(RealFs::open(dir, mode)).context("打开草稿目录失败")?;
        bash.mount(name, Arc::new(PosixFs::new(backend)))?;
    }
    if !request.read_only {
        draft.tests.mods_changed();
    }
    let result = runtime.block_on(bash.exec(&request.command));
    // Even a failing script may have already written files.
    if !request.read_only {
        let pack = draft.pack_mut()?;
        if let Some(server) = &mut pack.server {
            let loaded = &mut server.loaded;
            (loaded.extras, loaded.contains_mca) = server_pack::collect_extras(&loaded.files_root, &[])?;
        }
        let loaded = &mut pack.loaded;
        let mut detached = Vec::new();
        for extra in &loaded.embedded_extras {
            let path = loaded.source_dir.join(&extra.source_relative);
            if !path.try_exists()? || !crate::digests::hash(&path, crate::digests::Algorithm::Sha1, &Default::default())?.eq_ignore_ascii_case(&extra.sha1) {
                detached.push(extra.content.clone());
            }
        }
        loaded.embedded_extras.retain(|extra| !detached.contains(&extra.content));
        loaded.extras.retain(|entry| !detached.contains(entry));
    }
    let result = result.context("草稿命令执行失败")?;
    Ok(json!({
        "exit_code": result.exit_code,
        "stdout": result.stdout.to_string(),
        "stderr": result.stderr.to_string(),
        "truncated": result.stdout_truncated || result.stderr_truncated
    }))
}
