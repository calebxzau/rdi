use crate::api::server::ServerApi;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;

const REFRESH_AFTER: Duration = Duration::from_secs(15 * 60);
const USABLE_FOR: Duration = Duration::from_secs(29 * 60);

/// A game keeps the startup account even after another account signs in to the launcher.
#[derive(Clone)]
pub(crate) struct Identity {
    pub account_id: Uuid,
    pub origin: String,
    pub(super) server: ServerApi,
    pub(crate) prefetch_host: Option<Uuid>,
    pub(crate) managed: bool,
    pub(crate) launcher_tunnel: bool,
    pub(super) master_route: Option<String>,
    pub(super) production: bool,
    pub(super) master_failed: Arc<super::transport::MasterHealth>,
    pub(super) tunnel_gateway: Option<String>,
    pub(super) managed_root: Option<PathBuf>,
    tickets: Arc<Tickets>,
}

// P3–P5 consume the startup account's tickets. Launcher host management uses
// the same cache and issuance functions with its own signed-in client.
#[allow(dead_code)]
impl Identity {
    pub fn new(server: &ServerApi) -> Result<Self> {
        Ok(Self {
            account_id: server.account_uuid()?,
            origin: format!("{}/", server.dm_base()?),
            server: server.at(&server.base()),
            prefetch_host: None,
            managed: false,
            launcher_tunnel: false,
            master_route: None,
            production: false,
            master_failed: Arc::default(),
            tunnel_gateway: None,
            managed_root: None,
            tickets: Arc::default(),
        })
    }

    pub(crate) fn select_tunnel(&mut self) -> Result<()> {
        ensure!(
            self.managed && self.managed_root.is_some(),
            "启动器隧道需要启用启动器托管"
        );
        self.launcher_tunnel = true;
        if cfg!(debug_assertions) && !self.production {
            self.tunnel_gateway = std::env::var("RDI_DM_TUNNEL_GATEWAY").ok();
        }
        Ok(())
    }

    pub async fn api_ticket(&self) -> Result<String> {
        if self.prefetch_host.is_some() || self.managed {
            return self.bound_api_ticket().await;
        }
        self.tickets.api(&self.server).await
    }

    pub(super) async fn bound_api_ticket(&self) -> Result<String> {
        let ticket = self.tickets.api(&self.server).await?;
        if let Err(error) = check_account_ticket(&ticket, self.account_id) {
            self.tickets.invalidate(&ticket).await;
            return Err(error);
        }
        Ok(ticket)
    }

    pub async fn invalidate_api_ticket(&self, rejected: &str) {
        self.tickets.invalidate(rejected).await;
    }

    // The game has its own API cache and invalidates on 401. Always obtain a
    // fresh ticket so its cache never extends an older launcher's lifetime.
    pub(super) async fn game_ticket(&self, aud: &str, host: Option<Uuid>) -> Result<String> {
        let audience = match (aud, host) {
            ("api", None) => Audience::Api,
            ("tunnel", Some(id)) => Audience::Tunnel(id),
            ("join", Some(id)) => Audience::Join(id),
            _ => bail!("DM票据用途或房间不符"),
        };
        let ticket = issue(&self.server, audience).await?;
        check_ticket(&ticket, self.account_id, aud, host)?;
        Ok(ticket)
    }

    pub async fn tunnel_ticket(&self, host: Uuid) -> Result<String> {
        issue(&self.server, Audience::Tunnel(host)).await
    }

    pub async fn join_ticket(&self, host: Uuid) -> Result<String> {
        issue(&self.server, Audience::Join(host)).await
    }
}

/// A mismatched login must not populate another player's local cache. The
/// service still authenticates the ticket before returning any world data.
fn check_account_ticket(ticket: &str, account: Uuid) -> Result<()> {
    check_ticket(ticket, account, "api", None)
}

fn check_ticket(ticket: &str, account: Uuid, aud: &str, host: Option<Uuid>) -> Result<()> {
    let (claims, signature) = ticket.split_once('.').context("DM票据格式无效")?;
    ensure!(
        !signature.is_empty() && !signature.contains('.'),
        "DM票据格式无效"
    );
    let bytes = URL_SAFE_NO_PAD.decode(claims).context("DM票据格式无效")?;
    let payload: Value = serde_json::from_slice(&bytes).context("DM票据格式无效")?;
    ensure!(
        payload["aud"] == aud && payload["room"] == json!(host),
        "DM票据用途不符"
    );
    ensure!(
        payload["sub"] == account.to_string(),
        "DM票据与启动账号不符"
    );
    Ok(())
}

#[derive(Default)]
pub(crate) struct Tickets(Mutex<Option<Cached>>);

struct Cached {
    value: String,
    issued: Instant,
}

impl Tickets {
    pub async fn api(&self, server: &ServerApi) -> Result<String> {
        let mut cached = self.0.lock().await;
        if let Some(ticket) = cached
            .as_ref()
            .filter(|ticket| ticket.issued.elapsed() < REFRESH_AFTER)
        {
            return Ok(ticket.value.clone());
        }

        let issued = Instant::now();
        match issue(server, Audience::Api).await {
            Ok(value) => {
                *cached = Some(Cached {
                    value: value.clone(),
                    issued,
                });
                Ok(value)
            }
            Err(error) if error.is::<LoginExpired>() => {
                *cached = None;
                Err(error)
            }
            Err(error) => {
                let Some(ticket) = cached
                    .as_ref()
                    .filter(|ticket| ticket.issued.elapsed() < USABLE_FOR)
                else {
                    *cached = None;
                    return Err(error);
                };
                tracing::warn!(%error, "DM票据暂时无法刷新，继续使用现有票据");
                Ok(ticket.value.clone())
            }
        }
    }

    /// A delayed 401 only invalidates the ticket used by that request.
    pub async fn invalidate(&self, rejected: &str) {
        let mut cached = self.0.lock().await;
        if cached
            .as_ref()
            .is_some_and(|ticket| ticket.value == rejected)
        {
            *cached = None;
        }
    }
}

enum Audience {
    Api,
    Tunnel(Uuid),
    Join(Uuid),
}

impl Audience {
    fn body(self) -> Value {
        match self {
            Self::Api => json!({"aud": "api"}),
            Self::Tunnel(host) => json!({"aud": "tunnel", "room": host}),
            Self::Join(host) => json!({"aud": "join", "room": host}),
        }
    }
}

#[derive(Debug)]
pub(super) struct LoginExpired;

impl std::fmt::Display for LoginExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("登录已过期，请重新登录RDI启动器后再试")
    }
}

impl std::error::Error for LoginExpired {}

async fn issue(server: &ServerApi, audience: Audience) -> Result<String> {
    #[derive(Deserialize)]
    struct Response {
        code: i32,
        msg: Option<String>,
        data: Option<String>,
    }

    let url = Url::parse(&server.api_url("/player/dm-ticket"))?;
    let payload = audience.body();
    let send = |token: String| {
        server
            .http
            .post(url.clone())
            .bearer_auth(token)
            .json(&payload)
            .timeout(Duration::from_secs(10))
            .send()
    };
    let login_error = |error: anyhow::Error| -> anyhow::Error {
        if server.renewal_backoff_active() || super::transport::transient(&error) {
            error.context(super::transport::TemporaryFailure)
        } else {
            LoginExpired.into()
        }
    };
    let jwt = server.current_jwt().await.map_err(login_error)?;
    ensure!(!jwt.trim().is_empty() && jwt != "0", LoginExpired);
    let mut response = send(jwt.clone()).await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        server.renew_after_401(&jwt).await.map_err(login_error)?;
        response = send(server.current_jwt().await.map_err(login_error)?).await?;
    }
    ensure!(
        !response.status().is_redirection(),
        "DM票据签发地址被重定向"
    );
    ensure!(response.url() == &url, "DM票据签发地址被重定向");
    let status = response.status();
    ensure!(status != StatusCode::UNAUTHORIZED, LoginExpired);
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(super::transport::TemporaryFailure.into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= 16 * 1024 - bytes.len(), "DM票据响应过大");
        bytes.extend_from_slice(&chunk);
    }
    let body: Response =
        serde_json::from_slice(&bytes).with_context(|| format!("账号服务返回HTTP{status}"))?;
    if status != StatusCode::OK || body.code != 0 {
        bail!(
            "{}",
            body.msg
                .filter(|msg| !msg.trim().is_empty())
                .unwrap_or_else(|| format!("账号服务返回HTTP{status}"))
        );
    }
    body.data
        .filter(|value| !value.trim().is_empty())
        .context("账号服务没有返回票据")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::server::tests::mock;

    const SECOND: &str = "6b36ec80c0804a2bd5000001";

    #[tokio::test]
    async fn concurrent_api_calls_share_a_ticket_from_the_startup_account() {
        let (server, request) = mock(
            "200 OK",
            Some("application/json"),
            r#"{"code":0,"data":"first"}"#,
            None,
        )
        .await;
        let identity = Identity::new(&server).unwrap();
        let (other, second_request) = mock(
            "200 OK",
            Some("application/json"),
            r#"{"code":0,"data":"second"}"#,
            None,
        )
        .await;
        let uuid = Uuid::parse_str("01a2ce8b-d541-7345-8abc-5f23ac19105f").unwrap();
        let other = ServerApi::with_token(&other.base(), "second-account-token")
            .with_dm_origin(&other.base())
            .with_identity(SECOND, uuid);
        let next = Identity::new(&other).unwrap();
        server.switch_base(&other.base());

        let (a, b) = tokio::join!(identity.api_ticket(), identity.api_ticket());
        assert_eq!(a.unwrap(), "first");
        assert_eq!(b.unwrap(), "first");
        assert_eq!(next.api_ticket().await.unwrap(), "second");
        assert_eq!(identity.origin, format!("{}/", server.dm_base().unwrap()));
        assert_eq!(next.account_id, uuid);
        assert_ne!(identity.account_id, next.account_id);
        assert!(
            request
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization: bearer fake-token")
        );
        assert!(
            second_request
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization: bearer second-account-token")
        );
    }

    #[tokio::test]
    async fn temporary_issuer_failure_and_unauthorized_have_different_outcomes() {
        let tickets = Tickets::default();
        for (status, age, succeeds) in [
            ("503 Service Unavailable", REFRESH_AFTER, true),
            ("503 Service Unavailable", USABLE_FOR, false),
            ("401 Unauthorized", REFRESH_AFTER, false),
        ] {
            *tickets.0.lock().await = Some(Cached {
                value: "cached".into(),
                issued: Instant::now() - age,
            });
            let (server, request) = mock(status, None, "", None).await;
            let result = tickets.api(&server).await;
            request.await.unwrap();
            assert_eq!(result.is_ok(), succeeds);
            assert_eq!(tickets.0.lock().await.is_some(), succeeds);
            if status.starts_with("401") {
                assert!(result.unwrap_err().is::<LoginExpired>());
            }
        }

        *tickets.0.lock().await = Some(Cached {
            value: "new".into(),
            issued: Instant::now(),
        });
        tickets.invalidate("old").await;
        assert!(tickets.0.lock().await.is_some());
        tickets.invalidate("new").await;
        assert!(tickets.0.lock().await.is_none());
    }

    #[tokio::test]
    async fn tunnel_and_join_tickets_are_requested_for_their_host_every_time() {
        let host = Uuid::now_v7();
        let other_host = Uuid::now_v7();
        for (aud, host) in [("tunnel", host), ("tunnel", host), ("join", other_host)] {
            let (server, request) = mock(
                "200 OK",
                Some("application/json"),
                r#"{"code":0,"data":"room-ticket"}"#,
                None,
            )
            .await;
            let identity = Identity::new(&server).unwrap();
            let ticket = if aud == "tunnel" {
                identity.tunnel_ticket(host).await
            } else {
                identity.join_ticket(host).await
            };
            assert_eq!(ticket.unwrap(), "room-ticket");
            let raw = request.await.unwrap();
            let (_, body) = raw.split_once("\r\n\r\n").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(body).unwrap(),
                json!({"aud": aud, "room": host})
            );
        }
    }
}
