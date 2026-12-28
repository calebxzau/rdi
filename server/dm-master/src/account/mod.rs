//! Account and host operations share the dm-master PostgreSQL pool.
mod keys;
mod login;
mod mail;
mod msa;
mod profiles;
mod receipts;
mod store;
#[cfg(test)]
mod tests;

use crate::{config::Config, http::AppState, model::Response, tickets::unix_seconds};
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, FromRequest, FromRequestParts, Request, State, rejection::JsonRejection,
    },
    http::{StatusCode, header, request::Parts},
    response::{IntoResponse, Response as HttpResponse},
    routing::{get, post, put},
};
use rdi_account_store::PasswordCipher;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

/// Consumed only at startup. Signing keys do not belong in the cloneable host config.
pub struct AccountConfig {
    password_key: String,
    list_enabled: bool,
    keys: keys::Keys,
    imap: Option<dm_config::Imap>,
}

impl AccountConfig {
    pub fn from_settings(mut settings: dm_config::Settings) -> anyhow::Result<(Config, Self)> {
        ensure!(
            settings.auth.access_token_minutes == 60,
            "access_token_minutes must be 60"
        );
        if let Some(imap) = &settings.imap {
            imap.validate()?;
        }
        let password_key = settings
            .auth
            .password_key
            .take()
            .unwrap_or_else(|| "__rdi__".into());
        ensure!(!password_key.is_empty(), "empty auth.password_key");
        let jwt = settings
            .jwt
            .take()
            .context("missing [jwt] in config.toml")?;
        let ticket = settings
            .ticket
            .take()
            .context("missing [ticket] in config.toml")?;
        let imap = settings.imap.take();
        let list_enabled = settings.auth.list_enabled;
        let config = Config::from_settings(settings)?;
        let keys = keys::Keys::load(jwt, ticket, &config.ticket_keys)?;
        Ok((
            config,
            Self {
                password_key,
                list_enabled,
                keys,
                imap,
            },
        ))
    }

    /// Safe to copy into the legacy Master's config. Does not require PostgreSQL.
    pub fn jwt_public_key(&self) -> String {
        self.keys.public_key_toml()
    }

    pub(crate) async fn start(self, state: &AppState) -> anyhow::Result<Accounts> {
        let pool = state.repo.pool().clone();
        rdi_account_store::check_dm_permissions(&pool, None).await?;
        let cipher = PasswordCipher::load(&pool, &self.password_key).await?;
        let service = Arc::new(Service {
            pool,
            cipher,
            keys: self.keys,
            list_enabled: self.list_enabled,
            msa: msa::Verifier::new()?,
            limits: Default::default(),
            receipts: Default::default(),
        });
        service.cleanup().await?;
        if let Some(imap) = self.imap {
            mail::start(service.clone(), imap).await?;
        }
        let cleanup = service.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(86400)).await;
                if cleanup.cleanup().await.is_err() {
                    tracing::warn!("account retention cleanup failed");
                }
            }
        });
        Ok(service)
    }
}

pub(crate) type Accounts = Arc<Service>;
pub(crate) struct Service {
    pool: PgPool,
    cipher: PasswordCipher,
    keys: keys::Keys,
    list_enabled: bool,
    msa: msa::Verifier,
    limits: login::Limits,
    receipts: receipts::Registry,
}

pub(crate) async fn require_loopback(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    request: Request,
    next: axum::middleware::Next,
) -> HttpResponse {
    if !peer.ip().to_canonical().is_loopback() {
        return (
            StatusCode::FORBIDDEN,
            Json(Response::<()>::error("账号服务需要HTTPS")),
        )
            .into_response();
    }
    next.run(request).await
}

pub(crate) fn router(accounts: Accounts) -> Router {
    Router::new()
        .route("/player/login", post(login::login))
        .route("/player/register", post(msa::register))
        .route("/player/bind-ms", post(msa::bind))
        .route("/player/reset-pwd/msa", post(msa::reset))
        .route("/player/profile", put(profiles::change))
        .route(
            "/player/skin",
            post(profiles::skin).delete(profiles::clear_skin),
        )
        .route("/player/{uid}/name", get(profiles::name))
        .route("/player/{uid}/skin", get(profiles::get_skin))
        .route("/player/{uid}/info", get(profiles::info))
        .route("/player/infos", get(profiles::infos))
        .route("/player/unique-skin-list", get(profiles::unique_skins))
        .route("/player/by-qq/{qq}", get(profiles::by_qq))
        .route("/player/msid-match", post(profiles::msid_match))
        .route("/player/dm-ticket", post(ticket))
        .route("/receipt/{id}", get(mail::receipt))
        .route("/receipt/{id}/events", get(receipts::events))
        .route(
            "/session/minecraft/profile/{uuid}",
            get(profiles::game_profile),
        )
        .route("/mc-profile/{uuid}/clothes", get(profiles::clothes))
        .route(
            "/minecraft/profile/lookup/bulk/byname",
            post(profiles::bulk),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(accounts)
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
enum Error {
    Invalid(&'static str),
    Unauthorized,
    Missing(&'static str),
    Limited,
    Unavailable,
}

impl IntoResponse for Error {
    fn into_response(self) -> HttpResponse {
        let (status, msg) = match self {
            Self::Invalid(msg) => (StatusCode::BAD_REQUEST, msg),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "登录凭据无效"),
            Self::Missing(msg) => (StatusCode::NOT_FOUND, msg),
            Self::Limited => (StatusCode::TOO_MANY_REQUESTS, "请求过于频繁，请稍后再试"),
            Self::Unavailable => (StatusCode::SERVICE_UNAVAILABLE, "账号服务暂不可用"),
        };
        (status, Json(Response::<()>::error(msg))).into_response()
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        if let Some(db) = error
            .as_database_error()
            .filter(|e| e.is_unique_violation())
        {
            match db.constraint() {
                Some("account_name_key") => return Self::Invalid("昵称被占用"),
                Some("account_qq_key") => return Self::Invalid("QQ被占用"),
                Some("account_msid_key") => return Self::Invalid("此微软账号已被使用"),
                _ => {}
            }
        }
        tracing::error!(code = ?error.as_database_error().and_then(|e| e.code()), "account query failed");
        Self::Unavailable
    }
}

fn ok<T: Serialize>(data: T) -> Json<Response<T>> {
    Json(Response::ok(data))
}

struct Body<T>(T);
impl<T: DeserializeOwned> FromRequest<Accounts> for Body<T> {
    type Rejection = HttpResponse;

    async fn from_request(
        request: Request,
        state: &Accounts,
    ) -> std::result::Result<Self, Self::Rejection> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(value)| Self(value))
            .map_err(|error: JsonRejection| {
                (error.status(), Json(Response::<()>::error("请求格式错误"))).into_response()
            })
    }
}

struct Player {
    id: Uuid,
    name: String,
}

impl FromRequestParts<Accounts> for Player {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, service: &Accounts) -> Result<Self> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(Error::Unauthorized)?;
        let (id, oid) = service
            .keys
            .verify(token, unix_seconds())
            .ok_or(Error::Unauthorized)?;
        let name =
            sqlx::query_scalar("SELECT name FROM public.account WHERE id = $1 AND legacy_oid = $2")
                .bind(id)
                .bind(oid)
                .fetch_optional(&service.pool)
                .await?
                .ok_or(Error::Unauthorized)?;
        Ok(Self { id, name })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    aud: String,
    room: Option<Uuid>,
}

async fn ticket(
    State(service): State<Accounts>,
    player: Player,
    Body(req): Body<Ticket>,
) -> Result<Json<Response<String>>> {
    let token = service
        .keys
        .ticket(player.id, &player.name, &req.aud, req.room)
        .ok_or(Error::Invalid("票据参数不正确"))?;
    Ok(ok(token))
}

fn valid_oid(id: &str) -> bool {
    id.len() == 24
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
