#![allow(clippy::manual_async_fn, clippy::result_large_err)]

use crate::{
    config::{Config, MAX_MEMBERS_PER_HOST},
    db::PgHostRepo,
    model::{
        AddMemberRequest, HeartbeatData, HostBriefData, HostData, HostRecord, HostRole,
        HostSessionRequest, InfoData, OfflineRequest, RegistrationRefusal, RegistrationRequest,
        RenameHostRequest, Response, SessionListRequest, SessionRequest, SpeedTestUploadData,
        SyncChunkErrorData, SyncChunkErrorReason, SyncChunkLimits, SyncChunkMutationRequest,
        SyncChunkOutcome, SyncChunksData, TakeoverData, TakeoverErrorReason, TakeoverOutcome,
        TakeoverRequest,
    },
    mods::ModFingerprint,
    presence::Presence,
    store::{HostDiskStore, validate_name},
    sync_chunks::{MutationError, MutationOutcome},
    takeover::{CandidateMetrics, ClaimOutcome, ReportError, Takeovers},
    tickets::{self, TicketPlayer},
    v3::distribution::Registry,
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{DefaultBodyLimit, Extension, FromRequest, FromRequestParts, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response as HttpResponse},
    routing::{get, post, put},
};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use sha1::{Digest, Sha1};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, OwnedMutexGuard, RwLock, RwLockReadGuard, Semaphore},
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

mod limits;

#[derive(Clone)]
pub struct AppState {
    limits: Arc<limits::Limits>,
    pub config: Config,
    pub store: HostDiskStore,
    pub repo: PgHostRepo,
    creation_gate: Arc<Mutex<()>>,
    registering: Arc<StdMutex<HashMap<Uuid, (Instant, Uuid)>>>,
    pub presence: Presence,
    create_receive_slots: Arc<Semaphore>,
    create_processing_slots: Arc<Semaphore>,
    upload_receive_slots: Arc<Semaphore>,
    upload_processing_slots: Arc<Semaphore>,
    host_upload_slots: Arc<StdMutex<HashMap<Uuid, Arc<Semaphore>>>>,
    pub worlds: Registry,
    // Full gateway reconciliation replaces all sessions. Other mutations only
    // serialize on the host they affect. A stream owns its revision independently.
    gateway_sync_gate: Arc<RwLock<()>>,
    host_gates: Arc<StdMutex<HashMap<Uuid, std::sync::Weak<Mutex<()>>>>>,
    pub takeovers: Takeovers,
}

const PROCESSING_SLOTS: u32 = 32;

impl AppState {
    /// Called only after both listeners have drained. A disconnected request can
    /// leave an independent creation or checkpoint task holding its permit.
    pub async fn drain_uploads(&self) {
        let _all = self
            .upload_processing_slots
            .acquire_many(PROCESSING_SLOTS)
            .await;
    }

    pub async fn new(mut config: Config) -> anyhow::Result<Self> {
        let repo = PgHostRepo::connect(
            config
                .database
                .take()
                .ok_or_else(|| anyhow::anyhow!("missing database configuration"))?,
        )
        .await?;
        let store = HostDiskStore::open(&config.data_dir)?;
        let state = Self::with_storage(config, repo, store);
        state.recover_creations().await?;
        crate::v3::storage::Scratch::clean_interrupted(state.store.staging_path())?;
        for host in state.repo.checkpoint_hosts().await? {
            if let Err(error) =
                crate::v3::storage::Scratch::clean_interrupted(&state.store.host_root(host))
            {
                tracing::warn!(%host,%error,"interrupted upload cleanup failed");
            }
            if let Err(error) = state.flush_checkpoint(host).await {
                tracing::error!(%host, %error, "checkpoint recovery failed");
            }
        }
        let worker = state.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = worker.recover_creations().await {
                    tracing::warn!(%error, "cannot reconcile pending host creation");
                }
                match worker.repo.cleanup_tasks().await {
                    Ok(hosts) => {
                        for host in hosts {
                            if let Err(error) = worker.cleanup_host(host).await {
                                tracing::warn!(%host, %error, "cannot clean deleted host");
                            }
                        }
                    }
                    Err(error) => tracing::warn!(%error, "cannot read host cleanup tasks"),
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        Ok(state)
    }

    fn with_storage(config: Config, repo: PgHostRepo, store: HostDiskStore) -> Self {
        Self {
            store,
            repo,
            config,
            worlds: Registry::default(),
            limits: Arc::default(),
            creation_gate: Arc::default(),
            registering: Arc::default(),
            presence: Presence::default(),
            create_receive_slots: Arc::new(Semaphore::new(32)),
            create_processing_slots: Arc::new(Semaphore::new(8)),
            upload_receive_slots: Arc::new(Semaphore::new(128)),
            upload_processing_slots: Arc::new(Semaphore::new(PROCESSING_SLOTS as usize)),
            host_upload_slots: Arc::default(),
            gateway_sync_gate: Arc::default(),
            host_gates: Arc::default(),
            takeovers: Takeovers::default(),
        }
    }

    async fn recover_creations(&self) -> anyhow::Result<()> {
        let _gate = self.creation_gate.lock().await;
        for (host, creator) in self.store.pending_creations()? {
            if let Err(error) = self.resolve_creation(host, creator).await {
                tracing::warn!(%host, %error, "host creation remains pending");
            }
        }
        Ok(())
    }

    async fn resolve_creation(&self, host: Uuid, creator: Uuid) -> anyhow::Result<bool> {
        let committed = self.repo.creation_committed(host, creator).await?;
        if let Err(error) = self.store.finish_creation(host, committed) {
            tracing::warn!(%host, %error, "cannot clear host creation staging");
        }
        Ok(committed)
    }

    async fn cleanup_host(&self, host: Uuid) -> anyhow::Result<()> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.remove_world(host)).await??;
        self.repo.finish_cleanup(host).await?;
        Ok(())
    }

    fn registration_pending(&self, host: Uuid) -> bool {
        let mut registering = self
            .registering
            .lock()
            .expect("host registration registry poisoned");
        registering.retain(|_, (time, _)| time.elapsed() < Duration::from_secs(30));
        registering.contains_key(&host)
    }

    async fn host_gate(&self, id: Uuid) -> (OwnedMutexGuard<()>, RwLockReadGuard<'_, ()>) {
        let gate = {
            let mut gates = self.host_gates.lock().unwrap();
            gates.retain(|_, g| g.strong_count() > 0);
            let weak = gates.entry(id).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let gate = Arc::new(Mutex::new(()));
                *weak = Arc::downgrade(&gate);
                gate
            })
        };
        let guard = gate.lock_owned().await;
        (guard, self.gateway_sync_gate.read().await)
    }

    fn host_upload_slot(&self, host_id: Uuid) -> Arc<Semaphore> {
        self.host_upload_slots
            .lock()
            .expect("host upload slot registry poisoned")
            .entry(host_id)
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone()
    }
}

pub fn router(state: AppState) -> Router {
    // Anything a player can reach needs a ticket from the RDI master.
    let player_routes = Router::new()
        .route("/hosts", get(list_my_hosts).post(create_host))
        .route(
            "/hosts/{host_id}",
            get(get_host).patch(rename_host).delete(delete_host),
        )
        .route(
            "/hosts/{host_id}/members",
            get(list_members).post(add_member),
        )
        .route(
            "/hosts/{host_id}/members/{account_id}",
            axum::routing::delete(remove_member),
        )
        .route("/hosts/{host_id}/mods", get(get_host_mods))
        .route("/hosts/{host_id}/world-checkpoint/sync", post(sync_world))
        .route("/hosts/{host_id}/world-checkpoint/entries", post(entries))
        .route(
            "/hosts/{host_id}/candidates/{candidate_id}",
            put(report_candidate),
        )
        .route("/hosts/{host_id}/takeover", post(claim_takeover))
        .route(
            "/hosts/{host_id}/takeover/{claim_id}",
            put(renew_takeover).delete(release_takeover),
        )
        .route("/speedtest/upload", post(speed_test_upload))
        .layer(DefaultBodyLimit::max(64 << 10))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_player,
        ));
    // Only a host that passed registration knows its session id, and these routes check it. They
    // need no ticket, so a running room keeps saving while the RDI master is away.
    let session_routes = Router::new()
        .route("/hosts/{host_id}/leaving", post(announce_leaving))
        .route(
            "/hosts/{host_id}/session/members/{account_id}",
            get(session_member),
        )
        .route(
            "/hosts/{host_id}/world-checkpoint/status",
            get(world_checkpoint_status),
        )
        .route(
            "/hosts/{host_id}/world-checkpoint/upload",
            post(upload_world_checkpoint),
        )
        .route(
            "/hosts/{host_id}/sync-chunks",
            get(get_sync_chunks)
                .put(add_sync_chunk)
                .delete(remove_sync_chunk),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            limit_session_source,
        ));
    Router::new()
        .route("/info", get(info))
        .merge(player_routes)
        .merge(session_routes)
        .merge(gateway_routes(&state))
        .fallback(|| async { error("route not found") })
        .method_not_allowed_fallback(|| async { error("method not allowed") })
        .layer(middleware::from_fn_with_state(
            state.clone(),
            limit_anonymous,
        ))
        .with_state(state)
}

pub fn gateway_router(state: AppState) -> Router {
    gateway_routes(&state).with_state(state)
}

fn gateway_routes(state: &AppState) -> Router<AppState> {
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

fn json<T: serde::Serialize>(value: Response<T>) -> HttpResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        Json(value),
    )
        .into_response()
}

fn error(message: impl Into<String>) -> HttpResponse {
    json(Response::<()>::error(message))
}

fn unauthorized() -> HttpResponse {
    let mut response = error("authentication required");
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

async fn limit_session_source(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> HttpResponse {
    // Headers are untrusted. Never allocate a bucket for a caller-supplied UUID.
    // Sync chunk mutations authenticate in the small JSON body.
    let host = request
        .uri()
        .path()
        .split('/')
        .nth(2)
        .and_then(|id| Uuid::parse_str(id).ok());
    let active = match (host, header_session(request.headers())) {
        (Some(id), Ok(session)) => state.presence.has_active_session(id, session).await,
        _ => false,
    };
    if !active {
        if let Err(r) = state.limits.anonymous(&request) {
            return r;
        }
    }
    next.run(request).await
}

async fn limit_anonymous(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> HttpResponse {
    let path = request.uri().path();
    if path == "/info"
        || request
            .extensions()
            .get::<axum::extract::MatchedPath>()
            .is_none()
    {
        if let Err(r) = state.limits.anonymous(&request) {
            return r;
        }
    }
    next.run(request).await
}

async fn require_player(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> HttpResponse {
    let player = bearer_token(request.headers())
        .ok_or(())
        .and_then(|ticket| {
            state
                .config
                .ticket_keys
                .verify(ticket, tickets::AUDIENCE_API, None)
                .map_err(|_| ())
        });
    match player {
        Ok(player) => {
            if let Err(r) = state.limits.check(limits::Key::player(player.id, &request)) {
                return r;
            }
            request.extensions_mut().insert(player);
            next.run(request).await
        }
        Err(()) => state
            .limits
            .anonymous(&request)
            .err()
            .unwrap_or_else(unauthorized),
    }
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

/// Takes the same time wherever the values differ, so a guess cannot be refined byte by byte.
fn constant_time_eq(expected: &str, presented: &str) -> bool {
    expected.len() == presented.len()
        && expected
            .bytes()
            .zip(presented.bytes())
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

async fn info(State(state): State<AppState>) -> HttpResponse {
    json(Response::ok(InfoData {
        public_host: state.config.public_host.clone(),
        tunnel_port: state.config.tunnel_port,
        world_checkpoint_api_version: 3,
        world_checkpoint_limits: state.config.world_checkpoint,
        server_time_seconds: tickets::unix_seconds(),
    }))
}

#[derive(Debug)]

struct SafeJson<T>(T);

struct SyncChunkJson<T>(T);

impl<S, T> FromRequest<S> for SafeJson<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = HttpResponse;

    fn from_request(
        req: Request,
        state: &S,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        async {
            match tokio::time::timeout(
                Duration::from_secs(10),
                axum::Json::<T>::from_request(req, state),
            )
            .await
            {
                Ok(Ok(Json(value))) => Ok(Self(value)),
                Ok(Err(e)) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                    Err(limits::reject(e.status(), "BodyTooLarge"))
                }
                Ok(Err(_)) => Err(error("invalid JSON request")),
                Err(_) => Err(limits::reject(StatusCode::REQUEST_TIMEOUT, "BodyTimeout")),
            }
        }
    }
}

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

struct SafePath<T>(T);

impl<S, T> FromRequestParts<S> for SafePath<T>
where
    S: Send + Sync,
    T: DeserializeOwned + Send,
{
    type Rejection = HttpResponse;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        Path::<T>::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|_| error("房间或玩家ID格式无效"))
    }
}

const NO_HOST_ACCESS: &str = "房间不存在或无权访问";
fn database_error(err: impl std::fmt::Display) -> HttpResponse {
    tracing::error!(error = %err, "DM storage operation failed");
    error("房间服务暂时不可用，请稍后重试")
}

fn business_error(err: anyhow::Error) -> HttpResponse {
    if err.downcast_ref::<sqlx::Error>().is_some() {
        database_error(err)
    } else {
        error(err.to_string())
    }
}

async fn require_role(state: &AppState, id: Uuid, player: Uuid) -> Result<HostRole, HttpResponse> {
    match state.repo.role(id, player).await {
        Ok(Some(role)) => Ok(role),
        Ok(None) => Err(error(NO_HOST_ACCESS)),
        Err(err) => Err(database_error(err)),
    }
}

async fn list_my_hosts(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
) -> HttpResponse {
    let records = match state.repo.list(player.id).await {
        Ok(records) => records,
        Err(err) => return database_error(err),
    };
    let mut hosts = Vec::with_capacity(records.len());
    for (record, role, member_count) in records {
        let (presence, _) = state.presence.state_for(record.id).await;
        hosts.push(HostBriefData {
            id: record.id,
            name: record.name,
            state: presence,
            creator_id: record.creator_id,
            role,
            modpack_id: record.modpack_id,
            pack_ver: record.pack_ver,
            member_count,
        });
    }
    json(Response::ok(hosts))
}

async fn delete_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    use crate::model::PresenceState;
    const BUSY: &str = "房间正忙，请稍后再试";
    let _gate = state.host_gate(id).await;
    match require_role(&state, id, player.id).await {
        Ok(HostRole::Owner) => {}
        Ok(HostRole::Member) => return error("只有房间创建者才能删除房间"),
        Err(response) => return response,
    }
    match state.presence.state_for(id).await.0 {
        PresenceState::Offline => {}
        PresenceState::Online | PresenceState::Leaving => {
            return error("房间还在运行，房主退出后才能删除");
        }
        PresenceState::Unavailable => return error("暂时无法确认房间状态，请稍后再试"),
    }
    if state.registration_pending(id) || state.takeovers.state(id, Instant::now()).is_some() {
        return error("房间正在被接管，请稍后再试");
    }
    let slot = state.host_upload_slot(id);
    let Ok(_upload) = slot.try_acquire_owned() else {
        return error(BUSY);
    };
    if state.worlds.with(id, |v| v.busy()).unwrap_or_default() {
        return error(BUSY);
    }
    match state.repo.delete(id).await {
        Ok(true) => {}
        Ok(false) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    }
    state.worlds.forget(id);
    state.takeovers.forget(id);
    state
        .host_upload_slots
        .lock()
        .expect("host upload slot registry poisoned")
        .remove(&id);
    json(Response::<()>::empty())
}

async fn get_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    let role = match require_role(&state, id, player.id).await {
        Ok(role) => role,
        Err(response) => return response,
    };
    let (mut presence, game_port) = state.presence.state_for(id).await;
    if matches!(presence, crate::model::PresenceState::Offline) && state.registration_pending(id) {
        presence = crate::model::PresenceState::Leaving;
    }
    if matches!(presence, crate::model::PresenceState::Offline) {
        let slot = state.host_upload_slot(id);
        if let Ok(_upload) = slot.try_acquire_owned() {
            if let Err(err) = state.flush_checkpoint(id).await {
                tracing::warn!(host = %id, %err, "cannot reconcile offline checkpoint");
                presence = crate::model::PresenceState::Unavailable;
            }
        } else {
            presence = crate::model::PresenceState::Unavailable;
        }
    }
    let (host, fingerprint) = match state.repo.get(id).await {
        Ok(Some(host)) => match state.repo.mods(id).await {
            Ok(mods) => (host, mods.map(|value| value.fingerprint.registries.overall)),
            Err(err) => return database_error(err),
        },
        Ok(None) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    };
    json(Response::ok(HostData {
        id: host.id,
        name: host.name,
        state: presence,
        game_port,
        creator_id: host.creator_id,
        last_host_id: host.last_host_id,
        role,
        modpack_id: host.modpack_id,
        pack_ver: host.pack_ver,
        checkpoint_sequence: host.checkpoint_sequence,
        checkpoint_cycle_id: host.checkpoint_cycle_id,
        checkpoint_manifest_sha1: host.manifest_sha1,
        mod_fingerprint: fingerprint,
        takeover: state.takeovers.state(id, Instant::now()),
    }))
}

async fn get_host_mods(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    if let Err(response) = require_role(&state, id, player.id).await {
        return response;
    }
    match state.repo.mods(id).await {
        Ok(Some(mods)) => json(Response::ok(mods)),
        Ok(None) => json(Response::<()>::empty()),
        Err(err) => database_error(err),
    }
}

async fn rename_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
    SafeJson(request): SafeJson<RenameHostRequest>,
) -> HttpResponse {
    let _gate = state.host_gate(id).await;
    match require_role(&state, id, player.id).await {
        Ok(HostRole::Owner) => {}
        Ok(HostRole::Member) => return error("只有房间创建者才能重命名房间"),
        Err(response) => return response,
    }
    let name = request.name.trim();
    if let Err(err) = validate_name(name) {
        return error(err.to_string());
    }
    match state.repo.rename(id, name).await {
        Ok(()) => json(Response::ok(serde_json::json!({"id": id, "name": name}))),
        Err(err) => database_error(err),
    }
}

async fn list_members(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    if let Err(response) = require_role(&state, id, player.id).await {
        return response;
    }
    match state.repo.members(id).await {
        Ok(members) => json(Response::ok(members)),
        Err(err) => database_error(err),
    }
}

async fn add_member(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
    SafeJson(request): SafeJson<AddMemberRequest>,
) -> HttpResponse {
    let _gate = state.host_gate(id).await;
    match require_role(&state, id, player.id).await {
        Ok(HostRole::Owner) => {}
        Ok(HostRole::Member) => return error("只有房间创建者才能邀请好友"),
        Err(response) => return response,
    }
    match state
        .repo
        .add_member(id, request.qq.trim(), MAX_MEMBERS_PER_HOST)
        .await
    {
        Ok(member) => json(Response::ok(member)),
        Err(err) => business_error(err),
    }
}

async fn remove_member(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((host, account)): SafePath<(Uuid, Uuid)>,
) -> HttpResponse {
    use crate::model::PresenceState;
    let _gate = state.host_gate(host).await;
    match require_role(&state, host, player.id).await {
        Ok(HostRole::Owner) if player.id != account => {}
        Ok(HostRole::Member) if player.id == account => {}
        Ok(_) => return error("无法移除该成员"),
        Err(response) => return response,
    }
    let record = match state.repo.get(host).await {
        Ok(Some(record)) => record,
        Ok(None) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    };
    let (presence, _) = state.presence.state_for(host).await;
    if matches!(presence, PresenceState::Unavailable) {
        return error("暂时无法确认房间状态，请稍后再试");
    }
    if record.last_host_id == account
        && (!matches!(presence, PresenceState::Offline) || state.registration_pending(host))
    {
        return error("该玩家正在托管房间，请等对方保存退出后再移除");
    }
    match state.repo.remove_member(host, account).await {
        Ok(true) => json(Response::<()>::empty()),
        Ok(false) => error("无法移除该成员"),
        Err(err) => database_error(err),
    }
}

async fn session_member(
    State(state): State<AppState>,
    SafePath((host, account)): SafePath<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> HttpResponse {
    let _gate = state.host_gate(host).await;
    if let Err(response) = checkpoint_session(&state, host, &headers).await {
        return response;
    }
    match state.repo.role(host, account).await {
        Ok(role) => json(Response::ok(role.is_some())),
        Err(err) => database_error(err),
    }
}

/// The host announces a graceful shutdown before its final checkpoint, so guests it is about to
/// disconnect keep waiting instead of seeing the room online and giving up on taking it over.
async fn announce_leaving(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
) -> HttpResponse {
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    let session = match header_session(&headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    if state.presence.leaving(id, session).await {
        if let Err(r) = state.limits.check(limits::Key::Control(session)) {
            return r;
        }
        json(Response::<()>::empty())
    } else {
        error("host session is unavailable")
    }
}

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
    require_role(state, host, player).await?;
    Ok((host, guard))
}

fn duration_ms(value: std::time::Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
}

async fn report_candidate(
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

async fn claim_takeover(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    Path(host_id): Path<String>,
    SafeJson(request): SafeJson<TakeoverRequest>,
) -> HttpResponse {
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
    let Ok(_upload) = state.host_upload_slot(host).try_acquire_owned() else {
        return takeover_error(
            TakeoverErrorReason::HostLeaving,
            "world checkpoint is pending",
        );
    };
    if let Err(err) = state.flush_checkpoint(host).await {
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

async fn renew_takeover(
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

async fn release_takeover(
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

const SPEED_TEST_MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

async fn speed_test_upload(request: Request) -> HttpResponse {
    match limits::body(request, SPEED_TEST_MAX_UPLOAD_BYTES).await {
        Ok(bytes) => json(Response::ok(SpeedTestUploadData {
            bytes: bytes.len() as u64,
        })),
        Err(response) => response,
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

fn header_session(headers: &HeaderMap) -> Result<Uuid, HttpResponse> {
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

async fn get_sync_chunks(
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

async fn add_sync_chunk(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    SyncChunkJson(request): SyncChunkJson<SyncChunkMutationRequest>,
) -> HttpResponse {
    mutate_sync_chunk(state, host_id, request, false).await
}

async fn remove_sync_chunk(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    SyncChunkJson(request): SyncChunkJson<SyncChunkMutationRequest>,
) -> HttpResponse {
    mutate_sync_chunk(state, host_id, request, true).await
}

mod worlds;
use worlds::*;

const GATEWAY_INSTANCE_HEADER: &str = "x-dm-gateway-instance";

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
    match state.presence.heartbeat(instance, previous).await {
        Ok(sync_required) => json(Response::ok(HeartbeatData { sync_required })),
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
    let _gate = state.host_gate(id).await;
    if !state.presence.is_instance_accepted(instance).await {
        return service_unavailable("stale gateway instance");
    }
    let record = match state.repo.get(id).await {
        Ok(Some(record)) => record,
        Ok(None) => return error("host not found"),
        Err(_) => return storage_failure("cannot read host"),
    };
    match state.repo.role(id, player.id).await {
        Ok(Some(_)) => {}
        Ok(None) => return refused(RegistrationRefusal::NotOwner),
        Err(_) => return storage_failure("cannot read host members"),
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
        return refused(RegistrationRefusal::Claim);
    }
    let Ok(_upload) = state.host_upload_slot(id).try_acquire_owned() else {
        return service_unavailable("world checkpoint is pending");
    };
    if let Err(err) = state.flush_checkpoint(id).await {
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

async fn validate_gateway_host(state: &AppState, host: Uuid) -> Result<(), HttpResponse> {
    let record = match state.repo.get(host).await {
        Ok(Some(record)) => record,
        Ok(None) => return Err(error("host not found")),
        Err(err) => return Err(database_error(err)),
    };
    match state.repo.role(host, record.last_host_id).await {
        Ok(Some(_)) => Ok(()),
        Ok(None) => Err(error("host player is no longer a member")),
        Err(err) => Err(database_error(err)),
    }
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
    if let Err(response) = validate_gateway_host(&state, id).await {
        return response;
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
    for session in &request.sessions {
        if let Err(response) = validate_gateway_host(&state, session.host_id).await {
            return response;
        }
    }
    let hosts: Vec<_> = request
        .sessions
        .iter()
        .map(|session| session.host_id)
        .collect();
    match state.presence.sync(instance, request.sessions).await {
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
            json(Response::<()>::empty())
        }
        Err(message) => error(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const GW: Uuid = Uuid::from_u128(0x019aa000000070008000000000000001);
    use crate::tickets::test_support::{TEST_PLAYER, test_key, valid_ticket};
    use axum::body::Body;
    use http_body_util::BodyExt;

    use tempfile::tempdir;
    use tower::ServiceExt;

    const TEST_GATEWAY_TOKEN: &str = "test-gateway-token";

    fn with_auth_config(mut state: AppState) -> AppState {
        state.config.ticket_keys.add(test_key().verifying_key());
        state.config.gateway_token = Some(TEST_GATEWAY_TOKEN.to_owned());
        state
    }

    /// The real router, with the credentials a well-behaved caller would send filled in.
    fn authed_router(state: AppState) -> Router {
        router(with_auth_config(state)).layer(axum::middleware::map_request(
            |mut request: Request| async move {
                if request.uri().path().starts_with("/gateway/") {
                    request
                        .headers_mut()
                        .entry(GATEWAY_INSTANCE_HEADER)
                        .or_insert(GW.to_string().parse().unwrap());
                }
                if !request.headers().contains_key(header::AUTHORIZATION) {
                    let credential = if request.uri().path().starts_with("/gateway/") {
                        TEST_GATEWAY_TOKEN.to_owned()
                    } else {
                        valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None)
                    };
                    request.headers_mut().insert(
                        header::AUTHORIZATION,
                        format!("Bearer {credential}").parse().unwrap(),
                    );
                }
                request
            },
        ))
    }

    fn initial(name: &str, creator: Uuid) -> Vec<u8> {
        use crate::v3::*;
        let meta = serde_json::to_vec(&serde_json::json!({
            "name":name, "hostPlayerId":creator, "createRequestId":Uuid::now_v7(),
            "modpackId":test_pack_id(), "packVer":"1.0", "capturedAtMs":123,
            "modFingerprint":crate::mods::tests::fingerprint(&[("minecraft","a")])
        }))
        .unwrap();
        let mut records = Records::default();
        records
            .files
            .insert("level.dat".into(), File::Raw(Object::of(b"init").unwrap()));
        let mut body = vec![];
        Envelope::Initial {
            meta,
            manifest: Manifest {
                host: Uuid::nil(),
                sequence: 1,
                cycle: Uuid::now_v7(),
                records,
            },
        }
        .encode(&mut body, None, |_| Ok(b"init".to_vec()))
        .unwrap();
        body
    }

    async fn test_version(app: &Router, host: Uuid) -> serde_json::Value {
        let data = player_call(
            app,
            "GET",
            &format!("/hosts/{host}"),
            &valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None),
        )
        .await;
        let h = &data["data"];
        serde_json::json!({"sequence":h["checkpointSequence"],"cycleId":h["checkpointCycleId"],"manifestSha1":h["checkpointManifestSha1"]})
    }

    #[tokio::test]
    async fn upload_receivers_are_shared_and_slow_bodies_do_not_use_processing_slots() {
        let dir = tempdir().unwrap();
        let mut config = test_config(dir.path());
        config.max_upload_bytes = 2;
        let state = unit_state(config);
        gateway_ready(&state).await;
        let id = Uuid::now_v7();
        let session = host_online(&state, id).await;
        let app = authed_router(state.clone());
        let _other_receivers = state.upload_receive_slots.try_acquire_many(127).unwrap();
        let (mut client, server) = tokio::io::duplex(1);
        let request = Request::post("/hosts")
            .body(Body::from_stream(ReaderStream::new(server)))
            .unwrap();
        let upload = tokio::spawn(app.clone().oneshot(request));
        // The second byte cannot be sent until the handler has read the first.
        tokio::time::timeout(Duration::from_secs(3), client.write_all(b"ab"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.upload_receive_slots.available_permits(), 0);
        assert_eq!(state.upload_processing_slots.available_permits(), 32);
        let checkpoint = Request::post(format!("/hosts/{id}/world-checkpoint/upload"))
            .header("X-DM-Session", session.to_string())
            .header("X-DM-Upload-Sha1", hex::encode(Sha1::digest(b"")))
            .body(Body::empty())
            .unwrap();
        let response = app.oneshot(checkpoint).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "3");

        client.write_all(b"c").await.unwrap();
        drop(client);
        assert_eq!(
            upload.await.unwrap().unwrap().status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(state.upload_receive_slots.available_permits(), 1);
        assert_eq!(state.upload_processing_slots.available_permits(), 32);
        assert_eq!(state.store.staging_path().read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn shutdown_waits_for_detached_uploads() {
        let dir = tempdir().unwrap();
        let state = unit_state(test_config(dir.path()));
        let staged = receive_upload(
            &state,
            Request::new(Body::from("staged")),
            UploadKind::Create,
        )
        .await
        .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), state.drain_uploads())
                .await
                .is_err()
        );
        drop(staged);
        tokio::time::timeout(Duration::from_secs(1), state.drain_uploads())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn creation_cannot_exhaust_checkpoint_capacity() {
        let dir = tempdir().unwrap();
        let state = unit_state(test_config(dir.path()));
        let request = || Request::new(Body::from("staged"));
        let full = state.create_receive_slots.try_acquire_many(32).unwrap();
        assert!(
            matches!(receive_upload(&state, request(), UploadKind::Create).await, Err(r) if r.status()==503)
        );
        let checkpoint = receive_upload(&state, request(), UploadKind::Checkpoint)
            .await
            .unwrap();
        drop((full, checkpoint));
        let mut creates = Vec::new();
        for _ in 0..8 {
            creates.push(
                receive_upload(&state, request(), UploadKind::Create)
                    .await
                    .unwrap(),
            );
        }
        let waiting = receive_upload(&state, request(), UploadKind::Create);
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut waiting)
                .await
                .is_err()
        );
        assert_eq!(state.upload_processing_slots.available_permits(), 24);
        let checkpoint = receive_upload(&state, request(), UploadKind::Checkpoint)
            .await
            .unwrap();
        assert_eq!(state.upload_processing_slots.available_permits(), 23);
        drop((checkpoint, creates));
        waiting.await.unwrap();
        assert_eq!(state.create_processing_slots.available_permits(), 8);
        assert_eq!(state.create_receive_slots.available_permits(), 32);
    }

    #[tokio::test]
    async fn upload_processing_is_bounded_and_releases_the_receive_slot_on_handoff() {
        let dir = tempdir().unwrap();
        let state = unit_state(test_config(dir.path()));
        let request = || Request::new(Body::from("staged"));
        let mut writers = Vec::new();
        for _ in 0..32 {
            writers.push(
                receive_upload(&state, request(), UploadKind::Checkpoint)
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(state.upload_processing_slots.available_permits(), 0);
        assert_eq!(state.upload_receive_slots.available_permits(), 128);

        let waiting = receive_upload(&state, request(), UploadKind::Checkpoint);
        tokio::pin!(waiting);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut waiting)
                .await
                .is_err()
        );
        assert_eq!(state.upload_receive_slots.available_permits(), 127);
        drop(writers.pop());
        let next = tokio::time::timeout(Duration::from_secs(3), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.upload_receive_slots.available_permits(), 128);
        assert_eq!(state.upload_processing_slots.available_permits(), 0);
        drop((writers, next));
        assert_eq!(state.upload_processing_slots.available_permits(), 32);
        assert_eq!(state.store.staging_path().read_dir().unwrap().count(), 0);
    }

    #[tokio::test]
    async fn checkpoint_admission_is_per_host_and_releases_on_drop() {
        let dir = tempdir().unwrap();
        let state = unit_state(Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        });
        let host_a = Uuid::now_v7();
        let host_b = Uuid::now_v7();
        let guard = state.host_gate(host_a).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(10), state.host_gate(host_a))
                .await
                .is_err()
        );
        let other_gate = tokio::time::timeout(Duration::from_secs(1), state.host_gate(host_b))
            .await
            .unwrap();
        assert!(state.gateway_sync_gate.try_write().is_err());
        drop((guard, other_gate));
        assert!(state.gateway_sync_gate.try_write().is_ok());
        let first = state.host_upload_slot(host_a).try_acquire_owned().unwrap();
        assert!(state.host_upload_slot(host_a).try_acquire_owned().is_err());
        let other = state.host_upload_slot(host_b).try_acquire_owned().unwrap();
        drop(other);
        drop(first);
        assert!(state.host_upload_slot(host_a).try_acquire_owned().is_ok());
    }

    #[tokio::test]
    async fn retired_sync_chunk_snapshot_routes_are_gone() {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let app = authed_router(unit_state(config));
        let host_id = Uuid::now_v7();
        for uri in [
            format!("/hosts/{host_id}/sync-chunks/snapshot"),
            format!("/hosts/{host_id}/sync-chunks/snapshot/status"),
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["code"], -1);
            assert_eq!(value["msg"], "route not found");
        }
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn create_response_is_http_200_and_omits_null_data_on_error(pool: sqlx::PgPool) {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let app = authed_router(pg_state(config, pool).await);
        let (content_type, body) = ("application/octet-stream", initial("Room", TEST_PLAYER));
        let request = Request::builder()
            .method("POST")
            .uri("/hosts")
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], 0);
        assert!(value.get("data").is_some());

        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/hosts/{}", Uuid::now_v7()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], -1);
        assert!(value.get("data").is_none());
    }

    pub(super) fn test_config(dir: &std::path::Path) -> Config {
        Config {
            data_dir: dir.to_owned(),
            ..Config::default()
        }
    }

    pub(super) fn unit_state(config: Config) -> AppState {
        let repo = PgHostRepo::test_lazy();
        let store = HostDiskStore::open(&config.data_dir).unwrap();
        AppState::with_storage(config, repo, store)
    }

    async fn pg_state(config: Config, pool: sqlx::PgPool) -> AppState {
        let repo = PgHostRepo::test_pool(pool).await;
        let store = HostDiskStore::open(&config.data_dir).unwrap();
        let state = with_auth_config(AppState::with_storage(config, repo, store));
        state.repo.test_account(TEST_PLAYER).await;
        state
    }

    async fn auth_state(pool: sqlx::PgPool) -> (tempfile::TempDir, AppState) {
        let dir = tempdir().unwrap();
        let state = pg_state(test_config(dir.path()), pool).await;
        (dir, state)
    }

    fn test_host(creator: Uuid) -> HostRecord {
        HostRecord {
            id: Uuid::now_v7(),
            name: "room".into(),
            creator_id: creator,
            last_host_id: creator,
            modpack_id: test_pack_id(),
            pack_ver: "1.0".into(),
            checkpoint_sequence: 0,
            checkpoint_cycle_id: None,
            world_bytes: 0,
            manifest_sha1: None,
        }
    }

    fn test_pack_id() -> Uuid {
        Uuid::from_u128(Uuid::now_v7().as_u128().rotate_left(32) & !0xffff_ffff)
    }

    async fn room_with_creator(state: &AppState, creator: Uuid) -> Uuid {
        state.repo.test_account(creator).await;
        let app = router(state.clone());
        let reply = create_room(
            &app,
            &valid_ticket(tickets::AUDIENCE_API, creator, None),
            None,
        )
        .await;
        serde_json::from_value(reply["data"]["id"].clone()).unwrap_or_else(|_| panic!("{reply}"))
    }

    async fn status_with(
        app: &Router,
        method: &str,
        uri: &str,
        credential: Option<&str>,
    ) -> StatusCode {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(credential) = credential {
            builder = builder
                .header(header::AUTHORIZATION, format!("Bearer {credential}"))
                .header(GATEWAY_INSTANCE_HEADER, GW.to_string());
        }
        app.clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    async fn register(
        app: &Router,
        room: Uuid,
        claim: Option<Uuid>,
        ticket: &str,
    ) -> serde_json::Value {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/gateway/hosts/{room}/registration"))
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {TEST_GATEWAY_TOKEN}"),
            ).header(GATEWAY_INSTANCE_HEADER, GW.to_string())
            .body(Body::from(
                serde_json::json!({"claimId": claim, "ticket": ticket, "base":test_version(app,room).await}).to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["data"].clone()
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn player_routes_need_an_api_ticket(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let room = room_with_creator(&state, TEST_PLAYER).await;
        let app = router(state);
        let api = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        let tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(room));
        let expired =
            crate::tickets::test_support::ticket(tickets::AUDIENCE_API, TEST_PLAYER, None, 1000);
        let candidate = Uuid::now_v7();
        let claim = Uuid::now_v7();
        for (method, uri) in [
            ("POST", "/hosts".to_owned()),
            ("GET", format!("/hosts/{room}")),
            ("GET", format!("/hosts/{room}/mods")),
            ("POST", format!("/hosts/{room}/world-checkpoint/sync")),
            ("POST", format!("/hosts/{room}/world-checkpoint/entries")),
            ("PUT", format!("/hosts/{room}/candidates/{candidate}")),
            ("POST", format!("/hosts/{room}/takeover")),
            ("PUT", format!("/hosts/{room}/takeover/{claim}")),
            ("DELETE", format!("/hosts/{room}/takeover/{claim}")),
            ("POST", "/speedtest/upload".to_owned()),
        ] {
            for bad in [
                None,
                Some("garbage"),
                Some(tunnel.as_str()),
                Some(expired.as_str()),
                Some(TEST_GATEWAY_TOKEN),
            ] {
                assert_eq!(
                    status_with(&app, method, &uri, bad).await,
                    StatusCode::UNAUTHORIZED,
                    "{method} {uri}"
                );
            }
        }
        assert_eq!(
            status_with(&app, "GET", &format!("/hosts/{room}"), Some(&api)).await,
            StatusCode::OK
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn gateway_routes_need_the_gateway_credential(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let room = room_with_creator(&state, TEST_PLAYER).await;
        let app = router(state);
        let api = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        for (method, uri) in [
            ("POST", "/gateway/heartbeat".to_owned()),
            ("PUT", format!("/gateway/hosts/{room}")),
            ("DELETE", format!("/gateway/hosts/{room}")),
            ("POST", format!("/gateway/hosts/{room}/registration")),
            ("PUT", "/gateway/sessions".to_owned()),
        ] {
            for bad in [
                None,
                Some("test-gateway-toke"),
                Some("test-gateway-tokex"),
                Some(api.as_str()),
            ] {
                assert_eq!(
                    status_with(&app, method, &uri, bad).await,
                    StatusCode::UNAUTHORIZED,
                    "{method} {uri}"
                );
            }
        }
        assert_eq!(
            status_with(&app, "POST", "/gateway/heartbeat", Some(TEST_GATEWAY_TOKEN)).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn local_gateway_only_serves_authenticated_gateway_routes() {
        let dir = tempdir().unwrap();
        let app = gateway_router(with_auth_config(unit_state(test_config(dir.path()))));
        for invalid in [
            None,
            Some("bad"),
            Some("00000000-0000-0000-0000-000000000000"),
        ] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/gateway/heartbeat")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {TEST_GATEWAY_TOKEN}"),
                );
            if let Some(value) = invalid {
                request = request.header(GATEWAY_INSTANCE_HEADER, value);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            status_with(&app, "GET", "/info", None).await,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            status_with(&app, "POST", "/gateway/heartbeat", None).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_with(&app, "POST", "/gateway/heartbeat", Some(TEST_GATEWAY_TOKEN)).await,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn nothing_is_open_when_no_credentials_are_configured() {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let app = router(unit_state(config));
        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        assert_eq!(
            status_with(&app, "POST", "/speedtest/upload", Some(&ticket)).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_with(&app, "POST", "/gateway/heartbeat", Some("")).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            status_with(&app, "GET", "/info", None).await,
            StatusCode::OK
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn info_is_public_and_tells_the_server_time(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let response = router(state)
            .oneshot(Request::builder().uri("/info").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let reported = value["data"]["serverTimeSeconds"].as_i64().unwrap();
        assert!((tickets::unix_seconds() - reported).abs() < 5);
    }

    async fn create_room(
        app: &Router,
        ticket: &str,
        claimed_creator: Option<Uuid>,
    ) -> serde_json::Value {
        let mut keys = crate::tickets::TicketKeys::default();
        keys.add(test_key().verifying_key());
        let creator = keys.verify(ticket, tickets::AUDIENCE_API, None).unwrap().id;
        let content_type = "application/octet-stream";
        let body = initial("room", claimed_creator.unwrap_or(creator));
        let request = Request::builder()
            .method("POST")
            .uri("/hosts")
            .header(header::CONTENT_TYPE, content_type)
            .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
            .body(Body::from(body))
            .unwrap();
        let bytes = app
            .clone()
            .oneshot(request)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn player_call(app: &Router, method: &str, uri: &str, ticket: &str) -> serde_json::Value {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {ticket}"))
            .body(Body::empty())
            .unwrap();
        let bytes = app
            .clone()
            .oneshot(request)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn gateway_ready(state: &AppState) {
        state.presence.heartbeat(GW, None).await.unwrap();
        state.presence.sync(GW, vec![]).await.unwrap();
    }

    async fn host_online(state: &AppState, host_id: Uuid) -> Uuid {
        let session_id = Uuid::now_v7();
        state
            .presence
            .online(
                GW,
                host_id,
                SessionRequest {
                    host_id,
                    session_id,
                    game_port: 25565,
                },
            )
            .await
            .unwrap();
        session_id
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn the_list_shows_only_the_players_own_rooms_newest_first(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        gateway_ready(&state).await;
        let older = room_with_creator(&state, TEST_PLAYER).await;
        let newer = room_with_creator(&state, TEST_PLAYER).await;
        room_with_creator(&state, Uuid::now_v7()).await;
        host_online(&state, newer).await;
        let app = router(state);

        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        let listed = player_call(&app, "GET", "/hosts", &ticket).await;
        assert_eq!(listed["code"], 0, "{listed}");
        let rooms = listed["data"].as_array().unwrap();
        assert_eq!(rooms.len(), 2, "{listed}");
        assert_eq!(rooms[0]["id"], newer.to_string());
        assert_eq!(rooms[0]["state"], "Online");
        assert_eq!(rooms[1]["id"], older.to_string());
        assert_eq!(rooms[1]["state"], "Offline");

        assert_eq!(
            status_with(&app, "GET", "/hosts", None).await,
            StatusCode::UNAUTHORIZED
        );
        let tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(older));
        assert_eq!(
            status_with(&app, "GET", "/hosts", Some(&tunnel)).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn deleting_releases_the_host_slot_before_world_cleanup(pool: sqlx::PgPool) {
        let (_dir, mut state) = auth_state(pool).await;
        state.config.max_hosts_per_player = 1;
        gateway_ready(&state).await;
        let room = room_with_creator(&state, TEST_PLAYER).await;
        let app = router(state.clone());
        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        assert_eq!(create_room(&app, &ticket, None).await["code"], -1);

        let deleted = player_call(&app, "DELETE", &format!("/hosts/{room}"), &ticket).await;
        assert_eq!(deleted["code"], 0, "{deleted}");

        assert!(state.repo.get(room).await.unwrap().is_none());
        assert!(state.store.host_root(room).is_dir());
        state.cleanup_host(room).await.unwrap();
        assert!(!state.store.host_root(room).exists());
        assert_eq!(
            player_call(&app, "GET", "/hosts", &ticket).await["data"],
            serde_json::json!([])
        );
        let again = player_call(&app, "DELETE", &format!("/hosts/{room}"), &ticket).await;
        assert_eq!(again["msg"], NO_HOST_ACCESS);
        assert_eq!(create_room(&app, &ticket, None).await["code"], 0);
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn only_the_creator_may_delete_a_room(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        gateway_ready(&state).await;
        let room = room_with_creator(&state, TEST_PLAYER).await;
        let app = router(state.clone());
        let uri = format!("/hosts/{room}");

        assert_eq!(
            status_with(&app, "DELETE", &uri, None).await,
            StatusCode::UNAUTHORIZED
        );
        let other_id = Uuid::now_v7();
        let other = valid_ticket(tickets::AUDIENCE_API, other_id, None);
        let refused = player_call(&app, "DELETE", &uri, &other).await;
        assert_eq!(refused["msg"], NO_HOST_ACCESS);
        state.repo.test_invite(room, other_id).await;
        let refused = player_call(&app, "DELETE", &uri, &other).await;
        assert_eq!(refused["msg"], "只有房间创建者才能删除房间");
        assert!(state.repo.get(room).await.unwrap().is_some());
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn a_room_in_use_or_of_unknown_state_cannot_be_deleted(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let room = room_with_creator(&state, TEST_PLAYER).await;
        let app = router(state.clone());
        let uri = format!("/hosts/{room}");
        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);

        // No gateway heartbeat yet, so nobody knows whether the room is being hosted.
        let unknown = player_call(&app, "DELETE", &uri, &ticket).await;
        assert_eq!(unknown["msg"], "暂时无法确认房间状态，请稍后再试");

        gateway_ready(&state).await;
        let session = host_online(&state, room).await;
        let online = player_call(&app, "DELETE", &uri, &ticket).await;
        assert_eq!(online["msg"], "房间还在运行，房主退出后才能删除");

        assert!(state.presence.leaving(room, session).await);
        let leaving = player_call(&app, "DELETE", &uri, &ticket).await;
        assert_eq!(leaving["msg"], "房间还在运行，房主退出后才能删除");

        state.presence.offline(GW, room, session).await.unwrap();
        let candidate = Uuid::now_v7();
        state
            .takeovers
            .claim(room, candidate, TEST_PLAYER, 0, None, Instant::now());
        let electing = player_call(&app, "DELETE", &uri, &ticket).await;
        assert_eq!(electing["msg"], "房间正在被接管，请稍后再试");

        assert!(state.repo.get(room).await.unwrap().is_some());
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn a_deleted_room_cannot_come_online(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        gateway_ready(&state).await;
        let room = room_with_creator(&state, TEST_PLAYER).await;
        let app = router(state.clone());
        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        assert_eq!(
            player_call(&app, "DELETE", &format!("/hosts/{room}"), &ticket).await["code"],
            0
        );

        let request = Request::builder()
            .method("PUT")
            .uri(format!("/gateway/hosts/{room}"))
            .header(
                header::AUTHORIZATION,
                format!("Bearer {TEST_GATEWAY_TOKEN}"),
            )
            .header(GATEWAY_INSTANCE_HEADER, GW.to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::json!({ "sessionId": Uuid::now_v7(), "gamePort": 25565 }).to_string(),
            ))
            .unwrap();
        let bytes = app
            .oneshot(request)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let online: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(online["msg"], "host not found");
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn a_room_belongs_to_the_ticket_holder_whatever_the_upload_claims(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let app = router(state.clone());
        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        let created = create_room(&app, &ticket, Some(Uuid::now_v7())).await;
        assert_eq!(created["code"], -1);
        assert!(state.repo.checkpoint_hosts().await.unwrap().is_empty());
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn a_player_can_create_only_the_allowed_number_of_rooms(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let app = router(state.clone());
        let ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        for _ in 0..state.config.max_hosts_per_player {
            assert_eq!(create_room(&app, &ticket, None).await["code"], 0);
        }
        assert_eq!(create_room(&app, &ticket, None).await["msg"], "RateLimited");
        // Even with fresh request capacity, the persistent quota must still hold.
        let app = router(AppState {
            limits: Arc::default(),
            ..state.clone()
        });
        let refused = create_room(&app, &ticket, None).await;
        assert_eq!(refused["code"], -1);
        assert_eq!(refused["msg"], "你最多只能创建5个房间");

        let other_id = Uuid::now_v7();
        state.repo.test_account(other_id).await;
        let other = valid_ticket(tickets::AUDIENCE_API, other_id, None);
        assert_eq!(create_room(&app, &other, None).await["code"], 0);
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn the_host_limit_holds_for_concurrent_creations(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let first = test_host(TEST_PLAYER);
        let second = test_host(TEST_PLAYER);
        let (first, second) = tokio::join!(
            state.repo.create(&first, None, 1),
            state.repo.create(&second, None, 1)
        );
        assert_ne!(first.is_ok(), second.is_ok());
        assert_eq!(
            first.err().or(second.err()).unwrap().to_string(),
            "你最多只能创建1个房间"
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn registration_checks_the_ticket_and_who_may_host_without_a_claim(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let creator = TEST_PLAYER;
        let room = room_with_creator(&state, creator).await;
        gateway_ready(&state).await;
        let app = router(state.clone());
        let tunnel = |player| valid_ticket(tickets::AUDIENCE_TUNNEL, player, Some(room));
        let stranger = Uuid::now_v7();

        for bad in [
            String::new(),
            valid_ticket(tickets::AUDIENCE_API, creator, None),
            valid_ticket("join", creator, Some(room)),
            valid_ticket(tickets::AUDIENCE_TUNNEL, creator, Some(Uuid::now_v7())),
        ] {
            let refused = register(&app, room, None, &bad).await;
            assert_eq!(refused["allowed"], false);
            assert_eq!(refused["refusal"], "ticket");
        }
        assert_eq!(
            register(&app, room, None, &tunnel(stranger)).await["refusal"],
            "notOwner"
        );
        assert_eq!(
            state.repo.get(room).await.unwrap().unwrap().last_host_id,
            creator
        );

        assert_eq!(
            register(&app, room, None, &tunnel(creator)).await["allowed"],
            true
        );
        assert_eq!(
            state.repo.get(room).await.unwrap().unwrap().last_host_id,
            creator
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn after_a_takeover_only_the_new_host_may_come_back_without_a_claim(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let creator = TEST_PLAYER;
        let new_host = Uuid::now_v7();
        let room = room_with_creator(&state, creator).await;
        state.repo.test_invite(room, new_host).await;
        gateway_ready(&state).await;
        let app = router(state.clone());
        let tunnel = |player| valid_ticket(tickets::AUDIENCE_TUNNEL, player, Some(room));
        let candidate = Uuid::now_v7();
        let start = Instant::now() - std::time::Duration::from_secs(10);
        state
            .takeovers
            .claim(room, candidate, new_host, 0, None, start);
        let ClaimOutcome::Granted { claim_id, .. } =
            state
                .takeovers
                .claim(room, candidate, new_host, 0, None, Instant::now())
        else {
            panic!("the only claimant should win");
        };

        assert_eq!(
            register(&app, room, Some(claim_id), &tunnel(creator)).await["refusal"],
            "claim"
        );
        assert_eq!(
            register(&app, room, None, &tunnel(creator)).await["refusal"],
            "claim"
        );
        assert_eq!(
            register(&app, room, Some(claim_id), &tunnel(new_host)).await["allowed"],
            true
        );
        assert_eq!(
            state.repo.get(room).await.unwrap().unwrap().last_host_id,
            new_host
        );
        state.takeovers.host_online(room);
        state.registering.lock().unwrap().clear();

        assert_eq!(
            register(&app, room, None, &tunnel(new_host)).await["allowed"],
            true
        );
        assert_eq!(
            register(&app, room, None, &tunnel(creator)).await["refusal"],
            "notOwner"
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn another_player_cannot_touch_a_claim(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let winner = TEST_PLAYER;
        let room = room_with_creator(&state, winner).await;
        let app = router(state.clone());
        let candidate = Uuid::now_v7();
        let start = Instant::now() - std::time::Duration::from_secs(10);
        state
            .takeovers
            .claim(room, candidate, winner, 0, None, start);
        let ClaimOutcome::Granted { claim_id, .. } =
            state
                .takeovers
                .claim(room, candidate, winner, 0, None, Instant::now())
        else {
            panic!("the only claimant should win");
        };
        let other = valid_ticket(tickets::AUDIENCE_API, Uuid::now_v7(), None);
        let uri = format!("/hosts/{room}/takeover/{claim_id}");
        status_with(&app, "DELETE", &uri, Some(&other)).await;
        assert!(
            state
                .takeovers
                .renew(room, claim_id, winner, Instant::now())
                .is_some()
        );
    }

    #[tokio::test]
    async fn wrong_method_uses_application_response() {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let response = authed_router(unit_state(config))
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/info")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], -1);
        assert!(value.get("data").is_none());
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn sync_chunk_api_requires_session_and_returns_revisioned_mutations(pool: sqlx::PgPool) {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let state = pg_state(config, pool).await;
        let host_id = room_with_creator(&state, TEST_PLAYER).await;
        let session_id = Uuid::now_v7();
        let player_id = TEST_PLAYER;
        state.presence.heartbeat(GW, None).await.unwrap();
        state.presence.sync(GW, vec![]).await.unwrap();
        state
            .presence
            .online(
                GW,
                host_id,
                SessionRequest {
                    host_id,
                    session_id,
                    game_port: 25565,
                },
            )
            .await
            .unwrap();
        let app = authed_router(state);
        let get_without_session = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/hosts/{host_id}/sync-chunks"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_without_session.status(), StatusCode::OK);
        let bytes = get_without_session
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["data"]["reason"], "InvalidRequest");

        let body = serde_json::json!({
            "sessionId": session_id,
            "expectedRevision": 0,
            "playerId": player_id,
            "chunk": {
                "dimensionId": "minecraft:overworld",
                "chunkX": -1,
                "chunkZ": 2
            }
        });
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/hosts/{host_id}/sync-chunks"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], 0);
        assert_eq!(value["data"]["revision"], 1);
        assert_eq!(value["data"]["outcome"], "Added");

        let get = app
            .oneshot(
                Request::builder()
                    .uri(format!("/hosts/{host_id}/sync-chunks"))
                    .header("X-DM-Session", session_id.to_string())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = get.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["data"]["revision"], 1);
        assert_eq!(value["data"]["chunks"][0]["chunkX"], -1);
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: String,
        body: Option<serde_json::Value>,
    ) -> serde_json::Value {
        let mut builder = Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let request = builder
            .body(body.map_or_else(Body::empty, |value| Body::from(value.to_string())))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn takeover_api_reports_candidates_and_opens_an_election_only_when_offline(
        pool: sqlx::PgPool,
    ) {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let state = pg_state(config, pool).await;
        let host_id = room_with_creator(&state, TEST_PLAYER).await;
        let session_id = Uuid::now_v7();
        state.presence.heartbeat(GW, None).await.unwrap();
        state.presence.sync(GW, vec![]).await.unwrap();
        state
            .presence
            .online(
                GW,
                host_id,
                SessionRequest {
                    host_id,
                    session_id,
                    game_port: 25565,
                },
            )
            .await
            .unwrap();
        let app = authed_router(state.clone());
        let candidate = Uuid::now_v7();
        let metrics = serde_json::json!({
            "startupMs": 40000,
            "registryFingerprint":crate::mods::tests::part(&[("minecraft","a")]).overall,
            "maxMemoryBytes": 8u64 << 30,
            "cpuCores": 8,
            "rttMs": 30,
            "downloadBps": 5000000,
            "uploadBps": 1000000
        });
        let reported = call(
            &app,
            "PUT",
            format!("/hosts/{host_id}/candidates/{candidate}"),
            Some(metrics),
        )
        .await;
        assert_eq!(reported["code"], 0);
        let invalid = call(
            &app,
            "PUT",
            format!("/hosts/{host_id}/candidates/{candidate}"),
            Some(serde_json::json!({"maxMemoryBytes": 1, "cpuCores": 0})),
        )
        .await;
        assert_eq!(invalid["data"]["reason"], "InvalidRequest");

        let claim = serde_json::json!({"candidateId": candidate});
        let online = call(
            &app,
            "POST",
            format!("/hosts/{host_id}/takeover"),
            Some(claim.clone()),
        )
        .await;
        assert_eq!(online["data"]["reason"], "HostOnline");

        let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
        assert_eq!(host["data"]["checkpointSequence"], 1);
        assert!(host["data"].get("checkpointCycleId").is_some());
        assert!(host["data"].get("takeover").is_none());

        assert!(state.presence.leaving(host_id, session_id).await);
        let leaving = call(
            &app,
            "POST",
            format!("/hosts/{host_id}/takeover"),
            Some(claim.clone()),
        )
        .await;
        assert_eq!(leaving["data"]["reason"], "HostLeaving");
        let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
        assert_eq!(host["data"]["state"], "Leaving");
        assert!(host["data"].get("gamePort").is_none());

        state
            .presence
            .offline(GW, host_id, session_id)
            .await
            .unwrap();
        let pending = call(
            &app,
            "POST",
            format!("/hosts/{host_id}/takeover"),
            Some(claim),
        )
        .await;
        assert_eq!(pending["data"]["outcome"], "Pending");
        assert!(pending["data"]["retryAfterMs"].as_u64().unwrap() <= 3000);
        let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
        assert_eq!(host["data"]["takeover"], "Electing");

        let lost = call(
            &app,
            "PUT",
            format!("/hosts/{host_id}/takeover/{}", Uuid::now_v7()),
            None,
        )
        .await;
        assert_eq!(lost["data"]["reason"], "ClaimLost");

        let returning_owner = call(
            &app,
            "POST",
            format!("/gateway/hosts/{host_id}/registration"),
            Some(serde_json::json!({
                "base":test_version(&app,host_id).await,
                "claimId": null,
                "ticket": valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(host_id)),
            })),
        )
        .await;
        assert_eq!(returning_owner["data"]["allowed"], true);
        let stale_claim = call(
            &app,
            "POST",
            format!("/gateway/hosts/{host_id}/registration"),
            Some(serde_json::json!({
                "claimId": Uuid::now_v7(),
                "ticket": valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(host_id)),
            })),
        )
        .await;
        assert_eq!(stale_claim["data"]["allowed"], false);
        assert_eq!(stale_claim["data"]["refusal"], "claim");
        let unknown_room = call(
            &app,
            "POST",
            format!("/gateway/hosts/{}/registration", Uuid::now_v7()),
            Some(serde_json::json!({})),
        )
        .await;
        assert_eq!(unknown_room["data"]["refusal"], "ticket");

        let back = call(
            &app,
            "PUT",
            format!("/gateway/hosts/{host_id}"),
            Some(serde_json::json!({"sessionId": Uuid::now_v7(), "gamePort": 26001})),
        )
        .await;
        assert_eq!(back["code"], 0);
        let host = call(&app, "GET", format!("/hosts/{host_id}"), None).await;
        assert!(host["data"].get("takeover").is_none());

        let missing = call(
            &app,
            "POST",
            format!("/hosts/{}/takeover", Uuid::now_v7()),
            Some(serde_json::json!({"candidateId": candidate})),
        )
        .await;
        assert_eq!(missing["msg"], NO_HOST_ACCESS);
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn creation_recovery_keeps_committed_worlds_and_removes_only_uncommitted_worlds(
        pool: sqlx::PgPool,
    ) {
        let (_dir, state) = auth_state(pool).await;
        let committed = test_host(TEST_PLAYER);
        let rolled_back = test_host(TEST_PLAYER);
        for record in [&committed, &rolled_back] {
            state
                .store
                .begin_creation(record.id, record.creator_id)
                .unwrap();
        }
        state.repo.create(&committed, None, 5).await.unwrap();
        state.recover_creations().await.unwrap();
        assert!(state.store.host_root(committed.id).is_dir());
        assert!(!state.store.host_root(rolled_back.id).exists());
        assert!(state.store.pending_creations().unwrap().is_empty());
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn members_are_visible_until_removed_and_active_hosts_can_finish_saving(
        pool: sqlx::PgPool,
    ) {
        let (_dir, state) = auth_state(pool).await;
        let host = room_with_creator(&state, TEST_PLAYER).await;
        let member = Uuid::now_v7();
        let app = router(state.clone());
        let query = format!("/hosts/{host}/session/members/{member}");
        let membership = |session: Uuid| {
            let request = Request::builder()
                .uri(&query)
                .header("X-DM-Session", session.to_string())
                .body(Body::empty())
                .unwrap();
            let app = app.clone();
            async move {
                let bytes = app
                    .oneshot(request)
                    .await
                    .unwrap()
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes();
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()
            }
        };
        let member_ticket = valid_ticket(tickets::AUDIENCE_API, member, None);
        let owner_ticket = valid_ticket(tickets::AUDIENCE_API, TEST_PLAYER, None);
        assert_eq!(
            player_call(&app, "GET", &format!("/hosts/{host}"), &member_ticket).await["msg"],
            NO_HOST_ACCESS
        );
        state.repo.test_account(member).await;
        let invite = Request::builder()
            .method("POST")
            .uri(format!("/hosts/{host}/members"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_ticket}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"qq":"10001"}"#))
            .unwrap();
        let bytes = app
            .clone()
            .oneshot(invite)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let invited: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(invited["data"]["id"], member.to_string());
        assert!(invited["data"].get("qq").is_none());
        let listed = player_call(&app, "GET", "/hosts", &member_ticket).await;
        assert_eq!(listed["data"][0]["role"], "MEMBER");
        state.repo.set_last_host(host, member).await.unwrap();
        gateway_ready(&state).await;
        let session = host_online(&state, host).await;
        assert_eq!(membership(session).await["data"], true);
        let remove = format!("/hosts/{host}/members/{member}");
        assert_eq!(
            player_call(&app, "DELETE", &remove, &owner_ticket).await["msg"],
            "该玩家正在托管房间，请等对方保存退出后再移除"
        );
        assert!(state.presence.leaving(host, session).await);
        assert_eq!(
            player_call(&app, "DELETE", &remove, &owner_ticket).await["msg"],
            "该玩家正在托管房间，请等对方保存退出后再移除"
        );
        state.presence.offline(GW, host, session).await.unwrap();
        assert_eq!(
            player_call(&app, "DELETE", &remove, &owner_ticket).await["code"],
            0
        );
        assert_ne!(membership(session).await["code"], 0);
        state.repo.set_last_host(host, TEST_PLAYER).await.unwrap();
        assert_eq!(
            membership(host_online(&state, host).await).await["data"],
            false
        );
    }

    #[tokio::test]
    async fn oversized_json_and_speed_rate_return_http_errors() {
        let dir = tempdir().unwrap();
        let app = authed_router(unit_state(test_config(dir.path())));
        let req = Request::patch(format!("/hosts/{}", Uuid::now_v7()))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(vec![b' '; 65537]))
            .unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 413);
        for i in 0..4 {
            let req = Request::post("/speedtest/upload")
                .body(Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            if i == 3 {
                assert_eq!(res.status(), 429);
                assert!(res.headers().contains_key(header::RETRY_AFTER));
            } else {
                assert_eq!(res.status(), 200);
            }
        }
    }

    #[tokio::test]
    async fn speed_test_only_accepts_bounded_uploads() {
        let dir = tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let app = authed_router(unit_state(config));
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/speedtest/download")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["msg"], "route not found");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/speedtest/upload")
                    .body(Body::from(vec![7_u8; 1024]))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["data"]["bytes"], 1024);
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/speedtest/upload")
                    .body(Body::from(vec![0_u8; SPEED_TEST_MAX_UPLOAD_BYTES + 1]))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["code"], -1);
    }
    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn partial_entries_request_does_not_block_host_publication(pool: sqlx::PgPool) {
        let (_dir, state) = auth_state(pool).await;
        let id = room_with_creator(&state, TEST_PLAYER).await;
        let app = authed_router(state.clone());
        let revision = state.worlds.latest(id).unwrap();
        let entries = crate::v3::Entries {
            target: revision.id,
            indices: vec![0],
        };
        let bytes = entries.encode().unwrap();
        let (mut client, server) = tokio::io::duplex(128);
        let first_frame = Arc::new(tokio::sync::Notify::new());
        let signal = first_frame.clone();
        let body = Body::from_stream(ReaderStream::new(server)).map_frame(move |frame| {
            signal.notify_one();
            frame
        });
        let request = Request::builder()
            .method("POST")
            .uri(format!("/hosts/{id}/world-checkpoint/entries"))
            .body(Body::new(body))
            .unwrap();
        let response = tokio::spawn(app.oneshot(request));
        client.write_all(&bytes[..1]).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), first_frame.notified())
            .await
            .unwrap();
        // Publication and gateway reconciliation must both be possible while
        // the guest is still sending the rest of the request.
        drop(
            tokio::time::timeout(Duration::from_secs(1), state.host_gate(id))
                .await
                .expect("waiting for a request body held the host gate"),
        );
        assert!(state.gateway_sync_gate.try_write().is_ok());
        client.write_all(&bytes[1..]).await.unwrap();
        client.shutdown().await.unwrap();
        let reply = response.await.unwrap().unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let data = reply.into_body().collect().await.unwrap().to_bytes();
        entries
            .receive(&mut data.as_ref(), &revision.manifest, |_, raw| {
                assert_eq!(raw, b"init");
                Ok(())
            })
            .unwrap();
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn publish_retry_recover_and_reject_stale_session(pool: sqlx::PgPool) {
        use crate::v3::*;
        let (_dir, state) = auth_state(pool).await;
        gateway_ready(&state).await;
        let app = authed_router(state.clone());
        let bytes = initial("v3", TEST_PLAYER);
        let create = || {
            Request::builder()
                .method("POST")
                .uri("/hosts")
                .body(Body::from(bytes.clone()))
                .unwrap()
        };
        let mut results = vec![];
        for _ in 0..2 {
            let reply = app.clone().oneshot(create()).await.unwrap();
            let body = reply.into_body().collect().await.unwrap().to_bytes();
            results.push(serde_json::from_slice::<serde_json::Value>(&body).unwrap());
        }
        assert_eq!(results[0], results[1]);
        let Envelope::Initial { mut meta, manifest } =
            Envelope::read_header(&mut bytes.as_slice(), StreamType::Initial).unwrap()
        else {
            unreachable!()
        };
        let mut metadata: serde_json::Value = serde_json::from_slice(&meta).unwrap();
        metadata["name"] = "changed".into();
        meta = serde_json::to_vec(&metadata).unwrap();
        let mut conflict = Vec::new();
        Envelope::Initial { meta, manifest }
            .encode(&mut conflict, None, |_| Ok(b"init".to_vec()))
            .unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/hosts")
                    .body(Body::from(conflict))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let id: Uuid = serde_json::from_value(results[0]["data"]["id"].clone()).unwrap();
        let base = state.worlds.latest(id).unwrap();
        let session = host_online(&state, id).await;
        let ask = |mode, cache| {
            Request::builder()
                .method("POST")
                .uri(format!("/hosts/{id}/world-checkpoint/sync"))
                .body(Body::from(
                    SyncRequest {
                        mode,
                        cache,
                        candidate: Uuid::now_v7(),
                    }
                    .encode()
                    .unwrap(),
                ))
                .unwrap()
        };
        assert_eq!(
            app.clone()
                .oneshot(ask(Mode::Takeover, Cache::Empty))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let mut ahead = base.id;
        ahead.sequence += 1;
        assert_eq!(
            app.clone()
                .oneshot(ask(Mode::Prefetch, Cache::Ready(ahead)))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        // Keep the response open across a publication and consume it only afterwards.
        let reader = app
            .clone()
            .oneshot(ask(Mode::Prefetch, Cache::Empty))
            .await
            .unwrap();
        assert_eq!(reader.status(), StatusCode::OK);
        let build = |m: &Manifest, content: &[u8]| {
            let mut records = Records::default();
            records
                .files
                .insert("level.dat".into(), File::Raw(Object::of(content).unwrap()));
            let target = Manifest {
                host: id,
                cycle: Uuid::now_v7(),
                sequence: m.sequence + 1,
                records: records.clone(),
            };
            let delta = Delta {
                host: id,
                base: m.version().unwrap(),
                target: target.version().unwrap(),
                records,
            };
            let mut body = vec![];
            let mods =
                serde_json::to_vec(&crate::mods::tests::fingerprint(&[("updated", "b")])).unwrap();
            let sha = Envelope::Upload(
                Upload {
                    session,
                    player: TEST_PLAYER,
                    captured_at: 12,
                    mods,
                },
                delta,
            )
            .encode(&mut body, Some(m), |_| Ok(content.to_vec()))
            .unwrap();
            (body, hex::encode(sha), target)
        };
        let (body, sha, target) = build(&base.manifest, b"next");
        let upload = |sid: Uuid| {
            Request::builder()
                .method("POST")
                .uri(format!("/hosts/{id}/world-checkpoint/upload"))
                .header("X-DM-Session", sid.to_string())
                .header("X-DM-Upload-Sha1", &sha)
                .body(Body::from(body.clone()))
                .unwrap()
        };
        let root = state.store.host_root(id);
        let dir = root.join("journal");
        let pool = storage::ObjectStore::open(&root).unwrap();
        let k = Key(Kind::Raw, Object::of(b"next").unwrap());
        let collision = pool.0.join(storage::name(k));
        std::fs::write(&collision, b"bad!").unwrap();
        let res = app.clone().oneshot(upload(session)).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert!(!dir.join("2.bin").exists());
        std::fs::remove_file(collision).unwrap();
        for _ in 0..2 {
            let res = app.clone().oneshot(upload(session)).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK);
            assert_eq!(
                state.repo.receipt(id).await.unwrap().version().unwrap(),
                target.version().unwrap()
            );
        }
        assert!(
            state
                .repo
                .mods(id)
                .await
                .unwrap()
                .unwrap()
                .fingerprint
                .registries
                .namespaces
                .contains_key("updated")
        );
        let data = reader.into_body().collect().await.unwrap().to_bytes();
        let mut wire = data.as_ref();
        assert!(matches!(Reply::read(&mut wire).unwrap(),(Reply::World(id),_) if id==base.id));
        assert_eq!(
            read_world(wire, base.id, |_, raw| {
                assert_eq!(raw, b"init");
                Ok(())
            })
            .unwrap(),
            base.manifest
        );
        let (raw, hash, latest) = build(&target, b"after restart");
        // Crash immediately after journal publication. No DB mutation yet.
        let simulate = || {
            std::fs::write(dir.join("3.sha1"), &hash).unwrap();
            std::fs::write(dir.join("3.bin"), &raw).unwrap();
        };
        simulate();
        state.worlds.forget(id);
        state.flush_checkpoint(id).await.unwrap();
        assert_eq!(
            state.repo.receipt(id).await.unwrap().version().unwrap(),
            latest.version().unwrap()
        );
        // Crash after DB commit but before cleanup must not replay the same delta twice.
        simulate();
        state.worlds.forget(id);
        state.flush_checkpoint(id).await.unwrap();
        assert!(!dir.join("3.bin").exists());
        assert_eq!(state.worlds.latest(id).unwrap().manifest, latest);
        let replacement = host_online(&state, id).await;
        assert_eq!(
            app.clone().oneshot(upload(session)).await.unwrap().status(),
            StatusCode::CONFLICT
        );
        assert_ne!(
            app.clone()
                .oneshot(upload(replacement))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        state.presence.offline(GW, id, replacement).await.unwrap();
        let ticket = valid_ticket(tickets::AUDIENCE_TUNNEL, TEST_PLAYER, Some(id));
        let res = call(
            &app,
            "POST",
            format!("/gateway/hosts/{id}/registration"),
            Some(serde_json::json!({"ticket":ticket,"base":results[0]["data"]["version"]})),
        )
        .await;
        assert_eq!(res["data"]["refusal"], "versionOutdated");
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn gateway_restart_clears_orphaned_registering_and_fences_stale_instance(
        pool: sqlx::PgPool,
    ) {
        let (_dir, state) = auth_state(pool).await;
        let owner = TEST_PLAYER;
        let room = room_with_creator(&state, owner).await;
        let app = authed_router(state.clone());
        let owner_tunnel = valid_ticket(tickets::AUDIENCE_TUNNEL, owner, Some(room));
        let g1 = Uuid::now_v7();
        let g2 = Uuid::now_v7();

        let gw_call = |inst: Uuid, method: &str, uri: String, body: Option<serde_json::Value>| {
            let mut b = Request::builder()
                .method(method)
                .uri(uri)
                .header(GATEWAY_INSTANCE_HEADER, inst.to_string());
            if body.is_some() {
                b = b.header(header::CONTENT_TYPE, "application/json");
            }
            let req = b
                .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
                .unwrap();
            let app = app.clone();
            async move {
                let resp = app.oneshot(req).await.unwrap();
                let status = resp.status();
                let bytes = resp.into_body().collect().await.unwrap().to_bytes();
                (
                    status,
                    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                )
            }
        };

        // G1 boots and syncs.
        let (st, hb1) = gw_call(g1, "POST", "/gateway/heartbeat".into(), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(hb1["data"]["syncRequired"], true);
        let (st, _) = gw_call(
            g1,
            "PUT",
            "/gateway/sessions".into(),
            Some(serde_json::json!({"sessions": []})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // G1 approves registration (sets registering[room] owned by G1), then dies BEFORE PUT online!
        let base = test_version(&app, room).await;
        let (st, reg1) = gw_call(
            g1,
            "POST",
            format!("/gateway/hosts/{room}/registration"),
            Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reg1["data"]["allowed"], true);
        assert!(state.registration_pending(room));

        let (st, observed) = gw_call(g2, "POST", "/gateway/heartbeat".into(), None).await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert_eq!(observed, g1.to_string());
        assert!(state.registration_pending(room));
        let confirm = Request::builder()
            .method("POST")
            .uri("/gateway/heartbeat")
            .header(GATEWAY_INSTANCE_HEADER, g2.to_string())
            .header("x-dm-previous-instance", observed.as_str().unwrap())
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(confirm).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        // During reconciliation the old session must not cause a terminal refusal.
        let (st, _) = gw_call(
            g2,
            "POST",
            format!("/gateway/hosts/{room}/registration"),
            Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

        // G2 sends empty snapshot -> orphaned G1 registering entry is IMMEDIATELY cleared!
        let (st, _) = gw_call(
            g2,
            "PUT",
            "/gateway/sessions".into(),
            Some(serde_json::json!({"sessions": []})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert!(!state.registration_pending(room));

        // Late PUT online / PUT sessions / registration from retired G1 are rejected!
        let (st, late_on) = gw_call(
            g1,
            "PUT",
            format!("/gateway/hosts/{room}"),
            Some(serde_json::json!({"sessionId": Uuid::now_v7(), "gamePort": 1})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(late_on["code"], -1);
        let (st, _) = gw_call(
            g1,
            "POST",
            format!("/gateway/hosts/{room}/registration"),
            Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);

        // Busy upload slot returns 503 (retryable MASTER_UNAVAILABLE), NOT permanent refusal="claim"!
        let upload_guard = state.host_upload_slot(room).try_acquire_owned().unwrap();
        let (st, _) = gw_call(
            g2,
            "POST",
            format!("/gateway/hosts/{room}/registration"),
            Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        drop(upload_guard);

        // Once upload slot is free, owner registration on G2 succeeds immediately!
        let (st, reg2) = gw_call(
            g2,
            "POST",
            format!("/gateway/hosts/{room}/registration"),
            Some(serde_json::json!({"claimId": null, "ticket": owner_tunnel, "base": base})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(reg2["data"]["allowed"], true);
        let session = Uuid::now_v7();
        let (_, online) = gw_call(
            g2,
            "PUT",
            format!("/gateway/hosts/{room}"),
            Some(serde_json::json!({"sessionId":session,"gamePort":1})),
        )
        .await;
        assert_eq!(online["code"], 0);
        assert!(state.presence.leaving(room, session).await);
        let (st, _) = gw_call(
            g2,
            "POST",
            format!("/gateway/hosts/{room}/registration"),
            Some(serde_json::json!({"ticket":owner_tunnel,"base":base})),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    }
}
