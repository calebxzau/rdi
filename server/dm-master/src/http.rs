#![allow(clippy::manual_async_fn, clippy::result_large_err)]

use crate::{
    config::{Config, MAX_MEMBERS_PER_HOST},
    db::PgHostRepo,
    model::{
        AddMemberRequest, CreatedHostData, HeartbeatData, HostBriefData, HostData, HostRecord,
        HostRole, HostSessionRequest, InfoData, OfflineRequest, RegistrationRefusal,
        RegistrationRequest, RenameHostRequest, Response, SessionListRequest, SessionRequest,
        SpeedTestUploadData, SyncChunkErrorData, SyncChunkErrorReason, SyncChunkLimits,
        SyncChunkMutationRequest, SyncChunkOutcome, SyncChunksData, TakeoverData,
        TakeoverErrorReason, TakeoverOutcome, TakeoverRequest,
    },
    mods::ModFingerprint,
    presence::Presence,
    store::{HostDiskStore, validate_name},
    sync_chunks::{MutationError, MutationOutcome},
    takeover::{CandidateMetrics, ClaimOutcome, ReportError, Takeovers},
    tickets::{self, TicketPlayer},
    world_checkpoints::{self, WorldCheckpointStore},
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{
        DefaultBodyLimit, Extension, FromRequest, FromRequestParts, Multipart, Path, Request, State,
    },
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
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, Semaphore},
};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

static UPLOAD_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_FINGERPRINT_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub config: Config,
    pub store: HostDiskStore,
    pub repo: PgHostRepo,
    creation_gate: Arc<Mutex<()>>,
    registering: Arc<StdMutex<HashMap<Uuid, Instant>>>,
    pub presence: Presence,
    upload_slots: Arc<Semaphore>,
    host_upload_slots: Arc<StdMutex<HashMap<Uuid, Arc<Semaphore>>>>,
    pub world_checkpoints: WorldCheckpointStore,
    pub commit_gate: Arc<Mutex<()>>,
    pub takeovers: Takeovers,
}

impl AppState {
    pub async fn new(mut config: Config) -> anyhow::Result<Self> {
        let repo = PgHostRepo::connect(
            config
                .database
                .take()
                .ok_or_else(|| anyhow::anyhow!("missing database configuration"))?,
        )
        .await?;
        let store = HostDiskStore::open(&config.data_dir)?;
        let world_checkpoints = WorldCheckpointStore::new(store.clone(), config.world_checkpoint);
        let state = Self::with_storage(config, repo, store, world_checkpoints);
        state.recover_creations().await?;
        for host in state.repo.checkpoint_hosts().await? {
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

    fn with_storage(
        config: Config,
        repo: PgHostRepo,
        store: HostDiskStore,
        world_checkpoints: WorldCheckpointStore,
    ) -> Self {
        Self {
            store,
            repo,
            config,
            world_checkpoints,
            creation_gate: Arc::default(),
            registering: Arc::default(),
            presence: Presence::default(),
            upload_slots: Arc::new(Semaphore::new(2)),
            host_upload_slots: Arc::default(),
            commit_gate: Arc::default(),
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

    async fn flush_checkpoint(&self, host: Uuid) -> anyhow::Result<()> {
        let store = self.world_checkpoints.clone();
        let (summaries, status) = tokio::task::spawn_blocking(move || {
            Ok::<_, anyhow::Error>((store.commit_summaries(host)?, store.status(host)?))
        })
        .await??;
        for summary in summaries {
            self.repo.commit_checkpoint(host, &summary).await?;
            if let Err(error) = self
                .world_checkpoints
                .finish_summary(host, summary.metadata.sequence)
            {
                tracing::warn!(%host, %error, "cannot clear committed checkpoint journal");
            }
        }
        let record = self
            .repo
            .get(host)
            .await?
            .ok_or_else(|| anyhow::anyhow!("host does not exist"))?;
        anyhow::ensure!(
            record.checkpoint_sequence == status.applied_sequence
                && record.checkpoint_cycle_id == status.last_upload.map(|receipt| receipt.cycle_id),
            "checkpoint journal and database disagree for host {host}"
        );
        Ok(())
    }

    fn registration_pending(&self, host: Uuid) -> bool {
        let mut registering = self
            .registering
            .lock()
            .expect("host registration registry poisoned");
        registering.retain(|_, time| time.elapsed() < Duration::from_secs(30));
        registering.contains_key(&host)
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
        .route("/hosts/{host_id}/world-init", get(download_world_init))
        .route(
            "/hosts/{host_id}/world-checkpoint/download",
            get(download_world_checkpoint),
        )
        .route(
            "/hosts/{host_id}/candidates/{candidate_id}",
            put(report_candidate),
        )
        .route("/hosts/{host_id}/takeover", post(claim_takeover))
        .route(
            "/hosts/{host_id}/takeover/{claim_id}",
            put(renew_takeover).delete(release_takeover),
        )
        .route("/speedtest/download", get(speed_test_download))
        .route("/speedtest/upload", post(speed_test_upload))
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
            "/hosts/{host_id}/world-checkpoint/files",
            get(world_checkpoint_files),
        )
        .route(
            "/hosts/{host_id}/world-checkpoint/regions",
            get(world_checkpoint_regions),
        )
        .route(
            "/hosts/{host_id}/world-checkpoint/regions/{*path}",
            get(world_checkpoint_region),
        )
        .route(
            "/hosts/{host_id}/world-checkpoint",
            put(upload_world_checkpoint),
        )
        .route(
            "/hosts/{host_id}/sync-chunks",
            get(get_sync_chunks)
                .put(add_sync_chunk)
                .delete(remove_sync_chunk),
        );
    Router::new()
        .route("/info", get(info))
        .merge(player_routes)
        .merge(session_routes)
        .merge(gateway_routes(&state))
        .fallback(|| async { error("route not found") })
        .method_not_allowed_fallback(|| async { error("method not allowed") })
        .layer(DefaultBodyLimit::max(
            usize::try_from(state.config.max_upload_bytes.saturating_add(1024 * 1024))
                .unwrap_or(usize::MAX),
        ))
        .with_state(state)
}

pub fn gateway_router(state: AppState) -> Router {
    gateway_routes(&state).with_state(state)
}

fn gateway_routes(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/gateway/heartbeat", post(gateway_heartbeat))
        .route(
            "/gateway/hosts/{host_id}",
            put(gateway_online).delete(gateway_offline),
        )
        .route(
            "/gateway/hosts/{host_id}/registration",
            post(gateway_registration),
        )
        .route("/gateway/sessions", put(gateway_sync))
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
            request.extensions_mut().insert(player);
            next.run(request).await
        }
        Err(()) => unauthorized(),
    }
}

async fn require_gateway(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> HttpResponse {
    let authorized = state
        .config
        .gateway_token
        .as_deref()
        .zip(bearer_token(request.headers()))
        .is_some_and(|(expected, presented)| constant_time_eq(expected, presented));
    if authorized {
        next.run(request).await
    } else {
        unauthorized()
    }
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
        world_checkpoint_api_version: world_checkpoints::API_VERSION,
        world_checkpoint_limits: state.config.world_checkpoint,
        server_time_seconds: tickets::unix_seconds(),
    }))
}

#[derive(Debug)]
struct SafeMultipart(Multipart);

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
            axum::Json::<T>::from_request(req, state)
                .await
                .map(|Json(value)| Self(value))
                .map_err(|_| error("invalid JSON request"))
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
            match to_bytes(req.into_body(), 16 * 1024).await {
                Ok(bytes) => match serde_json::from_slice::<T>(&bytes) {
                    Ok(value) => Ok(Self(value)),
                    Err(_) => Err(sync_chunk_error(
                        SyncChunkErrorReason::InvalidRequest,
                        "invalid SyncChunk JSON request",
                    )),
                },
                Err(_) => Err(sync_chunk_error(
                    SyncChunkErrorReason::InvalidRequest,
                    "invalid SyncChunk JSON request",
                )),
            }
        }
    }
}

impl<S> FromRequest<S> for SafeMultipart
where
    S: Send + Sync,
{
    type Rejection = HttpResponse;
    fn from_request(
        req: Request,
        state: &S,
    ) -> impl std::future::Future<Output = Result<Self, Self::Rejection>> + Send {
        async {
            Multipart::from_request(req, state)
                .await
                .map(Self)
                .map_err(|_| error("invalid multipart request"))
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

async fn create_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafeMultipart(mut multipart): SafeMultipart,
) -> HttpResponse {
    let _permit = match state.upload_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => return error("too many uploads"),
    };
    let upload_name = format!(
        "upload-{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or_default(),
        UPLOAD_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let upload_path = state.store.staging_path().join(upload_name);
    let upload_cleanup = crate::snapshot_io::TempFile::new(upload_path.clone());
    let mut file = match tokio::fs::File::create(&upload_path).await {
        Ok(file) => file,
        Err(_) => return error("cannot create upload staging file"),
    };
    let mut host_name = None;
    let mut modpack_id = None;
    let mut pack_ver = None;
    let mut fingerprint = None;
    let mut has_world = false;
    let mut total = 0_u64;
    loop {
        let Some(mut field) = (match multipart.next_field().await {
            Ok(field) => field,
            Err(_) => return finish_upload_error(&upload_path, "invalid multipart request").await,
        }) else {
            break;
        };
        let field_name = field.name().unwrap_or_default().to_owned();
        if field_name == "name" {
            match field.text().await {
                Ok(value) if validate_name(value.trim()).is_ok() => {
                    host_name = Some(value.trim().to_owned())
                }
                Ok(_) => return finish_upload_error(&upload_path, "host name is too long").await,
                Err(_) => {
                    return finish_upload_error(&upload_path, "invalid host name field").await;
                }
            }
        } else if field_name == "modpackId" {
            modpack_id = field
                .text()
                .await
                .ok()
                .and_then(|value| value.parse::<Uuid>().ok())
                .filter(|value| value.as_bytes()[12..] == [0; 4]);
        } else if field_name == "packVer" {
            pack_ver = field
                .text()
                .await
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| {
                    !value.is_empty() && value.len() <= 512 && !value.contains(['\n', '\r', '\0'])
                });
        } else if field_name == "modFingerprint" {
            let parsed = match field.text().await {
                Ok(value) if value.len() <= MAX_FINGERPRINT_BYTES => {
                    serde_json::from_str::<ModFingerprint>(&value).map_err(anyhow::Error::from)
                }
                Ok(_) => Err(anyhow::anyhow!("mod fingerprint is too large")),
                Err(err) => Err(anyhow::Error::from(err)),
            };
            match parsed.and_then(|value| value.validate().map(|()| value)) {
                Ok(value) => fingerprint = Some(value),
                Err(_) => {
                    return finish_upload_error(&upload_path, "invalid modFingerprint field").await;
                }
            }
        } else if field_name == "worldInit" {
            let (Some(_), Some(pack), Some(_)) = (&host_name, modpack_id, &pack_ver) else {
                return error("请先提交有效的房间名称、整合包和版本");
            };
            if has_world {
                return error("请求只能包含一个初始世界");
            }
            if let Err(err) = state
                .repo
                .check_create(player.id, pack, state.config.max_hosts_per_player)
                .await
            {
                return business_error(err);
            }
            has_world = true;
            loop {
                let chunk = match field.chunk().await {
                    Ok(Some(chunk)) => chunk,
                    Ok(None) => break,
                    Err(_) => {
                        return finish_upload_error(&upload_path, "invalid multipart request")
                            .await;
                    }
                };
                total = total.saturating_add(chunk.len() as u64);
                if total > state.config.max_upload_bytes {
                    return finish_upload_error(&upload_path, "world initialization is too large")
                        .await;
                }
                if file.write_all(&chunk).await.is_err() {
                    return finish_upload_error(&upload_path, "cannot write upload").await;
                }
            }
        }
    }
    let (Some(name), Some(modpack_id), Some(pack_ver), true) =
        (host_name, modpack_id, pack_ver, has_world)
    else {
        return error("缺少房间名称、整合包版本或初始世界");
    };
    if file.flush().await.is_err() {
        return error("无法保存上传的世界");
    }
    drop(file);
    let id = Uuid::now_v7();
    let record = HostRecord {
        id,
        name,
        creator_id: player.id,
        last_host_id: player.id,
        modpack_id,
        pack_ver,
        checkpoint_sequence: 0,
        checkpoint_cycle_id: None,
        world_bytes: 0,
    };
    let gate = state.creation_gate.clone().lock_owned().await;
    let result = tokio::spawn(async move {
        let _gate = gate;
        let disk = state.store.clone();
        let upload = tokio::task::spawn_blocking(move || {
            let _upload_cleanup = upload_cleanup;
            disk.publish_world_init(id, player.id, &upload_path)
        })
        .await?;
        upload?;
        if let Err(error) = state
            .repo
            .create(
                &record,
                fingerprint.as_ref(),
                state.config.max_hosts_per_player,
            )
            .await
        {
            if !state.resolve_creation(id, player.id).await? {
                return Err(error);
            }
        } else if let Err(error) = state.store.finish_creation(id, true) {
            tracing::warn!(%id, %error, "cannot clear host creation staging");
        }
        Ok::<_, anyhow::Error>(record)
    })
    .await;
    match result {
        Ok(Ok(host)) => json(Response::ok(CreatedHostData {
            id: host.id,
            name: host.name,
            modpack_id: host.modpack_id,
            pack_ver: host.pack_ver,
        })),
        Ok(Err(err)) => business_error(err),
        Err(err) => database_error(err),
    }
}

async fn finish_upload_error(path: &std::path::Path, message: &str) -> HttpResponse {
    let _ = tokio::fs::remove_file(path).await;
    error(message)
}

/// Only the rooms the player created: a room ID is enough to join or take over a room, so other
/// players' rooms must not be listed.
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
    let _gate = state.commit_gate.lock().await;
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
    if state.world_checkpoints.try_while_idle(|| ()).is_none() {
        return error(BUSY);
    }
    match state.repo.delete(id).await {
        Ok(true) => {}
        Ok(false) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    }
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
    let _gate = state.commit_gate.lock().await;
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
    let _gate = state.commit_gate.lock().await;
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
    let _gate = state.commit_gate.lock().await;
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
    let _gate = state.commit_gate.lock().await;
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

async fn takeover_host(
    state: &AppState,
    host_id: &str,
    player: Uuid,
) -> Result<Uuid, HttpResponse> {
    let host = Uuid::parse_str(host_id)
        .map_err(|_| takeover_error(TakeoverErrorReason::InvalidRequest, "invalid host id"))?;
    require_role(state, host, player).await?;
    Ok(host)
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
    let _gate = state.commit_gate.lock().await;
    let host = match takeover_host(&state, &host_id, player.id).await {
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
    let _gate = state.commit_gate.lock().await;
    let host = match takeover_host(&state, &host_id, player.id).await {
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
    let world_bytes = match state.repo.get(host).await {
        Ok(Some(record)) if record.world_bytes != 0 => record.world_bytes as u64,
        Ok(Some(_)) => tokio::fs::metadata(state.store.world_init(host))
            .await
            .map_or(0, |file| file.len()),
        Ok(None) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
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
    let _gate = state.commit_gate.lock().await;
    let host = match takeover_host(&state, &host_id, player.id).await {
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
    let _gate = state.commit_gate.lock().await;
    let host = match takeover_host(&state, &host_id, player.id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Ok(claim) = Uuid::parse_str(&claim_id) else {
        return takeover_error(TakeoverErrorReason::InvalidRequest, "invalid claim id");
    };
    state.takeovers.release(host, claim, player.id);
    json(Response::<()>::empty())
}

const SPEED_TEST_BYTES: usize = 2 * 1024 * 1024;
const SPEED_TEST_MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

/// Incompressible bytes, so a compressing proxy cannot inflate the measured speed.
fn speed_test_payload() -> &'static [u8] {
    static PAYLOAD: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PAYLOAD.get_or_init(|| {
        let mut value = 0x9e37_79b9_7f4a_7c15_u64;
        (0..SPEED_TEST_BYTES)
            .map(|_| {
                value ^= value << 13;
                value ^= value >> 7;
                value ^= value << 17;
                (value >> 24) as u8
            })
            .collect()
    })
}

async fn speed_test_download() -> HttpResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from(speed_test_payload()),
    )
        .into_response()
}

async fn speed_test_upload(request: Request) -> HttpResponse {
    match to_bytes(request.into_body(), SPEED_TEST_MAX_UPLOAD_BYTES).await {
        Ok(bytes) => json(Response::ok(SpeedTestUploadData {
            bytes: bytes.len() as u64,
        })),
        Err(_) => error("speed test upload is too large"),
    }
}

async fn download_world_init(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    if let Err(response) = require_role(&state, id, player.id).await {
        return response;
    }
    let file = match tokio::fs::File::open(state.store.world_init(id)).await {
        Ok(file) => file,
        Err(_) => return error("world initialization is unavailable"),
    };
    let stream = ReaderStream::new(file);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/zip")],
        Body::from_stream(stream),
    )
        .into_response()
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
    let _gate = state.commit_gate.lock().await;
    if !state.presence.has_active_session(host_id, session_id).await {
        return sync_chunk_error(
            SyncChunkErrorReason::SessionUnavailable,
            "host session is unavailable",
        );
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
    let _gate = state.commit_gate.lock().await;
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

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct WorldCheckpointStatusData {
    api_version: u32,
    last_upload: Option<world_checkpoints::UploadReceipt>,
    applied_sequence: i64,
    baseline_complete: bool,
    limits: crate::config::WorldCheckpointLimits,
}

#[derive(serde::Serialize)]
struct WorldCheckpointFilesData {
    files: Vec<world_checkpoints::WorldFile>,
    directories: Vec<String>,
}

#[derive(serde::Serialize)]
struct WorldCheckpointRegionsData {
    regions: Vec<RegionDigestData>,
}

#[derive(serde::Serialize)]
struct RegionDigestData {
    path: String,
    digest: String,
}

#[derive(serde::Serialize)]
struct RegionSlotData {
    timestamp: i32,
    #[serde(rename = "sectorCount")]
    sector_count: u8,
}

async fn checkpoint_session(
    state: &AppState,
    host_id: Uuid,
    headers: &HeaderMap,
) -> Result<Uuid, HttpResponse> {
    let session = header_session(headers)?;
    if !state.presence.has_active_session(host_id, session).await {
        return Err(world_checkpoint_error(
            world_checkpoints::ErrorReason::SessionUnavailable,
            "host session is unavailable",
        ));
    }
    Ok(session)
}

fn world_checkpoint_error(
    reason: world_checkpoints::ErrorReason,
    message: impl Into<String>,
) -> HttpResponse {
    json(Response::<()>::error_data(
        message,
        serde_json::json!({"reason": reason}),
    ))
}

async fn world_checkpoint_status(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid host id",
            );
        }
    };
    if let Err(response) = checkpoint_session(&state, host_id, &headers).await {
        return response;
    }
    let store = state.world_checkpoints.clone();
    // A host that sees an unfinished checkpoint waits instead of uploading, so this is what retries it.
    let status = tokio::task::spawn_blocking(move || {
        if let Err(error) = store.apply_pending(host_id) {
            tracing::error!(host = %host_id, error = %format!("{error:#}"), "world checkpoint is still not applied");
        }
        store.status(host_id)
    });
    match status.await {
        Ok(Ok(status)) => json(Response::ok(WorldCheckpointStatusData {
            api_version: world_checkpoints::API_VERSION,
            last_upload: status.last_upload,
            applied_sequence: status.applied_sequence,
            baseline_complete: status.baseline_complete,
            limits: status.limits,
        })),
        Ok(Err(error)) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
        Err(error) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
    }
}

async fn world_checkpoint_files(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid host id",
            );
        }
    };
    if let Err(response) = checkpoint_session(&state, host_id, &headers).await {
        return response;
    }
    let store = state.world_checkpoints.clone();
    match tokio::task::spawn_blocking(move || store.files(host_id)).await {
        Ok(Ok((files, directories))) => json(Response::ok(WorldCheckpointFilesData {
            files,
            directories,
        })),
        Ok(Err(error)) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
        Err(error) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
    }
}

async fn world_checkpoint_regions(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid host id",
            );
        }
    };
    if let Err(response) = checkpoint_session(&state, host_id, &headers).await {
        return response;
    }
    let store = state.world_checkpoints.clone();
    match tokio::task::spawn_blocking(move || store.regions(host_id)).await {
        Ok(Ok(regions)) => json(Response::ok(WorldCheckpointRegionsData {
            regions: regions
                .into_iter()
                .map(|(path, digest)| RegionDigestData { path, digest })
                .collect(),
        })),
        Ok(Err(error)) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
        Err(error) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
    }
}

async fn world_checkpoint_region(
    State(state): State<AppState>,
    Path((host_id, path)): Path<(String, String)>,
    headers: HeaderMap,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid host id",
            );
        }
    };
    if let Err(response) = checkpoint_session(&state, host_id, &headers).await {
        return response;
    }
    let store = state.world_checkpoints.clone();
    match tokio::task::spawn_blocking(move || store.region_table(host_id, &path)).await {
        Ok(Ok(table)) => json(Response::ok(
            table
                .slots
                .into_iter()
                .map(|slot| RegionSlotData {
                    timestamp: slot.timestamp,
                    sector_count: slot.sector_count,
                })
                .collect::<Vec<_>>(),
        )),
        Ok(Err(error)) => world_checkpoint_error(
            world_checkpoints::ErrorReason::InvalidRequest,
            error.to_string(),
        ),
        Err(error) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
    }
}

async fn upload_world_checkpoint(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    request: Request,
) -> HttpResponse {
    let host_id = match Uuid::parse_str(&host_id) {
        Ok(value) => value,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid host id",
            );
        }
    };
    if !request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/zip"))
        })
    {
        return world_checkpoint_error(
            world_checkpoints::ErrorReason::InvalidRequest,
            "Content-Type must be application/zip",
        );
    }
    let session = match header_session(request.headers()) {
        Ok(value) => value,
        Err(response) => return response,
    };
    if !state.presence.has_active_session(host_id, session).await {
        return world_checkpoint_error(
            world_checkpoints::ErrorReason::SessionUnavailable,
            "host session is unavailable",
        );
    }
    let _host_permit = match state.host_upload_slot(host_id).try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::Busy,
                "checkpoint upload for this host is busy",
            );
        }
    };
    let _permit = match state.upload_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::Busy,
                "checkpoint upload is busy",
            );
        }
    };
    let sequence = request
        .headers()
        .get("x-dm-checkpoint-sequence")
        .or_else(|| request.headers().get("x-dm-snapshot-sequence"))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0);
    let sequence = match sequence {
        Some(value) => value,
        None => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid checkpoint sequence",
            );
        }
    };
    let cycle = match request
        .headers()
        .get("x-dm-sync-cycle")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v).ok())
    {
        Some(value) if value.get_version_num() == 7 => value,
        Some(_) | None => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid cycle id",
            );
        }
    };
    let declared_sha1 = match request
        .headers()
        .get("x-dm-sha1")
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            v.len() == 40
                && v.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
        Some(value) => value.to_owned(),
        None => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::InvalidRequest,
                "invalid X-DM-SHA1",
            );
        }
    };
    let staging = state.store.staging_path().join(format!(
        "world-checkpoint-{}-{}",
        std::process::id(),
        Uuid::now_v7()
    ));
    let mut file = match tokio::fs::File::create(&staging).await {
        Ok(value) => value,
        Err(error) => {
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::StorageError,
                error.to_string(),
            );
        }
    };
    let mut body = request.into_body();
    let mut hasher = Sha1::new();
    let mut total = 0u64;
    while let Some(frame) = body.frame().await {
        let data = match frame {
            Ok(frame) => match frame.into_data() {
                Ok(data) => data,
                Err(_) => {
                    let _ = tokio::fs::remove_file(&staging).await;
                    return world_checkpoint_error(
                        world_checkpoints::ErrorReason::InvalidRequest,
                        "invalid request body",
                    );
                }
            },
            Err(error) => {
                let _ = tokio::fs::remove_file(&staging).await;
                return world_checkpoint_error(
                    world_checkpoints::ErrorReason::InvalidRequest,
                    error.to_string(),
                );
            }
        };
        total = total.saturating_add(data.len() as u64);
        if total > state.config.world_checkpoint.max_upload_bytes {
            let _ = tokio::fs::remove_file(&staging).await;
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::TooLarge,
                "checkpoint upload is too large",
            );
        }
        hasher.update(&data);
        if let Err(error) = file.write_all(&data).await {
            let _ = tokio::fs::remove_file(&staging).await;
            return world_checkpoint_error(
                world_checkpoints::ErrorReason::StorageError,
                error.to_string(),
            );
        }
    }
    if let Err(error) = file.sync_all().await {
        let _ = tokio::fs::remove_file(&staging).await;
        return world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        );
    }
    drop(file);
    if hex::encode(hasher.finalize()) != declared_sha1 {
        let _ = tokio::fs::remove_file(&staging).await;
        return world_checkpoint_error(
            world_checkpoints::ErrorReason::InvalidRequest,
            "checkpoint SHA-1 does not match header",
        );
    }
    let result = commit_world_checkpoint(
        &state,
        host_id,
        session,
        staging.clone(),
        sequence,
        cycle,
        declared_sha1,
        total,
    )
    .await;
    let _ = tokio::fs::remove_file(&staging).await;
    match result {
        Ok(receipt) => json(Response::ok(receipt)),
        Err((reason, message)) => world_checkpoint_error(reason, message),
    }
}

type CheckpointFailure = (world_checkpoints::ErrorReason, String);

fn checkpoint_failure(
    error: anyhow::Error,
    otherwise: world_checkpoints::ErrorReason,
) -> CheckpointFailure {
    use world_checkpoints::ErrorReason;
    let message = format!("{error:#}");
    let reason = if message.contains("journal is busy") {
        ErrorReason::Busy
    } else if message.contains("sequence must") {
        ErrorReason::SequenceConflict
    } else if message.contains("host not found") {
        ErrorReason::StorageError
    } else {
        otherwise
    };
    if matches!(reason, ErrorReason::StorageError) {
        return storage_failure(&message);
    }
    (reason, message)
}

/// Storage errors can name server paths, so the details stay in the log.
fn storage_failure(detail: &str) -> CheckpointFailure {
    tracing::error!(error = detail, "world checkpoint storage failed");
    (
        world_checkpoints::ErrorReason::StorageError,
        "world checkpoint storage failed".to_owned(),
    )
}

async fn run_checkpoint_task<T: Send + 'static>(
    otherwise: world_checkpoints::ErrorReason,
    task: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, CheckpointFailure> {
    match tokio::task::spawn_blocking(task).await {
        Ok(result) => result.map_err(|error| checkpoint_failure(error, otherwise)),
        Err(error) => Err(storage_failure(&error.to_string())),
    }
}

/// Stores a fully received upload. The session is checked again under `commit_gate`, which host
/// changes also take, so an upload from a replaced host can never change the world after the new
/// host downloaded it. Only the fast durable step runs under that lock: it is shared by all rooms.
#[allow(clippy::too_many_arguments)]
async fn commit_world_checkpoint(
    state: &AppState,
    host: Uuid,
    session: Uuid,
    staged: std::path::PathBuf,
    sequence: i64,
    cycle: Uuid,
    sha1: String,
    bytes: u64,
) -> Result<world_checkpoints::UploadReceipt, CheckpointFailure> {
    use world_checkpoints::ErrorReason;
    let store = state.world_checkpoints.clone();
    let metadata = {
        let (store, staged) = (store.clone(), staged.clone());
        run_checkpoint_task(ErrorReason::InvalidRequest, move || {
            store.validate_upload(host, &staged, session, sequence, cycle)
        })
        .await?
    };
    state
        .flush_checkpoint(host)
        .await
        .map_err(|error| storage_failure(&error.to_string()))?;
    let mut receipt = {
        let _gate = state.commit_gate.lock().await;
        if !state.presence.has_active_session(host, session).await {
            return Err((
                ErrorReason::SessionUnavailable,
                "host session is unavailable".to_owned(),
            ));
        }
        let current = state
            .repo
            .get(host)
            .await
            .map_err(|error| storage_failure(&error.to_string()))?
            .ok_or_else(|| {
                (
                    ErrorReason::SessionUnavailable,
                    "host session is unavailable".to_owned(),
                )
            })?;
        if metadata.host_player_id != current.last_host_id {
            return Err((
                ErrorReason::InvalidRequest,
                "checkpoint player does not match the host session".to_owned(),
            ));
        }
        let store = store.clone();
        run_checkpoint_task(ErrorReason::StorageError, move || {
            store.accept(host, &staged, &metadata, &sha1, bytes)
        })
        .await?
    };
    state
        .flush_checkpoint(host)
        .await
        .map_err(|error| storage_failure(&error.to_string()))?;
    receipt.applied_sequence = sequence;
    Ok(receipt)
}

async fn download_world_checkpoint(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(host_id): SafePath<Uuid>,
) -> HttpResponse {
    if let Err(response) = require_role(&state, host_id, player.id).await {
        return response;
    }
    let Ok(upload) = state.host_upload_slot(host_id).try_acquire_owned() else {
        return world_checkpoint_error(
            world_checkpoints::ErrorReason::Busy,
            "world checkpoint is pending",
        );
    };
    if let Err(err) = state.flush_checkpoint(host_id).await {
        return database_error(err);
    }
    let store = state.world_checkpoints.clone();
    match tokio::task::spawn_blocking(move || {
        let _upload = upload;
        store.download(host_id)
    })
    .await
    {
        Ok(Ok(Some(download))) => {
            let mut response = (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/zip".to_owned()),
                    (
                        header::HeaderName::from_static("x-dm-checkpoint-sequence"),
                        download.sequence.to_string(),
                    ),
                ],
                Body::from(download.bytes),
            )
                .into_response();
            if let Some(cycle_id) = download.cycle_id {
                response.headers_mut().insert(
                    header::HeaderName::from_static("x-dm-checkpoint-cycle"),
                    header::HeaderValue::from_str(&cycle_id.to_string())
                        .expect("UUID is a valid header value"),
                );
            }
            response
        }
        Ok(Ok(None)) => {
            let mut response = world_checkpoint_error(
                world_checkpoints::ErrorReason::NoCheckpoint,
                "world checkpoint is not ready",
            );
            *response.status_mut() = StatusCode::NOT_FOUND;
            response
        }
        Ok(Err(error)) => {
            tracing::error!(host = %host_id, error = %format!("{error:#}"), "world checkpoint download failed");
            let mut response = world_checkpoint_error(
                world_checkpoints::ErrorReason::StorageError,
                "world checkpoint is temporarily unavailable",
            );
            *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            response
        }
        Err(error) => world_checkpoint_error(
            world_checkpoints::ErrorReason::StorageError,
            error.to_string(),
        ),
    }
}

async fn gateway_heartbeat(State(state): State<AppState>) -> HttpResponse {
    let _gate = state.commit_gate.lock().await;
    json(Response::ok(HeartbeatData {
        sync_required: state.presence.heartbeat().await,
    }))
}

/// The gateway asks this before starting a host session; storage errors must not read as "no such room".
async fn gateway_registration(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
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
    let _gate = state.commit_gate.lock().await;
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
    if !matches!(
        state.presence.state_for(id).await.0,
        crate::model::PresenceState::Offline
    ) || state.registration_pending(id)
    {
        return refused(RegistrationRefusal::Claim);
    }
    let Ok(_upload) = state.host_upload_slot(id).try_acquire_owned() else {
        return refused(RegistrationRefusal::Claim);
    };
    if let Err(err) = state.flush_checkpoint(id).await {
        tracing::error!(host = %id, %err, "cannot reconcile checkpoint before registration");
        return storage_failure("world checkpoint is unavailable");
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
                .insert(id, Instant::now());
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
    SafeJson(request): SafeJson<HostSessionRequest>,
) -> HttpResponse {
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    // Checked under the gate so that a room deleted just now cannot come online.
    let _gate = state.commit_gate.lock().await;
    if let Err(response) = validate_gateway_host(&state, id).await {
        return response;
    }
    let session = SessionRequest {
        host_id: id,
        session_id: request.session_id,
        game_port: request.game_port,
    };
    match state.presence.online(id, session).await {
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
    SafeJson(request): SafeJson<OfflineRequest>,
) -> HttpResponse {
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    let _gate = state.commit_gate.lock().await;
    state.presence.offline(id, request.session_id).await;
    json(Response::<()>::empty())
}

async fn gateway_sync(
    State(state): State<AppState>,
    SafeJson(request): SafeJson<SessionListRequest>,
) -> HttpResponse {
    let _gate = state.commit_gate.lock().await;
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
    match state.presence.sync(request.sessions).await {
        Ok(()) => {
            let mut registering = state
                .registering
                .lock()
                .expect("host registration registry poisoned");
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
    use crate::tickets::test_support::{TEST_PLAYER, test_key, valid_ticket};
    use axum::body::Body;
    use http_body_util::BodyExt;
    use std::io::Write;
    use tempfile::tempdir;
    use tower::ServiceExt;
    use zip::{ZipWriter, write::SimpleFileOptions};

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

    fn zip_bytes() -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut bytes);
            writer
                .start_file("level.dat", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"init").unwrap();
            writer.finish().unwrap();
        }
        bytes.into_inner()
    }

    fn multipart(name: &str, zip: &[u8]) -> (String, Vec<u8>) {
        let boundary = "dm-test-boundary";
        let mut body = Vec::new();
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\n{name}\r\n"
        )
        .unwrap();
        let pack = test_pack_id();
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"modpackId\"\r\n\r\n{pack}\r\n"
        )
        .unwrap();
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"packVer\"\r\n\r\n1.0\r\n"
        )
        .unwrap();
        write!(body, "--{boundary}\r\nContent-Disposition: form-data; name=\"worldInit\"; filename=\"world.zip\"\r\nContent-Type: application/zip\r\n\r\n").unwrap();
        body.extend_from_slice(zip);
        write!(body, "\r\n--{boundary}--\r\n").unwrap();
        (format!("multipart/form-data; boundary={boundary}"), body)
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
        let (content_type, body) = multipart("Room", &zip_bytes());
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

    fn test_config(dir: &std::path::Path) -> Config {
        Config {
            data_dir: dir.to_owned(),
            ..Config::default()
        }
    }

    fn unit_state(config: Config) -> AppState {
        let repo = PgHostRepo::test_lazy();
        let store = HostDiskStore::open(&config.data_dir).unwrap();
        let checkpoints = WorldCheckpointStore::new(store.clone(), config.world_checkpoint);
        AppState::with_storage(config, repo, store, checkpoints)
    }

    async fn pg_state(config: Config, pool: sqlx::PgPool) -> AppState {
        let repo = PgHostRepo::test_pool(pool).await;
        let store = HostDiskStore::open(&config.data_dir).unwrap();
        let checkpoints = WorldCheckpointStore::new(store.clone(), config.world_checkpoint);
        let state = with_auth_config(AppState::with_storage(config, repo, store, checkpoints));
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
        }
    }

    fn test_pack_id() -> Uuid {
        Uuid::from_u128(Uuid::now_v7().as_u128().rotate_left(32) & !0xffff_ffff)
    }

    async fn room_with_creator(state: &AppState, creator: Uuid) -> Uuid {
        state.repo.test_account(creator).await;
        let record = test_host(creator);
        let upload = state
            .store
            .staging_path()
            .join(format!("{}.zip", record.id));
        std::fs::write(&upload, zip_bytes()).unwrap();
        state
            .store
            .publish_world_init(record.id, creator, &upload)
            .unwrap();
        state.repo.create(&record, None, usize::MAX).await.unwrap();
        state.store.finish_creation(record.id, true).unwrap();
        record.id
    }

    async fn status_with(
        app: &Router,
        method: &str,
        uri: &str,
        credential: Option<&str>,
    ) -> StatusCode {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(credential) = credential {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {credential}"));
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
            )
            .body(Body::from(
                serde_json::json!({"claimId": claim, "ticket": ticket}).to_string(),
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
            ("GET", format!("/hosts/{room}/world-init")),
            ("GET", format!("/hosts/{room}/world-checkpoint/download")),
            ("PUT", format!("/hosts/{room}/candidates/{candidate}")),
            ("POST", format!("/hosts/{room}/takeover")),
            ("PUT", format!("/hosts/{room}/takeover/{claim}")),
            ("DELETE", format!("/hosts/{room}/takeover/{claim}")),
            ("GET", "/speedtest/download".to_owned()),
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
            status_with(&app, "GET", "/speedtest/download", Some(&ticket)).await,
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
        let (content_type, mut body) = multipart("room", &zip_bytes());
        if let Some(creator) = claimed_creator {
            let field = format!(
                "--dm-test-boundary\r\nContent-Disposition: form-data; name=\"creatorId\"\r\n\r\n{creator}\r\n"
            );
            body.splice(0..0, field.into_bytes());
        }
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
        state.presence.heartbeat().await;
        state.presence.sync(vec![]).await.unwrap();
    }

    async fn host_online(state: &AppState, host_id: Uuid) -> Uuid {
        let session_id = Uuid::now_v7();
        state
            .presence
            .online(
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

        state.presence.offline(room, session).await;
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
        assert_eq!(created["code"], 0, "{created}");
        let id = Uuid::parse_str(created["data"]["id"].as_str().unwrap()).unwrap();
        assert_eq!(
            state.repo.get(id).await.unwrap().unwrap().creator_id,
            TEST_PLAYER
        );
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
        state.presence.heartbeat().await;
        state.presence.sync(vec![]).await.unwrap();
        state
            .presence
            .online(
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
        state.presence.heartbeat().await;
        state.presence.sync(vec![]).await.unwrap();
        state
            .presence
            .online(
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
        assert_eq!(host["data"]["checkpointSequence"], 0);
        assert!(host["data"].get("checkpointCycleId").is_none());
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

        state.presence.offline(host_id, session_id).await;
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

    /// A room with an active session and a staged checkpoint ready to commit.
    async fn checkpoint_fixture(
        dir: &std::path::Path,
        pool: sqlx::PgPool,
    ) -> (AppState, Uuid, Uuid, Uuid, std::path::PathBuf, String, u64) {
        let state = pg_state(test_config(dir), pool).await;
        let host_id = room_with_creator(&state, TEST_PLAYER).await;
        let session_id = Uuid::now_v7();
        state.presence.heartbeat().await;
        state.presence.sync(vec![]).await.unwrap();
        state
            .presence
            .online(
                host_id,
                SessionRequest {
                    host_id,
                    session_id,
                    game_port: 25565,
                },
            )
            .await
            .unwrap();
        let cycle = Uuid::now_v7();
        let world = b"level";
        let metadata = serde_json::json!({
            "formatVersion": world_checkpoints::FORMAT_VERSION,
            "kind": "world-checkpoint",
            "hostId": host_id,
            "sessionId": session_id,
            "cycleId": cycle,
            "sequence": 1,
            "capturedAt": "2026-11-01T00:00:00Z",
            "baselineComplete": true,
            "hostPlayerId": TEST_PLAYER,
            "modFingerprint": crate::mods::tests::fingerprint(&[("minecraft", "a")]),
            "files": [{"path": "level.dat", "bytes": world.len(), "sha1": hex_sha1(world)}],
            "removedFiles": [],
            "directories": [],
            "chunks": [],
            "clears": [],
        });
        let staged = dir.join("staged.zip");
        let mut output = std::fs::File::create(&staged).unwrap();
        let mut zip = zip::ZipWriter::new(&mut output);
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file("metadata.json", options).unwrap();
        zip.write_all(&serde_json::to_vec(&metadata).unwrap())
            .unwrap();
        zip.start_file("world/level.dat", options).unwrap();
        zip.write_all(world).unwrap();
        zip.finish().unwrap();
        drop(output);
        let bytes = std::fs::read(&staged).unwrap();
        (
            state,
            host_id,
            session_id,
            cycle,
            staged,
            hex_sha1(&bytes),
            bytes.len() as u64,
        )
    }

    fn hex_sha1(bytes: &[u8]) -> String {
        Sha1::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn checkpoint_retains_the_fingerprint_across_each_commit_boundary(pool: sqlx::PgPool) {
        let dir = tempdir().unwrap();
        let (state, host, session, cycle, staged, hash, bytes) =
            checkpoint_fixture(dir.path(), pool).await;
        let metadata = state
            .world_checkpoints
            .validate_upload(host, &staged, session, 1, cycle)
            .unwrap();
        state
            .world_checkpoints
            .accept(host, &staged, &metadata, &hash, bytes)
            .unwrap();
        state.world_checkpoints.apply_pending(host).unwrap();
        let journal = state
            .store
            .host_root(host)
            .join("world-checkpoint/journal/1.zip");
        assert!(journal.is_file());
        assert_eq!(
            state
                .repo
                .get(host)
                .await
                .unwrap()
                .unwrap()
                .checkpoint_sequence,
            0
        );
        let restarted =
            WorldCheckpointStore::new(state.store.clone(), state.config.world_checkpoint);
        let pending = restarted.commit_summaries(host).unwrap();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].metadata.mod_fingerprint.is_some());
        // Simulate process exit after PG acknowledged commit but before the journal was removed.
        state
            .repo
            .commit_checkpoint(host, &pending[0])
            .await
            .unwrap();
        assert!(journal.is_file());
        state.flush_checkpoint(host).await.unwrap();
        assert!(!journal.exists());
        let record = state.repo.get(host).await.unwrap().unwrap();
        assert_eq!(
            (record.checkpoint_sequence, record.checkpoint_cycle_id),
            (1, Some(cycle))
        );
        let mods = state.repo.mods(host).await.unwrap().unwrap();
        assert_eq!(mods.updated_by, TEST_PLAYER);
        assert_eq!(Some(mods.fingerprint), metadata.mod_fingerprint);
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
            let path = state
                .store
                .staging_path()
                .join(format!("upload-{}", record.id));
            std::fs::write(&path, zip_bytes()).unwrap();
            state
                .store
                .publish_world_init(record.id, record.creator_id, &path)
                .unwrap();
        }
        state.repo.create(&committed, None, 5).await.unwrap();
        state.recover_creations().await.unwrap();
        assert!(state.store.world_init(committed.id).is_file());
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
        state.presence.offline(host, session).await;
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

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn a_checkpoint_from_the_active_session_is_applied(pool: sqlx::PgPool) {
        let dir = tempdir().unwrap();
        let (state, host, session, cycle, staged, sha1, bytes) =
            checkpoint_fixture(dir.path(), pool).await;
        let receipt = commit_world_checkpoint(&state, host, session, staged, 1, cycle, sha1, bytes)
            .await
            .unwrap();
        assert_eq!(receipt.applied_sequence, 1);
        assert_eq!(
            state
                .world_checkpoints
                .status(host)
                .unwrap()
                .applied_sequence,
            1
        );
    }

    #[sqlx::test(migrations = false)]
    #[ignore = "requires an isolated local PostgreSQL test server"]
    async fn an_upload_finishing_after_the_host_was_replaced_changes_nothing(pool: sqlx::PgPool) {
        let dir = tempdir().unwrap();
        let (state, host, session, cycle, staged, sha1, bytes) =
            checkpoint_fixture(dir.path(), pool).await;
        // The upload passed the entry check; the host then went away and a new one came online.
        state.presence.offline(host, session).await;
        state
            .presence
            .online(
                host,
                SessionRequest {
                    host_id: host,
                    session_id: Uuid::now_v7(),
                    game_port: 25566,
                },
            )
            .await
            .unwrap();
        let (reason, _) =
            commit_world_checkpoint(&state, host, session, staged, 1, cycle, sha1, bytes)
                .await
                .unwrap_err();
        assert!(matches!(
            reason,
            world_checkpoints::ErrorReason::SessionUnavailable
        ));
        let status = state.world_checkpoints.status(host).unwrap();
        assert_eq!(status.applied_sequence, 0);
        assert!(status.last_upload.is_none());
        assert!(state.world_checkpoints.download(host).unwrap().is_none());
    }

    #[tokio::test]
    async fn speed_test_routes_serve_and_accept_bounded_payloads() {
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
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes.len(), SPEED_TEST_BYTES);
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
}
