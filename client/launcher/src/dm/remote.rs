//! Single-attempt DM writes and receipt queries on the game's Master route.
//! Call only from a supervised blocking worker on the launcher's Tokio runtime.
use super::{
    identity::Identity,
    transport::{self, Route},
};
use anyhow::{Context, Result, ensure};
use hyper::body::{Body as HttpBody, Bytes, Frame};
use rdi_dm::client::{
    cache::CachePaths,
    remote::{Auth, Body, Failure, Method, Request, Response, Session, Transport},
    takeover::record_upload,
};
use reqwest::{StatusCode, header};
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
    route: Route,
    session: Option<Session>,
    upload: Option<(u64, Duration, String)>,
    pub(super) upload_dictionary: bool,
}

impl Http {
    pub fn new(
        mut identity: Identity,
        selected_origin: &str,
        session: Option<Session>,
    ) -> Result<Self> {
        ensure!(
            identity.managed || (cfg!(test) && !identity.production),
            "启动器托管未启用"
        );
        ensure!(identity.prefetch_host.is_none(), "访客实例不能提交存档");
        ensure!(identity.origin == selected_origin, "DM服务与启动账号不符");
        let route = Route::new(&identity)?;
        if let Some(session) = session {
            session.validate()?;
            ensure!(session.account == identity.account_id, "DM会话账号不符");
        }
        if !identity.production {
            transport::configure(&mut identity)?;
        }
        Ok(Self {
            identity,
            route,
            session,
            upload: None,
            upload_dictionary: false,
        })
    }

    fn validate(&self, request: &Request<'_>) -> Result<()> {
        let valid = match (self.session, request.auth, request.method, &request.body) {
            (None, Auth::Api(account), Method::Post, Body::Binary { .. }) => {
                account == self.identity.account_id
                    && request.path == "/hosts"
                    && request.upload_sha1.is_none()
            }
            (Some(session), Auth::Api(account), Method::Delete, Body::Json(body)) => {
                account == self.identity.account_id
                    && request.path == format!("/hosts/{}/owner/sync-chunks", session.host)
                    && request.upload_sha1.is_none()
                    && body.get("playerId").is_none()
                    && body.get("sessionId").is_none()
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
        let headers = request.headers();
        let ticket = if matches!(request.auth, Auth::Api(_)) {
            Some(
                self.identity
                    .api_ticket()
                    .await
                    .map_err(|error| Failure::rejected("TicketUnavailable", error.to_string()))?,
            )
        } else {
            None
        };
        let build = |url| {
            let mut builder = self
                .identity
                .server
                .http
                .request(method.clone(), url)
                .header(header::ACCEPT_ENCODING, "identity")
                .timeout(request.timeout);
            for (name, value) in &headers {
                builder = builder.header(*name, value);
            }
            if let Some(ticket) = &ticket {
                builder = builder.bearer_auth(ticket);
            }
            builder
        };
        let mut response = if request.method == Method::Get {
            self.route.read(&request.path, check, build).await
        } else {
            let target = self.route.write(&request.path).map_err(invalid)?;
            let builder = build(target.url.clone());
            check().map_err(invalid)?;
            let mut early = false;
            let result = match request.body {
                Body::Empty => builder.send().await.map_err(Into::into),
                Body::Json(value) => builder.json(value).send().await.map_err(Into::into),
                Body::Binary { stream, len } => {
                    send_stream(builder, stream, len, check, &mut early).await
                }
            };
            let response = self
                .route
                .finish_write(target, result)
                .await
                .map_err(network_error)?;
            if early && response.status().is_success() {
                return Err(Failure::Unknown(anyhow::anyhow!("DM服务提前确认上传")));
            }
            Ok(response)
        }
        .map_err(network_error)?;
        let status = response.status();
        if status == StatusCode::UNAUTHORIZED {
            if let Some(ticket) = ticket {
                self.identity.invalidate_api_ticket(&ticket).await;
            }
            return Err(Failure::rejected("Unauthorized", "DM账号或会话验证失败"));
        }
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()?.parse().ok())
            .map(Duration::from_secs);
        let bytes = self
            .route
            .bounded(&mut response, MAX_RESPONSE)
            .await
            .map_err(Failure::Unknown)?;
        let body = serde_json::from_slice(&bytes)
            .context("DM响应格式无效")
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

fn network_error(error: anyhow::Error) -> Failure {
    if error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(reqwest::Error::is_connect)
    {
        return Failure::Retryable {
            message: error.to_string(),
            retry_after: None,
        };
    }
    Failure::Unknown(error)
}

impl Transport for Http {
    fn report_capabilities(&mut self, upload_dictionary: bool) {
        self.upload_dictionary = upload_dictionary;
    }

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
                self.route
                    .environment()
                    .map(|environment| (*len, Instant::now(), environment))
            }
            _ => None,
        };
        let response = Handle::current().block_on(async {
            let retry = match (&request.auth, &request.body) {
                (Auth::Api(_), Body::Json(body)) => Some(Request {
                    path: request.path.clone(),
                    body: Body::Json(body),
                    ..request
                }),
                _ => None,
            };
            let started = Instant::now();
            let operation = async {
                let result = self.exchange(request, check).await;
                if let Some(mut retry) = retry
                    && result.as_ref().is_err_and(|e| e.reason() == Some("Unauthorized"))
                    && let Some(remaining) = retry.timeout.checked_sub(started.elapsed())
                {
                    retry.timeout = remaining;
                    check().map_err(invalid)?;
                    return self.exchange(retry, check).await;
                }
                result
            };
            tokio::pin!(operation);
            loop {
                tokio::select! {
                    result = &mut operation => return result,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => check().map_err(Failure::Unknown)?,
                }
            }
        })?;
        if response.status == 200 && response.body["code"] == 0 {
            self.upload = measurement
                .map(|(len, started, environment)| (len, started.elapsed(), environment));
        }
        Ok(response)
    }

    fn upload_confirmed(&mut self, session: Session, bytes: u64, check: &dyn Fn() -> Result<()>) {
        let Some((sent, elapsed, environment)) = self.upload.take() else {
            return;
        };
        let Some(root) = self.identity.managed_root.as_ref() else {
            return;
        };
        if self.session != Some(session)
            || sent != bytes
            || self.route.environment().as_ref() != Some(&environment)
        {
            return;
        }
        let result = CachePaths::new(root, &self.identity.origin, session.account, session.host)
            .and_then(|paths| record_upload(&paths, &environment, bytes, elapsed, check));
        if let Err(error) = result {
            tracing::warn!(%error, "房间测速缓存更新失败");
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
    early: &mut bool,
) -> Result<reqwest::Response> {
    let (tx, rx) = mpsc::channel(2);
    let response = builder.body(reqwest::Body::wrap(Frames(rx))).send();
    tokio::pin!(response);
    while remaining > 0 {
        let slot = tokio::select! {
            result = &mut response => {
                *early = true;
                return Ok(result?);
            }
            permit = tx.reserve() => match permit {
                Ok(slot) => slot,
                Err(_) => {
                    *early = true;
                    return Ok(response.await?);
                }
            },
        };
        check()?;
        let mut bytes = vec![0; remaining.min(FRAME_BYTES as u64) as usize];
        stream.read_exact(&mut bytes)?;
        remaining -= bytes.len() as u64;
        slot.send(Bytes::from(bytes));
    }
    drop(tx);
    Ok(response.await?)
}

#[cfg(test)]
mod tests;
