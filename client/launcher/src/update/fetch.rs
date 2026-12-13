//! `/update2` on the master: the manifest and the downloads. Requests go to the addresses in
//! order, as the old `start.exe` did: the faster entry `server-entry` names first, then the
//! primary address; a connection failure moves on to the next one.
use anyhow::{Context, Result, bail};
use rdi_update_format::Manifest;
use std::path::Path;
use std::io::Write;
use std::time::Duration;

/// A whole launcher over a slow line; the client's 60s request timeout is meant for API calls.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Clone)]
pub struct Server {
    pub http: reqwest::Client,
    /// Without a trailing `/`, tried in order.
    pub bases: Vec<String>,
}

/// What `/latest` answered.
pub enum Latest {
    Release(Manifest),
    /// The master has no release for this platform (an error message, not a failure).
    None(String),
}

impl Server {
    /// The faster entry from `server-entry` (best effort), then the primary address. A local test
    /// master (`RDI_PROTO_SERVER` or any loopback address) is the only address, so tests never
    /// query external services or fall back to production.
    pub async fn discover(http: reqwest::Client, endpoint: &crate::route::Endpoint) -> Self {
        let primary = endpoint.primary.trim_end_matches('/').to_owned();
        let mut bases = vec![];
        if !endpoint.debug && !is_loopback_url(&primary) {
            match backup_base(&http, &primary).await {
                Ok(Some(backup)) if backup != primary => bases.push(backup),
                Ok(_) => {}
                Err(error) => tracing::info!(error = %format!("{error:#}"), "更新不使用加速入口"),
            }
        }
        bases.push(primary);
        Self { http, bases }
    }

    pub async fn latest(&self, platform: &str) -> Result<Latest> {
        let path = format!("/update2/{platform}/latest");
        let mut last = None;
        for base in &self.bases {
            let response = match self.http.get(format!("{base}{path}")).send().await {
                Ok(response) => response,
                Err(error) => {
                    tracing::warn!(base, error = %error.without_url(), "更新检查连接失败");
                    last = Some(anyhow::anyhow!("无法连接服务器"));
                    continue;
                }
            };
            let status = response.status();
            tracing::info!(base, path, status = status.as_u16(), "更新检查");
            // A wrong answer (an old master without /update2, a proxy page) moves on, as a
            // connection failure does.
            let envelope = match response.bytes().await.map_err(anyhow::Error::from).and_then(|bytes| {
                serde_json::from_slice::<serde_json::Value>(&bytes).map_err(anyhow::Error::from)
            }) {
                Ok(envelope) if envelope.get("code").is_some() => envelope,
                _ => {
                    tracing::warn!(base, status = status.as_u16(), "更新检查的回应无法识别");
                    last = Some(anyhow::anyhow!("更新信息格式错误（HTTP {}）", status.as_u16()));
                    continue;
                }
            };
            if envelope["code"].as_i64() != Some(0) {
                return Ok(Latest::None(envelope["msg"].as_str().unwrap_or("没有可用的启动器版本").to_owned()));
            }
            let manifest = serde_json::from_value(envelope["data"].clone()).context("启动器版本清单格式不兼容")?;
            return Ok(Latest::Release(manifest));
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("没有服务器地址")))
    }

    /// Downloads `path` (`/update2/blob/...`) to `dest`, trying each address; `progress` gets the
    /// bytes of this file so far. A wrong size is an error, so a cut connection never passes.
    pub async fn download(&self, path: &str, dest: &Path, size: u64, progress: &mut dyn FnMut(u64)) -> Result<()> {
        let mut last = None;
        for base in &self.bases {
            match self.download_from(base, path, dest, size, progress).await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    tracing::warn!(base, path, error = %format!("{error:#}"), "更新文件下载失败");
                    last = Some(error);
                }
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("没有服务器地址")))
    }

    async fn download_from(&self, base: &str, path: &str, dest: &Path, size: u64, progress: &mut dyn FnMut(u64)) -> Result<()> {
        let mut response = self
            .http
            .get(format!("{base}{path}"))
            .timeout(DOWNLOAD_TIMEOUT)
            .send()
            .await
            .map_err(|error| anyhow::anyhow!("连接失败: {}", error.without_url()))?;
        let status = response.status();
        if !status.is_success() {
            bail!("HTTP {}", status.as_u16());
        }
        // The update thread has its own runtime, so plain file writes block nothing else.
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

/// `RouteState::server_base` for the entry `server-entry` gives this player.
async fn backup_base(http: &reqwest::Client, primary: &str) -> Result<Option<String>> {
    let ip = http.get("http://ip.3322.net/").timeout(Duration::from_secs(5)).send().await?.text().await?;
    let ip = ip.trim();
    let response = http
        .get(format!("{primary}/server-entry"))
        .query(&[("myIp", ip)])
        .timeout(Duration::from_secs(10))
        .send()
        .await?;
    let envelope: serde_json::Value = response.json().await?;
    let Some(data) = envelope.get("data").filter(|d| !d.is_null()) else { return Ok(None) };
    let entry: crate::route::ServerEntry = serde_json::from_value(data.clone())?;
    let mut state = crate::route::RouteState::default();
    state.apply(&entry);
    Ok(state.use_backup_node.then(|| state.server_base(primary)))
}

fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else { return false };
    let Some(host) = parsed.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}
