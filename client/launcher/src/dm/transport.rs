//! DM Master requests share a route across the game's workers. The canonical
//! origin remains the world identity even after a transport failure.
use super::identity::Identity;
use crate::api::dm_route::{self, DmResponse};
use anyhow::{Context, Result, ensure};
use hyper::body::Bytes;
use reqwest::{Client, ClientBuilder, RequestBuilder, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use std::{
    net::{IpAddr, UdpSocket},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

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

const COOLDOWN: Duration = Duration::from_secs(5 * 60);
const PROBE_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct MasterHealth(Mutex<State>);

#[derive(Default)]
struct State {
    generation: u64,
    retry_at: Option<Instant>,
    probing: bool,
}

impl MasterHealth {
    pub(super) fn using_direct(&self) -> bool {
        self.0.lock().unwrap().retry_at.is_some()
    }

    fn attempt(self: &Arc<Self>, read: bool, now: Instant) -> Option<Attempt> {
        let mut state = self.0.lock().unwrap();
        if let Some(retry_at) = state.retry_at {
            if !read || state.probing || now < retry_at {
                return None;
            }
            state.probing = true;
        }
        Some(Attempt {
            health: self.clone(),
            generation: state.generation,
            probe: state.probing,
        })
    }
}

/// A delayed response from an earlier route cannot alter a newer decision.
struct Attempt {
    health: Arc<MasterHealth>,
    generation: u64,
    probe: bool,
}

impl Attempt {
    fn failed(&self, now: Instant) {
        let mut state = self.health.0.lock().unwrap();
        if state.generation == self.generation {
            state.generation += 1;
            state.retry_at = Some(now + if self.probe { PROBE_COOLDOWN } else { COOLDOWN });
            state.probing = false;
            tracing::warn!("DM加速线路不可用，切换直连");
        }
    }

    fn received(&self) {
        if self.probe {
            let mut state = self.health.0.lock().unwrap();
            if state.generation == self.generation {
                state.retry_at = None;
                state.probing = false;
                tracing::info!("DM加速线路已恢复");
            }
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        // Cancellation must release the exclusive probe, even during send.
        let pending = self.probe && self.health.0.lock().unwrap().probing;
        if pending {
            self.failed(Instant::now());
        }
    }
}

pub(super) struct Route {
    direct: Url,
    accelerated: Option<Url>,
    health: Arc<MasterHealth>,
}

pub(super) struct Target {
    pub(super) url: Url,
    attempt: Option<Attempt>,
}

pub(super) struct Reply {
    body: DmResponse,
    attempt: Option<Attempt>,
}

impl std::ops::Deref for Reply {
    type Target = Response;

    fn deref(&self) -> &Response {
        &self.body.response
    }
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
            health: identity.master_failed.clone(),
        })
    }

    fn active(&self) -> &Url {
        self.accelerated
            .as_ref()
            .filter(|_| !self.health.using_direct())
            .unwrap_or(&self.direct)
    }

    fn target(&self, path: &str, read: bool) -> Result<Target> {
        let selected = self.accelerated.as_ref().and_then(|base| {
            self.health
                .attempt(read, Instant::now())
                .map(|attempt| (base, attempt))
        });
        let (base, attempt) = match selected {
            Some((base, attempt)) => (base, Some(attempt)),
            None => (&self.direct, None),
        };
        let url = base.join(path)?;
        ensure!(
            url.origin() == base.origin()
                && url.path() == path
                && url.query().is_none()
                && url.fragment().is_none(),
            "DM请求路径无效"
        );
        Ok(Target { url, attempt })
    }

    pub(super) fn write(&self, path: &str) -> Result<Target> {
        self.target(path, false)
    }

    async fn finish(target: Target, result: Result<Response>) -> Result<Reply> {
        let result = match result {
            Ok(response) => {
                let inspected = async {
                    ensure!(response.url() == &target.url, "DM服务返回重定向");
                    tokio::time::timeout(CHUNK_TIMEOUT, dm_route::inspect(response, false))
                        .await
                        .context("DM下载超过30秒没有进展")?
                };
                inspected.await.context(TemporaryFailure)
            }
            Err(error) => Err(error),
        };
        if let Some(attempt) = &target.attempt {
            match &result {
                Ok(body) if !body.response.status().is_success() => attempt.received(),
                Err(error) if transient(error) => attempt.failed(Instant::now()),
                _ => {}
            }
        }
        Ok(Reply {
            body: result?,
            attempt: target.attempt,
        })
    }

    /// Only GET and the two read-only binary download operations use this path.
    pub(super) async fn read(
        &self,
        path: &str,
        check: &dyn Fn() -> Result<()>,
        build: impl Fn(Url) -> RequestBuilder,
    ) -> Result<Reply> {
        check()?;
        let target = self.target(path, true)?;
        let accelerated = target.attempt.is_some();
        let result = build(target.url.clone()).send().await.map_err(Into::into);
        let result = Self::finish(target, result).await;
        if !accelerated || result.is_ok() {
            return result;
        }
        check()?;
        let target = Target {
            url: self.direct.join(path)?,
            attempt: None,
        };
        let result = build(target.url.clone()).send().await.map_err(Into::into);
        Self::finish(target, result).await
    }

    /// A failed write changes the route for subsequent operations only. The
    /// caller owns the frozen packet and decides whether a receipt permits retry.
    pub(super) async fn finish_write(
        &self,
        target: Target,
        result: Result<Response>,
    ) -> Result<Reply> {
        Self::finish(target, result).await
    }

    /// Once the caller has received a response, only the transaction can
    /// restart a transfer using its verified objects or query a write receipt.
    pub(super) async fn chunk(&self, response: &mut Reply) -> Result<Option<Bytes>> {
        self.chunk_with_timeout(response, CHUNK_TIMEOUT).await
    }

    async fn chunk_with_timeout(
        &self,
        response: &mut Reply,
        timeout: Duration,
    ) -> Result<Option<Bytes>> {
        let chunk = tokio::time::timeout(timeout, response.body.chunk())
            .await
            .context("DM下载超过30秒没有进展")
            .and_then(|chunk| chunk.map_err(Into::into));
        if let Some(attempt) = &response.attempt {
            match &chunk {
                Ok(None) => attempt.received(),
                Err(_) => attempt.failed(Instant::now()),
                _ => {}
            }
        }
        chunk
    }

    pub(super) async fn bounded(&self, response: &mut Reply, limit: usize) -> Result<Vec<u8>> {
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
