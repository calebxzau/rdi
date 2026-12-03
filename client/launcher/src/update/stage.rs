//! Downloads and decodes every file of a plan into the staging folder. Nothing in the install
//! folder changes here. A patch that fails in any way falls back to the whole file.
use super::fetch::Server;
use super::local::{Install, partial, remove_own, sha1_file};
use super::plan::{Plan, Source, Step, staged_path};
use anyhow::{Context, Result, ensure};
use rdi_update_format::{HashingWriter, decode_blob, decode_patch};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

/// Bytes downloaded so far and the planned total; the total grows when a patch falls back.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub total: u64,
}

pub async fn stage(install: &Install, server: &Server, plan: &Plan, report: &mut dyn FnMut(Progress)) -> Result<()> {
    std::fs::create_dir_all(install.staging()).context("创建更新目录失败")?;
    let mut progress = Progress { done: 0, total: plan.download_bytes() };
    report(progress);
    for step in &plan.steps {
        match &step.source {
            Source::Keep | Source::Staged => {}
            Source::Local { path } => {
                let copied = std::fs::File::open(path)
                    .map_err(anyhow::Error::from)
                    .and_then(|mut from| decode_into(install, step, |out| std::io::copy(&mut from, out)));
                if let Err(error) = copied {
                    tracing::warn!(path = %step.file.path, error = %format!("{error:#}"), "本地文件不可用，改为下载完整文件");
                    progress.total += step.file.zst_size;
                    stage_blob(install, server, step, &mut progress, report).await?;
                }
            }
            Source::Patch { base, from, size } => {
                match stage_patch(install, server, step, base, from, *size, &mut progress, report).await {
                    Ok(()) => {}
                    Err(error) => {
                        tracing::warn!(path = %step.file.path, error = %format!("{error:#}"), "补丁不可用，改为下载完整文件");
                        progress.total += step.file.zst_size;
                        stage_blob(install, server, step, &mut progress, report).await?;
                    }
                }
            }
            Source::Blob { .. } => stage_blob(install, server, step, &mut progress, report).await?,
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn stage_patch(
    install: &Install,
    server: &Server,
    step: &Step,
    base: &Path,
    from: &str,
    size: u64,
    progress: &mut Progress,
    report: &mut dyn FnMut(Progress),
) -> Result<()> {
    let download = install.staging().join(format!("{from}-{}.zst", step.file.sha1));
    let result = async {
        fetch(server, &format!("/update2/patch/{from}-{}", step.file.sha1), &download, size, progress, report).await?;
        let base_bytes = std::fs::read(base).with_context(|| format!("读取补丁基准{}失败", base.display()))?;
        ensure!(rdi_update_format::sha1_hex(&base_bytes) == from, "补丁基准已改变");
        decode_into(install, step, |out| decode_patch(&base_bytes, File::open(&download)?, out))
    }
    .await;
    remove_own(&download);
    result
}

async fn stage_blob(install: &Install, server: &Server, step: &Step, progress: &mut Progress, report: &mut dyn FnMut(Progress)) -> Result<()> {
    let download = install.staging().join(format!("{}.zst", step.file.sha1));
    let result = async {
        fetch(server, &format!("/update2/blob/{}", step.file.sha1), &download, step.file.zst_size, progress, report).await?;
        decode_into(install, step, |out| decode_blob(File::open(&download)?, out))
    }
    .await;
    remove_own(&download);
    result.with_context(|| format!("下载{}失败", step.file.path))
}

async fn fetch(server: &Server, path: &str, dest: &Path, size: u64, progress: &mut Progress, report: &mut dyn FnMut(Progress)) -> Result<()> {
    let (before, total) = (progress.done, progress.total);
    let result = server
        .download(path, dest, size, &mut |written| {
            report(Progress { done: before + written, total });
        })
        .await;
    progress.done = before + if result.is_ok() { size } else { 0 };
    report(*progress);
    result
}

/// Decodes into `<staged>.partial`, checks size and sha1, then renames to the staged name.
fn decode_into(install: &Install, step: &Step, decode: impl FnOnce(&mut HashingWriter<BufWriter<File>>) -> std::io::Result<u64>) -> Result<()> {
    let staged = staged_path(install, &step.file);
    let temp = partial(&staged);
    let result = (|| -> Result<PathBuf> {
        let mut out = HashingWriter::new(BufWriter::new(File::create(&temp)?));
        decode(&mut out).context("解压失败")?;
        let (writer, sha1, written) = out.finish();
        writer.into_inner().map_err(|error| error.into_error())?.sync_all()?;
        ensure!(written == step.file.size && sha1 == step.file.sha1, "解出的文件与版本清单不符");
        std::fs::rename(&temp, &staged)?;
        Ok(staged.clone())
    })();
    if result.is_err() {
        remove_own(&temp);
    }
    result.map(drop)
}

/// The staged file of `step`, checked again before it is moved into place.
pub fn verified_staged(install: &Install, step: &Step) -> Result<PathBuf> {
    let staged = staged_path(install, &step.file);
    ensure!(sha1_file(&staged)?.as_deref() == Some(step.file.sha1.as_str()), "{}的更新文件缺失或损坏", step.file.path);
    Ok(staged)
}
