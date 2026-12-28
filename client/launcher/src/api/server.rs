//! Direct server access. Never expose response bodies or authentication headers in diagnostics.
mod auth;
pub(crate) use auth::INVALID_PASSWORD;
use anyhow::{Context, Result, bail};
use reqwest::{Client, Response};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

#[derive(Clone)]
pub struct ServerApi {
    pub http: Client,
    primary: String,
    base: Base,
    auth: std::sync::Arc<auth::Auth>,
    dm_origin: String,
    // The local game fixture runs a separate per-player ticket stub.
    #[cfg(test)]
    pub(crate) test_game_origin: Option<String>,
    dm_list_enabled: bool,
    pub(super) dm_routes: super::dm_route::Routes,
}

/// The server address, shared by every clone of one `ServerApi`, so a node entry that moves the
/// player to the backup address (`RServer.now`) only changes the API and event stream URLs.
#[derive(Clone)]
struct Base(std::sync::Arc<std::sync::RwLock<String>>);
impl From<String> for Base {
    fn from(value: String) -> Self {
        Self(std::sync::Arc::new(std::sync::RwLock::new(value.trim_end_matches('/').to_owned())))
    }
}
impl std::fmt::Display for Base {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0.read().unwrap())
    }
}
pub struct Session {
    pub account: Value,
}
impl Session {
    pub fn uuid(&self) -> Result<uuid::Uuid> {
        let value = self.account["uuid"].as_str().context("服务器数据格式不兼容")?;
        let uuid = uuid::Uuid::parse_str(value).context("账号UUID格式错误")?;
        anyhow::ensure!(!uuid.is_nil() && uuid.to_string() == value, "账号UUID格式错误");
        Ok(uuid)
    }
    pub fn uid(&self) -> Result<&str> {
        self.account["_id"].as_str().context("服务器数据格式不兼容")
    }
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProxyConfig {
    enabled: bool,
    system_proxy: bool,
    host: String,
    port: i64,
    usr: String,
    pwd: String,
}
#[derive(Default, Deserialize)]
struct Config {
    #[serde(rename = "proxyConfig")]
    proxy: Option<ProxyConfig>,
}
#[derive(PartialEq, Eq)]
pub enum ProxyPolicy {
    None,
    System,
    Custom,
}
pub fn proxy_policy(config: Option<&ProxyConfig>) -> ProxyPolicy {
    match config {
        // A missing section (including legacy proxyConfig = null) follows the OS.
        None => ProxyPolicy::System,
        Some(c) if c.enabled && c.system_proxy => ProxyPolicy::System,
        Some(c) if c.enabled && !c.host.trim().is_empty() && c.port > 0 => ProxyPolicy::Custom,
        _ => ProxyPolicy::None,
    }
}
/// Kotlin's TOML encoder writes absent optional values as a bare `null`, which is not valid TOML.
/// A missing key means the same thing here, so those lines are dropped before parsing.
fn parse_config(text: &str) -> std::result::Result<Config, toml::de::Error> {
    let text = text
        .lines()
        .filter(|line| {
            !line
                .split_once('=')
                .is_some_and(|(_, value)| value.trim() == "null")
        })
        .collect::<Vec<_>>()
        .join("\n");
    toml::from_str(&text)
}
fn client(config: Option<&ProxyConfig>, redirect: reqwest::redirect::Policy) -> Result<Client> {
    let mut builder = Client::builder()
        .redirect(redirect)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent(concat!("rdi-launcher/", env!("RDI_APP_VERSION")));
    match proxy_policy(config) {
        ProxyPolicy::None => builder = builder.no_proxy(),
        ProxyPolicy::System => {}
        ProxyPolicy::Custom => {
            let c = config.context("代理设置缺失")?;
            let host = c.host.trim();
            let host = if host.contains(':') && !host.starts_with('[') {
                format!("[{host}]")
            } else {
                host.into()
            };
            let mut proxy = reqwest::Proxy::all(format!("http://{host}:{}", c.port))
                .map_err(|_| anyhow::anyhow!("代理设置无效"))?;
            if !c.usr.trim().is_empty() {
                proxy = proxy.basic_auth(&c.usr, &c.pwd);
            }
            builder = builder.no_proxy().proxy(proxy);
        }
    }
    builder
        .build()
        .map_err(|_| anyhow::anyhow!("创建服务器连接失败"))
}
/// Shares the launcher's proxy policy without constructing an account or a Master client.
pub(crate) fn http_client(directory: &Path) -> Result<Client> {
    http_client_with_redirects(directory, reqwest::redirect::Policy::default())
}
pub(crate) fn http_client_with_redirects(directory: &Path, redirect: reqwest::redirect::Policy) -> Result<Client> {
    let config = match std::fs::read_to_string(directory.join("config.toml")) {
        Ok(text) => match parse_config(&text) {
            Ok(config) => config,
            Err(_) => {
                tracing::warn!("config.toml格式无效，禁用代理");
                Config { proxy: Some(ProxyConfig::default()) }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(error) => {
            tracing::warn!(%error, "读取config.toml失败，禁用代理");
            Config { proxy: Some(ProxyConfig::default()) }
        }
    };
    client(config.proxy.as_ref(), redirect)
}
const PRIMARY: &str = "https://rdi.calebxzhou.cn:65331";
const DM_PRIMARY: &str = "https://rdi.calebxzhou.cn:15566";

fn direct_origin(value: &str) -> Result<String> {
    let url = reqwest::Url::parse(value).context("服务器地址无效")?;
    let local = url.host_str() == Some("localhost") || url.host_str().is_some_and(|host| {
        host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
    });
    anyhow::ensure!(
        (url.scheme() == "https" || (local && url.scheme() == "http"))
        && url.username().is_empty() && url.password().is_none()
        && url.query().is_none() && url.fragment().is_none() && url.path() == "/"
        && url.port() != Some(0), "服务器地址无效，必须使用HTTPS或本机回环地址"
    );
    Ok(url.origin().ascii_serialization())
}

impl ServerApi {
    pub fn new(base: String) -> Result<Self> {
        Self::from_dir(base, &crate::paths::data_dir())
    }
    pub fn from_dir(base: String, directory: &Path) -> Result<Self> {
        let primary = direct_origin(&base)?;
        let dm_origin = match std::env::var("RDI_DM_SERVER") {
            Ok(value) => direct_origin(&value)?,
            Err(std::env::VarError::NotPresent) if primary == PRIMARY => DM_PRIMARY.into(),
            Err(std::env::VarError::NotPresent) => {
                let mut url = reqwest::Url::parse(&primary)?;
                url.set_port(Some(15566)).map_err(|_| anyhow::anyhow!("DM服务器地址无效"))?;
                direct_origin(url.as_str())?
            }
            Err(_) => bail!("RDI_DM_SERVER格式错误"),
        };
        Ok(Self {
            http: http_client_with_redirects(directory, reqwest::redirect::Policy::none())?,
            primary: primary.clone(),
            base: primary.into(),
            auth: Default::default(),
            dm_origin,
            #[cfg(test)]
            test_game_origin: None,
            dm_list_enabled: true,
            dm_routes: Default::default(),
        })
    }

    pub fn store(&self) -> crate::credentials::Store {
        crate::credentials::Store::current(format!("{}|{}", self.primary, self.dm_origin))
    }

    pub fn import_legacy(&self) -> Result<()> {
        let path = crate::paths::data_dir().join("local_credentials.json");
        if path.try_exists()? {
            anyhow::ensure!(self.primary == PRIMARY && self.dm_origin == DM_PRIMARY,
                "历史账号缺少服务环境信息，请在原服务环境中导入");
            self.store().import_legacy(&path)?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn with_token(base: &str, jwt: &str) -> Self {
        let mut url = reqwest::Url::parse(base).unwrap();
        url.set_port(Some(15566)).unwrap();
        let mut server = Self {
            // Local test servers must be independent of the machine's proxy settings.
            http: client(Some(&ProxyConfig::default()), reqwest::redirect::Policy::none()).unwrap(),
            primary: base.trim_end_matches('/').to_owned(),
            base: base.to_owned().into(),
            auth: Default::default(),
            dm_origin: url.origin().ascii_serialization(),
            test_game_origin: None,
            dm_list_enabled: true,
            dm_routes: Default::default(),
        };
        server.set_test_token(jwt);
        server
    }
    #[cfg(test)]
    pub fn with_dm_origin(mut self, origin: &str) -> Self {
        self.dm_origin = direct_origin(origin).unwrap();
        self
    }

    /// The current server address, such as `https://rdi.calebxzhou.cn:65331`.
    pub fn base(&self) -> String {
        self.base.to_string()
    }
    /// DM storage and local world identity must survive game node switches.
    pub fn dm_base(&self) -> Result<String> {
        #[cfg(test)]
        if let Some(origin) = &self.test_game_origin {
            return Ok(origin.clone());
        }
        Ok(self.dm_origin.clone())
    }
    /// The authentication service sets this flag at login for the current session.
    pub fn dm_list_enabled(&self) -> bool {
        self.dm_list_enabled
    }
    /// Moves every clone of this API to another address; requests already sent keep theirs.
    pub fn switch_base(&self, base: &str) {
        let base = base.trim_end_matches('/');
        if !cfg!(test) && base != self.primary && !(self.primary == PRIMARY && base == "https://bkrdi.calebxzhou.cn:443") {
            tracing::warn!("忽略未经授权的备用服务器地址");
            return;
        }
        let mut current = self.base.0.write().unwrap();
        if *current != base {
            tracing::info!(from = %*current, to = %base, "切换服务器地址");
            *current = base.to_owned();
        }
    }
    /// Use an independent address for node discovery. Only the configured primary is trusted.
    pub fn at(&self, base: &str) -> Self {
        let base = if cfg!(test) || base.trim_end_matches('/') == self.primary { base } else { &self.primary };
        Self { base: base.to_owned().into(), ..self.clone() }
    }
    pub fn api_url(&self, path: &str) -> String {
        if (path.starts_with("/player/") && path != "/player/crash-report")
            || path.starts_with("/receipt/")
            || path.starts_with("/session/minecraft/profile/")
            || path.starts_with("/mc-profile/")
            || path.starts_with("/minecraft/profile/")
        {
            return format!("{}{path}", self.dm_origin);
        }
        format!("{}{path}", self.base)
    }
    /// RDI file transfers always use the configured primary, including local test servers.
    pub fn file_url(&self, path: &str) -> String {
        format!("{}{path}", self.primary)
    }

    pub fn api_request(&self, method: reqwest::Method, path: &str, json: Option<String>) -> reqwest::RequestBuilder {
        let request = self.http.request(method, self.api_url(path));
        match json {
            Some(body) => request.header(reqwest::header::CONTENT_TYPE, "application/json").body(body),
            None => request,
        }
    }

    pub fn file_part(&self, path: &str, bytes: Vec<u8>, sha1: String) -> reqwest::RequestBuilder {
        self.http.put(self.file_url(path))
            .header("X-Part-SHA1", sha1)
            .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
            .body(bytes)
            .timeout(Duration::from_secs(600))
    }

    pub async fn current_auth_headers(&self, url: &str) -> Result<reqwest::header::HeaderMap> {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(jwt) = self.download_jwt(url).await? {
            let mut value: reqwest::header::HeaderValue = format!("Bearer {jwt}").parse()?;
            value.set_sensitive(true);
            headers.insert(reqwest::header::AUTHORIZATION, value);
        }
        Ok(headers)
    }

    pub async fn download_jwt(&self, url: &str) -> Result<Option<String>> {
        if url.starts_with(&format!("{}/", self.primary)) && self.account_uuid().is_ok() {
            return Ok(Some(self.current_jwt().await?));
        }
        Ok(None)
    }

    async fn send(&self, request: reqwest::RequestBuilder, path: &str, authenticated: bool, retry_read: bool) -> Result<Value> {
        let response = if authenticated {
            let jwt = self.current_jwt().await?;
            let retry = if retry_read { request.try_clone() } else { None };
            let response = request.bearer_auth(&jwt).send().await.map_err(connection_error)?;
            if response.status() == reqwest::StatusCode::UNAUTHORIZED {
                self.renew_after_401(&jwt).await?;
                let request = retry.context("登录已恢复，请重新执行操作")?;
                self.authorize(request).await?.send().await.map_err(connection_error)?
            } else {
                response
            }
        } else {
            request.send().await.map_err(connection_error)?
        };
        tracing::info!(path, status = response.status().as_u16(), "服务器请求");
        decode(response).await
    }
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.get_query(path, &[]).await
    }
    pub async fn get_query<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<T> {
        let request = self.http.get(self.api_url(path)).query(query);
        let envelope = self.send(request, path, true, true).await?;
        let data = match envelope.get("data").filter(|v| !v.is_null()) {
            Some(data) => data.clone(),
            None if path == "/host/my" || path.starts_with("/host/list/") => json!([]),
            None => bail!("服务器未返回数据"),
        };
        serde_json::from_value(data).map_err(|_| anyhow::anyhow!("服务器数据格式不兼容"))
    }
    /// A JSON POST whose `data` may be absent, as Kotlin `response.data.orEmpty()` allows.
    pub async fn post<T: DeserializeOwned + Default>(&self, path: &str, body: &Value) -> Result<T> {
        self.request(reqwest::Method::POST, path, Some(body)).await
    }
    /// A POST without a body, as Kotlin `makeRequest(method = Post)` without `setBody`.
    pub async fn post_empty<T: DeserializeOwned + Default>(&self, path: &str) -> Result<T> {
        self.request(reqwest::Method::POST, path, None).await
    }
    /// A PUT with an optional JSON body; `data` may be absent.
    pub async fn put<T: DeserializeOwned + Default>(&self, path: &str, body: Option<&Value>) -> Result<T> {
        self.request(reqwest::Method::PUT, path, body).await
    }
    /// A DELETE with an optional JSON body; `data` may be absent.
    pub async fn delete<T: DeserializeOwned + Default>(&self, path: &str, body: Option<&Value>) -> Result<T> {
        self.request(reqwest::Method::DELETE, path, body).await
    }
    /// U4b1: a JSON POST before sign-in (注册, 忘记密码); `data` may be absent.
    pub async fn post_public<T: DeserializeOwned + Default>(&self, path: &str, body: &Value) -> Result<T> {
        self.request_as(reqwest::Method::POST, path, Some(body), false).await
    }
    /// U4b1: a GET before sign-in (`/receipt/{id}`); `data` may be absent.
    pub async fn get_public<T: DeserializeOwned + Default>(&self, path: &str) -> Result<T> {
        self.request_as(reqwest::Method::GET, path, None, false).await
    }
    async fn request<T: DeserializeOwned + Default>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<T> {
        self.request_as(method, path, body, true).await
    }
    async fn request_as<T: DeserializeOwned + Default>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        authenticated: bool,
    ) -> Result<T> {
        let mut request = self.http.request(method, self.api_url(path));
        if let Some(body) = body {
            request = request.json(body);
        }
        let envelope = self.send(request, path, authenticated, path == "/player/dm-ticket").await?;
        match envelope.get("data").filter(|v| !v.is_null()) {
            Some(data) => serde_json::from_value(data.clone())
                .map_err(|_| anyhow::anyhow!("服务器数据格式不兼容")),
            None => Ok(T::default()),
        }
    }
}
fn connection_error(error: reqwest::Error) -> anyhow::Error {
    let error = error.without_url();
    tracing::warn!(%error, "服务器连接失败");
    anyhow::Error::new(error).context("无法连接服务器 请检查网络连接")
}
fn message(envelope: &Value) -> String {
    envelope["msg"]
        .as_str()
        .unwrap_or("服务器响应格式错误")
        .into()
}
async fn decode(response: Response) -> Result<Value> {
    let status = response.status();
    anyhow::ensure!(!status.is_redirection(), "服务器拒绝重定向");
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("无Content-Type")
        .to_owned();
    let bytes = response.bytes().await.map_err(connection_error)?;
    let parsed = serde_json::from_slice::<Value>(&bytes);
    if !status.is_success() {
        if let Ok(value) = &parsed
            && let Some(msg) = value["msg"].as_str().filter(|s| !s.trim().is_empty())
        {
            bail!("{}", msg);
        }
        bail!(
            "服务器请求失败: {} {}",
            status.as_u16(),
            status.canonical_reason().unwrap_or("")
        );
    }
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    anyhow::ensure!(
        mime == "application/json" || mime.ends_with("+json"),
        "服务器响应格式错误: {content_type}"
    );
    let envelope = parsed.map_err(|_| anyhow::anyhow!("服务器数据格式不兼容"))?;
    let code = envelope["code"].as_i64().context("服务器数据格式不兼容")?;
    if code != 0 {
        bail!("{}", message(&envelope));
    }
    Ok(envelope)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    /// Reads one request, including a body that arrives after the headers.
    pub(crate) async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut chunk = vec![0; 16384];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            bytes.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let length = text[..end]
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    return text;
                }
            }
            if n == 0 {
                return text;
            }
        }
    }
    pub(crate) async fn mock(
        status: &str,
        content_type: Option<&str>,
        body: &str,
        jwt: Option<&str>,
    ) -> (ServerApi, tokio::task::JoinHandle<String>) {
        mock_with_headers(status, content_type, body, jwt, "").await
    }

    async fn mock_with_headers(
        status: &str,
        content_type: Option<&str>,
        body: &str,
        jwt: Option<&str>,
        extra_headers: &str,
    ) -> (ServerApi, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let response = format!(
            "HTTP/1.1 {status}\r\n{}{}{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            content_type
                .map(|v| format!("Content-Type: {v}\r\n"))
                .unwrap_or_default(),
            jwt.map(|v| format!("jwt: {v}\r\n")).unwrap_or_default(),
            body.len()
        );
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_request(&mut socket).await;
            socket.write_all(response.as_bytes()).await.unwrap();
            request
        });
        (
            ServerApi { dm_origin: base.clone(), ..ServerApi::with_token(&base, "fake-token") },
            task,
        )
    }
    #[tokio::test]
    async fn binary_parts_use_primary_while_session_actions_follow_api() -> Result<()> {
        use crate::base_world::api::{HttpWorldApi, WorldApi};
        use crate::save_import::api::{HttpImportApi, ImportApi};
        use crate::upload::publish::{HttpPublishApi, PublishApi};

        for (index, path) in ["/baseworld/w/upload/u", "/host/h/world-import/u", "/modpack/upload-sessions/u"].iter().enumerate() {
            let (api, primary) = mock("200 OK", Some("application/json"), r#"{"code":0}"#, None).await;
            let (backup, text) = mock("200 OK", Some("application/json"), r#"{"code":0}"#, None).await;
            api.switch_base(&backup.base());
            let bytes = b"part".to_vec();
            match index {
                0 => {
                    let world = HttpWorldApi::new(api);
                    world.upload_part("w", "u", 1, bytes, "hash".into()).await?;
                    world.delete("w").await?;
                }
                1 => {
                    let save = HttpImportApi::new(api);
                    save.upload_part("h", "u", 1, bytes, "hash".into()).await?;
                    save.cancel("h", "u").await?;
                }
                _ => {
                    let pack = HttpPublishApi::new(api);
                    pack.upload_part("u", 1, bytes, "hash".into()).await?;
                    pack.cancel("u").await?;
                }
            }
            let request = primary.await?.to_lowercase();
            assert!(request.starts_with(&format!("put {path}/parts/1 ")));
            assert!(request.contains("authorization: bearer fake-token"));
            assert!(request.contains("x-part-sha1: hash") && request.ends_with("part"));
            let control = text.await?.to_lowercase();
            assert!(control.starts_with("delete ") && control.contains("authorization: bearer fake-token"));
        }
        Ok(())
    }

    #[tokio::test]
    async fn core_manifest_and_anonymous_download_use_primary() -> Result<()> {
        use crate::{content_store::Store, download::Downloader, play::core, test_dir::TestDir};
        let root = TestDir::new("core-routes");
        let primary = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", primary.local_addr()?);
        let api = ServerApi::with_token(&base, "fake-token");
        let raw = b"core";
        let blob = zstd::encode_all(&raw[..], 1)?;
        let digest = rdi_update_format::sha1_hex(&blob);
        let slug = "1.21.1-neoforge";
        let manifest = json!({"schema":1,"slug":slug,"encoding":"zstd","file":"rdi-core.jar",
            "sha1":rdi_update_format::sha1_hex(raw),"size":raw.len(),"compressedSha1":digest,"compressedSize":blob.len()}).to_string();
        api.clone().switch_base("http://127.0.0.1:1");
        assert!(api.current_auth_headers(&format!("{base}.example/x")).await?.is_empty());
        let files = tokio::spawn(async move {
            loop {
                let (mut socket, _) = primary.accept().await.unwrap();
                let request = read_request(&mut socket).await.to_lowercase();
                assert!(!request.contains("authorization:"));
                let is_manifest = request.contains(&format!(" /update/mc/{slug}/manifest "));
                assert!(is_manifest || request.contains(&format!(" /update/mc/blob/{digest} ")));
                let body = if is_manifest { manifest.as_bytes() } else { &blob };
                let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                socket.write_all(header.as_bytes()).await.unwrap();
                if request.starts_with("get ") {
                    socket.write_all(body).await.unwrap();
                    if !is_manifest && !request.contains("range:") { break; }
                }
            }
        });
        let store = Store { root: root.join("cache"), downloader: Downloader { http: api.http.clone() } };
        let mods = root.join("mods");
        core::prepare(&api, &store, &mods, slug, &Default::default(), &|| false, &|_| {}, &|_| {}).await?;
        files.await?;
        assert_eq!(std::fs::read(mods.join("rdi-core.jar"))?, raw);
        let (events, stream) = mock("200 OK", Some("text/event-stream"), "data: done\n\n", None).await;
        api.switch_base(&events.base());
        assert!(api.sse("/events", Duration::from_secs(2), |_| false).await?);
        assert!(stream.await?.starts_with("GET /events "));
        Ok(())
    }

    #[tokio::test]
    async fn http_table_and_authorization() {
        for (status, ct, body, path, expected) in [
            (
                "403 Forbidden",
                Some("application/json"),
                r#"{"msg":"拒绝"}"#,
                "/x",
                "拒绝",
            ),
            (
                "502 Bad Gateway",
                None,
                "oops",
                "/x",
                "服务器请求失败: 502 Bad Gateway",
            ),
            (
                "403 Forbidden",
                None,
                r#"{"msg":" "}"#,
                "/x",
                "服务器请求失败: 403 Forbidden",
            ),
            (
                "200 OK",
                None,
                r#"{"code":0}"#,
                "/x",
                "服务器响应格式错误: 无Content-Type",
            ),
            (
                "200 OK",
                Some("text/plain"),
                r#"{"code":0}"#,
                "/x",
                "服务器响应格式错误: text/plain",
            ),
            (
                "200 OK",
                Some("application/json"),
                r#"{"code":1,"msg":"过期"}"#,
                "/x",
                "过期",
            ),
            (
                "200 OK",
                Some("application/json"),
                r#"{"code":0}"#,
                "/x",
                "服务器未返回数据",
            ),
            (
                "200 OK",
                Some("application/json"),
                r#"{"code":0,"data":{}}"#,
                "/host/my",
                "服务器数据格式不兼容",
            ),
            (
                "200 OK",
                Some("application/json"),
                "bad",
                "/x",
                "服务器数据格式不兼容",
            ),
        ] {
            let (api, task) = mock(status, ct, body, None).await;
            assert_eq!(
                api.get::<Vec<Value>>(path).await.unwrap_err().to_string(),
                expected
            );
            let request = task.await.unwrap().to_lowercase();
            assert!(request.contains("authorization: bearer fake-token"));
            assert!(request.contains(concat!(
                "user-agent: rdi-launcher/",
                env!("RDI_APP_VERSION")
            )));
        }
        for path in ["/host/my", "/host/list/0"] {
            let (api, task) = mock("200 OK", Some("application/json"), r#"{"code":0}"#, None).await;
            assert!(api.get::<Vec<Value>>(path).await.unwrap().is_empty());
            task.await.unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let api = ServerApi::with_token(&format!("http://{addr}"), "fake");
        assert_eq!(
            api.get::<Value>("/x").await.unwrap_err().to_string(),
            "无法连接服务器 请检查网络连接"
        );
    }
    pub(super) const ISSUED: u64 = 1_700_000_000;

    pub(super) fn login_jwt(iat: u64, exp: u64) -> String {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let payload = json!({"iss":"dm-master","iat":iat,"exp":exp});
        format!("e30.{}.test", URL_SAFE_NO_PAD.encode(payload.to_string()))
    }

    #[tokio::test]
    async fn dm_list_switch_is_read_at_login_and_defaults_to_enabled() {
        let body = login_response();
        let jwt = login_jwt(ISSUED, ISSUED + 3600);
        for (header, enabled) in [
            ("", true),
            ("X-RDI-DM-List-Enabled: true\r\n", true),
            ("X-RDI-DM-List-Enabled: false\r\n", false),
            ("X-RDI-DM-List-Enabled: unknown\r\n", true),
        ] {
            let (mut api, task) = mock_with_headers("200 OK", Some("application/json"), &body, Some(&jwt), header).await;
            let dm_base = api.dm_base().unwrap();
            api.login("typed", "fake-typed", None).await.unwrap();
            task.await.unwrap();
            assert_eq!(api.dm_list_enabled(), enabled);
            api.switch_base("https://backup.example:443");
            assert_eq!(api.clone().dm_list_enabled(), enabled);
            assert_eq!(api.dm_base().unwrap(), dm_base);
        }
    }

    fn login_response() -> String {
        json!({"code":0,"data":{"_id":"0123456789abcdef01234567","qq":"1","name":"玩家",
            "uuid":"01a2ce8b-d541-7345-8abc-5f23ac19105f",
            "expiresAt":ISSUED+3600}}).to_string()
    }
    #[test]
    fn authentication_is_direct_and_does_not_follow_the_game_node() {
        let api = ServerApi::with_token("https://primary.example:65331", "test")
            .with_dm_origin("http://127.0.0.1:23456");
        api.switch_base("https://backup.example:443");
        for path in ["/player/login", "/player/dm-ticket", "/player/profile", "/receipt/test"] {
            assert_eq!(api.api_url(path), format!("http://127.0.0.1:23456{path}"));
        }
        assert_eq!(api.api_url("/player/crash-report"), "https://backup.example:443/player/crash-report");
        for value in ["http://example.test", "https://user@example.test", "https://example.test/auth",
            "https://example.test/?q", "https://example.test/#bad"] {
            assert!(direct_origin(value).is_err());
        }
    }

    #[tokio::test]
    async fn login_contract() {
        let good = login_response();
        let valid = login_jwt(ISSUED, ISSUED + 3600);
        for (body, jwt, expected) in [
            (r#"{"code":0,"msg":"无账号"}"#, Some("fake"), Some("无账号")),
            (
                r#"{"code":0,"data":{}}"#,
                Some("fake"),
                Some("服务器数据格式不兼容"),
            ),
            (
                good.as_str(),
                None,
                Some("登录凭据缺失"),
            ),
            (
                good.as_str(),
                Some("fake-jwt"),
                Some("登录凭据格式错误"),
            ),
            (
                good.as_str(),
                Some(valid.as_str()),
                None,
            ),
        ] {
            let (mut api, task) = mock("200 OK", Some("application/json"), body, jwt).await;
            let result = api
                .login("typed", "fake-typed", Some(json!({"model":"test"})))
                .await;
            match expected {
                Some(expected) => assert_eq!(result.err().unwrap().to_string(), expected),
                None => {
                    let session = result.unwrap();
                    assert!(session.account.get("pwd").is_none());
                }
            }
            let request = task.await.unwrap();
            assert!(request.starts_with("POST /player/login "));
            let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["pwd"], "fake-typed");
            assert_eq!(body["spec"], r#"{"model":"test"}"#);
            assert_eq!(body["loginId"].as_str().unwrap().parse::<uuid::Uuid>().unwrap().get_version_num(), 7);
            assert!(body.get("renew").is_none());
        }
    }
    #[tokio::test]
    async fn put_delete_and_empty_post_share_the_envelope() {
        let ok = r#"{"code":0}"#;
        let (api, task) = mock("200 OK", Some("application/json"), ok, None).await;
        api.post_empty::<()>("/host/a/update").await.unwrap();
        let request = task.await.unwrap();
        assert!(request.starts_with("POST /host/a/update "));
        assert!(request.to_lowercase().contains("authorization: bearer fake-token"));
        assert!(!request.to_lowercase().contains("content-type"));

        let (api, task) = mock("200 OK", Some("application/json"), ok, None).await;
        api.put::<()>("/host/a/options", Some(&json!({"name":"房间"}))).await.unwrap();
        let request = task.await.unwrap();
        assert!(request.starts_with("PUT /host/a/options "));
        assert!(request.to_lowercase().contains("content-type: application/json"));
        assert!(request.ends_with(r#"{"name":"房间"}"#));

        let (api, task) = mock("200 OK", Some("application/json"), ok, None).await;
        api.put::<()>("/host/a/quit", None).await.unwrap();
        assert!(task.await.unwrap().starts_with("PUT /host/a/quit "));

        let (api, task) = mock("200 OK", Some("application/json"), ok, None).await;
        api.delete::<()>("/host/a", Some(&json!({}))).await.unwrap();
        let request = task.await.unwrap();
        assert!(request.starts_with("DELETE /host/a "));
        assert!(request.ends_with("{}"));

        let (api, task) = mock(
            "200 OK",
            Some("application/json"),
            r#"{"code":-1,"msg":"无权限"}"#,
            None,
        )
        .await;
        let error = api.delete::<()>("/host/a/member/b", None).await.unwrap_err();
        assert_eq!(error.to_string(), "无权限");
        task.await.unwrap();

        let (api, task) =
            mock("200 OK", Some("application/json"), r#"{"code":0,"data":[1]}"#, None).await;
        assert_eq!(api.put::<Vec<i32>>("/x", None).await.unwrap(), [1]);
        task.await.unwrap();
    }
    #[tokio::test]
    async fn timeout_maps_to_connection_message() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let mut api = ServerApi::with_token(&base, "fake");
        api.http = Client::builder().no_proxy().timeout(Duration::from_millis(30)).build().unwrap();
        assert_eq!(
            api.get::<Value>("/x").await.unwrap_err().to_string(),
            "无法连接服务器 请检查网络连接"
        );
        task.abort();
    }
    #[test]
    fn invalid_config_is_read_only_and_proxy_free() {
        let dir = std::env::temp_dir().join(format!("rdi-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "invalid = [").unwrap();
        assert!(ServerApi::from_dir("http://localhost".into(), &dir).is_ok());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "invalid = [");
    }
    #[test]
    fn kotlin_null_values_do_not_invalidate_config() {
        assert!(
            parse_config("preferModMirror = true\nproxyConfig = null\nsolidWindow = false")
                .unwrap()
                .proxy
                .is_none()
        );
        let quoted = parse_config("[proxyConfig]\nusr = \"null\"\npwd = null").unwrap();
        let proxy = quoted.proxy.unwrap();
        assert_eq!(proxy.usr, "null");
        assert_eq!(proxy.pwd, "");
    }
    #[tokio::test]
    async fn kotlin_written_proxy_config_routes_requests_through_proxy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!(
            "rdi-config-kotlin-{}-{port}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.toml"),
            include_str!("../../protocol/fixtures/config_kotlin.toml")
                .replace("port = 10808", &format!("port = {port}")),
        )
        .unwrap();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = vec![0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes[..n]).into_owned()
        });
        // The address never resolves, so only a proxied request can reach the listener.
        let api = ServerApi::from_dir("https://rdi.invalid".into(), &dir).unwrap();
        let response = api.http.get("http://rdi.invalid/x").send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert!(task.await.unwrap().starts_with("GET http://rdi.invalid/x "));
    }
    #[test]
    fn proxy_policy_all_branches() {
        assert!(proxy_policy(None) == ProxyPolicy::System);
        let legacy = parse_config("proxyConfig = null").unwrap();
        assert!(proxy_policy(legacy.proxy.as_ref()) == ProxyPolicy::System);
        for (text, expected) in [
            ("", ProxyPolicy::None),
            ("enabled = false\nsystemProxy = true", ProxyPolicy::None),
            ("enabled = true\nsystemProxy = true", ProxyPolicy::System),
            (
                "enabled = true\nhost = 'localhost'\nport = 8080\nusr = 'fake'\npwd = 'fake'",
                ProxyPolicy::Custom,
            ),
            ("enabled = true\nhost = ' '\nport = 8080", ProxyPolicy::None),
            (
                "enabled = true\nhost = 'localhost'\nport = 0",
                ProxyPolicy::None,
            ),
        ] {
            let c = toml::from_str::<ProxyConfig>(text).unwrap();
            assert!(proxy_policy(Some(&c)) == expected);
            assert!(client(Some(&c), Default::default()).is_ok());
        }
    }

    // Only the child inherits the fake system proxy. Changing this process's
    // environment could reroute requests made by unrelated parallel tests.
    #[tokio::test]
    async fn default_proxy_routes_downloads_and_respects_opt_out() -> Result<()> {
        const CHILD: &str = "RDI_TEST_PROXY_ORIGIN";
        if let Ok(origin) = std::env::var(CHILD) {
            let dir = crate::test_dir::TestDir::new("proxy-client");
            let path = dir.join("config.toml");
            for config in [None, Some("proxyConfig = null"), Some("[proxyConfig]\nenabled = false")] {
                if let Some(text) = config {
                    std::fs::write(&path, text)?;
                }
                let api = ServerApi::from_dir(origin.clone(), &dir)?;
                api.http.get(format!("{origin}/pack.jar")).timeout(Duration::from_secs(5))
                    .send().await?.error_for_status()?;
            }
            return Ok(());
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                requests.push(read_request(&mut socket).await.lines().next().unwrap().to_owned());
                socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            }
            requests
        });
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.args(["--exact", "api::server::tests::default_proxy_routes_downloads_and_respects_opt_out"])
            .env(CHILD, &origin)
            .env("HTTP_PROXY", &origin)
            .env("NO_PROXY", "unused.invalid")
            .env_remove("REQUEST_METHOD");
        let output = tokio::task::spawn_blocking(move || command.output()).await??;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        let requests = tokio::time::timeout(Duration::from_secs(5), server).await??;
        let proxied = format!("GET {origin}/pack.jar HTTP/1.1");
        assert_eq!(requests, [proxied.clone(), proxied, "GET /pack.jar HTTP/1.1".into()]);
        Ok(())
    }
}
