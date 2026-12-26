//! Single-pass visitor download. The caller runs in a supervised blocking task.
//! Only a deliberately selected local debug game can opt into this adapter.
use super::identity::{Identity, LoginExpired};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use hyper::body::Bytes;
use rdi_dm::{
    client::{
        cache::{CachePaths, WorldPool},
        transfer::{self, Endpoint, Failure, Transport},
    },
    wire::Mode,
};
use reqwest::{Response, StatusCode, Url, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Read},
    path::Path,
    time::Duration,
};
use tokio::runtime::Handle;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Request {
    pub dm_session_id: Uuid,
    pub operation_id: Uuid,
    pub host_id: Uuid,
    pub candidate_id: Uuid,
}

fn loopback(url: &str) -> bool {
    Url::parse(url).is_ok_and(|url| {
        url.scheme() == "http"
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0)
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
    })
}

impl Identity {
    pub(crate) fn configure_managed(&mut self, game: &Path) -> Result<()> {
        if cfg!(debug_assertions)
            && let Some(path) = std::env::var_os("RDI_DM_MANAGED_GAME_DIR")
        {
            self.select_managed(game, Path::new(&path))?;
        }
        Ok(())
    }

    pub(crate) fn select_managed(&mut self, game: &Path, selected: &Path) -> Result<()> {
        ensure!(cfg!(debug_assertions), "启动器托管仅限本机调试实例");
        if !selected.is_absolute() || selected.canonicalize()? != game.canonicalize()? {
            return Ok(());
        }
        ensure!(
            self.prefetch_host.is_none(),
            "访客预下载与启动器托管不能同时启用"
        );
        self.configure_local_http()?;
        self.managed_root = Some(game.canonicalize()?);
        self.managed = true;
        Ok(())
    }

    pub(crate) fn configure_visitor(&mut self, host: Uuid, game: &Path) -> Result<()> {
        if cfg!(debug_assertions)
            && let Some(path) = std::env::var_os("RDI_DM_PREFETCH_GAME_DIR")
        {
            self.select_visitor(host, game, Path::new(&path))?;
        }
        Ok(())
    }

    fn select_visitor(&mut self, host: Uuid, game: &Path, selected: &Path) -> Result<()> {
        if !selected.is_absolute() || selected.canonicalize()? != game.canonicalize()? {
            return Ok(());
        }
        ensure!(!self.managed, "启动器托管与访客预下载不能同时启用");
        self.configure_local_http()?;
        self.prefetch_host = Some(host);
        Ok(())
    }

    fn configure_local_http(&mut self) -> Result<()> {
        ensure!(
            loopback(&self.origin) && loopback(&self.server.base()),
            "DM试验仅限本机测试服务"
        );
        self.server.http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .read_timeout(Duration::from_secs(30))
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(())
    }

    pub(super) fn configure_election(&mut self, host: Uuid) -> Result<()> {
        ensure!(
            self.prefetch_host.is_none() && !host.is_nil() && (self.managed || cfg!(test)),
            "接管试验需要独立的本机测试实例"
        );
        self.configure_local_http()
    }
}

pub(super) fn download(
    identity: Identity,
    root: &Path,
    req: Request,
    stop: Cancellation,
) -> Result<Value> {
    ensure!(
        identity.prefetch_host == Some(req.host_id) || identity.managed,
        "未启用此房间的访客预下载"
    );
    let paths = CachePaths::new(root, &identity.origin, identity.account_id, req.host_id)?;
    let cancel = stop.clone();
    let pool = WorldPool::open(paths, move || cancel.cancelled())?;
    let mut http = Download {
        identity,
        host: req.host_id,
        stop,
        lost: None,
    };
    let sample = transfer::sync(&pool, &mut http, req.candidate_id, Mode::Prefetch)?;
    if let Some(error) = sample.cleanup_error {
        tracing::warn!(%error, "房间缓存已确认，清理待重试");
    }
    Ok(json!({
        "confirmed":sample.manifest.version()?,
        "poll":sample.poll.as_secs(),
        "receivedBytes":sample.received_bytes,
        "downloadBps":sample.download_bps,
    }))
}

// Drive a single pending request or body chunk on the launcher's runtime.
// Dropping the future on cancellation also drops the in-flight socket reader.
pub(super) fn wait<T>(
    check: &dyn Fn() -> Result<()>,
    operation: impl Future<Output = Result<T>>,
) -> Result<T> {
    check()?;
    Handle::current().block_on(async {
        tokio::pin!(operation);
        loop {
            tokio::select! {
                result = &mut operation => return result,
                _ = tokio::time::sleep(Duration::from_millis(50)) => check()?,
            }
        }
    })
}

pub(super) struct Download {
    identity: Identity,
    host: Uuid,
    stop: Cancellation,
    lost: Option<Cancellation>,
}

impl Download {
    pub(super) fn for_takeover(
        mut identity: Identity,
        host: Uuid,
        stop: Cancellation,
        lost: Option<Cancellation>,
    ) -> Result<Self> {
        identity.configure_election(host)?;
        Ok(Self {
            identity,
            host,
            stop,
            lost,
        })
    }
}

#[cfg(test)]
pub(super) fn takeover(
    identity: Identity,
    root: &Path,
    host: Uuid,
    candidate: Uuid,
    stop: Cancellation,
) -> Result<rdi_dm::wire::Version> {
    ensure!(
        candidate.get_version_num() == 7 && candidate.get_variant() == uuid::Variant::RFC4122,
        "接管候选编号无效"
    );
    let mut http = Download::for_takeover(identity.clone(), host, stop.clone(), None)?;
    let paths = CachePaths::new(root, &identity.origin, identity.account_id, host)?;
    let cancel = stop.clone();
    let pool = WorldPool::open(paths, move || cancel.cancelled())?;
    let sample = transfer::sync(&pool, &mut http, candidate, Mode::Takeover)?;
    if let Some(error) = sample.cleanup_error {
        tracing::warn!(%error, "房间缓存已确认，清理待重试");
    }
    sample.manifest.version()
}

impl Transport for Download {
    type Body = Body;

    fn post(
        &mut self,
        host: Uuid,
        endpoint: Endpoint,
        data: &[u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Body> {
        check()?;
        ensure!(self.host == host, "房间已切换");
        let url = Url::parse(&self.identity.origin)?.join(&endpoint.path(host))?;
        let response = wait(&|| active(&self.stop, &self.lost), async {
            // Both v3 endpoints read state. A 401 can be retried once with a fresh ticket.
            for attempt in 0..=1 {
                let ticket = self.identity.bound_api_ticket().await.map_err(|error| {
                    if error.is::<LoginExpired>() {
                        error.context(unauthorized("LoginExpired"))
                    } else {
                        error
                    }
                })?;
                let mut response = self
                    .identity
                    .server
                    .http
                    .post(url.clone())
                    .bearer_auth(&ticket)
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .header(header::ACCEPT_ENCODING, "identity")
                    .timeout(Duration::from_secs(600))
                    .body(data.to_vec())
                    .send()
                    .await
                    .context(Failure::Interrupted)?;
                ensure!(response.url() == &url, "DM下载地址被重定向");
                let status = response.status();
                if status == StatusCode::OK {
                    return Ok(response);
                }
                if status == StatusCode::UNAUTHORIZED {
                    self.identity.invalidate_api_ticket(&ticket).await;
                    if attempt == 0 {
                        continue;
                    }
                    return Err(unauthorized("Unauthorized").into());
                }
                let retry_after = response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()?.parse().ok())
                    .map(Duration::from_secs);
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await.context(Failure::Interrupted)? {
                    if body.len() + chunk.len() > 8192 {
                        body.clear();
                        break;
                    }
                    body.extend_from_slice(&chunk);
                }
                let reason = serde_json::from_slice::<Value>(&body).ok().and_then(|v| {
                    v["reason"]
                        .as_str()
                        .or_else(|| v["data"]["reason"].as_str())
                        .map(str::to_owned)
                });
                return Err(Failure::Rejected {
                    status: status.as_u16(),
                    reason,
                    retry_after,
                }
                .into());
            }
            unreachable!()
        })?;
        Ok(Body {
            response,
            stop: self.stop.clone(),
            lost: self.lost.clone(),
            pending: Bytes::new(),
        })
    }
}

fn unauthorized(reason: &str) -> Failure {
    Failure::Rejected {
        status: StatusCode::UNAUTHORIZED.as_u16(),
        reason: Some(reason.to_owned()),
        retry_after: None,
    }
}

pub(super) struct Body {
    response: Response,
    stop: Cancellation,
    lost: Option<Cancellation>,
    pending: Bytes,
}

fn active(stop: &Cancellation, lost: &Option<Cancellation>) -> Result<()> {
    stop.check()?;
    ensure!(
        !lost.as_ref().is_some_and(Cancellation::cancelled),
        "接管资格已失效"
    );
    Ok(())
}

impl Read for Body {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.pending.is_empty() {
            let chunk = wait(&|| active(&self.stop, &self.lost), async {
                Ok(tokio::time::timeout(Duration::from_secs(30), self.response.chunk()).await??)
            })
            .map_err(io::Error::other)?;
            let Some(chunk) = chunk else {
                return Ok(0);
            };
            self.pending = chunk;
        }
        let count = buf.len().min(self.pending.len());
        buf[..count].copy_from_slice(&self.pending.split_to(count));
        Ok(count)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        api::server::ServerApi,
        dm::{capabilities, session::Session},
        test_dir::TestDir,
    };
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    use rdi_dm::wire::{Cache, File, Manifest, Object, Records, Reply, SyncRequest, write_world};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
        time::timeout,
    };

    pub(in crate::dm) fn account(server: &ServerApi) -> Identity {
        Identity::new(server, "66a000000000000000000001").unwrap()
    }

    pub(in crate::dm) fn ticket(account: Uuid, label: &str) -> String {
        let payload = json!({"sub": account, "aud":"api", "jti":label});
        format!("{}.test", URL_SAFE_NO_PAD.encode(payload.to_string()))
    }

    #[test]
    fn prefetch_requires_an_explicit_instance_and_local_account_and_origin() -> Result<()> {
        let root = TestDir::new("dm-guest");
        let other = TestDir::new("dm-other");
        let host = Uuid::now_v7();
        for url in [
            "https://example.invalid",
            "http://127.0.0.1.example.org:9000",
        ] {
            let mut identity = account(&ServerApi::with_token(url, "token"));
            assert!(identity.select_visitor(host, &root, &root).is_err());
            assert!(identity.prefetch_host.is_none());
        }
        let mut identity = account(&ServerApi::with_token("http://127.0.0.1:65331", "token"));
        identity.select_visitor(host, &root, &other)?;
        assert!(identity.prefetch_host.is_none());
        identity.select_visitor(host, &root, &root)?;
        assert_eq!(identity.prefetch_host, Some(host));
        Ok(())
    }

    pub(in crate::dm) async fn receive(
        listener: &TcpListener,
        path: &str,
        ticket: &str,
    ) -> Result<(TcpStream, Vec<u8>)> {
        let (socket, _) = listener.accept().await?;
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        assert_eq!(line, format!("POST {path} HTTP/1.1\r\n"));
        let mut length = 0;
        let mut authorized = false;
        loop {
            line.clear();
            ensure!(reader.read_line(&mut line).await? > 0, "missing header");
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').context("header")?;
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse()?;
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorized = value.trim() == format!("Bearer {ticket}");
            }
        }
        ensure!(
            authorized && (1..=8192).contains(&length),
            "invalid authorization or body length"
        );
        let mut data = vec![0; length];
        reader.read_exact(&mut data).await?;
        Ok((reader.into_inner(), data))
    }

    pub(in crate::dm) async fn reply(
        mut socket: TcpStream,
        status: &str,
        body: &[u8],
    ) -> Result<()> {
        socket
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
        for part in body.chunks(7) {
            socket.write_all(part).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn dm_prefetch_rejects_another_accounts_ticket_before_world_access() -> Result<()> {
        let root = TestDir::new("dm-wrong-account");
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}/", listener.local_addr()?);
        let mut identity = account(&ServerApi::with_token(&origin, "login"));
        identity.origin = origin;
        identity.select_visitor(Uuid::now_v7(), &root, &root)?;
        let (sender, request) = tokio::join!(
            async {
                let (socket, _) = receive(&listener, "/player/dm-ticket", "login").await?;
                reply(
                    socket,
                    "200 OK",
                    json!({"code":0,"data":ticket(Uuid::now_v7(), "wrong")})
                        .to_string()
                        .as_bytes(),
                )
                .await
            },
            identity.api_ticket()
        );
        sender?;
        assert!(request.unwrap_err().to_string().contains("启动账号"));
        Ok(())
    }

    #[tokio::test]
    async fn dm_prefetch_second_401_and_expired_login_terminate_without_replaying() -> Result<()> {
        let root = TestDir::new("dm-401");
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}/", listener.local_addr()?);
        let mut identity = account(&ServerApi::with_token(&origin, "login"));
        identity.origin = origin;
        let host = Uuid::now_v7();
        identity.select_visitor(host, &root, &root)?;
        let account_id = identity.account_id;
        let server = tokio::spawn(async move {
            for label in ["first", "second"] {
                let (socket, _) = receive(&listener, "/player/dm-ticket", "login").await?;
                let token = ticket(account_id, label);
                reply(
                    socket,
                    "200 OK",
                    json!({"code":0,"data":token}).to_string().as_bytes(),
                )
                .await?;
                let (socket, _) = receive(&listener, &Endpoint::Sync.path(host), &token).await?;
                reply(socket, "401 Unauthorized", b"").await?;
            }
            let (socket, _) = receive(&listener, "/player/dm-ticket", "login").await?;
            reply(socket, "401 Unauthorized", b"").await
        });
        let worker = tokio::task::spawn_blocking(move || {
            let mut http = Download {
                identity,
                host,
                stop: Cancellation::default(),
                lost: None,
            };
            for expected in ["Unauthorized", "LoginExpired"] {
                let error = http
                    .post(host, Endpoint::Sync, &[1], &|| Ok(()))
                    .err()
                    .unwrap();
                assert!(
                    matches!(error.downcast_ref::<Failure>(), Some(Failure::Rejected { status: 401, reason: Some(reason), .. }) if reason == expected)
                );
            }
        });
        timeout(Duration::from_secs(8), worker).await??;
        timeout(Duration::from_secs(2), server).await???;
        Ok(())
    }

    #[tokio::test]
    async fn dm_prefetch_can_cancel_while_waiting_for_ticket_issuance() -> Result<()> {
        let root = TestDir::new("dm-ticket-cancel");
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}/", listener.local_addr()?);
        let mut identity = account(&ServerApi::with_token(&origin, "login"));
        identity.origin = origin;
        let host = Uuid::now_v7();
        identity.select_visitor(host, &root, &root)?;
        let stop = Cancellation::default();
        let cancel = stop.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let mut http = Download {
                identity,
                host,
                stop,
                lost: None,
            };
            assert!(http.post(host, Endpoint::Sync, &[1], &|| Ok(())).is_err());
        });
        let (mut socket, _) = timeout(
            Duration::from_secs(5),
            receive(&listener, "/player/dm-ticket", "login"),
        )
        .await??;
        cancel.cancel();
        timeout(Duration::from_secs(2), worker).await??;
        let mut buf = [0; 1];
        assert!(!matches!(
            timeout(Duration::from_secs(2), socket.read(&mut buf)).await?,
            Ok(1)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn dm_prefetch_is_idempotent_refreshes_401_and_cancels_stalled_reads_before_detach()
    -> Result<()> {
        timeout(Duration::from_secs(12), scenario()).await?
    }

    async fn scenario() -> Result<()> {
        let root = TestDir::new("dm-http");
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}/", listener.local_addr()?);
        let mut identity = account(&ServerApi::with_token(&origin, "login"));
        identity.origin = origin.clone();
        let host = Uuid::now_v7();
        let candidate = Uuid::now_v7();
        let session = Uuid::now_v7();
        let paths = CachePaths::new(&root, &origin, identity.account_id, host)?;
        let mut offer = json!({"accountId":identity.account_id,"origin":origin,"hostId":host,
            "dmSessionId":session,"layout":"1.21.1","capabilities":["join","prefetch"]});
        let local = capabilities::for_game("1.21.1", "neoforge", true);
        let regular = Session::new(identity.clone(), local);
        let offered = regular
            .control("dm.attach", &serde_json::to_vec(&offer)?)
            .await?;
        assert_eq!(offered["capabilities"], json!(["join"]));
        identity.select_visitor(host, &root, &root)?;
        let dm = Session::new(identity, local);
        let mut ineligible = offer.clone();
        ineligible["capabilities"] = json!(["join", "host", "prefetch"]);
        assert!(
            dm.control("dm.attach", &serde_json::to_vec(&ineligible)?)
                .await
                .is_err()
        );
        let attached = dm
            .control("dm.attach", &serde_json::to_vec(&offer)?)
            .await?;
        assert_eq!(attached["capabilities"], offer["capabilities"]);
        let content = b"local-world";
        let mut records = Records::default();
        records.files.insert(
            "data/sample.bin".to_owned(),
            File::Raw(Object::of(content)?),
        );
        let target = Manifest {
            host,
            sequence: 1,
            cycle: Uuid::now_v7(),
            records,
        };
        let version = target.version()?;
        let mut world = Vec::new();
        Reply::World(version).write(&mut world, 45)?;
        write_world(&mut world, &target, |_| Ok(content.to_vec()))?;
        let size = world.len();
        let (waiting, stalled) = tokio::sync::oneshot::channel();
        let account_id = paths.account();
        let server = tokio::spawn(async move {
            let path = Endpoint::Sync.path(host);
            for (label, issued) in [("expired", true), ("valid", false)] {
                let ticket = ticket(account_id, label);
                let (s, data) = receive(&listener, "/player/dm-ticket", "login").await?;
                assert_eq!(
                    serde_json::from_slice::<Value>(&data)?,
                    json!({"aud":"api"})
                );
                reply(
                    s,
                    "200 OK",
                    json!({"code":0,"data":ticket}).to_string().as_bytes(),
                )
                .await?;
                let (s, data) = receive(&listener, &path, &ticket).await?;
                assert_eq!(
                    SyncRequest::decode(&data)?,
                    SyncRequest {
                        candidate,
                        mode: Mode::Prefetch,
                        cache: Cache::Empty
                    }
                );
                if issued {
                    reply(s, "401 Unauthorized", b"").await?;
                } else {
                    reply(s, "200 OK", &world).await?;
                }
            }
            for step in 0..3 {
                let (mut s, data) = receive(&listener, &path, &ticket(account_id, "valid")).await?;
                assert_eq!(SyncRequest::decode(&data)?.cache, Cache::Ready(version));
                match step {
                    0 => reply(s, "200 OK", &[1, 0, 45, 0]).await?,
                    1 => {
                        reply(
                            s,
                            "403 Forbidden",
                            br#"{"data":{"reason":"MembershipRevoked"}}"#,
                        )
                        .await?
                    }
                    _ => {
                        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n\x01")
                            .await?;
                        waiting.send(()).unwrap();
                        let mut buf = [0; 1];
                        assert!(!matches!(s.read(&mut buf).await, Ok(1)));
                        break;
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        });
        for round in 0..4 {
            let key = json!({"dmSessionId":session,"operationId":Uuid::now_v7()});
            offer = key.clone();
            offer["hostId"] = json!(host);
            offer["candidateId"] = json!(candidate);
            let request = serde_json::to_vec(&offer)?;
            assert!(regular.prefetch(root.to_path_buf(), &request).is_err());
            let response = dm.prefetch(root.to_path_buf(), &request)?;
            assert_eq!(response["operationId"], key["operationId"]);
            if round == 3 {
                break;
            }
            let done = loop {
                let status = dm
                    .control("dm.operation", &serde_json::to_vec(&key)?)
                    .await?;
                if status["state"] != "running" {
                    break status;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            assert_eq!(dm.prefetch(root.to_path_buf(), &request)?, done);
            if round == 2 {
                assert_eq!(done["reason"], "MembershipRevoked");
                continue;
            }
            assert_eq!(done["state"], "completed", "{done}");
            assert_eq!(done["result"]["poll"], 45);
            assert_eq!(
                done["result"]["receivedBytes"],
                if round == 0 { size } else { 4 }
            );
            assert_eq!(done["result"]["confirmed"], json!(version));
        }
        stalled.await?;
        let detach = serde_json::to_vec(&json!({"dmSessionId":session}))?;
        timeout(Duration::from_secs(2), dm.control("dm.detach", &detach)).await??;
        server.await??;
        let pool = WorldPool::open(paths, || false)?;
        assert_eq!(pool.current(true)?, Some(target));
        assert!(!pool.paths().hosting().exists());
        Ok(())
    }
}
