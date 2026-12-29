//! DM discovery always starts at the canonical origin, independently of the ordinary API route.
mod health;

use super::server::ServerApi;
use anyhow::{Context, Result, ensure};
pub(crate) use health::{Attempt, MasterHealth};
use hyper::body::Bytes;
use reqwest::{Client, Response, StatusCode, Url, header};
use std::collections::{HashMap, VecDeque};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    sync::{Arc, Mutex as StateMutex},
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

/// Keep the inspected prefix available to streaming downloads and JSON decoders.
pub(crate) struct DmResponse {
    pub(crate) response: Response,
    prefix: VecDeque<Bytes>,
}

impl DmResponse {
    pub(crate) async fn chunk(&mut self) -> reqwest::Result<Option<Bytes>> {
        match self.prefix.pop_front() {
            Some(bytes) => Ok(Some(bytes)),
            None => self.response.chunk().await,
        }
    }
}

/// Gateway failures and HTML error pages can also arrive with a successful HTTP
/// status. Preserve explicit DM rejections, including JSON 413 and 503 replies.
pub(crate) async fn inspect(mut response: Response, binary: bool) -> Result<DmResponse> {
    let status = response.status();
    ensure!(!status.is_redirection(), "DM服务返回重定向");
    ensure!(!matches!(status.as_u16(), 502 | 504 | 520..=529), "DM网关返回HTTP{status}");
    let mut prefix = VecDeque::new();
    if !matches!(status.as_u16(), 401 | 409 | 429) {
        let media = response.headers().get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';').next().unwrap_or_default().trim();
        ensure!(
            !media.eq_ignore_ascii_case("text/html") && !media.eq_ignore_ascii_case("application/xhtml+xml"),
            "DM服务返回HTML页面"
        );
        // A modpack blob can legitimately contain arbitrary HTML bytes.
        if !binary {
            let mut sample = Vec::new();
            while sample.len() < 512 {
                let Some(chunk) = response.chunk().await? else { break };
                let take = chunk.len().min(512 - sample.len());
                sample.extend_from_slice(&chunk[..take]);
                prefix.push_back(chunk);
                let bytes = sample.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&sample);
                if let Some(first) = bytes.iter().find(|b| !b.is_ascii_whitespace()) {
                    ensure!(*first != b'<', "DM服务返回HTML页面");
                    if *first != 0xef || sample.len() >= 3 {
                        break;
                    }
                }
            }
        }
    }
    Ok(DmResponse { response, prefix })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Route {
    pub master: Option<String>,
    pub gateway: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct Routes {
    cache: Arc<Mutex<Option<(Instant, Route)>>>,
    masters: Arc<StateMutex<HashMap<String, Arc<MasterHealth>>>>,
}

impl Routes {
    fn health(&self, master: &str) -> Arc<MasterHealth> {
        let mut masters = self.masters.lock().unwrap();
        if let Some(health) = masters.get(master) {
            return health.clone();
        }
        // Keep outstanding transfers and cooldowns across discovery refreshes.
        masters.retain(|_, health| Arc::strong_count(health) > 1 || health.using_direct());
        masters.entry(master.to_owned()).or_default().clone()
    }

    pub(super) fn attempt(&self, master: &str, read: bool, now: tokio::time::Instant) -> Option<Attempt> {
        self.health(master).attempt(read, now)
    }
}

#[derive(Deserialize)]
struct Entry {
    master: Option<Value>,
    gateway: Option<Value>,
}
#[derive(Deserialize)]
struct Master {
    accelerated: bool,
    url: Option<String>,
}
#[derive(Deserialize)]
struct Gateway {
    id: u32,
    addr: String,
}

impl Route {
    pub fn jvm_args(&self) -> impl Iterator<Item = String> + '_ {
        self.master
            .iter()
            .map(|u| format!("-Drdi.dm.master={u}"))
            .chain(self.gateway.iter().map(|a| format!("-Drdi.dm.gateway={a}")))
    }

    fn from_entry(entry: Entry) -> Self {
        Self {
            master: decode_endpoint("master", entry.master, Master::endpoint),
            gateway: decode_endpoint("gateway", entry.gateway, Gateway::endpoint),
        }
    }
}

fn decode_endpoint<T: DeserializeOwned>(service: &str, data: Option<Value>, endpoint: impl FnOnce(T) -> Result<Option<String>>) -> Option<String> {
    match serde_json::from_value(data?).map_err(anyhow::Error::from).and_then(endpoint) {
        Ok(endpoint) => endpoint,
        Err(error) => {
            tracing::warn!(service, %error, "DM加速地址无效，使用直连");
            None
        }
    }
}

impl Master {
    fn endpoint(self) -> Result<Option<String>> {
        if !self.accelerated {
            return Ok(None);
        }
        let url = Url::parse(&self.url.context("缺少DM加速地址")?)?;
        ensure!(
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.port() != Some(0),
            "DM加速地址无效"
        );
        Ok(Some(url.origin().ascii_serialization()))
    }
}

impl Gateway {
    fn endpoint(self) -> Result<Option<String>> {
        if self.id == 0 {
            return Ok(None);
        }
        gateway_address(&self.addr)?;
        Ok(Some(self.addr))
    }
}

pub(crate) fn gateway_host(host: &str) -> Result<String> {
    if let Some(ip) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return Ok(ip.parse::<std::net::Ipv6Addr>()?.to_string());
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    ensure!(
        host.len() <= 253 && host.split('.').all(|label|
            (1..=63).contains(&label.len())
                && !label.starts_with('-') && !label.ends_with('-')
                && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
            && host.bytes().any(|c| c.is_ascii_alphabetic()),
        "DM网关主机名无效"
    );
    Ok(host.to_owned())
}

pub(crate) fn gateway_address(addr: &str) -> Result<(String, std::num::NonZeroU16)> {
    let (host, port) = addr.rsplit_once(':').context("缺少DM网关端口")?;
    ensure!((!host.contains(':') || host.starts_with('[')) && port.bytes().all(|c| c.is_ascii_digit()), "DM网关地址无效");
    Ok((gateway_host(host)?, port.parse()?))
}

async fn discover(http: &Client, origin: &str) -> Result<Route> {
    #[derive(Deserialize)]
    struct Response {
        code: i32,
        data: Option<Entry>,
    }
    let url = format!("{origin}/server-entry");
    let response = crate::http::send_dm(http.get(&url).timeout(Duration::from_secs(3))).await?;
    ensure!(response.url().as_str() == url && !response.status().is_redirection(), "DM选路地址被重定向");
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(Route::default());
    }
    let body: Response = response.error_for_status()?.json().await?;
    ensure!(body.code == 0, "DM选路失败");
    Ok(Route::from_entry(body.data.context("DM选路响应缺少数据")?))
}

impl ServerApi {
    pub(super) async fn dm_entry(&self) -> Result<Route> {
        let origin = self.dm_base()?;
        let mut cache = self.dm_routes.cache.lock().await;
        if let Some((at, route)) = cache.as_ref()
            && at.elapsed() < Duration::from_secs(60)
        {
            return Ok(route.clone());
        }
        let route = match discover(&self.clients.api(), &origin).await {
            Ok(route) => route,
            Err(error) => {
                tracing::warn!(%error, "DM节点查询失败");
                Route::default()
            }
        };
        tracing::info!(master = ?route.master, gateway = ?route.gateway, "DM节点已更新");
        *cache = Some((Instant::now(), route.clone()));
        Ok(route)
    }

    /// Game launch can use a healthy node. Only a read may claim an overdue probe.
    pub(crate) async fn dm_route(&self) -> Result<Route> {
        let mut route = self.dm_entry().await?;
        if let Some(master) = route.master.as_deref()
            && self.dm_routes.health(master).using_direct()
        {
            route.master = None;
        }
        Ok(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const BOOTSTRAP: &str = "https://rdidmbk.calebxzhou.cn";

    #[tokio::test]
    async fn dm_discovery_without_credentials_supports_legacy_servers() {
        use crate::api::server::tests::mock;
        let (api, request) = mock("404 Not Found", None, "", None).await;
        assert_eq!(discover(&api.clients.api(), &api.base()).await.unwrap(), Route::default());
        let raw = request.await.unwrap();
        assert!(raw.starts_with("GET /server-entry HTTP/"));
        assert!(!raw.to_lowercase().contains("authorization:"));
        let body = r#"{"code":0,"data":{"master":{"accelerated":true,"url":"https://rdidmbk.calebxzhou.cn"},"gateway":{"id":1,"name":"test","addr":"frp-leg.com:32847"}}}"#;
        let (api, request) = mock("200 OK", Some("application/json"), body, None).await;
        let route = discover(&api.clients.api(), &api.base()).await.unwrap();
        request.await.unwrap();
        assert_eq!(
            route.jvm_args().collect::<Vec<_>>(),
            [
                "-Drdi.dm.master=https://rdidmbk.calebxzhou.cn",
                "-Drdi.dm.gateway=frp-leg.com:32847"
            ]
        );
        *api.dm_routes.cache.lock().await = Some((Instant::now(), route));
        let now = tokio::time::Instant::now();
        api.clone().dm_routes.attempt(BOOTSTRAP, false, now).unwrap().failed(now);
        let cached = api.dm_route().await.unwrap();
        assert!(cached.master.is_none());
        assert_eq!(cached.gateway.as_deref(), Some("frp-leg.com:32847"));
        assert_eq!(api.dm_entry().await.unwrap().master.as_deref(), Some(BOOTSTRAP));
    }

    #[test]
    fn dm_master_cooldown_is_scoped_to_each_node_across_refreshes() {
        let routes = Routes::default();
        let now = tokio::time::Instant::now();
        let second = "https://other.example";
        let stale = routes.attempt(BOOTSTRAP, true, now).unwrap();
        routes.attempt(BOOTSTRAP, false, now).unwrap().failed(now);
        let refreshed = now + Duration::from_secs(60);
        assert!(routes.attempt(second, false, refreshed).is_some());
        assert!(routes.attempt(BOOTSTRAP, true, refreshed).is_none());
        let due = now + Duration::from_secs(5 * 60);
        let probe = routes.attempt(BOOTSTRAP, true, due).unwrap();
        assert!(routes.clone().attempt(BOOTSTRAP, true, due).is_none());
        assert!(routes.attempt(BOOTSTRAP, false, due).is_none());
        assert!(routes.attempt(second, true, due).is_some());
        probe.failed(due);
        let next = due + Duration::from_secs(15 * 60);
        assert!(routes.attempt(BOOTSTRAP, true, next - Duration::from_secs(1)).is_none());
        let retry = routes.attempt(BOOTSTRAP, true, next).unwrap();
        drop(probe);
        assert!(routes.attempt(BOOTSTRAP, true, next).is_none());
        retry.received();
        stale.failed(next);
        assert!(routes.attempt(BOOTSTRAP, false, next).is_some());
    }

    #[test]
    fn dm_routes_are_independent() {
        for accelerated in [true, false] {
            for id in [0, 1] {
                let route = Route::from_entry(
                    serde_json::from_value(json!({
                        "master":{"accelerated":accelerated,"url":BOOTSTRAP},
                        "gateway":{"id":id,"addr":"frp-leg.com:32847"}
                    }))
                    .unwrap(),
                );
                assert_eq!(route.master.as_deref(), accelerated.then_some(BOOTSTRAP));
                assert_eq!(route.gateway.as_deref(), (id != 0).then_some("frp-leg.com:32847"));
                assert_eq!(route.jvm_args().count(), accelerated as usize + id);
            }
        }
    }
    #[test]
    fn a_bad_endpoint_does_not_disable_the_other_service() {
        for master in [
            json!("malformed"),
            json!({"accelerated": true, "url": "http://insecure"}),
            json!({"accelerated": true, "url": "https://a@b"}),
        ] {
            let route = Route::from_entry(Entry { master: Some(master), gateway: Some(json!({"id": 1, "addr": "x:80"})) });
            assert_eq!(route.master, None);
            assert_eq!(route.gateway.as_deref(), Some("x:80"));
        }
        for addr in ["host:0", "user@host:80", "host:80/path:90", "host:80?port:90"] {
            let route = Route::from_entry(Entry {
                master: Some(json!({"accelerated": true, "url": BOOTSTRAP})),
                gateway: Some(json!({"id": 1, "addr": addr})),
            });
            assert_eq!(route.master.as_deref(), Some(BOOTSTRAP));
            assert_eq!(route.gateway, None);
        }
    }
}
