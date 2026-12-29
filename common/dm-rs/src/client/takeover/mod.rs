//! Candidate reporting and election control. Each call performs at most one
//! election request. The caller schedules further polls and owns the game UI.
mod metrics;
pub use metrics::{GameMetrics, Report, Reporter, record_upload};

use crate::wire::Version;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const LEASE_INTERVAL: Duration = Duration::from_secs(10);
const HOST_POLL: Duration = Duration::from_secs(2);
const HOST_WAIT: Duration = Duration::from_secs(300);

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
    /// The transport supplies this many bytes of random, uncompressed data.
    Probe(usize),
}

pub struct Request<'a> {
    pub method: Method,
    pub path: String,
    pub body: Body<'a>,
    pub timeout: Duration,
    pub authenticated: bool,
}

impl<'a> Request<'a> {
    fn new(method: Method, path: String, body: Body<'a>) -> Self {
        Self {
            method,
            path,
            body,
            timeout: REQUEST_TIMEOUT,
            authenticated: true,
        }
    }
}

/// Return the complete DM JSON envelope. The transport must classify HTTP
/// authentication and connection failures before handing the result back.
pub trait Transport {
    fn send(&mut self, request: Request<'_>, check: &dyn Fn() -> Result<()>) -> Result<Value>;
    /// SHA-256 of the current normalized transport URI, newline and sorted
    /// network addresses. None when the local network cannot be identified.
    fn environment(&self) -> Option<String>;
    /// A transport that retries or obtains tickets can refine the wall time
    /// or discard the sample. Simple one-shot clients use the elapsed time.
    fn last_rtt(&self, elapsed: Duration) -> Option<Duration> {
        Some(elapsed)
    }
}

fn send(
    transport: &mut impl Transport,
    request: Request<'_>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Value> {
    check()?;
    let response = transport.send(request, check)?;
    check()?;
    if response["code"] != 0 {
        let reason = response["data"]["reason"]
            .as_str()
            .or_else(|| response["reason"].as_str());
        bail!(Rejected {
            reason: reason.unwrap_or("Unknown").to_owned(),
            message: response["msg"]
                .as_str()
                .unwrap_or("DM request rejected")
                .to_owned(),
        });
    }
    Ok(response["data"].clone())
}

#[derive(Debug)]
pub struct Rejected {
    pub reason: String,
    pub message: String,
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{}: {}", self.reason, self.message)
    }
}
impl std::error::Error for Rejected {}

/// A participant keeps the same candidate ID for reports, prefetch and the
/// election. Join-only participants cannot create an election candidate.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    host: Uuid,
    id: Uuid,
}

impl Candidate {
    pub fn new(host: Uuid, can_take_over: bool) -> Result<Self> {
        ensure!(can_take_over, "this game cannot take over a DM host");
        Self::from_id(host, Uuid::now_v7())
    }

    /// The game chooses this identifier once, before prefetch and reporting.
    pub fn from_id(host: Uuid, id: Uuid) -> Result<Self> {
        ensure!(!host.is_nil(), "missing DM host");
        ensure!(
            id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122,
            "invalid DM candidate id"
        );
        Ok(Self { host, id })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn claim(
        &self,
        transport: &mut impl Transport,
        completed: Option<Version>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Decision> {
        let mut body = json!({"candidateId": self.id});
        if let Some(version) = completed {
            body["completed"] = serde_json::to_value(version)?;
        }
        let request = Request::new(
            Method::Post,
            format!("/hosts/{}/takeover", self.host),
            Body::Json(&body),
        );
        let start = Instant::now();
        let response = match send(transport, request, check) {
            Ok(data) => data,
            Err(error)
                if error.downcast_ref::<Rejected>().is_some_and(|e| {
                    matches!(e.reason.as_str(), "HostLeaving" | "GatewayUnavailable")
                }) =>
            {
                return Ok(Decision::Pending(Duration::from_secs(1)));
            }
            Err(error)
                if error
                    .downcast_ref::<Rejected>()
                    .is_some_and(|e| e.reason == "HostOnline") =>
            {
                return Ok(Decision::Reconnect);
            }
            Err(error) => return Err(error),
        };
        let reply: Outcome = serde_json::from_value(response)?;
        match reply {
            Outcome::Granted { claim_id, lease_ms } => {
                ensure!(!claim_id.is_nil(), "missing DM lease id");
                let expires_at = deadline(start, lease_ms)?;
                Ok(Decision::Granted(Lease {
                    candidate: *self,
                    claim_id,
                    expires_at,
                    renewed_at: start,
                }))
            }
            Outcome::Pending { retry_after_ms } => {
                ensure!(retry_after_ms <= 30_000, "invalid DM election delay");
                Ok(Decision::Pending(Duration::from_millis(
                    retry_after_ms + 100,
                )))
            }
            Outcome::Claimed { retry_after_ms } => {
                ensure!(retry_after_ms <= 30_000, "invalid DM election delay");
                Ok(Decision::WaitForHost(self.wait_for_host()))
            }
            Outcome::Incompatible => Ok(Decision::Incompatible),
        }
    }

    pub fn wait_for_host(&self) -> WaitForHost {
        WaitForHost {
            host: self.host,
            started: Instant::now(),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "outcome", rename_all_fields = "camelCase")]
enum Outcome {
    Granted { claim_id: Uuid, lease_ms: u64 },
    Pending { retry_after_ms: u64 },
    Claimed { retry_after_ms: u64 },
    Incompatible,
}

#[derive(Debug)]
pub enum Decision {
    Granted(Lease),
    Pending(Duration),
    WaitForHost(WaitForHost),
    Reconnect,
    Incompatible,
}

#[derive(Debug)]
pub struct WaitForHost {
    host: Uuid,
    started: Instant,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Next {
    PollAfter(Duration),
    Reconnect,
    ClaimAgain,
}

impl WaitForHost {
    pub fn poll(
        &self,
        transport: &mut impl Transport,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Next> {
        ensure!(
            self.started.elapsed() < HOST_WAIT,
            "timed out waiting for the new DM host"
        );
        let request = Request::new(Method::Get, format!("/hosts/{}", self.host), Body::Empty);
        let data = send(transport, request, check)?;
        ensure!(data["id"] == self.host.to_string(), "unexpected DM host");
        match data["state"].as_str() {
            Some("Online")
                if data["gamePort"]
                    .as_u64()
                    .is_some_and(|port| (1..=65535).contains(&port)) =>
            {
                Ok(Next::Reconnect)
            }
            Some("Offline") if data["takeover"].is_null() => Ok(Next::ClaimAgain),
            Some("Online" | "Offline" | "Leaving" | "Unavailable") => {
                Ok(Next::PollAfter(HOST_POLL))
            }
            _ => bail!("invalid DM host state"),
        }
    }
}

fn deadline(start: Instant, lease_ms: u64) -> Result<Instant> {
    ensure!(
        (1..=30_000).contains(&lease_ms),
        "invalid DM lease duration"
    );
    let expires_at = start + Duration::from_millis(lease_ms);
    ensure!(
        expires_at > Instant::now(),
        "DM lease expired before the reply arrived"
    );
    Ok(expires_at)
}

/// A grant is consumed by release. Failed renewals never extend a lease.
#[derive(Debug)]
pub struct Lease {
    candidate: Candidate,
    claim_id: Uuid,
    expires_at: Instant,
    renewed_at: Instant,
}

impl Lease {
    pub fn claim_id(&self) -> Uuid {
        self.claim_id
    }

    pub fn candidate_id(&self) -> Uuid {
        self.candidate.id
    }

    pub fn active(&self) -> Result<()> {
        ensure!(
            Instant::now() < self.expires_at,
            "DM takeover lease has expired"
        );
        Ok(())
    }

    pub fn renew_in(&self) -> Duration {
        let now = Instant::now();
        let interval = (self.renewed_at + LEASE_INTERVAL).saturating_duration_since(now);
        interval.min(self.expires_at.saturating_duration_since(now) / 2)
    }

    fn request(&self, method: Method) -> Request<'static> {
        Request::new(
            method,
            format!("/hosts/{}/takeover/{}", self.candidate.host, self.claim_id),
            Body::Empty,
        )
    }

    pub fn renew(
        &mut self,
        transport: &mut impl Transport,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        self.active()?;
        let start = Instant::now();
        let data = match send(transport, self.request(Method::Put), check) {
            Ok(data) => data,
            Err(error) => {
                if error.downcast_ref::<Rejected>().is_some_and(|e| {
                    matches!(
                        e.reason.as_str(),
                        "ClaimLost" | "HostNotFound" | "NotMember" | "MembershipRevoked"
                    )
                }) {
                    self.expires_at = start;
                }
                return Err(error);
            }
        };
        self.active()?;
        self.expires_at = deadline(
            start,
            data["leaseMs"]
                .as_u64()
                .context("missing DM lease duration")?,
        )?;
        self.renewed_at = start;
        Ok(())
    }

    /// Release is also needed after cancellation, so it uses the transport's
    /// own request timeout and a cleanup token distinct from the stopped job.
    pub fn release(self, transport: &mut impl Transport) -> Result<()> {
        send(transport, self.request(Method::Delete), &|| Ok(()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
