use super::Client;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Tickets(Mutex<Option<(String, Instant)>>);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum State {
    Online,
    Leaving,
    Offline,
    Unavailable,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "房主在线",
            Self::Leaving => "正在保存",
            Self::Offline => "房主离线",
            Self::Unavailable => "状态未知",
        }
    }

    pub fn indicator(self) -> i32 {
        match self {
            Self::Online => 1,
            Self::Leaving => 2,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum Role {
    Owner,
    Member,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub id: Uuid,
    pub name: String,
    pub state: State,
    pub creator_id: Uuid,
    pub role: Role,
    pub modpack_id: Uuid,
    pub pack_ver: String,
    /// Only the list endpoint includes the membership count.
    #[serde(default)]
    pub member_count: Option<i64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub id: Uuid,
    pub name: String,
    pub role: Role,
    pub skin: String,
    pub is_slim: bool,
}

#[derive(Deserialize)]
struct Envelope<T> {
    code: i32,
    msg: String,
    data: Option<T>,
}

impl Client {
    async fn dm_ticket(&self, rejected: Option<&str>) -> Result<String> {
        let mut cached = self.dm_tickets.0.lock().await;
        if let Some((ticket, issued)) = cached.as_ref() {
            if Some(ticket.as_str()) != rejected && issued.elapsed() < Duration::from_secs(900) {
                return Ok(ticket.clone());
            }
        }
        let ticket: String = self.post("/player/dm-ticket", &json!({"aud": "api"})).await?;
        ensure!(!ticket.is_empty(), "房间服务登录失败");
        *cached = Some((ticket.clone(), Instant::now()));
        Ok(ticket)
    }

    async fn dm_request<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<T>> {
        let base = self.server().dm_base()?;
        #[cfg(test)]
        let base = self.test_dm_base.as_deref().unwrap_or(&base);
        let request = self.http.request(method, format!("{base}{path}")).timeout(Duration::from_secs(10));
        let request = if let Some(body) = body { request.json(&body) } else { request };
        let ticket = self.dm_ticket(None).await?;
        let response = request.try_clone().context("无法构建房间请求")?.bearer_auth(&ticket).send().await?;
        let response = if response.status() == StatusCode::UNAUTHORIZED {
            request.bearer_auth(self.dm_ticket(Some(&ticket)).await?).send().await?
        } else {
            response
        };
        let response = response.error_for_status()?.json::<Envelope<T>>().await?;
        if response.code != 0 {
            bail!("{}", response.msg);
        }
        Ok(response.data)
    }

    pub async fn dm_hosts(&self) -> Result<Vec<Host>> {
        self.dm_request(Method::GET, "/hosts", None).await?.context("房间列表缺少数据")
    }

    pub async fn dm_host(&self, id: Uuid) -> Result<Host> {
        self.dm_request(Method::GET, &format!("/hosts/{id}"), None).await?.context("房间详情缺少数据")
    }

    pub async fn dm_members(&self, id: Uuid) -> Result<Vec<Member>> {
        self.dm_request(Method::GET, &format!("/hosts/{id}/members"), None).await?.context("房间成员缺少数据")
    }

    pub async fn dm_invite(&self, id: Uuid, qq: &str) -> Result<()> {
        self.dm_request::<Value>(Method::POST, &format!("/hosts/{id}/members"), Some(json!({ "qq": qq }))).await?;
        Ok(())
    }

    pub async fn dm_remove_member(&self, id: Uuid, member: Uuid) -> Result<()> {
        self.dm_request::<Value>(Method::DELETE, &format!("/hosts/{id}/members/{member}"), None).await?;
        Ok(())
    }

    pub async fn dm_rename(&self, id: Uuid, name: &str) -> Result<()> {
        self.dm_request::<Value>(Method::PATCH, &format!("/hosts/{id}"), Some(json!({ "name": name }))).await?;
        Ok(())
    }

    pub async fn dm_delete(&self, id: Uuid) -> Result<()> {
        self.dm_request::<Value>(Method::DELETE, &format!("/hosts/{id}"), None).await?;
        Ok(())
    }
}
