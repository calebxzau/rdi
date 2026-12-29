use super::models::{CatalogError, Platform};
use anyhow::Result;
use reqwest::{Client, Method, header::HeaderMap};
use serde_json::Value;
use std::{
    future::Future,
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
pub type TransportFuture<'a> = Pin<Box<dyn Future<Output = Result<Value>> + Send + 'a>>;
pub trait Transport: Send + Sync {
    fn request<'a>(
        &'a self,
        platform: Platform,
        method: Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a>;
    /// The official API alone, Kotlin `ignoreMirror`: the upload asks it again for the ids a
    /// mirror answer left out. Transports without a mirror answer as `request`.
    fn request_official<'a>(
        &'a self,
        platform: Platform,
        method: Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        self.request(platform, method, path, query, body)
    }
}

fn curseforge_header() -> Result<reqwest::header::HeaderValue> {
    let mut key = reqwest::header::HeaderValue::from_bytes(rdi_modpack::curseforge_api_key())?;
    key.set_sensitive(true);
    Ok(key)
}

pub(crate) fn curseforge_api(url: &reqwest::Url) -> bool {
    url.scheme() == "https" && url.port_or_known_default() == Some(443)
        && match url.host_str() {
            Some("api.curseforge.com") => url.path().starts_with("/v1/"),
            Some("mod.mcimirror.top") => url.path().starts_with("/curseforge/v1/"),
            _ => false,
        }
}

/// UI catalogs outlive settings changes. A single install can keep its original pool.
#[derive(Clone)]
pub enum PublicHttp {
    Shared(crate::http::Clients),
    Fixed(Client),
}
impl From<Client> for PublicHttp {
    fn from(client: Client) -> Self {
        Self::Fixed(client)
    }
}
impl PublicHttp {
    fn client(&self) -> Client {
        match self {
            Self::Shared(clients) => clients.public(),
            Self::Fixed(client) => client.clone(),
        }
    }
}

pub struct HttpTransport {
    /// Only read-only search may parse imperfect file lists from the official API.
    pub(crate) read_only_search: bool,
    pub http: PublicHttp,
    pub official: [String; 2],
    pub mirror: String,
    pub prefer_mirror: bool,
    pub preference_file: Option<std::path::PathBuf>,
    /// How long the mirror has alone before the official API is asked too.
    pub hedge_delay: Duration,
    /// The mirror's own limit, longer than the shared client's 60s: it answers large batches
    /// slowly (about 0.27s per id), and players who cannot reach the official APIs depend on it.
    pub mirror_timeout: Duration,
}
impl HttpTransport {
    pub fn new(http: impl Into<PublicHttp>, prefer_mirror: bool) -> Self {
        Self {
            read_only_search: false,
            http: http.into(),
            official: [
                "https://api.curseforge.com/v1".into(),
                "https://api.modrinth.com/v2".into(),
            ],
            mirror: "https://mod.mcimirror.top".into(),
            prefer_mirror,
            preference_file: None,
            hedge_delay: Duration::from_secs(3),
            mirror_timeout: Duration::from_secs(180),
        }
    }
    #[allow(clippy::too_many_arguments)]
    async fn call(
        &self,
        p: Platform,
        base: &str,
        method: Method,
        path: &str,
        query: &[(String, String)],
        body: &Option<Value>,
        timeout: Option<Duration>,
    ) -> Result<(u16, Option<u64>, Value)> {
        let mut r = self
            .http.client()
            .request(
                method,
                format!(
                    "{}/{}",
                    base.trim_end_matches('/'),
                    path.trim_start_matches('/')
                ),
            )
            .query(query)
            .header("Accept", "application/json");
        if let Some(timeout) = timeout {
            r = r.timeout(timeout);
        }
        if p == Platform::CurseForge {
            r = r.header("x-api-key", curseforge_header()?);
        } else {
            r = r.header("User-Agent", "rdi5-mod-catalog");
        }
        if let Some(body) = body {
            r = r.json(body);
        }
        let response = r.send().await.map_err(|e| {
            if self.read_only_search && e.is_timeout() { CatalogError::Timeout } else { CatalogError::Network(p) }
        })?;
        let status = response.status().as_u16();
        let retry = response
            .headers()
            .get("retry-after")
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v.saturating_mul(1000));
        let json = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
            });
        if !(200..300).contains(&status) {
            return Ok((status, retry, Value::Null));
        }
        if !json {
            return Err(CatalogError::InvalidResponse(p).into());
        }
        Ok((
            status,
            retry,
            response
                .json()
                .await
                .map_err(|_| CatalogError::InvalidResponse(p))?,
        ))
    }
    pub fn download_headers(&self, p: Platform, url: &str) -> Result<HeaderMap> {
        let mut headers = HeaderMap::new();
        // Public files can redirect to a CDN. reqwest forwards custom headers across origins.
        if p == Platform::CurseForge && curseforge_api(&reqwest::Url::parse(url)?) {
            headers.insert("x-api-key", curseforge_header()?);
        }
        Ok(headers)
    }
}
impl HttpTransport {
    fn uses_mirror(&self) -> bool {
        self.preference_file
            .as_ref()
            .map(|p| prefer_mirror(p))
            .unwrap_or(self.prefer_mirror)
    }
    /// A valid mirror answer, or `None` after logging why it is not usable.
    async fn ask_mirror(
        &self,
        p: Platform,
        method: &Method,
        path: &str,
        query: &[(String, String)],
        body: &Option<Value>,
    ) -> Option<Value> {
        let base = format!(
            "{}/{}",
            self.mirror,
            if p == Platform::CurseForge {
                "curseforge/v1"
            } else {
                "modrinth/v2"
            }
        );
        match self
            .call(p, &base, method.clone(), path, query, body, Some(self.mirror_timeout))
            .await
        {
            Ok((200..=299, _, v)) if valid_shape(p, path, &v) => Some(v),
            Ok(_) => {
                tracing::warn!(platform=?p,"Mod镜像响应无效，使用源站");
                None
            }
            Err(error) => {
                tracing::warn!(%error,"Mod镜像不可用，使用源站");
                None
            }
        }
    }
    async fn ask_official(
        &self,
        p: Platform,
        method: &Method,
        path: &str,
        query: &[(String, String)],
        body: &Option<Value>,
    ) -> Result<Value> {
        let base = &self.official[if p == Platform::CurseForge { 0 } else { 1 }];
        for attempt in 0..2 {
            let response = self
                .call(p, base, method.clone(), path, query, body, None)
                .await;
            match response {
                Ok((200..=299, _, v)) if valid_shape(p, path, &v)
                    || (self.read_only_search && file_list_envelope(p, path, &v)) => return Ok(v),
                Ok((401 | 403, _, _)) => return Err(CatalogError::Unauthorized(p).into()),
                Ok((404, _, _)) if self.read_only_search => return Err(CatalogError::NotFound(p).into()),
                Ok((429, retry, _)) => return Err(CatalogError::RateLimited(p, retry).into()),
                Ok((502..=504, _, _)) if attempt == 0 => {}
                Err(ref e)
                    if attempt == 0
                        && e.downcast_ref::<CatalogError>()
                            .is_some_and(|e| matches!(e, CatalogError::Network(_) | CatalogError::Timeout)) => {}
                Err(e) => return Err(e),
                _ => return Err(CatalogError::InvalidResponse(p).into()),
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(CatalogError::Network(p).into())
    }
}
impl Transport for HttpTransport {
    /// With the mirror preferred, the mirror goes first and the official API joins after
    /// `hedge_delay`; the first valid answer wins. A failed mirror starts the official request at
    /// once, and a failed official request waits for the mirror.
    fn request<'a>(
        &'a self,
        p: Platform,
        method: Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        Box::pin(async move {
            if !self.uses_mirror() {
                return self.ask_official(p, &method, path, &query, &body).await;
            }
            let official_started = AtomicBool::new(false);
            let mirror = self.ask_mirror(p, &method, path, &query, &body);
            let official = async {
                tokio::time::sleep(self.hedge_delay).await;
                official_started.store(true, Ordering::Relaxed);
                self.ask_official(p, &method, path, &query, &body).await
            };
            tokio::pin!(mirror, official);
            tokio::select! {
                answer = &mut mirror => match answer {
                    Some(v) => Ok(v),
                    // Still in its hedge delay: start now instead of waiting it out.
                    None if !official_started.load(Ordering::Relaxed) => {
                        self.ask_official(p, &method, path, &query, &body).await
                    }
                    None => official.await,
                },
                answer = &mut official => match answer {
                    Ok(v) => {
                        tracing::info!(platform=?p, "Mod镜像较慢，使用源站结果");
                        Ok(v)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "Mod源站不可用，等待镜像");
                        mirror.await.ok_or(error)
                    }
                },
            }
        })
    }
    fn request_official<'a>(
        &'a self,
        p: Platform,
        method: Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        self.official_only(p, method, path, query, body)
    }
}
impl HttpTransport {
    fn official_only<'a>(
        &'a self,
        p: Platform,
        method: Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        Box::pin(async move { self.ask_official(p, &method, path, &query, &body).await })
    }
}
pub fn prefer_mirror(path: &std::path::Path) -> bool {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let text = text
                .lines()
                .filter(|line| {
                    !line
                        .split_once('=')
                        .is_some_and(|(_, v)| v.trim() == "null")
                })
                .collect::<Vec<_>>()
                .join("\n");
            match toml::from_str::<toml::Value>(&text) {
                Ok(v) => v
                    .get("preferModMirror")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(true),
                Err(_) => {
                    tracing::warn!("config.toml格式无效，使用默认Mod镜像设置");
                    true
                }
            }
        }
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(%error,"读取Mod镜像设置失败");
            }
            true
        }
    }
}

fn file_list_envelope(platform: Platform, path: &str, value: &Value) -> bool {
    match platform {
        Platform::CurseForge => path.starts_with("mods/") && path.ends_with("/files") && value["data"].is_array(),
        Platform::Modrinth => path.starts_with("project/") && path.ends_with("/version") && value.is_array(),
    }
}

fn valid_shape(platform: Platform, path: &str, value: &Value) -> bool {
    fn project(v: &Value, cf: bool) -> bool {
        v.is_object()
            && !v["id"].is_null()
            && v["slug"].is_string()
            && v[if cf { "name" } else { "title" }].is_string()
    }
    fn file(v: &Value, cf: bool) -> bool {
        v.is_object()
            && !v["id"].is_null()
            && !v[if cf { "modId" } else { "project_id" }].is_null()
            && if cf {
                v["fileName"].is_string() && v["hashes"].is_array()
            } else {
                v["files"].is_array() && v["version_type"].is_string()
            }
    }
    if platform == Platform::CurseForge {
        let data = &value["data"];
        if path == "mods" || path == "mods/search" {
            return data
                .as_array()
                .is_some_and(|a| a.iter().all(|v| project(v, true)));
        }
        if path == "mods/files" || path.ends_with("/files") {
            return data
                .as_array()
                .is_some_and(|a| a.iter().all(|v| file(v, true)));
        }
        if path.starts_with("fingerprints/") {
            return data["exactMatches"].is_array();
        }
        if path.ends_with("/description") || path.ends_with("/changelog") {
            return data.is_string();
        }
        return project(data, true);
    }
    if path == "projects" {
        value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| project(v, false)))
    } else if path.starts_with("project/") && path.ends_with("/members") {
        value.as_array().is_some_and(|members| members.iter().all(|m| {
            m["user"]["username"].is_string() || m["user"]["name"].is_string()
        }))
    } else if path == "versions" || path.ends_with("/version") {
        value
            .as_array()
            .is_some_and(|a| a.iter().all(|v| file(v, false)))
    } else if path == "search" {
        value["hits"].is_array() && value["total_hits"].is_number()
    } else if path == "version_files" {
        value
            .as_object()
            .is_some_and(|a| a.values().all(|v| file(v, false)))
    } else if path.starts_with("version/") {
        file(value, false)
    } else {
        project(value, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn curseforge_key_is_valid_and_redacted() -> Result<()> {
        let header = super::curseforge_header()?;
        assert!(!header.is_empty() && header.is_sensitive());
        Ok(())
    }

    #[test]
    fn public_download_redirects_start_without_a_curseforge_key() -> Result<()> {
        let http = HttpTransport::new(reqwest::Client::new(), false);
        for host in ["edge.forgecdn.net", "mediafilez.forgecdn.net", "mod.mcimirror.top"] {
            let url = format!("https://{host}/files/5773/96/mod.jar");
            assert!(http.download_headers(Platform::CurseForge, &url)?.is_empty());
        }
        for url in ["https://api.curseforge.com/v1/mods", "https://mod.mcimirror.top/curseforge/v1/mods"] {
            assert!(http.download_headers(Platform::CurseForge, url)?["x-api-key"].is_sensitive());
        }
        Ok(())
    }

    /// Answers every request with `status` and a one-project list whose id is `id`, after `delay`.
    async fn server(id: &'static str, status: u16, delay: Duration) -> (String, Arc<AtomicUsize>) {
        serve_body(format!(r#"[{{"id":"{id}","slug":"{id}","title":"{id}"}}]"#), status, delay).await
    }

    async fn serve_body(body: String, status: u16, delay: Duration) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                counter.fetch_add(1, Ordering::SeqCst);
                let body = body.clone();
                tokio::spawn(async move {
                    let mut bytes = [0u8; 4096];
                    let _ = stream.read(&mut bytes).await;
                    tokio::time::sleep(delay).await;
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body.as_bytes()).await;
                });
            }
        });
        (format!("http://{address}"), hits)
    }

    fn transport(mirror: String, official: String, hedge: Duration) -> HttpTransport {
        let http = Client::builder().no_proxy().build().unwrap();
        let mut t = HttpTransport::new(http, true);
        t.mirror = mirror;
        t.official[1] = official;
        t.hedge_delay = hedge;
        t
    }

    #[tokio::test]
    async fn lookup_accepts_member_lists_and_distinguishes_project_404() {
        let members = serde_json::json!([{"user":{"username":"Ada"}}]);
        let (official, _) = serve_body(members.to_string(), 200, Duration::ZERO).await;
        let mut t = transport(String::new(), official, Duration::ZERO);
        t.prefer_mirror = false;
        t.read_only_search = true;
        let mr = Platform::Modrinth;
        let path = "project/Ab12/members";
        assert_eq!(t.request(mr, Method::GET, path, vec![], None).await.unwrap(), members);
        assert!(!valid_shape(mr, path, &serde_json::json!([{"id":"not-a-member"}])));
        t.official[1] = serve_body("{}".into(), 404, Duration::ZERO).await.0;
        let err = t.request(mr, Method::GET, "project/unknown", vec![], None).await.unwrap_err();
        assert!(matches!(err.downcast_ref::<CatalogError>(), Some(CatalogError::NotFound(Platform::Modrinth))));
    }

    #[tokio::test]
    async fn only_search_accepts_a_mixed_file_list_after_mirror_fallback() {
        let row = serde_json::json!({"id":"v1","project_id":"Ab12","files":[],"version_type":"release"});
        let mixed = serde_json::json!([row,null]);
        let (mirror, _) = serve_body("[null]".into(), 200, Duration::ZERO).await;
        let (official, hits) = serve_body(mixed.to_string(), 200, Duration::ZERO).await;
        let mut t = transport(mirror, official, Duration::from_secs(3));
        let path = "project/Ab12/version";
        assert!(t.request(Platform::Modrinth, Method::GET, path, vec![], None).await.is_err());
        t.read_only_search = true;
        assert_eq!(t.request(Platform::Modrinth, Method::GET, path, vec![], None).await.unwrap(), mixed);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    async fn ask(t: &HttpTransport) -> Result<String> {
        let v = t.request(Platform::Modrinth, Method::GET, "projects", vec![], None).await?;
        Ok(v[0]["id"].as_str().unwrap().to_owned())
    }

    #[tokio::test]
    async fn fast_mirror_wins_and_official_is_never_asked() {
        let (mirror, _) = server("mirror", 200, Duration::ZERO).await;
        let (official, official_hits) = server("official", 200, Duration::ZERO).await;
        let t = transport(mirror, official, Duration::from_millis(500));
        assert_eq!(ask(&t).await.unwrap(), "mirror");
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(official_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn slow_mirror_loses_to_official_after_the_hedge_delay() {
        let (mirror, _) = server("mirror", 200, Duration::from_secs(5)).await;
        let (official, _) = server("official", 200, Duration::ZERO).await;
        let t = transport(mirror, official, Duration::from_millis(100));
        let start = Instant::now();
        assert_eq!(ask(&t).await.unwrap(), "official");
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn failed_mirror_starts_official_without_waiting_for_the_hedge() {
        // A closed port may silently drop connections and outlast the hedge delay.
        let (mirror, mirror_hits) = server("mirror", 503, Duration::ZERO).await;
        let (official, _) = server("official", 200, Duration::ZERO).await;
        let t = transport(mirror, official, Duration::from_secs(30));
        let start = Instant::now();
        assert_eq!(ask(&t).await.unwrap(), "official");
        assert_eq!(mirror_hits.load(Ordering::SeqCst), 1);
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn failed_official_waits_for_a_slow_mirror() {
        let (mirror, _) = server("mirror", 200, Duration::from_millis(800)).await;
        let (official, _) = server("official", 403, Duration::ZERO).await;
        let t = transport(mirror, official, Duration::ZERO);
        assert_eq!(ask(&t).await.unwrap(), "mirror");
    }

    #[tokio::test]
    async fn mirror_may_outlast_the_shared_client_timeout() {
        let (mirror, _) = server("mirror", 200, Duration::from_millis(600)).await;
        let (official, _) = server("official", 403, Duration::ZERO).await;
        let http = Client::builder().no_proxy().timeout(Duration::from_millis(200)).build().unwrap();
        let mut t = HttpTransport::new(http, true);
        t.mirror = mirror;
        t.official[1] = official;
        t.hedge_delay = Duration::ZERO;
        assert_eq!(ask(&t).await.unwrap(), "mirror");
    }

    #[tokio::test]
    async fn both_failing_reports_the_official_error() {
        let (mirror, _) = server("mirror", 500, Duration::ZERO).await;
        let (official, _) = server("official", 403, Duration::ZERO).await;
        let t = transport(mirror, official, Duration::ZERO);
        let error = ask(&t).await.unwrap_err();
        assert!(matches!(error.downcast_ref::<CatalogError>(), Some(CatalogError::Unauthorized(_))));
    }
}
