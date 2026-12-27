use super::*;
use crate::{
    model::{
        SyncChunkCoordinates, SyncChunkErrorData, SyncChunkErrorReason, SyncChunkLimits,
        SyncChunkMutationRequest, SyncChunkOutcome, SyncChunksData,
    },
    sync_chunks::{Mutation, MutationError, MutationOutcome},
};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OwnerRemoval {
    expected_revision: i64,
    chunk: SyncChunkCoordinates,
}

pub(super) struct SyncChunkJson<T>(T);

impl<S, T> FromRequest<S> for SyncChunkJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = HttpResponse;

    fn from_request(
        req: Request,
        _state: &S,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        async {
            match limits::body(req, 16 * 1024).await {
                Ok(bytes) => match serde_json::from_slice::<T>(&bytes) {
                    Ok(value) => Ok(Self(value)),
                    Err(_) => Err(sync_chunk_error(
                        SyncChunkErrorReason::InvalidRequest,
                        "invalid SyncChunk JSON request",
                    )),
                },
                Err(response) => Err(response),
            }
        }
    }
}

fn sync_chunk_limits(state: &AppState) -> SyncChunkLimits {
    SyncChunkLimits {
        max_total: state.config.sync_chunk_max_total,
    }
}

fn sync_chunk_data(
    state: &AppState,
    snapshot: crate::sync_chunks::SyncChunkSnapshot,
    outcome: Option<SyncChunkOutcome>,
) -> SyncChunksData {
    SyncChunksData {
        revision: snapshot.revision,
        chunks: snapshot.chunks,
        limits: sync_chunk_limits(state),
        outcome,
    }
}

fn sync_chunk_error(reason: SyncChunkErrorReason, message: impl Into<String>) -> HttpResponse {
    json(Response::<SyncChunkErrorData>::error_data(
        message,
        SyncChunkErrorData { reason },
    ))
}

pub(super) async fn get_sync_chunks(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => return sync_chunk_error(SyncChunkErrorReason::InvalidRequest, "invalid host id"),
    };
    let session_id = match header_session(&headers) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let _gate = state.host_gate(host_id).await;
    if !state.presence.has_active_session(host_id, session_id).await {
        return sync_chunk_error(
            SyncChunkErrorReason::SessionUnavailable,
            "host session is unavailable",
        );
    }
    if let Err(r) = state.limits.check(limits::Key::Session(session_id)) {
        return r;
    }
    read_snapshot(&state, host_id).await
}

async fn read_snapshot(state: &AppState, host_id: Uuid) -> HttpResponse {
    match state.repo.read_sync_chunks(host_id).await {
        Ok(snapshot) => json(Response::ok(sync_chunk_data(state, snapshot, None))),
        Err(err) => database_error(err),
    }
}

async fn require_owner(
    state: &AppState,
    host_id: Uuid,
    player: &TicketPlayer,
) -> Result<(), HttpResponse> {
    match state.repo.access_role(host_id, player.id).await {
        Ok(Some(HostRole::Owner)) => Ok(()),
        Ok(_) => Err(sync_chunk_error(
            SyncChunkErrorReason::OwnedByOther,
            "只有房主或系统管理员可以管理其他玩家的区块标记",
        )),
        Err(err) => Err(database_error(err)),
    }
}

pub(super) async fn list_owner_sync_chunks(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path(host_id): Path<Uuid>,
) -> HttpResponse {
    let _gate = state.host_gate(host_id).await;
    if let Err(response) = require_owner(&state, host_id, &player).await {
        return response;
    }
    read_snapshot(&state, host_id).await
}

pub(super) async fn remove_owner_sync_chunk(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path(host_id): Path<Uuid>,
    SyncChunkJson(request): SyncChunkJson<OwnerRemoval>,
) -> HttpResponse {
    let _gate = state.host_gate(host_id).await;
    if let Err(response) = require_owner(&state, host_id, &player).await {
        return response;
    }
    apply_mutation(
        &state,
        host_id,
        request.expected_revision,
        &request.chunk,
        Mutation::RemoveAny,
    )
    .await
}

async fn mutate_sync_chunk(
    state: AppState,
    host_id: String,
    request: SyncChunkMutationRequest,
    delete: bool,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => return sync_chunk_error(SyncChunkErrorReason::InvalidRequest, "invalid host id"),
    };
    let _gate = state.host_gate(host_id).await;
    if !state
        .presence
        .has_active_session(host_id, request.session_id)
        .await
    {
        return sync_chunk_error(
            SyncChunkErrorReason::SessionUnavailable,
            "host session is unavailable",
        );
    }
    if let Err(r) = state.limits.check(limits::Key::Session(request.session_id)) {
        return r;
    }
    // The session supplies the player's ID. Only the authenticated owner route
    // can remove a mark on someone else's behalf.
    match state.repo.access_role(host_id, request.player_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return sync_chunk_error(SyncChunkErrorReason::InvalidRequest, NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    }
    let mutation = if delete {
        Mutation::RemoveOwn(request.player_id)
    } else {
        Mutation::Add(request.player_id)
    };
    apply_mutation(
        &state,
        host_id,
        request.expected_revision,
        &request.chunk,
        mutation,
    )
    .await
}

async fn apply_mutation(
    state: &AppState,
    host_id: Uuid,
    expected_revision: i64,
    chunk: &SyncChunkCoordinates,
    mutation: Mutation,
) -> HttpResponse {
    if expected_revision < 0 {
        return sync_chunk_error(
            SyncChunkErrorReason::InvalidRequest,
            "expectedRevision must be nonnegative",
        );
    }
    match state
        .repo
        .mutate_sync_chunk(
            host_id,
            expected_revision,
            chunk,
            mutation,
            state.config.sync_chunk_max_total,
        )
        .await
    {
        Ok((snapshot, outcome)) => {
            let outcome = match outcome {
                MutationOutcome::Added => SyncChunkOutcome::Added,
                MutationOutcome::AlreadyPresent => SyncChunkOutcome::AlreadyPresent,
                MutationOutcome::Removed => SyncChunkOutcome::Removed,
                MutationOutcome::AlreadyAbsent => SyncChunkOutcome::AlreadyAbsent,
            };
            json(Response::ok(sync_chunk_data(
                state,
                snapshot,
                Some(outcome),
            )))
        }
        Err(MutationError::RevisionConflict) => sync_chunk_error(
            SyncChunkErrorReason::RevisionConflict,
            "SyncChunk revision conflict",
        ),
        Err(MutationError::OwnedByOther) => sync_chunk_error(
            SyncChunkErrorReason::OwnedByOther,
            "SyncChunk is owned by another player",
        ),
        Err(MutationError::TotalLimitReached) => sync_chunk_error(
            SyncChunkErrorReason::TotalLimitReached,
            "SyncChunk total limit reached",
        ),
        Err(MutationError::InvalidRequest(error)) => {
            sync_chunk_error(SyncChunkErrorReason::InvalidRequest, error.to_string())
        }
        Err(MutationError::Storage(error)) => {
            if error.to_string() == "host not found" {
                sync_chunk_error(SyncChunkErrorReason::HostNotFound, error.to_string())
            } else {
                sync_chunk_error(SyncChunkErrorReason::StorageError, error.to_string())
            }
        }
    }
}

pub(super) async fn add_sync_chunk(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    SyncChunkJson(request): SyncChunkJson<SyncChunkMutationRequest>,
) -> HttpResponse {
    mutate_sync_chunk(state, host_id, request, false).await
}

pub(super) async fn remove_sync_chunk(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    SyncChunkJson(request): SyncChunkJson<SyncChunkMutationRequest>,
) -> HttpResponse {
    mutate_sync_chunk(state, host_id, request, true).await
}

pub(super) fn header_session(headers: &HeaderMap) -> Result<Uuid, HttpResponse> {
    let value = headers.get("x-dm-session").ok_or_else(|| {
        sync_chunk_error(
            SyncChunkErrorReason::InvalidRequest,
            "X-DM-Session is required",
        )
    })?;
    let value = value.to_str().map_err(|_| {
        sync_chunk_error(SyncChunkErrorReason::InvalidRequest, "invalid X-DM-Session")
    })?;
    Uuid::parse_str(value)
        .map_err(|_| sync_chunk_error(SyncChunkErrorReason::InvalidRequest, "invalid X-DM-Session"))
}
