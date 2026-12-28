//! DM Master requests share a route across the game's workers. The canonical
//! origin remains the world identity even after a transport failure.
use super::identity::Identity;
use anyhow::{Context, Result, ensure};
use hyper::body::Bytes;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, UdpSocket},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Debug)]
pub(super) struct TemporaryFailure;
impl std::fmt::Display for TemporaryFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DM服务暂时不可用")
    }
}
impl std::error::Error for TemporaryFailure {}

pub(super) fn transient(error: &anyhow::Error) -> bool {
    error.is::<TemporaryFailure>() || error.is::<reqwest::Error>()
}

fn endpoint(value: &str, production: bool) -> Result<Url> {
    let url = Url::parse(value).context("DM服务地址无效")?;
    let valid = if production {
        url.scheme() == "https" && url.host().is_some()
    } else {
        url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
    };
    ensure!(
        valid
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0),
        "DM服务地址无效"
    );
    Ok(url)
}

pub(super) fn origin(identity: &Identity) -> Result<Url> {
    let direct = endpoint(&identity.origin, identity.production)?;
    let api = endpoint(&identity.server.base(), identity.production)?;
    ensure!(direct.path() == "/", "DM存档地址不能包含路径");
    if identity.production {
        ensure!(
            identity.origin == format!("{}/", identity.server.dm_base()?)
                && identity.origin == direct.as_str(),
            "DM存档地址与启动账号不符"
        );
    } else {
        ensure!(
            api.path() == "/" && identity.master_route.is_none(),
            "DM试验仅限本机测试服务"
        );
    }
    Ok(direct)
}

pub(super) fn client(production: bool) -> ClientBuilder {
    Client::builder()
        .https_only(production)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_deflate()
        // All requests have total deadlines. A read timer can fire during a healthy upload.
        .connect_timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(if production { 2 } else { 0 })
}

pub(super) fn configure(identity: &mut Identity) -> Result<()> {
    Route::new(identity)?;
    identity.server.http = client(identity.production).build()?;
    Ok(())
}

pub(super) struct Route {
    direct: Url,
    accelerated: Option<Url>,
    failed: Arc<AtomicBool>,
}

impl Route {
    pub(super) fn new(identity: &Identity) -> Result<Self> {
        let direct = origin(identity)?;
        let accelerated = if let Some(value) = &identity.master_route {
            let url = endpoint(value, true)?;
            ensure!(
                value == &url.origin().ascii_serialization(),
                "DM加速地址无效"
            );
            (url != direct).then_some(url)
        } else {
            None
        };
        Ok(Self {
            direct,
            accelerated,
            failed: identity.master_failed.clone(),
        })
    }

    fn active(&self) -> &Url {
        self.accelerated
            .as_ref()
            .filter(|_| !self.failed.load(Ordering::Relaxed))
            .unwrap_or(&self.direct)
    }

    pub(super) fn url(&self, path: &str) -> Result<Url> {
        let base = self.active();
        let url = base.join(path)?;
        ensure!(
            url.origin() == base.origin()
                && url.path() == path
                && url.query().is_none()
                && url.fragment().is_none(),
            "DM请求路径无效"
        );
        Ok(url)
    }

    fn unavailable(&self, url: &Url, result: &Result<Response>) -> bool {
        if url.origin() == self.direct.origin() {
            return false;
        }
        let failed = match result {
            Ok(response) => matches!(
                response.status(),
                StatusCode::BAD_GATEWAY | StatusCode::GATEWAY_TIMEOUT
            ),
            Err(error) => error.downcast_ref::<reqwest::Error>().is_some_and(|error| {
                error.is_connect() || error.is_timeout() || error.is_request()
            }),
        };
        if failed {
            self.use_direct();
        }
        failed
    }

    fn use_direct(&self) {
        if !self.failed.swap(true, Ordering::Relaxed) {
            tracing::warn!("DM加速线路不可用，切换直连");
        }
    }

    fn verify(url: &Url, result: Result<Response>) -> Result<Response> {
        let response = result?;
        ensure!(
            response.url() == url && !response.status().is_redirection(),
            "DM服务返回重定向"
        );
        Ok(response)
    }

    /// Only GET and the two read-only binary download operations use this path.
    pub(super) async fn read(
        &self,
        path: &str,
        check: &dyn Fn() -> Result<()>,
        build: impl Fn(Url) -> RequestBuilder,
    ) -> Result<Response> {
        let url = self.url(path)?;
        check()?;
        let result = build(url.clone()).send().await.map_err(anyhow::Error::from);
        if !self.unavailable(&url, &result) {
            return Self::verify(&url, result);
        }
        drop(result);
        check()?;
        let direct = self.url(path)?;
        let result = build(direct.clone())
            .send()
            .await
            .map_err(anyhow::Error::from);
        Self::verify(&direct, result)
    }

    /// A failed write changes the route for subsequent operations only. The
    /// caller owns the frozen packet and decides whether a receipt permits retry.
    pub(super) fn finish_write(&self, url: &Url, result: Result<Response>) -> Result<Response> {
        self.unavailable(url, &result);
        Self::verify(url, result)
    }

    /// Once the caller has received a response, only the transaction can
    /// restart a transfer using its verified objects or query a write receipt.
    pub(super) async fn chunk(&self, response: &mut Response) -> Result<Option<Bytes>> {
        let chunk = tokio::time::timeout(Duration::from_secs(30), response.chunk())
            .await
            .context("DM下载超过30秒没有进展")?;
        if chunk.is_err() && response.url().origin() != self.direct.origin() {
            self.use_direct();
        }
        Ok(chunk?)
    }

    pub(super) async fn bounded(&self, response: &mut Response, limit: usize) -> Result<Vec<u8>> {
        ensure!(
            response.content_length().is_none_or(|n| n <= limit as u64),
            "DM响应过大"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = self.chunk(response).await? {
            ensure!(chunk.len() <= limit - bytes.len(), "DM响应过大");
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    pub(super) fn environment(&self) -> Option<String> {
        if self.direct.scheme() == "http" {
            return Some(fingerprint(&self.direct, "loopback"));
        }
        // UDP connect selects the local source address without sending a packet.
        let mut addresses = [("0.0.0.0:0", "192.0.2.1:9"), ("[::]:0", "[2001:db8::1]:9")]
            .into_iter()
            .filter_map(|(bind, target)| {
                let socket = UdpSocket::bind(bind).ok()?;
                socket.connect(target).ok()?;
                let ip = socket.local_addr().ok()?.ip();
                match ip {
                    IpAddr::V4(v4) if v4.is_link_local() => None,
                    IpAddr::V6(v6) if v6.is_unicast_link_local() => None,
                    _ if ip.is_loopback() || ip.is_unspecified() => None,
                    _ => Some(ip.to_string()),
                }
            })
            .collect::<Vec<_>>();
        addresses.sort();
        (!addresses.is_empty()).then(|| fingerprint(self.active(), &addresses.join("\n")))
    }
}

fn fingerprint(route: &Url, network: &str) -> String {
    format!("{:x}", Sha256::digest(format!("{route}\n{network}")))
}

pub(super) async fn info(identity: &Identity) -> Result<Vec<u8>> {
    let route = Route::new(identity)?;
    let mut response = route
        .read("/info", &|| Ok(()), |url| {
            identity
                .server
                .http
                .get(url)
                .timeout(Duration::from_secs(10))
        })
        .await?;
    ensure!(
        response.status() == StatusCode::OK,
        "DM网关地址查询返回HTTP{}",
        response.status()
    );
    route.bounded(&mut response, 64 * 1024).await
}

#[cfg(test)]
mod tests;
