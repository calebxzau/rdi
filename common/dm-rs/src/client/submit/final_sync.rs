//! Final upload retries share the budget started by ServerStoppedEvent.
//! No runtime or game callback is required after the packet is sealed.
use super::{Ready, Reconciled, SessionState, metadata};
use crate::{
    client::remote::{self, Failure, Transport},
    wire::Version,
};
use anyhow::{Result, bail, ensure};
use std::time::{Duration, Instant};

/// Create once at runFinal, after local saving. An IPC caller passes only
/// the remaining time. Copying this value never renews its deadline.
#[derive(Clone, Copy)]
pub struct FinalBudget(Instant);

impl FinalBudget {
    pub fn from_remaining(remaining: Duration) -> Self {
        Self(Instant::now() + remaining.min(Duration::from_secs(20)))
    }

    pub fn remaining(self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }

    fn check(self) -> Result<()> {
        ensure!(!self.remaining().is_zero(), "DM final upload timed out");
        Ok(())
    }
}

struct Limited<'a, T>(&'a mut T, FinalBudget);

impl<T: Transport> Transport for Limited<'_, T> {
    fn send(
        &mut self,
        mut request: remote::Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<remote::Response, Failure> {
        request.timeout = request.timeout.min(self.1.remaining());
        if request.timeout.is_zero() {
            return Err(Failure::Unknown(anyhow::anyhow!(
                "DM final upload timed out"
            )));
        }
        self.0.send(request, check)
    }
}

fn wait(
    failure: Failure,
    attempt: u32,
    budget: FinalBudget,
    check: &dyn Fn() -> Result<()>,
) -> Result<()> {
    let delay = match failure {
        Failure::Rejected { .. } => return Err(failure.into()),
        Failure::Retryable { retry_after, .. } => retry_after.unwrap_or_default(),
        Failure::Unknown(_) => Duration::ZERO,
    }
    .max(Duration::from_millis(100 << attempt.min(4)));
    if delay >= budget.remaining() {
        bail!("DM final upload retry exceeds remaining time: {failure}");
    }
    let until = Instant::now() + delay;
    loop {
        check()?;
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

impl Ready<'_> {
    /// Settle only a durable final packet. Every attempt checks /status first,
    /// including after a lost response. An error retains the recovery evidence.
    /// Run on a blocking worker, keeping the pool and gateway alive until return.
    pub fn finish_final(
        self,
        transport: &mut impl Transport,
        budget: FinalBudget,
    ) -> Result<Version> {
        let check = || {
            budget.check()?;
            drop(self.check()?);
            Ok(())
        };
        check()?;
        let meta = metadata(self.pool)?;
        ensure!(
            meta.state == SessionState::FinalUploadTimedOut
                && meta.pending_upload.as_ref().is_some_and(|p| p.final_upload),
            "no sealed final DM upload"
        );
        let mut http = Limited(transport, budget);
        for attempt in 0.. {
            check()?;
            let receipt = match remote::status(&mut http, self.session, &check) {
                Ok(value) => value,
                Err(error) => {
                    wait(error, attempt, budget, &check)?;
                    continue;
                }
            };
            check()?;
            let ready = Ready { ..self };
            let request = match ready.reconcile(receipt, true)? {
                Reconciled::Confirmed(version) => return Ok(version),
                Reconciled::Upload(request) => request,
                Reconciled::Recapture => bail!("a final DM upload cannot be recaptured"),
            };
            let mut body = request.open_body()?;
            let len = body.metadata()?.len();
            check()?;
            let result = remote::upload(
                &mut http,
                self.session,
                &mut body,
                len,
                request.sha1(),
                request.target(),
                &check,
            );
            drop(body);
            match result {
                Ok(version) => return request.accept(version, true),
                Err(error) => wait(error, attempt, budget, &check)?,
            }
        }
        unreachable!()
    }
}
