#![allow(clippy::manual_async_fn, clippy::result_large_err)]

use crate::{
    config::Config,
    db::PgHostRepo,
    model::{HostRole, InfoData, Response, SpeedTestUploadData},
    presence::Presence,
    store::HostDiskStore,
    takeover::Takeovers,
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
use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock, RwLockReadGuard, Semaphore};
use uuid::Uuid;

mod gateway;
mod hosts;
mod limits;
mod modpacks;
mod sync_chunks;
mod takeover;
mod worlds;

#[cfg(test)]
mod tests;

use gateway::*;
use hosts::*;
use sync_chunks::*;
use takeover::*;
use worlds::*;

type HostGates = Arc<StdMutex<HashMap<Uuid, std::sync::Weak<Mutex<()>>>>>;

#[derive(Clone)]
pub struct AppState {
    modpacks: Option<Arc<modpacks::Service>>,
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
    host_gates: HostGates,
    recovery_gates: HostGates,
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
        let slots: Vec<_> = self
            .host_upload_slots
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        for slot in slots {
            let _permit = slot.acquire_owned().await;
        }
    }

    pub async fn new(mut config: Config) -> anyhow::Result<Self> {
        let database = config
            .database
            .take()
            .ok_or_else(|| anyhow::anyhow!("missing database configuration"))?;
        let repo = PgHostRepo::connect(database.clone()).await?;
        // Never spend a world checkpoint connection or transfer permit on pack files.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(8)
            .connect_with(database)
            .await?;
        let modpacks = modpacks::Service::open(pool, &config.modpack, config.host_admins.clone())?;
        let data_dir = config.data_dir.clone();
        let store = tokio::task::spawn_blocking(move || HostDiskStore::open(data_dir)).await??;
        let mut state = Self::with_storage(config, repo, store);
        state.modpacks = Some(modpacks.clone());
        state.recover_creations().await?;
        state.recover_checkpoints().await?;
        modpacks.start_workers();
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

    async fn recover_checkpoints(&self) -> anyhow::Result<()> {
        let stage = self.store.staging_path().to_owned();
        tokio::task::spawn_blocking(move || crate::v3::storage::Scratch::clean_interrupted(&stage))
            .await??;
        for host in self.repo.checkpoint_hosts().await? {
            let root = self.store.host_root(host);
            let pending = tokio::task::spawn_blocking(move || {
                if let Err(error) = crate::v3::storage::Scratch::clean_interrupted(&root) {
                    tracing::warn!(%host,%error,"interrupted upload cleanup failed");
                }
                has_pending_journal(&root)
            })
            .await?;
            match pending {
                Ok(false) => continue,
                Ok(true) => {}
                Err(error) => {
                    tracing::error!(%host, %error, "cannot inspect checkpoint journal");
                    continue;
                }
            }
            if let Err(error) = self.flush_checkpoint(host).await {
                tracing::error!(%host, %error, "checkpoint recovery failed");
            }
        }
        Ok(())
    }

    fn with_storage(config: Config, repo: PgHostRepo, store: HostDiskStore) -> Self {
        Self {
            modpacks: None,
            store,
            repo: repo.with_host_admins(config.host_admins.clone()),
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
            recovery_gates: Arc::default(),
            takeovers: Takeovers::default(),
        }
    }

    async fn recover_creations(&self) -> anyhow::Result<()> {
        let _gate = self.creation_gate.lock().await;
        let store = self.store.clone();
        let pending = tokio::task::spawn_blocking(move || store.pending_creations()).await??;
        for (host, creator) in pending {
            if let Err(error) = self.resolve_creation(host, creator).await {
                tracing::warn!(%host, %error, "host creation remains pending");
            }
        }
        Ok(())
    }

    async fn resolve_creation(&self, host: Uuid, creator: Uuid) -> anyhow::Result<bool> {
        let committed = self.repo.creation_committed(host, creator).await?;
        let store = self.store.clone();
        if let Err(error) =
            tokio::task::spawn_blocking(move || store.finish_creation(host, committed)).await?
        {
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
        let guard = Self::lock_host(&self.host_gates, id).await;
        (guard, self.gateway_sync_gate.read().await)
    }

    async fn lock_host(registry: &HostGates, id: Uuid) -> OwnedMutexGuard<()> {
        let gate = {
            let mut gates = registry.lock().unwrap();
            gates.retain(|_, g| g.strong_count() > 0);
            let weak = gates.entry(id).or_default();
            weak.upgrade().unwrap_or_else(|| {
                let gate = Arc::new(Mutex::new(()));
                *weak = Arc::downgrade(&gate);
                gate
            })
        };
        gate.lock_owned().await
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

/// The public listener always provides the account service. The gateway listener never does.
pub async fn router(
    state: AppState,
    config: crate::account::AccountConfig,
) -> anyhow::Result<Router> {
    let accounts = config.start(&state).await?;
    let mut routes = crate::account::router(accounts);
    if state.config.tls.is_none() {
        routes = routes.layer(middleware::from_fn(crate::account::require_loopback));
    }
    Ok(host_router(state).merge(routes))
}

fn host_router(state: AppState) -> Router {
    // Anything a player can reach needs a ticket from the RDI master.
    let player_routes = Router::new()
        .route("/hosts", get(list_my_hosts).post(create_host))
        .route("/hosts/public", get(list_public_hosts))
        .route("/hosts/directory", get(list_directory))
        .route(
            "/hosts/{host_id}",
            get(get_host).patch(update_host).delete(delete_host),
        )
        .route(
            "/hosts/{host_id}/owner/sync-chunks",
            get(list_owner_sync_chunks).delete(remove_owner_sync_chunk),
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
        .merge(modpacks::routes(&state))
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
        .route("/server-entry", get(server_entry))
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
    let mut request = request;
    let mut session = header_session(request.headers()).ok();
    if request.uri().path().ends_with("/sync-chunks")
        && matches!(
            *request.method(),
            axum::http::Method::PUT | axum::http::Method::DELETE
        )
    {
        let body = std::mem::replace(request.body_mut(), Body::empty());
        let bytes = match limits::body(Request::new(body), 16 * 1024).await {
            Ok(bytes) => bytes,
            Err(e) => return state.limits.anonymous(&request).err().unwrap_or(e),
        };
        session = serde_json::from_slice::<crate::model::SyncChunkMutationRequest>(&bytes)
            .ok()
            .map(|r| r.session_id);
        *request.body_mut() = Body::from(bytes);
    }
    let active = match (host, session) {
        (Some(id), Some(session)) => state.presence.has_active_session(id, session).await,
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
    if matches!(path, "/info" | "/server-entry")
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

/// Takes the same time wherever the values differ, so a guess cannot be refined byte by byte.
fn constant_time_eq(expected: &str, presented: &str) -> bool {
    expected.len() == presented.len()
        && expected
            .bytes()
            .zip(presented.bytes())
            .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
            == 0
}

async fn server_entry(State(state): State<AppState>, request: Request) -> HttpResponse {
    let peer = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .and_then(|addr| match addr.ip().to_canonical() {
            std::net::IpAddr::V4(ip) => Some(ip),
            _ => None,
        });
    let host = request.uri().authority().cloned().or_else(|| {
        request
            .headers()
            .get(header::HOST)?
            .to_str()
            .ok()?
            .parse()
            .ok()
    });
    let config = &state.config;
    let entry = config.routing.select(
        peer,
        host.as_ref(),
        tickets::unix_seconds(),
        config.public_host.as_deref(),
        config.tunnel_port,
    );
    let mut response = json(Response::ok(entry));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, no-store"),
    );
    response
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
    match require_access(state, id, player).await? {
        HostRole::Guest => Err(error(NO_HOST_ACCESS)),
        role => Ok(role),
    }
}

async fn require_access(
    state: &AppState,
    id: Uuid,
    player: Uuid,
) -> Result<HostRole, HttpResponse> {
    match state.repo.access_role(id, player).await {
        Ok(Some(role)) => Ok(role),
        Ok(None) => Err(error(NO_HOST_ACCESS)),
        Err(err) => Err(database_error(err)),
    }
}

const SPEED_TEST_MAX_UPLOAD_BYTES: usize = 4 * 1024 * 1024;

async fn speed_test_upload(mut request: Request) -> HttpResponse {
    let count = async {
        let mut bytes = 0;
        while let Some(frame) = request.body_mut().frame().await {
            let frame =
                frame.map_err(|_| limits::reject(StatusCode::BAD_REQUEST, "InvalidBody"))?;
            if let Some(data) = frame.data_ref() {
                if data.len() > SPEED_TEST_MAX_UPLOAD_BYTES - bytes {
                    return Err(limits::reject(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "BodyTooLarge",
                    ));
                }
                bytes += data.len();
            }
        }
        Ok(bytes)
    };
    match tokio::time::timeout(Duration::from_secs(10), count).await {
        Ok(Ok(bytes)) => json(Response::ok(SpeedTestUploadData {
            bytes: bytes as u64,
        })),
        Ok(Err(response)) => response,
        Err(_) => limits::reject(StatusCode::REQUEST_TIMEOUT, "BodyTimeout"),
    }
}
