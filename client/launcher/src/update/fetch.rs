//! All launcher update traffic uses the configured primary, including manifest checks.
use crate::api::server::ServerApi;
use anyhow::{Context, Result, bail};
use rdi_update_format::Manifest;
use std::path::Path;
use std::io::Write;
use std::time::Duration;

/// A whole launcher over a slow line; the client's 60s request timeout is meant for API calls.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone)]
pub struct Server {
    pub api: ServerApi,
}

/// What `/latest` answered.
pub enum Latest {
    Release(Manifest),
    /// The master has no release for this platform (an error message, not a failure).
    None(String),
}

impl Server {
    pub async fn latest(&self, platform: &str) -> Result<Latest> {
        let path = format!("/update2/{platform}/latest");
        let response = self.api.clients.public().get(self.api.file_url(&path)).send().await.map_err(|error| {
            tracing::warn!(error = %error.without_url(), "更新检查连接失败");
            anyhow::anyhow!("无法连接服务器")
        })?;
        let status = response.status();
        tracing::info!(path, status = status.as_u16(), "更新检查");
        let envelope = response.json::<serde_json::Value>().await.ok()
            .filter(|value| value.get("code").is_some())
            .with_context(|| format!("更新信息格式错误（HTTP {}）", status.as_u16()))?;
        if envelope["code"].as_i64() != Some(0) {
            return Ok(Latest::None(envelope["msg"].as_str().unwrap_or("没有可用的启动器版本").to_owned()));
        }
        let manifest = serde_json::from_value(envelope["data"].clone()).context("启动器版本清单格式不兼容")?;
        Ok(Latest::Release(manifest))
    }

    /// The byte count must match so a cut connection never passes.
    pub async fn download(&self, path: &str, dest: &Path, size: u64, progress: &mut dyn FnMut(u64)) -> Result<()> {
        let mut response = self.api.clients.public()
            .get(self.api.file_url(path))
            .timeout(DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|error| anyhow::anyhow!("连接失败: {}", error.without_url()))?;
        let status = response.status();
        if !status.is_success() {
            bail!("HTTP {}", status.as_u16());
        }
        // The dedicated update thread polls this future and performs the file writes.
        let mut file = std::io::BufWriter::new(std::fs::File::create(dest).with_context(|| format!("创建{}失败", dest.display()))?);
        let mut written = 0u64;
        progress(0);
        while let Some(chunk) = response.chunk().await.map_err(|error| anyhow::anyhow!("下载中断: {}", error.without_url()))? {
            written += chunk.len() as u64;
            if written > size {
                bail!("下载的文件比预期大");
            }
            file.write_all(&chunk)?;
            progress(written);
        }
        file.flush()?;
        if written != size {
            bail!("下载不完整: {written}/{size}字节");
        }
        Ok(())
    }
}
