use super::*;
use crate::{
    model::{
        SyncChunkErrorData, SyncChunkErrorReason, SyncChunkLimits, SyncChunkMutationRequest,
        SyncChunkOutcome, SyncChunksData,
    },
    sync_chunks::{MutationError, MutationOutcome},
};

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
    match state.repo.read_sync_chunks(host_id).await {
        Ok(snapshot) => json(Response::ok(sync_chunk_data(&state, snapshot, None))),
        Err(err) => database_error(err),
    }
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
    if request.expected_revision < 0 {
        return sync_chunk_error(
            SyncChunkErrorReason::InvalidRequest,
            "expectedRevision must be nonnegative",
        );
    }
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
    match state.repo.role(host_id, request.player_id).await {
        Ok(Some(_)) => {}
        Ok(None) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    }
    match state
        .repo
        .mutate_sync_chunk(host_id, &request, delete, state.config.sync_chunk_max_total)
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
                &state,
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
