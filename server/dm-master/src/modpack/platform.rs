use super::repository::PlatformItem;
use anyhow::{Context, Result, bail, ensure};
use rdi_modpack::Platform;
use reqwest::{Client, RequestBuilder, Response, Url, header, redirect};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime};
use tokio::{sync::Semaphore, task::JoinSet};

const MAX_CONCURRENT: usize = 4;
const MAX_METADATA: usize = 4 * 1024 * 1024;
static REQUESTS: Semaphore = Semaphore::const_new(MAX_CONCURRENT);

/// Only official metadata and public release assets are accepted. Platform files never enter CAS.
pub async fn verify(items: &[PlatformItem]) -> Result<()> {
    for item in items {
        validate(item)?;
    }
    let client = Client::builder()
        .user_agent("rdi5-dm-master/0.1")
        .https_only(true)
        .redirect(redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut tasks = JoinSet::new();
    for item in items {
        if tasks.len() == MAX_CONCURRENT {
            let outcome = tasks.join_next().await.context("平台校验任务缺失")?;
            outcome??;
        }
        let client = client.clone();
        let item = item.clone();
        tasks.spawn(async move {
            let _permit = REQUESTS.acquire().await?;
            verify_item(&client, &item).await.with_context(|| {
                format!(
                    "{}项目{}文件{}校验失败",
                    item.platform, item.project_id, item.file_id
                )
            })
        });
    }
    while let Some(outcome) = tasks.join_next().await {
        outcome??;
    }
    Ok(())
}

fn numeric_id(id: &str) -> bool {
    id.parse::<u32>()
        .is_ok_and(|n| n > 0 && n.to_string() == id)
}

fn github_identity(item: &PlatformItem) -> Result<(&str, &str, &str, &str)> {
    let (owner, repo) = item
        .project_id
        .split_once('/')
        .context("GitHub项目标识无效")?;
    let (tag, name) = item.file_id.split_once('/').context("GitHub文件标识无效")?;
    for part in [owner, repo, tag, name] {
        ensure!(
            !matches!(part, "" | "." | "..")
                && part.len() <= 255
                && !part.contains(['/', '\\', '?', '#', '%'])
                && !part.contains(char::is_whitespace)
                && !part.contains(char::is_control),
            "GitHub标识无效"
        );
    }
    ensure!(
        [owner, repo].iter().all(|part| part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))),
        "GitHub项目标识无效"
    );
    Ok((owner, repo, tag, name))
}

fn validate(item: &PlatformItem) -> Result<()> {
    ensure!(item.file_size >= 0, "文件大小无效");
    let lower_hex = |length| {
        item.hash.len() == length
            && item
                .hash
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    };
    match item.platform.as_str() {
        "curseforge" => ensure!(
            numeric_id(&item.project_id)
                && numeric_id(&item.file_id)
                && item
                    .hash
                    .parse::<u32>()
                    .is_ok_and(|n| n.to_string() == item.hash),
            "CurseForge标识或指纹无效"
        ),
        "modrinth" => ensure!(
            [&item.project_id, &item.file_id]
                .iter()
                .all(|id| !id.is_empty()
                    && id.len() <= 64
                    && id.bytes().all(|c| c.is_ascii_alphanumeric()))
                && lower_hex(40),
            "Modrinth标识或SHA-1无效"
        ),
        "github" => {
            github_identity(item)?;
            ensure!(lower_hex(64), "GitHub SHA-256无效");
        }
        _ => bail!("未知平台"),
    }
    Ok(())
}

fn official_url(url: &str, platform: Platform) -> Result<Url> {
    let url = Url::parse(url).context("下载地址无效")?;
    let host = url.host_str().context("下载地址缺少主机名")?;
    let allowed = platform.allows_download_host(host)
        || (platform == Platform::GitHub
            && matches!(
                host,
                "release-assets.githubusercontent.com" | "objects.githubusercontent.com"
            ));
    ensure!(
        allowed
            && url.scheme() == "https"
            && url.port_or_known_default() == Some(443)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "非官方资源地址"
    );
    Ok(url)
}

fn retry_after(value: &header::HeaderValue) -> Option<Duration> {
    let value = value.to_str().ok()?.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    httpdate::parse_http_date(value)
        .ok()?
        .duration_since(SystemTime::now())
        .ok()
}

fn transient(error: &reqwest::Error) -> bool {
    if let Some(status) = error.status() {
        return matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504);
    }
    // Response::chunk reports an interrupted stream as a decode error. JSON
    // parsing uses serde_json separately and never enters this retry path.
    error.is_timeout()
        || error.is_connect()
        || error.is_request()
        || error.is_body()
        || error.is_decode()
}

/// Replay a single GET, including its body, under the existing publication deadline.
async fn get_with_retry<T, F: Future<Output = Result<T>> + Send>(
    request: RequestBuilder,
    read: impl Fn(Response) -> F,
) -> Result<T> {
    let mut backoff = [1, 2].into_iter();
    loop {
        let mut hint = None;
        let response = request
            .try_clone()
            .context("无法重建平台请求")?
            .send()
            .await
            .and_then(|response| {
                hint = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(retry_after);
                response.error_for_status()
            });
        let result = match response {
            Ok(response) => read(response).await,
            Err(error) => Err(error.without_url().into()),
        };
        let Err(ref err) = result else { return result };
        if !err.downcast_ref::<reqwest::Error>().is_some_and(transient) {
            return result;
        }
        let Some(seconds) = backoff.next() else {
            return result;
        };
        let delay = Duration::from_secs(seconds).max(hint.unwrap_or_default());
        // Do not hammer a rate-limited service or stall the publication queue.
        if delay > Duration::from_secs(60) {
            return result;
        }
        tokio::time::sleep(delay).await;
    }
}

async fn metadata<T: serde::de::DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let request = request.header(header::ACCEPT, "application/json");
    let bytes = get_with_retry(request, read_metadata).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn read_metadata(mut response: Response) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "平台访问失败 HTTP {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= MAX_METADATA, "平台元数据过大");
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn verify_item(client: &Client, item: &PlatformItem) -> Result<()> {
    match item.platform.as_str() {
        "curseforge" => {
            let mut key = header::HeaderValue::from_str(
                &std::env::var("RDI_CURSEFORGE_API_KEY").context("缺少服务端CurseForge API密钥")?,
            )?;
            key.set_sensitive(true);
            let url = format!(
                "https://api.curseforge.com/v1/mods/{}/files/{}",
                item.project_id, item.file_id
            );
            let response: CurseForgeResponse =
                metadata(client.get(url).header("x-api-key", key)).await?;
            response.check(item)
        }
        "modrinth" => {
            let url = format!("https://api.modrinth.com/v2/version/{}", item.file_id);
            let response: ModrinthVersion = metadata(client.get(url)).await?;
            response.check(item)
        }
        "github" => {
            let (owner, repo, tag, name) = github_identity(item)?;
            let mut url = Url::parse("https://api.github.com/repos/")?;
            url.path_segments_mut()
                .map_err(|_| anyhow::anyhow!("GitHub地址无效"))?
                .pop_if_empty()
                .extend([owner, repo, "releases", "tags", tag]);
            let response: GitHubRelease = metadata(client.get(url)).await?;
            if let Some(download) = response.checked_download(item, tag, name)? {
                check_asset(client, download, item).await?;
            }
            Ok(())
        }
        _ => bail!("未知平台"),
    }
}

#[derive(Deserialize)]
struct CurseForgeResponse {
    data: CurseForgeFile,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CurseForgeFile {
    id: u32,
    mod_id: u32,
    file_length: i64,
    file_fingerprint: u32,
    file_name: Option<String>,
    download_url: Option<String>,
    is_available: bool,
}

impl CurseForgeResponse {
    fn check(&self, item: &PlatformItem) -> Result<()> {
        let file = &self.data;
        ensure!(
            file.is_available
                && file.id.to_string() == item.file_id
                && file.mod_id.to_string() == item.project_id
                && file.file_length == item.file_size
                && file.file_fingerprint.to_string() == item.hash,
            "CurseForge文件身份、大小或指纹不符"
        );
        let url = rdi_modpack::curseforge_download_url(
            file.id,
            file.file_name.as_deref(),
            file.download_url.as_deref(),
        )?;
        official_url(&url, Platform::CurseForge)?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct ModrinthVersion {
    id: String,
    project_id: String,
    files: Vec<ModrinthFile>,
}

#[derive(Deserialize)]
struct ModrinthFile {
    hashes: ModrinthHashes,
    size: i64,
    url: String,
}

#[derive(Deserialize)]
struct ModrinthHashes {
    sha1: String,
}

impl ModrinthVersion {
    fn check(&self, item: &PlatformItem) -> Result<()> {
        ensure!(
            self.id == item.file_id && self.project_id == item.project_id,
            "Modrinth项目或版本不符"
        );
        let file = self
            .files
            .iter()
            .find(|f| f.hashes.sha1 == item.hash && f.size == item.file_size)
            .context("Modrinth文件大小或SHA-1不符")?;
        official_url(&file.url, Platform::Modrinth)?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    size: i64,
    state: String,
    digest: Option<String>,
    browser_download_url: String,
}

impl GitHubRelease {
    fn checked_download(&self, item: &PlatformItem, tag: &str, name: &str) -> Result<Option<Url>> {
        ensure!(!self.draft && self.tag_name == tag, "GitHub版本不符");
        let file = self
            .assets
            .iter()
            .find(|asset| asset.name == name)
            .context("GitHub发布文件缺失")?;
        ensure!(
            file.state == "uploaded" && file.size == item.file_size,
            "GitHub文件状态或大小不符"
        );
        let url = official_url(&file.browser_download_url, Platform::GitHub)?;
        let expected = Url::parse(&format!(
            "https://github.com/{}/releases/download/{}",
            item.project_id, item.file_id
        ))?;
        ensure!(url == expected, "GitHub文件地址不符");
        if let Some(digest) = &file.digest {
            ensure!(
                digest.strip_prefix("sha256:") == Some(item.hash.as_str()),
                "GitHub SHA-256不符"
            );
            return Ok(None);
        }
        Ok(Some(url))
    }
}

async fn check_asset(client: &Client, mut url: Url, item: &PlatformItem) -> Result<()> {
    for _ in 0..3 {
        let next =
            get_with_retry(client.get(url), move |response| read_asset(response, item)).await?;
        let Some(next) = next else { return Ok(()) };
        url = next;
    }
    bail!("GitHub重定向次数过多")
}

async fn read_asset(mut response: Response, item: &PlatformItem) -> Result<Option<Url>> {
    if response.status().is_redirection() {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .context("GitHub重定向缺少地址")?
            .to_str()?;
        let url = official_url(location, Platform::GitHub)?;
        ensure!(url.host_str() != Some("github.com"), "GitHub重定向目标无效");
        return Ok(Some(url));
    }
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "GitHub文件下载失败"
    );
    let mut size = 0i64;
    let mut hash = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        size += chunk.len() as i64;
        ensure!(size <= item.file_size, "GitHub文件超出声明大小");
        hash.update(chunk);
    }
    ensure!(
        size == item.file_size && hex::encode(hash.finalize()) == item.hash,
        "GitHub文件大小或SHA-256不符"
    );
    Ok(None)
}

#[cfg(test)]
mod tests;
