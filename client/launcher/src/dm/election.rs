//! Candidate reporting, takeover and lease operations on the game's DM route.
use super::{identity::Identity, prefetch, transport::Route};
#[cfg(test)]
use crate::tasks::Cancellation;
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rdi_dm::{
    client::takeover::{Body, Method, Request, Transport},
    wire::Version,
};
use reqwest::{StatusCode, header};
use serde_json::{Value, json};
use std::cell::Cell;
#[cfg(test)]
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_REPLY: usize = 64 * 1024;

pub(crate) struct Election {
    identity: Identity,
    host: Uuid,
    route: Route,
    last_rtt: Option<Duration>,
}

#[derive(Debug)]
pub(crate) struct WaitingForOffline;

impl std::fmt::Display for WaitingForOffline {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("房间当前不可接管")
    }
}

impl std::error::Error for WaitingForOffline {}

#[derive(Debug)]
pub(crate) struct InvalidTunnelTicket;

impl std::fmt::Display for InvalidTunnelTicket {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("DM隧道票据与启动账号或房间不符")
    }
}

impl std::error::Error for InvalidTunnelTicket {}

impl Election {
    pub(crate) fn new(mut identity: Identity, host: Uuid) -> Result<Self> {
        identity.configure_election(host)?;
        let route = Route::new(&identity)?;
        Ok(Self {
            identity,
            host,
            route,
            last_rtt: None,
        })
    }

    pub(crate) fn offline_version(&mut self, check: &dyn Fn() -> Result<()>) -> Result<Version> {
        self.read_version(check, false)
    }

    pub(crate) fn owner_version(&mut self, check: &dyn Fn() -> Result<()>) -> Result<Version> {
        self.read_version(check, true)
    }

    pub(crate) async fn tunnel_ticket(&self) -> Result<String> {
        let ticket = self.identity.tunnel_ticket(self.host).await?;
        // The gateway authenticates the signature. Reject a misbound ticket
        // before sending it over the tunnel.
        let (claims, signature) = ticket.split_once('.').ok_or(InvalidTunnelTicket)?;
        ensure!(
            !signature.is_empty() && !signature.contains('.'),
            InvalidTunnelTicket
        );
        let bytes = URL_SAFE_NO_PAD
            .decode(claims)
            .map_err(|_| InvalidTunnelTicket)?;
        let payload: Value = serde_json::from_slice(&bytes).map_err(|_| InvalidTunnelTicket)?;
        ensure!(
            payload["aud"] == "tunnel"
                && payload["sub"] == self.identity.account_id.to_string()
                && payload["room"] == self.host.to_string(),
            InvalidTunnelTicket
        );
        Ok(ticket)
    }

    pub(super) fn host_info(&mut self, check: &dyn Fn() -> Result<()>) -> Result<Value> {
        let reply = self.send(
            Request {
                method: Method::Get,
                path: format!("/hosts/{}", self.host),
                body: Body::Empty,
                timeout: Duration::from_secs(60),
                authenticated: true,
            },
            check,
        )?;
        ensure!(reply["code"] == 0, "无法获取房间权威版本");
        let data = &reply["data"];
        ensure!(data["id"] == self.host.to_string(), "DM房间编号与请求不符");
        Ok(data.clone())
    }

    fn read_version(
        &mut self,
        check: &dyn Fn() -> Result<()>,
        owner_only: bool,
    ) -> Result<Version> {
        let data = self.host_info(check)?;
        if owner_only {
            ensure!(
                data["lastHostId"] == self.identity.account_id.to_string(),
                "当前账号不是上一次房主"
            );
        }
        if matches!(
            data["state"].as_str(),
            Some("Online" | "Leaving" | "Unavailable")
        ) {
            return Err(WaitingForOffline.into());
        }
        ensure!(
            data["state"] == "Offline" && data["gamePort"].is_null(),
            "房间当前不可接管"
        );
        serde_json::from_value(json!({
            "sequence": data["checkpointSequence"],
            "cycleId": data["checkpointCycleId"],
            "manifestSha1": data["checkpointManifestSha1"],
        }))
        .context("房间存档版本无效")
    }

    fn validate(&self, request: &Request<'_>) -> Result<()> {
        let host = format!("/hosts/{}", self.host);
        let valid_id = |prefix: &str| {
            request.path.strip_prefix(prefix).is_some_and(|id| {
                Uuid::parse_str(id).is_ok_and(|uuid| !uuid.is_nil() && uuid.to_string() == id)
            })
        };
        let valid = match (request.method, &request.body, request.authenticated) {
            (Method::Get, Body::Empty, false) => request.path == "/info",
            (Method::Get, Body::Empty, true) => request.path == host,
            (Method::Post, Body::Json(_), true) => request.path == format!("{host}/takeover"),
            (Method::Put, Body::Json(_), true) => valid_id(&format!("{host}/candidates/")),
            (Method::Put | Method::Delete, Body::Empty, true) => {
                valid_id(&format!("{host}/takeover/"))
            }
            (Method::Post, Body::Probe(size), true) => {
                *size == 512 * 1024 && request.path == "/speedtest/upload"
            }
            _ => false,
        };
        ensure!(valid, "DM接管请求与当前房间不符");
        Ok(())
    }

    async fn exchange(
        &self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<(Value, Option<Duration>)> {
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Delete => reqwest::Method::DELETE,
        };
        let deadline = tokio::time::Instant::now() + request.timeout;
        let mut refreshed = false;
        loop {
            check()?;
            let ticket = if request.authenticated {
                Some(self.identity.bound_api_ticket().await?)
            } else {
                None
            };
            let started = Instant::now();
            let attempts = Cell::new(0);
            let build = |url| {
                attempts.set(attempts.get() + 1);
                let builder = self
                    .identity
                    .server
                    .clients.api()
                    .request(method.clone(), url)
                    .timeout(deadline.saturating_duration_since(tokio::time::Instant::now()))
                    .header(header::ACCEPT_ENCODING, "identity");
                match &ticket {
                    Some(ticket) => builder.bearer_auth(ticket),
                    None => builder,
                }
            };
            let mut response = if request.method == Method::Get {
                self.route.read(&request.path, check, build).await?
            } else {
                let target = self.route.write(&request.path)?;
                let builder = build(target.url.clone());
                let builder = match request.body {
                    Body::Empty => builder,
                    Body::Json(body) => builder.json(body),
                    Body::Probe(size) => {
                        let mut bytes = vec![0; size];
                        OsRng
                            .try_fill_bytes(&mut bytes)
                            .map_err(|error| anyhow::anyhow!("DM测速数据生成失败，{error}"))?;
                        builder
                            .header(header::CONTENT_TYPE, "application/octet-stream")
                            .body(bytes)
                    }
                };
                check()?;
                self.route
                    .finish_write(target, crate::http::send_dm(builder).await.map_err(Into::into))
                    .await?
            };
            if response.status() == StatusCode::UNAUTHORIZED {
                if let Some(ticket) = ticket {
                    self.identity.invalidate_api_ticket(&ticket).await;
                    if !refreshed && tokio::time::Instant::now() < deadline {
                        refreshed = true;
                        continue;
                    }
                }
                anyhow::bail!("DM接管账号验证失败");
            }
            let status = response.status();
            if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
                return Err(super::transport::TemporaryFailure.into());
            }
            let bytes = self.route.bounded(&mut response, MAX_REPLY).await?;
            let envelope: Value = serde_json::from_slice(&bytes).context("DM接管响应无效")?;
            ensure!(
                envelope["code"].is_i64() && (status == StatusCode::OK || envelope["code"] != 0),
                "DM接管响应状态无效"
            );
            let lightweight = request.path == "/info" || request.path.contains("/candidates/");
            let rtt = (lightweight && !refreshed && attempts.get() == 1 && envelope["code"] == 0)
                .then(|| started.elapsed());
            return Ok((envelope, rtt));
        }
    }
}

impl Transport for Election {
    fn send(&mut self, request: Request<'_>, check: &dyn Fn() -> Result<()>) -> Result<Value> {
        self.last_rtt = None;
        self.validate(&request)?;
        let (reply, rtt) = prefetch::wait(check, self.exchange(request, check))?;
        check()?;
        self.last_rtt = rtt;
        Ok(reply)
    }

    fn last_rtt(&self, _: Duration) -> Option<Duration> {
        self.last_rtt
    }

    fn environment(&self) -> Option<String> {
        self.identity
            .managed
            .then(|| self.route.environment())
            .flatten()
    }
}

#[cfg(test)]
pub(crate) fn download(
    identity: Identity,
    root: &Path,
    host: Uuid,
    candidate: Uuid,
    stop: Cancellation,
) -> Result<Version> {
    prefetch::takeover(identity, root, host, candidate, stop)
}

#[cfg(test)]
mod tests;
