//! DM discovery always starts at the canonical origin, independently of the ordinary API route.
use super::server::ServerApi;
use anyhow::{Context, Result, ensure};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Route {
    pub master: Option<String>,
    pub gateway: Option<String>,
}

#[derive(Clone, Default)]
pub(super) struct Routes(Arc<Mutex<Option<(Instant, Route)>>>);

#[derive(Deserialize)]
struct Entry {
    master: Master,
    gateway: Gateway,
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

    fn from_entry(entry: Entry) -> Result<Self> {
        let master = if entry.master.accelerated {
            let raw = entry.master.url.context("缺少DM加速地址")?;
            let url = Url::parse(&raw)?;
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
            Some(url.origin().ascii_serialization())
        } else {
            None
        };
        let gateway = if entry.gateway.id != 0 {
            let addr = entry.gateway.addr;
            let (host, port) = addr.rsplit_once(':').context("缺少DM网关端口")?;
            ensure!(
                reqwest::Url::parse(&format!("tcp://{addr}"))
                    .is_ok_and(|url| url.host_str() == Some(host) && url.username().is_empty() && url.password().is_none())
                    && port.parse::<u16>()? > 0,
                "DM网关地址无效"
            );
            Some(addr)
        } else {
            None
        };
        Ok(Self { master, gateway })
    }
}

async fn discover(http: &Client, origin: &str) -> Result<Route> {
    #[derive(Deserialize)]
    struct Response {
        code: i32,
        data: Option<Entry>,
    }
    let url = format!("{origin}/server-entry");
    let response = http.get(&url).timeout(Duration::from_secs(3)).send().await?;
    ensure!(response.url().as_str() == url, "DM选路地址被重定向");
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(Route::default());
    }
    let body: Response = response.error_for_status()?.json().await?;
    ensure!(body.code == 0, "DM选路失败");
    Route::from_entry(body.data.context("DM选路响应缺少数据")?)
}

impl ServerApi {
    pub(crate) async fn dm_route(&self) -> Result<Route> {
        let origin = self.dm_base()?;
        let mut cache = self.dm_routes.0.lock().await;
        if let Some((at, route)) = cache.as_ref()
            && at.elapsed() < Duration::from_secs(60)
        {
            return Ok(route.clone());
        }
        let route = match discover(&self.http, &origin).await {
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

    pub(super) async fn dm_master_failed(&self, failed: &str) {
        if let Some((_, route)) = self.dm_routes.0.lock().await.as_mut()
            && route.master.as_deref() == Some(failed)
        {
            route.master = None;
        }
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
        assert_eq!(discover(&api.http, &api.base()).await.unwrap(), Route::default());
        let raw = request.await.unwrap();
        assert!(raw.starts_with("GET /server-entry HTTP/"));
        assert!(!raw.to_lowercase().contains("authorization:"));
        let body = r#"{"code":0,"data":{"master":{"accelerated":true,"url":"https://rdidmbk.calebxzhou.cn"},"gateway":{"id":1,"name":"test","addr":"frp-leg.com:32847"}}}"#;
        let (api, request) = mock("200 OK", Some("application/json"), body, None).await;
        let route = discover(&api.http, &api.base()).await.unwrap();
        request.await.unwrap();
        assert_eq!(
            route.jvm_args().collect::<Vec<_>>(),
            [
                "-Drdi.dm.master=https://rdidmbk.calebxzhou.cn",
                "-Drdi.dm.gateway=frp-leg.com:32847"
            ]
        );
        *api.dm_routes.0.lock().await = Some((Instant::now(), route));
        api.clone().dm_master_failed(BOOTSTRAP).await;
        let cached = api.dm_route().await.unwrap();
        assert!(cached.master.is_none());
        assert_eq!(cached.gateway.as_deref(), Some("frp-leg.com:32847"));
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
                )
                .unwrap();
                assert_eq!(route.master.as_deref(), accelerated.then_some(BOOTSTRAP));
                assert_eq!(route.gateway.as_deref(), (id != 0).then_some("frp-leg.com:32847"));
                assert_eq!(route.jvm_args().count(), accelerated as usize + id);
            }
        }
    }
    #[test]
    fn dm_rejects_bad_endpoints() {
        for (url, addr) in [
            ("http://insecure", "x:80"),
            ("https://a@b", "x:1"),
            (BOOTSTRAP, "host:0"),
            (BOOTSTRAP, "user@host:80"),
        ] {
            assert!(
                Route::from_entry(Entry {
                    master: Master {
                        accelerated: true,
                        url: Some(url.into())
                    },
                    gateway: Gateway { id: 1, addr: addr.into() }
                })
                .is_err()
            );
        }
    }
}
