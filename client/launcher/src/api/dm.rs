mod owner_chunks;

use super::Client;
use super::dm_route::{self, Attempt, DmResponse};
use super::server::ServerApi;
pub(super) use crate::dm::identity::Tickets;
use anyhow::{Context, Result, bail};
use reqwest::{Method, RequestBuilder, Response, StatusCode};
use hyper::body::Bytes;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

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
    Guest,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub id: Uuid,
    pub name: String,
    pub state: State,
    pub creator_id: Uuid,
    pub role: Role,
    #[serde(default)]
    pub is_public: bool,
    pub modpack_id: Uuid,
    pub pack_ver: String,
    #[serde(default)]
    pub modpack_source: rdi_modpack::Source,
    pub modpack_version_id: Option<Uuid>,
    pub modpack_rev_id: Option<i32>,
    /// Only the list endpoint includes the membership count.
    #[serde(default)]
    pub member_count: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicHostPage {
    pub items: Vec<Host>,
    pub next_before: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryPage {
    pub items: Vec<DirectoryEntry>,
    pub next_before: Option<Uuid>,
}

impl From<PublicHostPage> for DirectoryPage {
    fn from(page: PublicHostPage) -> Self {
        Self {
            items: page.items.into_iter().map(DirectoryEntry::Accessible).collect(),
            next_before: page.next_before,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "DirectoryRow")]
pub enum DirectoryEntry {
    Accessible(Host),
    Locked { id: Uuid, name: String },
}

impl DirectoryEntry {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Accessible(host) => host.id,
            Self::Locked { id, .. } => *id,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum DirectoryRow {
    Accessible(Host),
    Locked {
        id: Uuid,
        name: String,
        #[serde(rename = "isPublic")]
        is_public: bool,
        role: String,
    },
}

impl TryFrom<DirectoryRow> for DirectoryEntry {
    type Error = &'static str;

    fn try_from(row: DirectoryRow) -> Result<Self, Self::Error> {
        match row {
            DirectoryRow::Accessible(host) if host.is_public || host.role != Role::Guest => Ok(Self::Accessible(host)),
            DirectoryRow::Locked { id, name, is_public: false, role } if role == "LOCKED" => Ok(Self::Locked { id, name }),
            _ => Err("房间目录权限信息无效"),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct HostDetail {
    #[serde(flatten)]
    pub host: Host,
    takeover: Option<String>,
}

impl HostDetail {
    pub fn is_idle(&self) -> bool {
        self.host.state == State::Offline && self.takeover.is_none()
    }
}

impl Host {
    pub fn can_view_members(&self) -> bool {
        matches!(self.role, Role::Owner | Role::Member)
    }

    pub fn revision(&self) -> Result<Option<rdi_modpack::Revision>> {
        rdi_modpack::Revision::from_host(self.modpack_source, self.modpack_id, self.modpack_version_id, self.modpack_rev_id)
    }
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
    async fn dm_endpoints(&self) -> Result<(String, Option<String>)> {
        #[cfg(test)]
        if let Some(base) = &self.test_dm_base {
            return Ok((base.clone(), None));
        }
        Ok((self.server().dm_base()?, self.server().dm_entry().await?.master))
    }

    async fn dm_request<T: DeserializeOwned>(&self, method: Method, path: &str, body: Option<Value>) -> Result<Option<T>> {
        let server = self.server();
        let (direct, selected) = self.dm_endpoints().await?;
        let base = selected.as_deref().unwrap_or(&direct);
        let build = |base: &str, ticket: &str| {
            let request = server.clients.api().request(method.clone(), format!("{base}{path}")).timeout(Duration::from_secs(10));
            let request = if let Some(body) = &body { request.json(body) } else { request };
            request.bearer_auth(ticket)
        };
        let mut ticket = self.dm_tickets.api(server).await?;
        let (base, mut response) = send(server, &method, base, &direct, |base| build(base, &ticket)).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            self.dm_tickets.invalidate(&ticket).await;
            if method == Method::GET {
                ticket = self.dm_tickets.api(server).await?;
                (_, response) = send(server, &method, base, &direct, |base| build(base, &ticket)).await?;
                if response.status() == StatusCode::UNAUTHORIZED {
                    self.dm_tickets.invalidate(&ticket).await;
                }
            }
        }
        let response = response.json::<Envelope<T>>().await?;
        if response.code != 0 {
            bail!("{}", response.msg);
        }
        Ok(response.data)
    }

    /// All pack URLs are relative to the selected DM master. Only replay on an
    /// explicit authentication or rate rejection, never on a write with unknown status.
    pub(crate) async fn pack_transfer(&self, method: Method, path: &str, data: Option<&[u8]>) -> Result<Transfer> {
        anyhow::ensure!(path.starts_with("/modpacks/") || path == "/modpacks" || path.starts_with("/modpacks?"), "整合包接口无效");
        let (direct, selected) = self.dm_endpoints().await?;
        let mut base = selected.as_deref().unwrap_or(&direct);
        let mut refreshed = false;
        let mut retries = 0;
        loop {
            let ticket = self.dm_tickets.api(self.server()).await?;
            let (used, response) = send(self.server(), &method, base, &direct, |base| {
                let request = self.server().clients.api().request(method.clone(), format!("{base}{path}"))
                    .timeout(Duration::from_secs(180)).bearer_auth(&ticket);
                match data {
                    None => request,
                    Some(bytes) => request.header(reqwest::header::CONTENT_TYPE,
                        if method == Method::PUT { "application/octet-stream" } else { "application/json" })
                        .body(bytes.to_vec()),
                }
            }).await?;
            if response.status() == StatusCode::TOO_MANY_REQUESTS && retries < 3 {
                retries += 1;
                let seconds = response.headers().get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()?.parse::<u64>().ok()).unwrap_or(1).clamp(1, 10);
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                base = used;
                continue;
            }
            if response.status() != StatusCode::UNAUTHORIZED {
                response.error_for_status_ref()?;
                return Ok(response);
            }
            self.dm_tickets.invalidate(&ticket).await;
            if refreshed { bail!("登录已失效，请重新登录"); }
            refreshed = true;
            base = used;
        }
    }

    pub(crate) async fn pack_request<T: DeserializeOwned>(&self, method: Method, path: &str, data: Option<&[u8]>) -> Result<T> {
        let response = self.pack_transfer(method, path, data).await?.json::<Envelope<T>>().await?;
        if response.code != 0 { bail!("{}", response.msg); }
        response.data.context("整合包响应缺少数据")
    }

    pub async fn dm_hosts(&self) -> Result<Vec<Host>> {
        self.dm_request(Method::GET, "/hosts", None).await?.context("房间列表缺少数据")
    }

    pub async fn dm_public_hosts(&self, before: Option<Uuid>, limit: u32) -> Result<PublicHostPage> {
        self.dm_page("public", before, limit).await
    }

    pub async fn dm_directory(&self, before: Option<Uuid>, limit: u32) -> Result<DirectoryPage> {
        let page: DirectoryPage = self.dm_page("directory", before, limit).await?;
        anyhow::ensure!(page.next_before.is_none_or(|next| before.is_none_or(|old| next < old)), "房间目录分页游标无效");
        let mut ids = std::collections::HashSet::new();
        anyhow::ensure!(page.items.iter().all(|item| ids.insert(item.id())), "房间目录出现重复房间");
        Ok(page)
    }

    async fn dm_page<T: DeserializeOwned>(&self, endpoint: &str, before: Option<Uuid>, limit: u32) -> Result<T> {
        let mut path = format!("/hosts/{endpoint}?limit={limit}");
        if let Some(before) = before {
            path.push_str(&format!("&before={before}"));
        }
        self.dm_request(Method::GET, &path, None).await?.context("房间列表缺少数据")
    }

    pub async fn dm_host(&self, id: Uuid) -> Result<Host> {
        Ok(self.dm_host_detail(id).await?.host)
    }

    pub(crate) async fn dm_host_detail(&self, id: Uuid) -> Result<HostDetail> {
        let detail: HostDetail = self.dm_request(Method::GET, &format!("/hosts/{id}"), None).await?.context("房间详情缺少数据")?;
        anyhow::ensure!(detail.host.id == id, "DM房间编号与请求不符");
        Ok(detail)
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

    pub async fn dm_set_public(&self, id: Uuid, is_public: bool) -> Result<()> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Updated {
            id: Uuid,
            is_public: bool,
        }
        let updated: Updated = self.dm_request(Method::PATCH, &format!("/hosts/{id}"), Some(json!({ "isPublic": is_public })))
            .await?.context("房间公开状态更新缺少数据")?;
        anyhow::ensure!(updated.id == id && updated.is_public == is_public, "服务器返回的房间公开状态与请求不符");
        Ok(())
    }

    pub async fn dm_delete(&self, id: Uuid) -> Result<()> {
        self.dm_request::<Value>(Method::DELETE, &format!("/hosts/{id}"), None).await?;
        Ok(())
    }
}

pub(crate) struct Transfer {
    attempt: Option<Attempt>,
    body: DmResponse,
}

impl std::ops::Deref for Transfer {
    type Target = Response;

    fn deref(&self) -> &Response {
        &self.body.response
    }
}

impl Transfer {
    pub(crate) async fn chunk(&mut self) -> Result<Option<Bytes>> {
        let result = self.body.chunk().await;
        if let Some(attempt) = &self.attempt {
            match &result {
                Ok(None) => attempt.received(),
                Err(_) => attempt.failed(Instant::now()),
                Ok(Some(_)) => {}
            }
        }
        Ok(result?)
    }

    async fn json<T: DeserializeOwned>(mut self) -> Result<T> {
        self.error_for_status_ref()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            bytes.extend_from_slice(&chunk);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
}

async fn send<'a>(
    server: &ServerApi,
    method: &Method,
    base: &'a str,
    direct: &'a str,
    build: impl Fn(&str) -> RequestBuilder,
) -> Result<(&'a str, Transfer)> {
    let read = *method == Method::GET;
    let mut attempt = (base != direct)
        .then(|| server.dm_routes.attempt(base, read, Instant::now()))
        .flatten();
    loop {
        let used = if attempt.is_some() { base } else { direct };
        let response = match crate::http::send_dm(build(used)).await {
            Ok(response) => response,
            Err(error) => {
                if error.is_builder() {
                    return Err(error.into());
                }
                if let Some(failed) = attempt.take() {
                    failed.failed(Instant::now());
                    // A connection failure precedes transmission of the request.
                    if read || error.is_connect() {
                        continue;
                    }
                }
                return Err(error.into());
            }
        };
        let binary = response.status().is_success()
            && response.url().path().contains("/blobs/")
            && response.headers().get(reqwest::header::CONTENT_TYPE)
                .is_some_and(|v| v == "application/octet-stream");
        match dm_route::inspect(response, binary).await {
            Ok(body) => {
                if !body.response.status().is_success() && let Some(attempt) = &attempt {
                    attempt.received();
                }
                return Ok((used, Transfer { attempt, body }));
            }
            Err(error) => {
                if let Some(failed) = attempt.take() {
                    failed.failed(Instant::now());
                    if read {
                        continue;
                    }
                }
                return Err(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::server::tests::mock;

    #[tokio::test]
    async fn directory_keeps_private_placeholders_out_of_host_decoding() {
        let (server, ticket) = mock("200 OK", None, r#"{"code":0,"data":"ticket"}"#, None).await;
        let mut api = Client::for_test(server, "66a000000000000000000001", "player");
        let before = Uuid::from_u128(3);
        let locked = json!({"id": Uuid::from_u128(2), "name": "hidden", "isPublic": false, "role": "LOCKED"});
        let owner = json!({
            "id": Uuid::from_u128(1), "creatorId": Uuid::nil(), "name": "world", "state": "Offline",
            "role": "OWNER", "isPublic": false, "modpackId": Uuid::nil(), "packVer": "1"
        });
        let body = json!({"code": 0, "msg": "", "data": {"items": [locked, owner], "nextBefore": Uuid::from_u128(1)}});
        let (master, request) = mock("200 OK", None, &body.to_string(), None).await;
        api.test_dm_base = Some(master.base());
        let page = api.dm_directory(Some(before), 2).await.unwrap();
        assert_eq!(page.next_before, Some(Uuid::from_u128(1)));
        assert!(matches!(&page.items[0], DirectoryEntry::Locked { name, .. } if name == "hidden"));
        assert!(matches!(&page.items[1], DirectoryEntry::Accessible(host) if host.role == Role::Owner && !host.is_public));
        assert!(request.await.unwrap().starts_with(&format!("GET /hosts/directory?limit=2&before={before} HTTP/")));
        ticket.await.unwrap();

        assert!(serde_json::from_value::<Host>(locked.clone()).is_err());
        let mut invalid = locked;
        invalid["isPublic"] = json!(true);
        assert!(serde_json::from_value::<DirectoryEntry>(invalid).is_err());
        let mut private_guest = owner;
        private_guest["role"] = json!("GUEST");
        assert!(serde_json::from_value::<DirectoryEntry>(private_guest).is_err());
    }

    #[tokio::test]
    async fn public_hosts_use_cursor_and_guest_role() {
        let (server, ticket) = mock("200 OK", None, r#"{"code":0,"data":"ticket"}"#, None).await;
        let mut api = Client::for_test(server, "66a000000000000000000001", "player");
        let before = Uuid::from_u128(3);
        let id = Uuid::from_u128(2);
        let body = json!({"code": 0, "msg": "", "data": {
            "items": [{
                "id": id, "creatorId": Uuid::nil(), "name": "world", "state": "Offline",
                "role": "GUEST", "isPublic": true, "modpackId": Uuid::nil(), "packVer": "1"
            }],
            "nextBefore": id
        }});
        let (master, request) = mock("200 OK", None, &body.to_string(), None).await;
        api.test_dm_base = Some(master.base());
        let page = api.dm_public_hosts(Some(before), 20).await.unwrap();
        assert_eq!(page.next_before, Some(id));
        assert_eq!(page.items[0].role, Role::Guest);
        assert!(page.items[0].is_public);
        assert!(!page.items[0].can_view_members());
        assert!(request.await.unwrap().starts_with(&format!("GET /hosts/public?limit=20&before={before} HTTP/")));
        ticket.await.unwrap();

        let mut legacy = body["data"]["items"][0].clone();
        legacy["role"] = json!("MEMBER");
        legacy.as_object_mut().unwrap().remove("isPublic");
        let host: Host = serde_json::from_value(legacy).unwrap();
        assert!(!host.is_public);
        assert!(host.can_view_members());
    }

    #[test]
    fn offline_host_is_busy_during_takeover() {
        let mut body = json!({
            "id": Uuid::nil(), "creatorId": Uuid::nil(), "name": "world", "state": "Offline",
            "role": "OWNER", "modpackId": Uuid::nil(), "packVer": "1"
        });
        let detail: HostDetail = serde_json::from_value(body.clone()).unwrap();
        assert!(detail.is_idle());
        for state in ["Electing", "Claimed"] {
            body["takeover"] = json!(state);
            let detail: HostDetail = serde_json::from_value(body.clone()).unwrap();
            assert!(!detail.is_idle());
        }
    }

    #[tokio::test]
    async fn changing_visibility_requires_matching_host_and_explicit_confirmation() {
        let (server, ticket) = mock("200 OK", None, r#"{"code":0,"data":"ticket"}"#, None).await;
        let mut api = Client::for_test(server, "66a000000000000000000001", "player");
        let id = Uuid::from_u128(1);
        for (data, accepted) in [
            (json!({"id": id, "isPublic": false}), true),
            (json!({"id": id}), false),
            (json!({"id": id, "isPublic": true}), false),
            (json!({"id": Uuid::nil(), "isPublic": false}), false),
        ] {
            let body = json!({"code": 0, "msg": "", "data": data});
            let (master, request) = mock("200 OK", None, &body.to_string(), None).await;
            api.test_dm_base = Some(master.base());
            assert_eq!(api.dm_set_public(id, false).await.is_ok(), accepted);
            let request = request.await.unwrap();
            assert!(request.starts_with(&format!("PATCH /hosts/{id} HTTP/")));
            assert!(request.ends_with(r#"{"isPublic":false}"#));
        }
        ticket.await.unwrap();
    }

    #[tokio::test]
    async fn dm_ui_write_falls_back_once_on_connection_refusal() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let master = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let (direct, request) = mock("200 OK", None, "{}", None).await;
        let origin = direct.base();
        let (used, mut response) = send(&direct, &Method::PATCH, &master, &origin, |base| {
            direct.clients.api().patch(format!("{base}/hosts/1")).body("payload")
        }).await.unwrap();
        assert_eq!(used, origin);
        assert_eq!(response.chunk().await.unwrap().unwrap(), &b"{}"[..]);
        let raw = request.await.unwrap();
        assert!(raw.starts_with("PATCH /hosts/1 HTTP/"));
        assert!(raw.ends_with("payload"));
        assert!(direct.dm_routes.attempt(&master, false, Instant::now()).is_none());
    }

    #[tokio::test]
    async fn dm_ui_write_does_not_retry_after_disconnect_or_business_rejection() {
        use crate::api::server::tests::read_request;
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        for reply in [
            "",
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\n\r\n{}",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let master = format!("http://{}", listener.local_addr().unwrap());
            let (direct, second) = mock("200 OK", None, "{}", None).await;
            let origin = direct.base();
            let first = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert!(read_request(&mut socket).await.ends_with("payload"));
                socket.write_all(reply.as_bytes()).await.unwrap();
            });
            let result = send(&direct, &Method::POST, &master, &origin, |base| {
                direct.clients.api().post(format!("{base}/hosts")).body("payload")
            }).await;
            first.await.unwrap();
            if reply.is_empty() {
                assert!(result.is_err());
            } else {
                let (used, response) = result.unwrap();
                assert_eq!(used, master);
                assert_eq!(response.status().as_str(), &reply[9..12]);
            }
            assert_eq!(direct.dm_routes.attempt(&master, false, Instant::now()).is_some(), !reply.is_empty());
            assert!(!second.is_finished());
            second.abort();
        }
    }

    #[tokio::test]
    async fn dm_ui_local_builder_error_releases_an_overdue_probe() {
        let (direct, request) = mock("200 OK", None, "{}", None).await;
        let origin = direct.base();
        let master = "http://127.0.0.1:1";
        let routes = &direct.dm_routes;
        let now = Instant::now();
        routes.attempt(master, false, now).unwrap().failed(now - Duration::from_secs(5 * 60));
        let result = send(&direct, &Method::GET, master, &origin, |base| {
            direct.clients.api().get(format!("{base}/hosts")).header("invalid header", "value")
        }).await;
        assert!(result.is_err());
        assert!(routes.attempt(master, true, now).is_some());
        assert!(routes.attempt(master, false, now).is_none());
        assert!(!request.is_finished());
        request.abort();
    }

    #[tokio::test]
    async fn dm_ui_stream_holds_probe_until_eof_and_ignores_late_disconnects() {
        use crate::api::server::tests::read_request;
        use tokio::{io::AsyncWriteExt, net::TcpListener};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let master = format!("http://{}", listener.local_addr().unwrap());
        let direct = ServerApi::with_token("http://127.0.0.1:1", "test");
        let origin = direct.base();
        let service = tokio::spawn(async move {
            for size in [8, 1, 1] {
                let (mut socket, _) = listener.accept().await.unwrap();
                assert!(read_request(&mut socket).await.starts_with("GET /modpacks/pack/blobs/hash "));
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {size}\r\nConnection: close\r\n\r\nx"
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let method = Method::GET;
        let read = || send(&direct, &method, &master, &origin, |base| {
            direct.clients.api().get(format!("{base}/modpacks/pack/blobs/hash"))
        });
        let (_, mut stale) = read().await.unwrap();
        let routes = &direct.dm_routes;
        let now = Instant::now();
        routes.attempt(&master, false, now).unwrap().failed(now - Duration::from_secs(5 * 60));
        let (_, cancelled) = read().await.unwrap();
        assert!(routes.attempt(&master, true, now).is_none());
        drop(cancelled);
        let (_, mut recovered) = read().await.unwrap();
        assert_eq!(recovered.chunk().await.unwrap().unwrap(), &b"x"[..]);
        assert!(routes.attempt(&master, false, now).is_none());
        assert!(recovered.chunk().await.unwrap().is_none());
        assert!(stale.chunk().await.unwrap().is_some());
        assert!(stale.chunk().await.is_err());
        assert!(routes.attempt(&master, false, now).is_some());
        service.await.unwrap();
    }

    #[tokio::test]
    async fn dm_ui_retries_html_reads_and_preserves_binary_blob_bytes() {
        let (accelerated, first) = mock("200 OK", None, "  <html>error", None).await;
        let (direct, second) = mock("200 OK", Some("application/octet-stream"), "<html>legitimate file", None).await;
        let (master, origin) = (accelerated.base(), direct.base());
        let (used, mut response) = send(&accelerated, &Method::GET, &master, &origin, |base| {
            accelerated.clients.api().get(format!("{base}/modpacks/pack/blobs/hash"))
        }).await.unwrap();
        assert_eq!(used, origin);
        assert!(first.await.unwrap().starts_with("GET /modpacks/pack/blobs/hash "));
        assert!(second.await.unwrap().starts_with("GET /modpacks/pack/blobs/hash "));
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.unwrap() {
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, b"<html>legitimate file");
    }

    #[tokio::test]
    async fn dm_ui_never_replays_a_write_after_an_html_response() {
        let (accelerated, first) = mock("200 OK", Some("text/html"), "error", None).await;
        let (direct, second) = mock("200 OK", None, "", None).await;
        let (master, origin) = (accelerated.base(), direct.base());
        let result = send(&accelerated, &Method::PUT, &master, &origin, |base| {
            accelerated.clients.api().put(format!("{base}/modpacks/pack"))
        }).await;
        assert!(result.is_err());
        assert!(first.await.unwrap().starts_with("PUT /modpacks/pack "));
        assert!(!second.is_finished());
        second.abort();
    }

    #[tokio::test]
    async fn dm_master_failover_replays_reads_without_replaying_unknown_writes() {
        for method in [Method::GET, Method::POST] {
            let (accelerated, first) = mock("504 Gateway Timeout", None, "", None).await;
            let (direct, second) = mock("200 OK", None, "", None).await;
            let (accelerated_base, direct_base) = (accelerated.base(), direct.base());
            let result = send(&accelerated, &method, &accelerated_base, &direct_base, |base| {
                accelerated.clients.api().request(method.clone(), format!("{base}/hosts"))
            }).await;
            assert!(first.await.unwrap().starts_with(&format!("{method} /hosts HTTP/")));
            if method == Method::GET {
                let (base, response) = result.unwrap();
                assert_eq!(base, direct_base);
                assert_eq!(response.status(), StatusCode::OK);
                assert!(second.await.unwrap().starts_with("GET /hosts HTTP/"));
            } else {
                assert!(result.is_err());
                assert!(!second.is_finished());
                second.abort();
            }
        }
    }
}
