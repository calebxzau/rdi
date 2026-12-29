//! Single-attempt DM requests. Only the transaction owner may replay a write,
//! after comparing the actual server receipt with the frozen request.
use crate::wire::{Digest20, Envelope, MAX_UPLOAD, StreamType, Version};
use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    io::{Cursor, Read},
    time::Duration,
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Session {
    pub host: Uuid,
    pub session: Uuid,
    pub account: Uuid,
}

impl Session {
    pub fn validate(self) -> Result<()> {
        ensure!(
            !self.host.is_nil() && !self.session.is_nil() && !self.account.is_nil(),
            "incomplete DM session"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Receipt {
    pub version: Version,
    pub upload_sha1: Option<Digest20>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Created {
    pub host: Uuid,
    pub version: Version,
}

#[derive(Debug)]
pub enum Failure {
    /// A definitive validation, authorization or version rejection.
    Rejected { reason: String, message: String },
    /// The request did not commit, e.g. a pre-connect failure or a busy server.
    Retryable {
        message: String,
        retry_after: Option<Duration>,
    },
    /// The write may already have reached the server.
    Unknown(anyhow::Error),
}

impl Failure {
    pub fn rejected(reason: &str, message: impl Into<String>) -> Self {
        Self::Rejected {
            reason: reason.into(),
            message: message.into(),
        }
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Rejected { reason, .. } => Some(reason),
            _ => None,
        }
    }

    fn invalid(error: anyhow::Error) -> Self {
        Self::rejected("InvalidRequest", error.to_string())
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected { reason, message } => write!(out, "{reason}: {message}"),
            Self::Retryable { message, .. } => write!(out, "{message}"),
            Self::Unknown(error) => write!(out, "DM request outcome unknown: {error:#}"),
        }
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Get,
    Put,
    Post,
    Delete,
}

pub enum Body<'a> {
    Empty,
    Json(&'a Value),
    Binary { stream: &'a mut dyn Read, len: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Auth {
    /// Obtain the API ticket exclusively for this launching account.
    Api(Uuid),
    /// Session requests must never include a player JWT or API ticket.
    Session(Uuid),
    /// The session ID is in the sync-chunk mutation body.
    Mutation,
}

pub struct Request<'a> {
    pub method: Method,
    pub path: String,
    pub auth: Auth,
    pub upload_sha1: Option<Digest20>,
    pub body: Body<'a>,
    pub timeout: Duration,
}

impl<'a> Request<'a> {
    pub(crate) fn session(session: Session, method: Method, route: &str) -> Self {
        Self {
            method,
            path: format!("/hosts/{}/{route}", session.host),
            auth: Auth::Session(session.session),
            upload_sha1: None,
            body: Body::Empty,
            timeout: Duration::from_secs(10),
        }
    }

    pub fn headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = Vec::new();
        if let Auth::Session(session) = self.auth {
            headers.push(("X-DM-Session", session.to_string()));
        }
        if let Some(sha1) = self.upload_sha1 {
            headers.push(("X-DM-Upload-Sha1", hex::encode(sha1)));
        }
        match self.body {
            Body::Empty => {}
            Body::Json(_) => headers.push(("Content-Type", "application/json".into())),
            Body::Binary { len, .. } => {
                headers.push(("Content-Type", "application/octet-stream".into()));
                headers.push(("Content-Length", len.to_string()));
            }
        }
        headers
    }
}

pub struct Response {
    pub status: u16,
    pub body: Value,
    pub retry_after: Option<Duration>,
}

/// A transport consumes the request exactly once. A lost reply, partial send
/// or timeout after sending must return Unknown. Do not retry on another route.
pub trait Transport {
    fn send(
        &mut self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Response, Failure>;

    /// Capabilities from the latest successfully validated checkpoint status.
    fn report_capabilities(&mut self, _upload_dictionary: bool) {}

    /// Optional telemetry for a fully acknowledged upload. A status lookup
    /// cannot recover a transfer duration and never invokes this hook.
    fn upload_confirmed(
        &mut self,
        _session: Session,
        _bytes: u64,
        _check: &dyn Fn() -> Result<()>,
    ) {
    }
}

pub(crate) fn send(
    transport: &mut impl Transport,
    request: Request<'_>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value, Failure> {
    check().map_err(Failure::invalid)?;
    let write = request.method != Method::Get;
    let response = transport.send(request, check)?;
    check().map_err(Failure::Unknown)?;
    let body = response.body;
    if response.status == 200 && body["code"] == 0 {
        return Ok(body["data"].clone());
    }
    let reason = body["data"]["reason"]
        .as_str()
        .or_else(|| body["reason"].as_str());
    let message = body["msg"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("HTTP {}", response.status));
    if response.status == 429
        || (response.status == 408 && reason == Some("UploadTimeout"))
        || (response.status == 503 && reason == Some("Busy"))
    {
        return Err(Failure::Retryable {
            message,
            retry_after: response.retry_after,
        });
    }
    if response.status == 408
        || response.status >= 500
        || (response.status == 200 && body["code"].as_i64().is_none())
        || reason == Some("StorageError")
    {
        if write {
            return Err(Failure::Unknown(anyhow::anyhow!(message)));
        }
        return Err(Failure::Retryable {
            message,
            retry_after: response.retry_after,
        });
    }
    Err(Failure::rejected(
        reason.unwrap_or("RequestFailed"),
        message,
    ))
}

pub(crate) fn parse<T: DeserializeOwned>(data: Value) -> Result<T, Failure> {
    serde_json::from_value(data).map_err(|error| Failure::Unknown(error.into()))
}

fn check_length(len: u64) -> Result<(), Failure> {
    if !(1..=MAX_UPLOAD).contains(&len) {
        return Err(Failure::rejected(
            "InvalidRequest",
            "invalid DM archive length",
        ));
    }
    Ok(())
}

/// Read and validate only the header, then replay it in front of the same
/// reader. This preserves the frozen transaction bytes without a second file read.
fn header(
    body: &mut impl Read,
    len: u64,
    stream_type: StreamType,
) -> Result<(Envelope, Vec<u8>), Failure> {
    struct Prefix<R>(R, Vec<u8>);
    impl<R: Read> Read for Prefix<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let count = self.0.read(buf)?;
            self.1.extend_from_slice(&buf[..count]);
            Ok(count)
        }
    }
    check_length(len)?;
    let mut input = Prefix(body.take(len), Vec::new());
    let envelope = Envelope::read_header(&mut input, stream_type).map_err(Failure::invalid)?;
    Ok((envelope, input.1))
}

pub fn create(
    transport: &mut impl Transport,
    account: Uuid,
    body: &mut impl Read,
    len: u64,
    check: &dyn Fn() -> Result<()>,
) -> Result<Created, Failure> {
    check().map_err(Failure::invalid)?;
    let (envelope, prefix) = header(body, len, StreamType::Initial)?;
    let Envelope::Initial { meta, mut manifest } = envelope else {
        return Err(Failure::rejected("InvalidRequest", "expected DMIN"));
    };
    let meta: Value =
        serde_json::from_slice(&meta).map_err(|error| Failure::invalid(error.into()))?;
    if account.is_nil() || meta["hostPlayerId"] != account.to_string() {
        return Err(Failure::rejected(
            "InvalidRequest",
            "DM creation account mismatch",
        ));
    }
    let mut stream = Cursor::new(prefix).chain(body).take(len);
    let request = Request {
        method: Method::Post,
        path: "/hosts".into(),
        auth: Auth::Api(account),
        upload_sha1: None,
        body: Body::Binary {
            stream: &mut stream,
            len,
        },
        timeout: Duration::from_secs(600),
    };
    let data = send(transport, request, check)?;
    let host: Uuid = parse(data["id"].clone())?;
    let version: Version = parse(data["version"].clone())?;
    manifest.host = host;
    if host.is_nil()
        || version.sequence != 1
        || manifest.version().map_err(Failure::Unknown)? != version
    {
        return Err(Failure::Unknown(anyhow::anyhow!(
            "invalid DM creation receipt"
        )));
    }
    Ok(Created { host, version })
}

pub fn upload(
    transport: &mut impl Transport,
    session: Session,
    body: &mut impl Read,
    len: u64,
    sha1: Digest20,
    target: Version,
    check: &dyn Fn() -> Result<()>,
) -> Result<Version, Failure> {
    check().map_err(Failure::invalid)?;
    session.validate().map_err(Failure::invalid)?;
    let (envelope, prefix) = header(body, len, StreamType::Upload(sha1))?;
    let Envelope::Upload(info, delta) = envelope else {
        return Err(Failure::rejected("InvalidRequest", "expected DMUP"));
    };
    if info.session != session.session
        || info.player != session.account
        || delta.host != session.host
        || delta.target != target
    {
        return Err(Failure::rejected(
            "InvalidRequest",
            "DM upload identity or target mismatch",
        ));
    }
    let mut stream = Cursor::new(prefix).chain(body).take(len);
    let request = Request {
        upload_sha1: Some(sha1),
        body: Body::Binary {
            stream: &mut stream,
            len,
        },
        timeout: Duration::from_secs(120),
        ..Request::session(session, Method::Post, "world-checkpoint/upload")
    };
    let receipt: Version = parse(send(transport, request, check)?)?;
    if receipt != target {
        return Err(Failure::Unknown(anyhow::anyhow!(
            "DM upload receipt does not match the target"
        )));
    }
    transport.upload_confirmed(session, len, check);
    Ok(receipt)
}

pub fn status(
    transport: &mut impl Transport,
    session: Session,
    check: &dyn Fn() -> Result<()>,
) -> Result<Receipt, Failure> {
    status_with_capabilities(transport, session, check).map(|(receipt, _)| receipt)
}

pub fn status_with_capabilities(
    transport: &mut impl Transport,
    session: Session,
    check: &dyn Fn() -> Result<()>,
) -> Result<(Receipt, bool), Failure> {
    session.validate().map_err(Failure::invalid)?;
    let data = send(
        transport,
        Request::session(session, Method::Get, "world-checkpoint/status"),
        check,
    )?;
    let version = parse(data["version"].clone())?;
    let upload_sha1 = if data["uploadSha1"].is_null() {
        None
    } else {
        let text = data["uploadSha1"]
            .as_str()
            .context("invalid upload SHA-1")
            .map_err(Failure::Unknown)?;
        let mut hash = [0; 20];
        hex::decode_to_slice(text, &mut hash).map_err(|error| Failure::Unknown(error.into()))?;
        Some(hash)
    };
    let upload_dictionary = data["uploadDictionary"].as_bool() == Some(true);
    transport.report_capabilities(upload_dictionary);
    Ok((
        Receipt {
            version,
            upload_sha1,
        },
        upload_dictionary,
    ))
}

pub fn leaving(
    transport: &mut impl Transport,
    session: Session,
    check: &dyn Fn() -> Result<()>,
) -> Result<(), Failure> {
    session.validate().map_err(Failure::invalid)?;
    let request = Request {
        timeout: Duration::from_secs(3),
        ..Request::session(session, Method::Post, "leaving")
    };
    send(transport, request, check)?;
    Ok(())
}
