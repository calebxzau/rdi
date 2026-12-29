//! One pair of connection pools for the launcher. Credentials belong to requests, never pools.
use anyhow::{Context, Result};
use reqwest::{Client, RequestBuilder, Response, Url, redirect::Policy};
use serde::Deserialize;
use std::{
    path::Path,
    sync::{Arc, Mutex, RwLock},
    time::Duration,
};

static LAUNCHER: Mutex<Option<Clients>> = Mutex::new(None);

#[derive(Clone)]
pub(crate) struct Clients(Arc<RwLock<Pair>>);

pub(crate) struct Pair {
    api: Client,
    public: Client,
}

pub(crate) fn launcher() -> Result<Clients> {
    let mut slot = LAUNCHER.lock().unwrap();
    if let Some(clients) = slot.as_ref() {
        return Ok(clients.clone());
    }
    let clients = Clients::from_dir(&crate::paths::data_dir())?;
    *slot = Some(clients.clone());
    Ok(clients)
}

impl Clients {
    pub(crate) fn from_dir(directory: &Path) -> Result<Self> {
        Ok(Self(Arc::new(RwLock::new(Pair::new(
            read_config(directory).proxy.as_ref(),
        )?))))
    }

    pub(crate) fn api(&self) -> Client {
        self.0.read().unwrap().api.clone()
    }

    pub(crate) fn public(&self) -> Client {
        self.0.read().unwrap().public.clone()
    }

    fn replace(&self, pair: Pair) {
        *self.0.write().unwrap() = pair;
    }

    #[cfg(test)]
    pub(crate) fn direct() -> Self {
        Self(Arc::new(RwLock::new(
            Pair::new(Some(&ProxyConfig::default())).unwrap(),
        )))
    }

    #[cfg(test)]
    pub(crate) fn with_api(&self, api: Client) -> Self {
        Self(Arc::new(RwLock::new(Pair {
            api,
            public: self.public(),
        })))
    }
}

impl Pair {
    fn new(config: Option<&ProxyConfig>) -> Result<Self> {
        let api = builder(config)?
            .redirect(redirects(|_| true))
            .retry(reqwest::retry::never())
            .build()
            .context("创建服务器连接失败")?;
        let public = builder(config)?
            .redirect(redirects(crate::catalog::transport::curseforge_api))
            .build()
            .context("创建下载连接失败")?;
        Ok(Self { api, public })
    }

    pub(crate) fn prepare(text: &str) -> Result<Self> {
        let config = parse_config(text).map_err(|_| anyhow::anyhow!("代理设置无效"))?;
        Self::new(config.proxy.as_ref())
    }

    // Publish only after config.toml was saved. Pending requests own their old Client.
    pub(crate) fn install(self) {
        let mut slot = LAUNCHER.lock().unwrap();
        match slot.as_ref() {
            Some(clients) => clients.replace(self),
            None => *slot = Some(Clients(Arc::new(RwLock::new(self)))),
        }
    }
}

// reqwest configures redirects on the pool. Scope stricter rules to the future
// polling this particular request, including across Tokio worker changes.
type Filter = Box<dyn Fn(&Url, usize) -> bool + Send + Sync>;
tokio::task_local! { static REDIRECT_FILTER: Filter; }

pub(crate) async fn send_filtered(
    request: RequestBuilder,
    allow: impl Fn(&Url, usize) -> bool + Send + Sync + 'static,
) -> reqwest::Result<Response> {
    REDIRECT_FILTER.scope(Box::new(allow), request.send()).await
}

pub(crate) async fn send_dm(request: RequestBuilder) -> reqwest::Result<Response> {
    send_filtered(request, |_, _| false).await
}

fn redirects(same_origin: fn(&Url) -> bool) -> Policy {
    Policy::custom(move |attempt| {
        // A 307/308 can replay a password in the JSON body. Custom API keys also survive redirects.
        if attempt
            .previous()
            .first()
            .is_some_and(|url| same_origin(url) && url.origin() != attempt.url().origin())
            || REDIRECT_FILTER
                .try_with(|allow| !allow(attempt.url(), attempt.previous().len()))
                .unwrap_or(false)
        {
            return attempt.stop();
        }
        Policy::default().redirect(attempt)
    })
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ProxyConfig {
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
enum ProxyPolicy {
    None,
    System,
    Custom,
}
fn proxy_policy(config: Option<&ProxyConfig>) -> ProxyPolicy {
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
fn builder(config: Option<&ProxyConfig>) -> Result<reqwest::ClientBuilder> {
    let mut builder = Client::builder()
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
    Ok(builder)
}

fn read_config(directory: &Path) -> Config {
    match std::fs::read_to_string(directory.join("config.toml")) {
        Ok(text) => match parse_config(&text) {
            Ok(config) => config,
            Err(_) => {
                tracing::warn!("config.toml格式无效，禁用代理");
                Config {
                    proxy: Some(ProxyConfig::default()),
                }
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(error) => {
            tracing::warn!(%error, "读取config.toml失败，禁用代理");
            Config {
                proxy: Some(ProxyConfig::default()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::server::{ServerApi, tests::read_request};
    use tokio::{io::AsyncWriteExt, net::TcpListener, time::timeout};

    #[test]
    fn separate_sessions_share_launcher_pools() -> Result<()> {
        let first = ServerApi::new("http://localhost:9001".into())?;
        let second = ServerApi::new("http://localhost:9002".into())?;
        assert!(Arc::ptr_eq(&first.clients.0, &second.clients.0));
        assert!(Arc::ptr_eq(&first.clients.0, &launcher()?.0));
        Ok(())
    }

    #[tokio::test]
    async fn api_and_dm_reuse_one_connection_and_resources_reuse_another() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let clients = Clients::direct();
        let other = clients.clone();
        let serve = async {
            let (mut api, _) = listener.accept().await?;
            let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
            assert!(read_request(&mut api).await.starts_with("GET /account "));
            api.write_all(reply).await?;
            assert!(read_request(&mut api).await.starts_with("GET /hosts "));
            api.write_all(reply).await?;
            let (mut public, _) = listener.accept().await?;
            for path in ["/image", "/mod"] {
                let request = read_request(&mut public).await;
                assert!(request.starts_with(&format!("GET {path} ")));
                assert!(!request.to_lowercase().contains("authorization:"));
                public.write_all(reply).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let request = async {
            clients
                .api()
                .get(format!("{url}/account"))
                .bearer_auth("test")
                .send()
                .await?
                .bytes()
                .await?;
            send_dm(other.api().get(format!("{url}/hosts")))
                .await?
                .bytes()
                .await?;
            clients
                .public()
                .get(format!("{url}/image"))
                .send()
                .await?
                .bytes()
                .await?;
            other
                .public()
                .get(format!("{url}/mod"))
                .send()
                .await?
                .bytes()
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(serve, request)
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn proxy_change_preserves_in_flight_and_switches_both_pools() -> Result<()> {
        let origin = TcpListener::bind("127.0.0.1:0").await?;
        let proxy = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", origin.local_addr()?);
        let clients = Clients::direct();
        let other = clients.clone();
        let pending = clients
            .public()
            .get(&url)
            .timeout(Duration::from_secs(5))
            .send();
        let serve = async {
            let (mut socket, _) = origin.accept().await?;
            assert!(read_request(&mut socket).await.starts_with("GET / "));
            let text = format!(
                "[proxyConfig]\nenabled=true\nhost='127.0.0.1'\nport={}",
                proxy.local_addr()?.port()
            );
            clients.replace(Pair::prepare(&text)?);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nold")
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        let (served, response) = timeout(Duration::from_secs(5), async {
            tokio::join!(serve, pending)
        })
        .await?;
        served?;
        assert_eq!(response?.bytes().await?, "old");
        let serve = async {
            for path in ["hosts", "file"] {
                let (mut socket, _) = proxy.accept().await?;
                let request = read_request(&mut socket).await;
                assert!(request.starts_with(&format!("GET {url}/{path} ")));
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let request = async {
            send_dm(other.api().get(format!("{url}/hosts")))
                .await?
                .error_for_status()?;
            other
                .public()
                .get(format!("{url}/file"))
                .send()
                .await?
                .error_for_status()?;
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(serve, request)
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn redirect_rules_are_scoped_to_one_request() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let clients = Clients::direct();
        let serve = async {
            for path in ["/write", "/mod", "/mod", "/cdn", "/login", "/cdn"] {
                let (mut socket, _) = listener.accept().await?;
                assert!(
                    read_request(&mut socket)
                        .await
                        .contains(&format!(" {path} HTTP/"))
                );
                let status = if path == "/cdn" {
                    "200 OK"
                } else {
                    "307 Temporary Redirect\r\nLocation: /cdn"
                };
                socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let request = async {
            let write = clients.api().post(format!("{url}/write")).body("data");
            assert_eq!(send_dm(write).await?.status(), 307);
            let download = || clients.public().get(format!("{url}/mod"));
            assert_eq!(
                send_filtered(download(), |next, _| next.path() != "/cdn")
                    .await?
                    .status(),
                307
            );
            assert_eq!(download().send().await?.status(), 200);
            assert_eq!(
                clients
                    .api()
                    .post(format!("{url}/login"))
                    .send()
                    .await?
                    .status(),
                200
            );
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(5), async {
            tokio::try_join!(serve, request)
        })
        .await??;
        Ok(())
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
            assert!(Pair::new(Some(&c)).is_ok());
        }
    }
}
