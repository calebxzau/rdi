use super::*;
use crate::{
    model::{TakeoverData, TakeoverErrorReason, TakeoverOutcome, TakeoverRequest},
    takeover::{CandidateMetrics, ClaimOutcome, ReportError},
};

fn takeover_error(reason: TakeoverErrorReason, message: impl Into<String>) -> HttpResponse {
    json(Response::<()>::error_data(
        message,
        serde_json::json!({"reason": reason}),
    ))
}

async fn takeover_host<'a>(
    state: &'a AppState,
    host_id: &str,
    player: Uuid,
) -> Result<(Uuid, (OwnedMutexGuard<()>, RwLockReadGuard<'a, ()>)), HttpResponse> {
    let host = Uuid::parse_str(host_id)
        .map_err(|_| takeover_error(TakeoverErrorReason::InvalidRequest, "invalid host id"))?;
    let guard = state.host_gate(host).await;
    require_access(state, host, player).await?;
    Ok((host, guard))
}

fn duration_ms(value: std::time::Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
}

pub(super) async fn report_candidate(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path((host_id, candidate_id)): Path<(String, String)>,
    SafeJson(metrics): SafeJson<CandidateMetrics>,
) -> HttpResponse {
    let (host, _gate) = match takeover_host(&state, &host_id, player.id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Ok(candidate) = Uuid::parse_str(&candidate_id) else {
        return takeover_error(TakeoverErrorReason::InvalidRequest, "invalid candidate id");
    };
    if let Err(message) = metrics.validate() {
        return takeover_error(TakeoverErrorReason::InvalidRequest, message);
    }
    match state
        .takeovers
        .report(host, candidate, player.id, metrics, Instant::now())
    {
        Ok(()) => json(Response::<()>::empty()),
        Err(ReportError::TooManyCandidates) => takeover_error(
            TakeoverErrorReason::TooManyCandidates,
            "too many takeover candidates",
        ),
        Err(ReportError::NotYourCandidate) => takeover_error(
            TakeoverErrorReason::InvalidRequest,
            "candidate id belongs to another player",
        ),
    }
}

pub(super) async fn claim_takeover(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path(host_id): Path<String>,
    SafeJson(request): SafeJson<TakeoverRequest>,
) -> HttpResponse {
    let Ok(id) = Uuid::parse_str(&host_id) else {
        return takeover_error(TakeoverErrorReason::InvalidRequest, "invalid host id");
    };
    let _recovery = AppState::lock_host(&state.recovery_gates, id).await;
    let (host, _gate) = match takeover_host(&state, &host_id, player.id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    match state.presence.state_for(host).await.0 {
        crate::model::PresenceState::Offline => {}
        crate::model::PresenceState::Online => {
            return takeover_error(TakeoverErrorReason::HostOnline, "host is online");
        }
        crate::model::PresenceState::Unavailable => {
            return takeover_error(
                TakeoverErrorReason::GatewayUnavailable,
                "gateway presence is unavailable",
            );
        }
        crate::model::PresenceState::Leaving => {
            return takeover_error(
                TakeoverErrorReason::HostLeaving,
                "host is saving its final checkpoint",
            );
        }
    }
    if state.registration_pending(host) {
        return takeover_error(
            TakeoverErrorReason::HostLeaving,
            "host registration is pending",
        );
    }
    let Ok(upload) = state.host_upload_slot(host).try_acquire_owned() else {
        return takeover_error(
            TakeoverErrorReason::HostLeaving,
            "world checkpoint is pending",
        );
    };
    if let Err(err) = state.reconcile_checkpoint(host, upload).await {
        return database_error(err);
    }
    let completed = request.completed.as_ref().and_then(|v| v.version());
    let staged = request
        .staging
        .and_then(|s| Some((s.version.version()?, s.remaining_bytes)));
    let Some(world_bytes) = state.worlds.with(host, |v| v.remaining(completed, staged)) else {
        return error("world unavailable");
    };
    let room_fingerprint = match state.repo.mods(host).await {
        Ok(mods) => mods.map(|value| value.fingerprint.registries.overall),
        Err(err) => return database_error(err),
    };
    let outcome = state.takeovers.claim(
        host,
        request.candidate_id,
        player.id,
        world_bytes,
        room_fingerprint.as_deref(),
        Instant::now(),
    );
    let data = match outcome {
        ClaimOutcome::Granted { claim_id, lease } => TakeoverData {
            outcome: TakeoverOutcome::Granted,
            claim_id: Some(claim_id),
            lease_ms: Some(duration_ms(lease)),
            retry_after_ms: None,
        },
        ClaimOutcome::Pending { retry_after } => TakeoverData {
            outcome: TakeoverOutcome::Pending,
            claim_id: None,
            lease_ms: None,
            retry_after_ms: Some(duration_ms(retry_after)),
        },
        ClaimOutcome::Claimed { retry_after } => TakeoverData {
            outcome: TakeoverOutcome::Claimed,
            claim_id: None,
            lease_ms: None,
            retry_after_ms: Some(duration_ms(retry_after)),
        },
        ClaimOutcome::Incompatible => TakeoverData {
            outcome: TakeoverOutcome::Incompatible,
            claim_id: None,
            lease_ms: None,
            retry_after_ms: None,
        },
    };
    json(Response::ok(data))
}

pub(super) async fn renew_takeover(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path((host_id, claim_id)): Path<(String, String)>,
) -> HttpResponse {
    let (host, _gate) = match takeover_host(&state, &host_id, player.id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Ok(claim) = Uuid::parse_str(&claim_id) else {
        return takeover_error(TakeoverErrorReason::InvalidRequest, "invalid claim id");
    };
    match state
        .takeovers
        .renew(host, claim, player.id, Instant::now())
    {
        Some(lease) => json(Response::ok(
            serde_json::json!({"leaseMs": duration_ms(lease)}),
        )),
        None => takeover_error(
            TakeoverErrorReason::ClaimLost,
            "takeover claim is no longer valid",
        ),
    }
}

pub(super) async fn release_takeover(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path((host_id, claim_id)): Path<(String, String)>,
) -> HttpResponse {
    let (host, _gate) = match takeover_host(&state, &host_id, player.id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Ok(claim) = Uuid::parse_str(&claim_id) else {
        return takeover_error(TakeoverErrorReason::InvalidRequest, "invalid claim id");
    };
    state.takeovers.release(host, claim, player.id);
    json(Response::<()>::empty())
}
