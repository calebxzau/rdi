use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Browse {
    #[serde(default)]
    query: String,
    #[serde(default)]
    scope: Scope,
    before: Option<Uuid>,
    limit: Option<i64>,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    #[default]
    Listed,
    Mine,
    Uploadable,
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Summary {
    modpack_id: Uuid,
    name: String,
    summary: String,
    icon_url: Option<String>,
    source_url: Option<String>,
    categories: Vec<String>,
    owner_id: Uuid,
    open_contributions: bool,
    status: String,
    can_manage: bool,
    can_contribute: bool,
    version_id: Option<Uuid>,
    version_name: Option<String>,
    rev_id: Option<i32>,
    published_at: Option<i64>,
}

pub(super) async fn list(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    Query(q): Query<Browse>,
) -> ApiResult {
    let n = q.limit.unwrap_or(30).clamp(1, 100);
    let scope = match q.scope {
        Scope::Listed => "listed",
        Scope::Mine => "mine",
        Scope::Uploadable => "uploadable",
    };
    let mut rows:Vec<Summary>=sqlx::query_as(
        "WITH candidates AS (
           SELECT p.id AS modpack_id,p.name,p.summary,p.icon_url,p.source_url,p.owner_id,p.status,p.open_contributions,
              (p.owner_id=$1 OR $6) AS can_manage,
              (p.owner_id=$1 OR m.account_id IS NOT NULL) AS mine,
              (coalesce(a.has_msid,false) AND (p.open_contributions OR p.owner_id=$1 OR m.account_id IS NOT NULL)) AS can_contribute
           FROM modpack p LEFT JOIN modpack_maintainer m ON m.modpack_id=p.id AND m.account_id=$1
           LEFT JOIN modpack_upload_eligibility a ON a.id=$1
           WHERE p.owner_id IS NOT NULL AND ($2::uuid IS NULL OR p.id<$2)
           AND (strpos(lower(p.name),lower(btrim($3)))>0 OR strpos(lower(p.summary),lower(btrim($3)))>0))
         SELECT p.*,ARRAY(SELECT category FROM modpack_category WHERE modpack_id=p.modpack_id ORDER BY category) categories,v.version_id,v.version_name,v.rev_id,v.published_at FROM candidates p
         LEFT JOIN LATERAL (
           SELECT v.id version_id,v.name version_name,r.id rev_id,(extract(epoch from v.published_at)*1000)::bigint published_at
           FROM modpack_version v JOIN modpack_rev r ON v.id=r.version_id
           WHERE v.modpack_id=p.modpack_id AND r.status='ready'
           ORDER BY v.published_at DESC,v.id DESC,r.id DESC LIMIT 1
         ) v ON TRUE WHERE CASE $4 WHEN 'mine' THEN p.mine
           WHEN 'uploadable' THEN p.status='listed' AND p.can_contribute ELSE p.status='listed' END
         ORDER BY p.modpack_id DESC LIMIT $5")
        .bind(player.id).bind(q.before).bind(q.query).bind(scope).bind(n+1).bind(s.repo.is_admin(player.id)).fetch_all(&s.pool).await?;
    let more = rows.len() > n as usize;
    rows.truncate(n as usize);
    let next = if more {
        rows.last().map(|r| r.modpack_id)
    } else {
        None
    };
    ok(serde_json::json!({"items":rows,"next":next}))
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    version_id: Uuid,
    name: String,
    uploader_id: Uuid,
    rev_id: i32,
    rev_uploader_id: Uuid,
    uploader_name: String,
    rev_uploader_name: String,
    loader_version: String,
    note: String,
    can_revise: bool,
    published_at: i64,
    size: i64,
}
pub(super) async fn versions(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(pack): SafePath<Uuid>,
) -> ApiResult {
    let versions:Vec<Version>=sqlx::query_as(
        "SELECT v.id version_id,v.name,v.uploader_id,r.id rev_id,r.uploader_id rev_uploader_id,
           u.name AS uploader_name,ru.name AS rev_uploader_name,
           r.loader_version,r.note,(extract(epoch from v.published_at)*1000)::bigint published_at,
           c.total_size+f.total_raw_size AS size,coalesce(a.has_msid,false) AND (p.owner_id=$2 OR m.account_id IS NOT NULL
           OR (p.open_contributions AND v.uploader_id=$2)) AS can_revise
         FROM modpack p JOIN modpack_version v ON p.id=v.modpack_id JOIN modpack_rev r ON r.version_id=v.id
         JOIN account u ON u.id=v.uploader_id JOIN account ru ON ru.id=r.uploader_id
         JOIN modpack_content_snapshot c ON r.content_snapshot_id=c.id
         JOIN modpack_file_manifest f ON r.file_manifest_id=f.id
         LEFT JOIN modpack_maintainer m ON m.modpack_id=p.id AND m.account_id=$2
         LEFT JOIN modpack_upload_eligibility a ON a.id=$2
         WHERE p.id=$1 AND p.owner_id IS NOT NULL AND r.status='ready'
         ORDER BY v.published_at DESC,v.id DESC,r.id DESC")
        .bind(pack).bind(player.id).fetch_all(&s.pool).await?;
    ok(versions)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Selection {
    pub version_id: Option<Uuid>,
    pub rev_id: Option<i32>,
    pub host_id: Option<Uuid>,
}
impl Selection {
    pub(super) async fn resolve(
        &self,
        s: &Service,
        actor: Uuid,
        pack: Uuid,
    ) -> Result<db::Installation, ApiError> {
        if let Some(host) = self.host_id {
            let pinned = s.repo.host_installation(host, actor).await?;
            if pinned.modpack_id != pack
                || self.version_id.is_some_and(|id| id != pinned.version_id)
                || self.rev_id.is_some_and(|n| n != pinned.rev_id)
            {
                return Err(invalid("房间修订不匹配"));
            }
            Ok(pinned)
        } else {
            Ok(s.repo.resolve(pack, self.version_id, self.rev_id).await?)
        }
    }
}

pub(super) async fn manifest(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(pack): SafePath<Uuid>,
    Query(q): Query<Selection>,
) -> ApiResult {
    let resolved = q.resolve(&s, player.id, pack).await?;
    let (items, files) = s.repo.content(&resolved).await?;
    let name: String =
        sqlx::query_scalar("SELECT name FROM modpack WHERE id=$1 AND owner_id IS NOT NULL")
            .bind(pack)
            .fetch_one(&s.pool)
            .await?;
    let revision = wire::Revision {
        modpack_id: pack,
        version_id: resolved.version_id,
        rev_id: resolved.rev_id,
    };
    let content = wire::Content {
        mc_version: "1.21.1".into(),
        loader: "neoforge".into(),
        loader_version: resolved.loader_version,
        items: serde_json::from_value(serde_json::to_value(items).map_err(db::Error::from)?)
            .map_err(db::Error::from)?,
        files: serde_json::from_value(serde_json::to_value(files).map_err(db::Error::from)?)
            .map_err(db::Error::from)?,
    };
    ok(wire::InstallManifest {
        revision,
        name,
        version_name: resolved.version_name,
        content,
    })
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Change {
    Info {
        metadata: wire::PackInfo,
    },
    Visibility {
        value: wire::Visibility,
    },
    Contributions {
        open: bool,
    },
    Maintainer {
        account_id: Uuid,
        enabled: bool,
    },
    Yank {
        version_id: Uuid,
        rev_id: Option<i32>,
    },
    Block {
        version_id: Uuid,
        rev_id: i32,
    },
    Purge {
        version_id: Uuid,
        rev_id: i32,
    },
}
pub(super) async fn manage(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(pack): SafePath<Uuid>,
    SafeJson(change): SafeJson<Change>,
) -> ApiResult {
    let actor = player.id;
    let r = |version_id, rev_id| db::Revision {
        modpack_id: pack,
        version_id,
        rev_id,
    };
    match change {
        Change::Info { metadata } => s.repo.set_info(actor, pack, &metadata).await?,
        Change::Visibility { value } => {
            s.repo
                .set_visibility(actor, pack, visibility(value))
                .await?
        }
        Change::Contributions { open } => s.repo.set_contributions(actor, pack, open).await?,
        Change::Maintainer {
            account_id,
            enabled,
        } => {
            s.repo
                .set_maintainer(actor, pack, account_id, enabled)
                .await?
        }
        Change::Yank { version_id, rev_id } => {
            return ok(s.repo.yank(actor, pack, version_id, rev_id).await?);
        }
        Change::Block { version_id, rev_id } => s.repo.block(actor, r(version_id, rev_id)).await?,
        Change::Purge { version_id, rev_id } => s.repo.purge(actor, r(version_id, rev_id)).await?,
    }
    ok(true)
}
