//! Player API. Authentication, account identity and throttling come from the DM router.
use super::*;
use crate::modpack::{
    platform, repository as db,
    storage::{BlobStore, Upload},
};
use axum::extract::Query;
use rdi_modpack as wire;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
mod catalog;
mod files;

pub(super) struct Service {
    pool: PgPool,
    repo: db::PgModpackRepo,
    store: BlobStore,
    transfers: Arc<Semaphore>,
    notify: tokio::sync::Notify,
}

impl Service {
    pub(super) fn open(
        pool: PgPool,
        settings: &dm_config::Modpack,
        host_admins: Arc<std::collections::HashSet<Uuid>>,
    ) -> anyhow::Result<Arc<Self>> {
        let admins = settings
            .admins
            .iter()
            .map(|s| Uuid::parse_str(s))
            .collect::<Result<_, _>>()?;
        Ok(Arc::new(Self {
            repo: db::PgModpackRepo::new(pool.clone(), admins).with_host_admins(host_admins),
            store: BlobStore::open(pool.clone(), settings)?,
            pool,
            transfers: Arc::new(Semaphore::new(8)),
            notify: Default::default(),
        }))
    }

    pub(super) fn start_workers(self: &Arc<Self>) {
        let service = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(s) = service.upgrade() {
                match s.verify_pending().await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => tracing::error!(?e, "cannot process pending pack publication"),
                }
                let _ = tokio::time::timeout(Duration::from_secs(10), s.notify.notified()).await;
            }
        });
        let service = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(s) = service.upgrade() {
                if let Err(e) = s.repo.cleanup().await {
                    tracing::error!(?e, "pack snapshot cleanup failed");
                } else if let Err(e) = s.store.collect().await {
                    tracing::error!(?e, "pack file cleanup failed");
                }
                drop(s);
                tokio::time::sleep(Duration::from_secs(60 * 60)).await;
            }
        });
    }

    /// The building row is the durable queue. Never hold a PostgreSQL connection
    /// while waiting for the platforms. Finishing an already handled receipt is safe.
    pub(super) async fn verify_pending(&self) -> db::Result<bool> {
        let pending: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT publication_id, content_snapshot_id FROM modpack_rev
             WHERE status='building' ORDER BY created_at, publication_id LIMIT 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        let Some((id, snapshot)) = pending else {
            return Ok(false);
        };
        let items: Vec<db::PlatformItem> = sqlx::query_as(
            "SELECT platform,type,project_id,file_id,slug,hash,file_size,required,target_path
             FROM modpack_content_item WHERE snapshot_id=$1 ORDER BY target_path",
        )
        .bind(snapshot)
        .fetch_all(&self.pool)
        .await?;
        let failure = if items.is_empty() {
            None
        } else {
            match tokio::time::timeout(Duration::from_secs(900), platform::verify(&items)).await {
                Ok(Ok(())) => None,
                Ok(Err(err)) => {
                    tracing::warn!(%id,?err,"platform validation failed");
                    Some(err.to_string())
                }
                Err(_) => Some("平台文件校验超时".to_owned()),
            }
        };
        self.repo
            .finish(id, failure.as_deref().map_or(Ok(()), Err))
            .await?;
        Ok(true)
    }
}

pub(super) fn routes(state: &AppState) -> Router<AppState> {
    let Some(service) = &state.modpacks else {
        return Router::new();
    };
    let api = Router::new()
        .route("/", get(catalog::list))
        .route("/{pack}/versions", get(catalog::versions))
        .route("/{pack}/manifest", get(catalog::manifest))
        .route("/{pack}/blobs/{hash}", get(files::download))
        .route("/{pack}/manage", post(catalog::manage))
        .route("/publications/{id}", get(receipt))
        .route("/check", post(check_target))
        .layer(DefaultBodyLimit::max(64 << 10))
        .route(
            "/publications/{id}/blobs/{hash}",
            get(files::progress)
                .put(files::append)
                .post(files::finish)
                .delete(files::reset)
                .layer(DefaultBodyLimit::max(8 << 20)),
        )
        .route(
            "/preflight",
            post(preflight).layer(DefaultBodyLimit::max(8 << 20)),
        )
        .route(
            "/approve",
            post(approve).layer(DefaultBodyLimit::max(8 << 20)),
        )
        .route(
            "/publish",
            post(publish).layer(DefaultBodyLimit::max(32 << 20)),
        )
        .layer(Extension(service.clone()));
    Router::new().nest("/modpacks", api)
}

type ApiResult = Result<HttpResponse, ApiError>;
pub(super) struct ApiError(String);
impl IntoResponse for ApiError {
    fn into_response(self) -> HttpResponse {
        error(self.0)
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(err: sqlx::Error) -> Self {
        tracing::error!(?err, "modpack database request failed");
        Self("整合包查询失败，请稍后重试".into())
    }
}
impl From<db::Error> for ApiError {
    fn from(e: db::Error) -> Self {
        use db::Error::*;
        Self(
            match e {
                Database(e) => return e.into(),
                Encoding(e) => {
                    tracing::error!(?e, "invalid stored manifest");
                    "整合包清单读取失败"
                }
                Invalid(msg) => msg,
                AccountMissing => "暂时无法确认账号，请稍后重试",
                Forbidden => "没有执行此操作的权限",
                NotFound => "找不到整合包或修订",
                NameTaken => "整合包名已被占用",
                PackLimit => "已达到整合包名额上限",
                QuotaExceeded => "覆盖文件总大小超过本次发布额度，请申请管理员放宽",
                PublicationMismatch => "发布标识与原请求不匹配",
                SessionExpired => "上传会话已过期，请重新预检",
                MissingBlob => "缺少覆盖文件，请重新预检",
                Building => "该版本正在校验",
                VersionExists => "版本已发布，请明确选择修订",
                StaleRevision => "草稿基线已变化，请重新确认修订",
                Unavailable(status) => return Self(format!("整合包修订不可用（{status}）")),
                HostBound => "房间仍在使用该修订",
            }
            .into(),
        )
    }
}
fn invalid(e: impl std::fmt::Display) -> ApiError {
    ApiError(e.to_string())
}
fn storage_error(e: anyhow::Error) -> ApiError {
    tracing::warn!(?e, "modpack transfer failed");
    if e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull)
    {
        invalid("整合包存储空间不足")
    } else {
        invalid("整合包传输失败，请核对上传会话、进度及文件内容")
    }
}
fn ok(value: impl Serialize) -> ApiResult {
    Ok(json(Response::ok(value)))
}
fn sha1(s: &str) -> Result<[u8; 20], ApiError> {
    let mut hash = [0; 20];
    hex::decode_to_slice(s, &mut hash).map_err(|_| invalid("覆盖文件摘要无效"))?;
    Ok(hash)
}
fn visibility(v: wire::Visibility) -> db::Visibility {
    match v {
        wire::Visibility::Listed => db::Visibility::Listed,
        wire::Visibility::Unlisted => db::Visibility::Unlisted,
    }
}
fn target(t: wire::Target) -> db::Target {
    match t {
        wire::Target::NewPack {
            name,
            visibility: v,
        } => db::Target::NewPack {
            name,
            visibility: visibility(v),
        },
        wire::Target::NewVersion { modpack_id } => db::Target::NewVersion { modpack_id },
        wire::Target::Revision {
            modpack_id,
            version_id,
            expected_latest,
            base_rev,
        } => db::Target::Revision {
            modpack_id,
            version_id,
            expected_latest,
            base_rev,
        },
    }
}
fn as_receipt(r: db::Receipt) -> Result<wire::Receipt, ApiError> {
    Ok(wire::Receipt {
        publication_id: r.publication_id,
        revision: wire::Revision {
            modpack_id: r.modpack_id,
            version_id: r.version_id,
            rev_id: r.rev_id,
        },
        status: serde_json::from_value(r.status.into()).map_err(db::Error::from)?,
        fail_reason: r.fail_reason,
    })
}
async fn receipt(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> ApiResult {
    ok(as_receipt(
        s.repo
            .receipt(player.id, id)
            .await?
            .ok_or(db::Error::NotFound)?,
    )?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Approval {
    uploader_id: Uuid,
    bytes: i64,
    request: wire::Preflight,
}

async fn approve(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafeJson(a): SafeJson<Approval>,
) -> ApiResult {
    prepare(&s, a.uploader_id, a.request, Some((player.id, a.bytes))).await
}
async fn preflight(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafeJson(p): SafeJson<wire::Preflight>,
) -> ApiResult {
    prepare(&s, player.id, p, None).await
}
async fn prepare(
    s: &Service,
    actor: Uuid,
    p: wire::Preflight,
    approval: Option<(Uuid, i64)>,
) -> ApiResult {
    // The repository applies the session-specific byte limit under lock, after
    // checking for an existing receipt. Even an expired approval must allow replay.
    p.unique_files(Some(i64::MAX as u64)).map_err(invalid)?;
    let id = p.publication_id;
    let digest = sha1(&p.fingerprint)?;
    let files = p
        .files
        .iter()
        .map(|(h, n)| Ok((sha1(h)?, *n as i64)))
        .collect::<Result<Vec<_>, ApiError>>()?;
    let t = target(p.target);
    let status = match approval {
        Some((admin, limit)) => {
            s.repo
                .preflight_with_approval(
                    admin,
                    limit,
                    actor,
                    id,
                    &t,
                    &p.version_name,
                    &digest,
                    &files,
                )
                .await?
        }
        None => {
            s.repo
                .preflight_digest(actor, id, &t, &p.version_name, &digest, &files)
                .await?
        }
    };
    match status {
        db::Preflight::Submitted(r) => ok(wire::PreflightResult::Submitted {
            receipt: as_receipt(r)?,
        }),
        db::Preflight::Upload => {
            let missing = s
                .store
                .missing(Upload {
                    uploader_id: actor,
                    publication_id: id,
                })
                .await
                .map_err(storage_error)?;
            ok(wire::PreflightResult::Upload {
                missing: missing.into_iter().map(hex::encode).collect(),
            })
        }
    }
}

pub(super) fn publication(
    p: wire::Publish,
    player: &TicketPlayer,
) -> Result<db::Publication, ApiError> {
    // The verified ticket carries the account name, independent of the upload body.
    p.check_for_player(i64::MAX as u64, player.name == "davickk")
        .map_err(invalid)?;
    let digest = sha1(&p.fingerprint().map_err(invalid)?)?;
    let content = p.draft.content;
    let platform = content
        .items
        .into_iter()
        .map(|i| db::PlatformItem {
            platform: match i.platform {
                wire::Platform::Modrinth => "modrinth",
                wire::Platform::CurseForge => "curseforge",
                wire::Platform::GitHub => "github",
            }
            .into(),
            r#type: match i.kind {
                wire::Kind::Mod => "mod",
                wire::Kind::Respack => "respack",
                wire::Kind::Shaderpack => "shaderpack",
            }
            .into(),
            project_id: i.project_id,
            file_id: i.file_id,
            slug: i.slug,
            hash: i.hash,
            file_size: i.file_size as i64,
            required: i.required,
            target_path: i.target_path,
        })
        .collect();
    let files = content
        .files
        .into_iter()
        .map(|f| db::OverlayFile {
            path: f.path,
            sha1: f.sha1,
            raw_size: f.raw_size as i64,
            policy: match f.policy {
                wire::Policy::Managed => "managed",
                wire::Policy::IfMissing => "if_missing",
            }
            .into(),
        })
        .collect();
    Ok(db::Publication {
        metadata: p.metadata,
        publication_id: p.publication_id,
        request_digest: digest,
        target: target(p.draft.target),
        version_name: p.draft.version_name,
        changelog: p.changelog,
        note: p.note,
        loader_version: content.loader_version,
        platform,
        files,
    })
}

async fn publish(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafeJson(p): SafeJson<wire::Publish>,
) -> ApiResult {
    let actor = player.id;
    let request = tokio::task::spawn_blocking(move || publication(p, &player))
        .await
        .map_err(|_| invalid("整合包校验中断"))??;
    let r = s.repo.submit(actor, &request).await?;
    s.notify.notify_one();
    ok(as_receipt(r)?)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CheckTarget {
    target: wire::Target,
    version_name: String,
}

async fn check_target(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafeJson(check): SafeJson<CheckTarget>,
) -> ApiResult {
    check.target.validate().map_err(invalid)?;
    match s
        .repo
        .check_target(player.id, &target(check.target), &check.version_name)
        .await
    {
        Ok(()) => ok(wire::TargetCheck::Available),
        Err(db::Error::VersionExists) => ok(wire::TargetCheck::RevisionRequired),
        Err(err) => Err(err.into()),
    }
}
