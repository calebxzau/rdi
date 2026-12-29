//! Plan unique archive objects and verify each response before admitting any of its files.
use super::{Deps, manifest::FileEntry};
use crate::{
    content_store,
    digests::{Algorithm, Digest},
    download::cancellable,
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
use sha1::{Digest as _, Sha1};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
};

const MIB: u64 = 1024 * 1024;
pub const LARGE: u64 = MIB / 4;
const MAX_BATCH: u64 = 16 * MIB;

#[derive(Default)]
pub(super) struct Transfers<'a> {
    pub blobs: Vec<&'a FileEntry>,
    pub batches: Vec<Vec<&'a FileEntry>>,
    pub full: bool,
    pub estimate: u64,
}

fn compressed(path: &str) -> bool {
    matches!(
        path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase().as_str(),
        "jar" | "zip" | "png" | "jpg" | "jpeg" | "webp" | "avif" | "ogg" | "mp3" | "flac" | "mp4" | "gz" | "7z" | "zst" | "bz2" | "xz"
    )
}

pub(super) fn plan<'a>(unique: impl Iterator<Item = &'a FileEntry>, archive_size: u64) -> Transfers<'a> {
    let mut result = Transfers::default();
    let mut batch = Vec::new();
    let mut bytes = 0;
    let mut estimate = 0;
    for file in unique {
        let binary = compressed(&file.path);
        estimate += file.size * if binary { 100 } else { 45 };
        if file.size > MAX_BATCH || (binary && file.size >= LARGE) {
            result.blobs.push(file);
        } else if file.size > 8 * MIB {
            result.batches.push(vec![file]);
        } else {
            if bytes + file.size > 8 * MIB || batch.len() == 2000 {
                result.batches.push(std::mem::take(&mut batch));
                bytes = 0;
            }
            bytes += file.size;
            batch.push(file);
        }
    }
    if !batch.is_empty() {
        result.batches.push(batch);
    }
    estimate += (result.blobs.len() + result.batches.len()) as u64 * 2048 * 100;
    result.estimate = estimate / 100;
    result.full = archive_size > 0 && estimate >= archive_size.saturating_mul(90);
    result
}

pub(super) fn fetch(deps: &Deps, base: &str, batch: &[&FileEntry], tmp: &Path, cancel: &Cancellation) -> Result<()> {
    let url = deps.server.file_url(&format!("{base}/delta"));
    let hashes: Vec<_> = batch.iter().map(|f| &f.sha1).collect();
    let data = deps.runtime.block_on(cancellable(cancel, async {
        let mut response = deps
            .server
            .clients.api()
            .post(&url)
            .timeout(std::time::Duration::from_secs(600))
            .headers(deps.server.current_auth_headers(&url).await?)
            .json(&serde_json::json!({"sha1s":hashes}))
            .send()
            .await?;
        if response
            .headers()
            .get("X-RDI-Error-Code")
            .is_some_and(|v| v == "DOWNLOAD_QUOTA_EXCEEDED")
        {
            anyhow::bail!("下载额度不足，请稍后再试");
        }
        ensure!(response.status() == 200, "整合包增量下载失败 ({})", response.status());
        let length = response.content_length().context("缺少增量包大小")?;
        ensure!(length <= 20 * MIB, "增量包过大");
        let mut data = Vec::with_capacity(length as usize);
        while let Some(chunk) = response.chunk().await? {
            ensure!(data.len() + chunk.len() <= length as usize, "增量包大小不符");
            data.extend_from_slice(&chunk);
        }
        ensure!(data.len() == length as usize, "增量包下载中断");
        Ok(data)
    }))?;
    verify(&data, batch, tmp, cancel)?;
    for file in batch {
        let digest = Digest::new(Algorithm::Sha1, &file.sha1)?;
        content_store::adopt(&deps.store.root, &tmp.join(&file.sha1), &[digest])?;
    }
    Ok(())
}

pub(super) fn verify(data: &[u8], batch: &[&FileEntry], tmp: &Path, cancel: &Cancellation) -> Result<()> {
    let mut expected: BTreeMap<_, _> = batch.iter().map(|f| (f.sha1.as_str(), f.size)).collect();
    ensure!(
        expected.len() == batch.len() && !batch.is_empty() && batch.len() <= 2000 && expected.values().sum::<u64>() <= MAX_BATCH,
        "增量请求无效"
    );
    let mut decoder = zstd::stream::read::Decoder::new(data)?;
    decoder.window_log_max(25)?;
    let mut tar = tar::Archive::new(decoder);
    let mut buffer = [0u8; 65536];
    // Raw iteration forbids PAX and GNU metadata from overriding names, sizes or file types.
    for entry in tar.entries()?.raw(true) {
        cancel.check()?;
        let mut entry = entry?;
        ensure!(entry.header().entry_type().is_file(), "增量包包含非普通文件");
        let name = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        ensure!(
            name.len() == 40 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "增量文件名无效"
        );
        let size = expected.remove(name.as_str()).context("增量包包含重复或未请求文件")?;
        ensure!(entry.size() == size, "增量文件长度不符");
        let mut output = fs::File::create_new(tmp.join(&name))?;
        let mut hash = Sha1::new();
        let mut written = 0;
        loop {
            cancel.check()?;
            let n = entry.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            output.write_all(&buffer[..n])?;
            hash.update(&buffer[..n]);
            written += n as u64;
        }
        ensure!(written == size && format!("{:x}", hash.finalize()) == name, "增量文件校验失败");
    }
    let mut padding = Vec::new();
    tar.into_inner().take(65537).read_to_end(&mut padding)?;
    ensure!(
        (512..=65536).contains(&padding.len()) && padding.iter().all(|&b| b == 0),
        "增量包结尾无效"
    );
    ensure!(expected.is_empty(), "增量包缺少文件");
    Ok(())
}
