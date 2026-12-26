//! Single-attempt DM transport for explicitly selected, isolated local services.
//! Call only from a supervised blocking worker on the launcher's Tokio runtime.
use super::{election::loopback_environment, identity::Identity};
use anyhow::{Context, Result, ensure};
use hyper::body::{Body as HttpBody, Bytes, Frame};
use rdi_dm::client::{
    cache::CachePaths,
    remote::{Auth, Body, Failure, Method, Request, Response, Session, Transport},
    takeover::record_upload,
};
use reqwest::{Client, StatusCode, Url, header};
use std::{
    io::{self, Read},
    pin::Pin,
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::mpsc};

const FRAME_BYTES: usize = 64 * 1024;
const MAX_RESPONSE: usize = 1024 * 1024;

pub(crate) struct Http {
    identity: Identity,
    origin: Url,
    session: Option<Session>,
    upload: Option<(u64, Duration)>,
}

fn local_origin(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    ensure!(
        url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && url.port() != Some(0),
        "DM写入试验仅限本机测试服务"
    );
    Ok(url)
}

impl Http {
    pub fn new(
        mut identity: Identity,
        selected_origin: &str,
        session: Option<Session>,
    ) -> Result<Self> {
        ensure!(identity.managed || cfg!(test), "本机托管试验未启用");
        ensure!(identity.prefetch_host.is_none(), "访客实例不能提交存档");
        let origin = local_origin(selected_origin)?;
        ensure!(
            identity.origin == selected_origin,
            "DM测试服务与启动账号不符"
        );
        local_origin(&identity.server.base())?;
        if let Some(session) = session {
            session.validate()?;
            ensure!(session.account == identity.account_id, "DM会话账号不符");
        }
        // Keep ticket issuance and DM calls on the same restricted HTTP policy.
        identity.server.http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_gzip()
            .no_deflate()
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(0)
            .build()?;
        Ok(Self {
            identity,
            origin,
            session,
            upload: None,
        })
    }

    fn validate(&self, request: &Request<'_>) -> Result<()> {
        let valid = match (self.session, request.auth, request.method, &request.body) {
            (None, Auth::Api(account), Method::Post, Body::Binary { .. }) => {
                account == self.identity.account_id
                    && request.path == "/hosts"
                    && request.upload_sha1.is_none()
            }
            (Some(session), Auth::Session(id), method, body) if id == session.session => {
                let route = match (method, body, request.upload_sha1) {
                    (Method::Post, Body::Binary { .. }, Some(_)) => "world-checkpoint/upload",
                    (Method::Post, Body::Empty, None) => "leaving",
                    (Method::Get, Body::Empty, None) if request.path.ends_with("/sync-chunks") => {
                        "sync-chunks"
                    }
                    (Method::Get, Body::Empty, None) => "world-checkpoint/status",
                    _ => anyhow::bail!("DM会话请求无效"),
                };
                request.path == format!("/hosts/{}/{route}", session.host)
            }
            (Some(session), Auth::Mutation, Method::Put | Method::Delete, Body::Json(body)) => {
                request.path == format!("/hosts/{}/sync-chunks", session.host)
                    && request.upload_sha1.is_none()
                    && body["sessionId"] == session.session.to_string()
            }
            _ => false,
        };
        ensure!(valid, "DM请求与绑定会话不符");
        if let Body::Binary { len, .. } = request.body {
            ensure!(
                (1..=rdi_dm::wire::MAX_UPLOAD).contains(&len),
                "DM上传长度无效"
            );
        }
        Ok(())
    }

    async fn exchange(
        &self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Response, Failure> {
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Put => reqwest::Method::PUT,
            Method::Post => reqwest::Method::POST,
            Method::Delete => reqwest::Method::DELETE,
        };
        let url = self
            .origin
            .join(&request.path)
            .map_err(|error| invalid(error.into()))?;
        let mut builder = self
            .identity
            .server
            .http
            .request(method, url.clone())
            .header(header::ACCEPT_ENCODING, "identity")
            .timeout(request.timeout);
        for (name, value) in request.headers() {
            builder = builder.header(name, value);
        }
        let ticket = if matches!(request.auth, Auth::Api(_)) {
            let ticket = self
                .identity
                .api_ticket()
                .await
                .map_err(|error| Failure::rejected("TicketUnavailable", error.to_string()))?;
            builder = builder.bearer_auth(&ticket);
            Some(ticket)
        } else {
            None
        };
        check().map_err(invalid)?;
        let mut response = match request.body {
            Body::Empty => builder.send().await.map_err(network_error)?,
            Body::Json(value) => builder.json(value).send().await.map_err(network_error)?,
            Body::Binary { stream, len } => send_stream(builder, stream, len, check).await?,
        };
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            if let Some(ticket) = ticket {
                self.identity.invalidate_api_ticket(&ticket).await;
            }
            return Err(Failure::rejected("Unauthorized", "DM账号或会话验证失败"));
        }
        if response.url() != &url || status.is_redirection() {
            return Err(Failure::Unknown(anyhow::anyhow!("DM服务返回重定向")));
        }
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let body = read_response(&mut response)
            .await
            .map_err(Failure::Unknown)?;
        Ok(Response {
            status: status.as_u16(),
            body,
            retry_after,
        })
    }
}

fn invalid(error: anyhow::Error) -> Failure {
    Failure::rejected("InvalidRequest", error.to_string())
}

fn network_error(error: reqwest::Error) -> Failure {
    if error.is_connect() {
        return Failure::Retryable {
            message: error.without_url().to_string(),
            retry_after: None,
        };
    }
    Failure::Unknown(error.without_url().into())
}

impl Transport for Http {
    fn send(
        &mut self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Response, Failure> {
        self.upload = None;
        check().map_err(invalid)?;
        self.validate(&request).map_err(invalid)?;
        let measurement = match &request.body {
            Body::Binary { len, .. } if request.upload_sha1.is_some() && self.identity.managed => {
                Some((*len, Instant::now()))
            }
            _ => None,
        };
        let response = Handle::current().block_on(async {
            let operation = self.exchange(request, check);
            tokio::pin!(operation);
            loop {
                tokio::select! {
                    result = &mut operation => return result,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => check().map_err(Failure::Unknown)?,
                }
            }
        })?;
        if response.status == 200 && response.body["code"] == 0 {
            self.upload = measurement.map(|(len, started)| (len, started.elapsed()));
        }
        Ok(response)
    }

    fn upload_confirmed(&mut self, session: Session, bytes: u64, check: &dyn Fn() -> Result<()>) {
        let Some((sent, elapsed)) = self.upload.take() else {
            return;
        };
        let Some(root) = self.identity.managed_root.as_ref() else {
            return;
        };
        if self.session != Some(session) || sent != bytes {
            return;
        }
        let result = CachePaths::new(root, &self.identity.origin, session.account, session.host)
            .and_then(|paths| {
                record_upload(
                    &paths,
                    &loopback_environment(&self.origin),
                    bytes,
                    elapsed,
                    check,
                )
            });
        if let Err(error) = result {
            tracing::warn!(%error, "本机房间测速缓存更新失败");
        }
    }
}

// Read the borrowed frozen stream only on the current blocking worker. Reqwest
// owns a bounded receiver and never receives the borrowed file or its path.
struct Frames(mpsc::Receiver<Bytes>);

impl HttpBody for Frames {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        self.0
            .poll_recv(cx)
            .map(|item| item.map(|bytes| Ok(Frame::data(bytes))))
    }
}

async fn send_stream(
    builder: reqwest::RequestBuilder,
    stream: &mut dyn Read,
    mut remaining: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<reqwest::Response, Failure> {
    let (tx, rx) = mpsc::channel(2);
    let response = builder.body(reqwest::Body::wrap(Frames(rx))).send();
    tokio::pin!(response);
    while remaining > 0 {
        let slot = tokio::select! {
            result = &mut response => {
                let early = result.map_err(network_error)?;
                if early.status().is_success() {
                    return Err(Failure::Unknown(anyhow::anyhow!("DM服务提前确认上传")));
                }
                return Ok(early);
            }
            permit = tx.reserve() => permit.map_err(|error| Failure::Unknown(error.into()))?,
        };
        check().map_err(Failure::Unknown)?;
        let mut bytes = vec![0; remaining.min(FRAME_BYTES as u64) as usize];
        stream
            .read_exact(&mut bytes)
            .map_err(|error| Failure::Unknown(error.into()))?;
        remaining -= bytes.len() as u64;
        slot.send(Bytes::from(bytes));
    }
    drop(tx);
    response.await.map_err(network_error)
}

async fn read_response(response: &mut reqwest::Response) -> Result<serde_json::Value> {
    ensure!(
        response
            .content_length()
            .is_none_or(|n| n <= MAX_RESPONSE as u64),
        "DM响应过大"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(chunk.len() <= MAX_RESPONSE - bytes.len(), "DM响应过大");
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).context("DM响应格式无效")
}

#[cfg(test)]
mod tests;
