use super::*;
use crate::model::{
    HostSessionRequest, OfflineRequest, RegistrationRefusal, RegistrationRequest,
    SessionListRequest, SessionRequest,
};

pub(super) fn gateway_routes(state: &AppState) -> Router<AppState> {
    let normal = Router::new()
        .route("/gateway/heartbeat", post(gateway_heartbeat))
        .route(
            "/gateway/hosts/{host_id}",
            put(gateway_online).delete(gateway_offline),
        )
        .route(
            "/gateway/hosts/{host_id}/registration",
            post(gateway_registration),
        )
        .layer(DefaultBodyLimit::max(64 << 10));
    normal
        // Up to 65,535 allocated ports, each serialized session fits in 160 bytes.
        .route(
            "/gateway/sessions",
            put(gateway_sync).layer(DefaultBodyLimit::max(12 << 20)),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_gateway,
        ))
}

#[derive(Clone, Copy)]
struct GatewayInstance(Uuid);

async fn require_gateway(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> HttpResponse {
    let authorized = state
        .config
        .gateway_token
        .as_deref()
        .zip(bearer_token(request.headers()))
        .is_some_and(|(expected, presented)| constant_time_eq(expected, presented));
    if !authorized {
        return state
            .limits
            .anonymous(&request)
            .err()
            .unwrap_or_else(unauthorized);
    }
    let instance = match gateway_instance(request.headers()) {
        Ok(instance) => instance,
        Err(response) => return response,
    };
    request.extensions_mut().insert(GatewayInstance(instance));
    next.run(request).await
}

pub(super) const GATEWAY_INSTANCE_HEADER: &str = "x-dm-gateway-instance";

fn gateway_instance(headers: &HeaderMap) -> Result<Uuid, HttpResponse> {
    headers
        .get(GATEWAY_INSTANCE_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
        .filter(|id| id.get_version_num() == 7)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "missing or invalid gateway instance",
            )
                .into_response()
        })
}

fn service_unavailable(message: &str) -> HttpResponse {
    let mut response = error(message);
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response
}

async fn gateway_heartbeat(
    State(state): State<AppState>,
    Extension(GatewayInstance(instance)): Extension<GatewayInstance>,
    headers: HeaderMap,
) -> HttpResponse {
    let previous = headers
        .get("x-dm-previous-instance")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok());
    // Serialize the switch with registration and checkpoint commit checks.
    let _gate = if previous.is_some() {
        Some(state.gateway_sync_gate.write().await)
    } else {
        None
    };
    match state.presence.heartbeat_status(instance, previous).await {
        Ok(status) => json(Response::ok(status)),
        Err(active) => (StatusCode::CONFLICT, Json(active)).into_response(),
    }
}

/// The gateway asks this before starting a host session; storage errors must not read as "no such room".
async fn gateway_registration(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    Extension(GatewayInstance(instance)): Extension<GatewayInstance>,
    SafeJson(request): SafeJson<RegistrationRequest>,
) -> HttpResponse {
    fn storage_failure(message: &str) -> HttpResponse {
        let mut response = error(message);
        *response.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
        response
    }
    fn refused(refusal: RegistrationRefusal) -> HttpResponse {
        json(Response::ok(
            serde_json::json!({ "allowed": false, "refusal": refusal }),
        ))
    }
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    let Ok(player) =
        state
            .config
            .ticket_keys
            .verify(&request.ticket, tickets::AUDIENCE_TUNNEL, Some(id))
    else {
        return refused(RegistrationRefusal::Ticket);
    };
    let _recovery = AppState::lock_host(&state.recovery_gates, id).await;
    let _gate = state.host_gate(id).await;
    if !state.presence.is_instance_accepted(instance).await {
        return service_unavailable("stale gateway instance");
    }
    let record = match state.repo.get(id).await {
        Ok(Some(record)) => record,
        Ok(None) => return error("host not found"),
        Err(_) => return storage_failure("cannot read host"),
    };
    match state.repo.access_role(id, player.id).await {
        Ok(Some(_)) => {}
        Ok(None) => return refused(RegistrationRefusal::NotOwner),
        Err(_) => return storage_failure("cannot read host access"),
    }
    if request.claim_id.is_none() && record.last_host_id != player.id {
        return refused(RegistrationRefusal::NotOwner);
    }
    match state.presence.state_for(id).await.0 {
        crate::model::PresenceState::Offline => {}
        crate::model::PresenceState::Online => return refused(RegistrationRefusal::Claim),
        crate::model::PresenceState::Unavailable => {
            return service_unavailable("gateway presence is unavailable");
        }
        crate::model::PresenceState::Leaving => {
            return service_unavailable("host is saving its final checkpoint");
        }
    }
    if state.registration_pending(id) {
        if !state
            .takeovers
            .registration_allowed(id, request.claim_id, player.id, Instant::now())
        {
            return refused(RegistrationRefusal::Claim);
        }
        return service_unavailable("host registration is pending");
    }
    let Ok(upload) = state.host_upload_slot(id).try_acquire_owned() else {
        return service_unavailable("world checkpoint is pending");
    };
    if let Err(err) = state.reconcile_checkpoint(id, upload).await {
        tracing::error!(host = %id, %err, "cannot reconcile checkpoint before registration");
        return storage_failure("world checkpoint is unavailable");
    }
    if request
        .base
        .and_then(|v| v.version())
        .is_none_or(|v| state.worlds.latest(id).is_none_or(|r| r.id != v))
    {
        return refused(RegistrationRefusal::VersionOutdated);
    }
    if !state
        .takeovers
        .authorize_registration(id, request.claim_id, player.id, Instant::now())
    {
        return refused(RegistrationRefusal::Claim);
    }
    match state.repo.set_last_host(id, player.id).await {
        Ok(()) => {
            state
                .registering
                .lock()
                .expect("host registration registry poisoned")
                .insert(id, (Instant::now(), instance));
            json(Response::ok(serde_json::json!({ "allowed": true })))
        }
        Err(err) => {
            tracing::error!(host = %id, %err, "cannot record the room's host");
            storage_failure("cannot record host")
        }
    }
}

async fn gateway_rejection(
    state: &AppState,
    host: Uuid,
) -> Result<Option<&'static str>, sqlx::Error> {
    let Some(record) = state.repo.get(host).await? else {
        return Ok(Some("HostNotFound"));
    };
    Ok(state
        .repo
        .access_role(host, record.last_host_id)
        .await?
        .is_none()
        .then_some("NotMember"))
}

async fn gateway_online(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    Extension(GatewayInstance(instance)): Extension<GatewayInstance>,
    SafeJson(request): SafeJson<HostSessionRequest>,
) -> HttpResponse {
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    // Checked under the gate so that a room deleted just now cannot come online.
    let _gate = state.host_gate(id).await;
    match gateway_rejection(&state, id).await {
        Ok(None) => {}
        Ok(Some("HostNotFound")) => return error("host not found"),
        Ok(Some(_)) => return error("host player is no longer a member"),
        Err(err) => return database_error(err),
    }
    let session = SessionRequest {
        host_id: id,
        session_id: request.session_id,
        game_port: request.game_port,
    };
    match state.presence.online(instance, id, session).await {
        Ok(()) => {
            state.takeovers.host_online(id);
            state
                .registering
                .lock()
                .expect("host registration registry poisoned")
                .remove(&id);
            json(Response::<()>::empty())
        }
        Err(message) => error(message),
    }
}

async fn gateway_offline(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    Extension(GatewayInstance(instance)): Extension<GatewayInstance>,
    SafeJson(request): SafeJson<OfflineRequest>,
) -> HttpResponse {
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    let _gate = state.host_gate(id).await;
    if let Err(message) = state
        .presence
        .offline(instance, id, request.session_id)
        .await
    {
        return error(message);
    }
    if matches!(
        state.presence.state_for(id).await.0,
        crate::model::PresenceState::Offline
    ) {
        let mut registering = state
            .registering
            .lock()
            .expect("host registration registry poisoned");
        if registering
            .get(&id)
            .is_some_and(|(_, reg_instance)| *reg_instance == instance)
        {
            registering.remove(&id);
        }
    }
    json(Response::<()>::empty())
}

async fn gateway_sync(
    State(state): State<AppState>,
    Extension(GatewayInstance(instance)): Extension<GatewayInstance>,
    SafeJson(request): SafeJson<SessionListRequest>,
) -> HttpResponse {
    let _gate = state.gateway_sync_gate.write().await;
    let mut accepted = Vec::with_capacity(request.sessions.len());
    let mut rejected = Vec::new();
    for session in request.sessions {
        match gateway_rejection(&state, session.host_id).await {
            Ok(None) => accepted.push(session),
            Ok(Some(reason)) => rejected.push(serde_json::json!({
                "hostId": session.host_id,
                "sessionId": session.session_id,
                "reason": reason,
            })),
            Err(err) => {
                tracing::error!(%err, "gateway synchronization failed");
                return service_unavailable("cannot validate gateway sessions");
            }
        }
    }
    let hosts: Vec<_> = accepted.iter().map(|session| session.host_id).collect();
    match state.presence.sync(instance, accepted).await {
        Ok(()) => {
            let mut registering = state
                .registering
                .lock()
                .expect("host registration registry poisoned");
            // Pending registrations from a previous dead gateway instance can never finish PUT online.
            registering.retain(|_, (_, reg_instance)| *reg_instance == instance);
            for host in hosts {
                registering.remove(&host);
                state.takeovers.host_online(host);
            }
            json(Response::ok(serde_json::json!({"rejected": rejected})))
        }
        Err(message) => error(message),
    }
}
