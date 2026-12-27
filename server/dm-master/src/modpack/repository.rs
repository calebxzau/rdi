use serde::Serialize;
use sha1::{Digest, Sha1};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

const DEFAULT_LIMIT: i64 = 1024 * 1024 * 1024;
const MAX_FILES: usize = 50_000;

#[derive(Debug)]
pub enum Error {
    Database(sqlx::Error),
    Encoding(serde_json::Error),
    Invalid(&'static str),
    AccountMissing,
    Forbidden,
    NotFound,
    NameTaken,
    QuotaExceeded,
    PackLimit,
    PublicationMismatch,
    SessionExpired,
    MissingBlob,
    Building,
    VersionExists,
    StaleRevision,
    Unavailable(String),
    HostBound,
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Encoding(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Listed,
    Unlisted,
}

impl Visibility {
    fn as_str(self) -> &'static str {
        match self {
            Self::Listed => "listed",
            Self::Unlisted => "unlisted",
        }
    }
}

#[derive(Clone, Serialize)]
pub enum Target {
    NewPack {
        name: String,
        visibility: Visibility,
    },
    NewVersion {
        modpack_id: Uuid,
    },
    Revision {
        modpack_id: Uuid,
        version_id: Uuid,
        // The latest available revision at draft creation. A rollback can copy an older base.
        expected_latest: Option<i32>,
        base_rev: Option<i32>,
    },
}

#[derive(Clone, Serialize, sqlx::FromRow, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlatformItem {
    pub platform: String,
    pub r#type: String,
    pub project_id: String,
    pub file_id: String,
    pub slug: String,
    pub hash: String,
    pub file_size: i64,
    pub required: bool,
    pub target_path: String,
}

#[derive(Clone, Serialize, sqlx::FromRow, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct OverlayFile {
    pub path: String,
    pub sha1: String,
    pub raw_size: i64,
    pub policy: String,
}

#[derive(Clone, Serialize)]
pub struct Publication {
    pub metadata: Option<rdi_modpack::PackInfo>,
    pub publication_id: Uuid,
    pub request_digest: [u8; 20],
    pub target: Target,
    pub version_name: String,
    pub changelog: String,
    pub loader_version: String,
    pub note: String,
    pub platform: Vec<PlatformItem>,
    pub files: Vec<OverlayFile>,
}

#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct Receipt {
    pub publication_id: Uuid,
    pub modpack_id: Uuid,
    pub version_id: Uuid,
    pub rev_id: i32,
    pub uploader_id: Uuid,
    pub status: String,
    pub fail_reason: Option<String>,
}

#[derive(Debug)]
pub enum Preflight {
    Upload,
    Submitted(Receipt),
}

#[derive(Debug, sqlx::FromRow)]
pub struct Installation {
    pub modpack_id: Uuid,
    pub version_id: Uuid,
    pub version_name: String,
    pub version_uploader_id: Uuid,
    pub rev_id: i32,
    pub rev_uploader_id: Uuid,
    pub loader_version: String,
    pub content_snapshot_id: Uuid,
    pub file_manifest_id: Uuid,
}

#[derive(Clone, Copy)]
pub struct Revision {
    pub modpack_id: Uuid,
    pub version_id: Uuid,
    pub rev_id: i32,
}

#[derive(Clone)]
pub struct PgModpackRepo {
    pool: PgPool,
    admins: HashSet<Uuid>,
    host_admins: std::sync::Arc<HashSet<Uuid>>,
}

struct Manifest<'a> {
    files: Vec<&'a OverlayFile>,
    platform: Vec<&'a PlatformItem>,
    upload: Upload,
    sha1: Vec<u8>,
}

fn validate_path(
    path: &str,
    paths: &mut HashSet<String>,
    dirs: &mut HashSet<String>,
) -> Result<()> {
    let path = path.to_lowercase();
    let mut prefix = String::new();
    for part in path.split('/') {
        if part.trim().is_empty() || matches!(part, "." | "..") || part.contains(['\\', ':', '\0'])
        {
            return Err(Error::Invalid("invalid installation path"));
        }
        if !prefix.is_empty() {
            if paths.contains(&prefix) {
                return Err(Error::Invalid("file conflicts with directory"));
            }
            dirs.insert(prefix.clone());
            prefix.push('/');
        } else if matches!(
            part,
            "logs" | "crash-reports" | ".rdi" | "options.txt" | "servers.dat"
        ) {
            return Err(Error::Invalid("reserved installation path"));
        }
        prefix.push_str(part);
    }
    if dirs.contains(&path) || !paths.insert(path) {
        return Err(Error::Invalid("duplicate or conflicting path"));
    }
    Ok(())
}

impl<'a> Manifest<'a> {
    fn new(request: &'a Publication) -> Result<Self> {
        if request.publication_id.get_version_num() != 7
            || request.version_name.trim().is_empty()
            || request.loader_version.trim().is_empty()
            || request.files.len() > MAX_FILES
        {
            return Err(Error::Invalid("invalid publication"));
        }

        let mut files: Vec<_> = request.files.iter().collect();
        files.sort_by_key(|file| &file.path);
        let mut platform: Vec<_> = request.platform.iter().collect();
        platform.sort_by_key(|item| &item.target_path);
        let mut paths = HashSet::new();
        let mut dirs = HashSet::new();
        let mut declarations = Vec::with_capacity(files.len());
        for item in &platform {
            validate_path(&item.target_path, &mut paths, &mut dirs)?;
        }
        for file in &files {
            validate_path(&file.path, &mut paths, &mut dirs)?;
            if file.raw_size < 0 || !matches!(file.policy.as_str(), "managed" | "if_missing") {
                return Err(Error::Invalid("invalid overlay"));
            }
            let sha1 = hex::decode(&file.sha1).map_err(|_| Error::Invalid("invalid SHA-1"))?;
            if sha1.len() != 20 || hex::encode(&sha1) != file.sha1 {
                return Err(Error::Invalid("invalid SHA-1"));
            }
            declarations.push((
                sha1.try_into()
                    .map_err(|_| Error::Invalid("invalid SHA-1"))?,
                file.raw_size,
            ));
        }
        let upload = Upload::new(&declarations)?;
        let sha1 = Sha1::digest(serde_json::to_vec(&files)?).to_vec();
        Ok(Self {
            files,
            platform,
            upload,
            sha1,
        })
    }
}

struct Upload {
    files: Vec<([u8; 20], i64)>,
    blobs: BTreeMap<Vec<u8>, i64>,
    total: i64,
}

impl Upload {
    fn new(files: &[([u8; 20], i64)]) -> Result<Self> {
        if files.len() > MAX_FILES {
            return Err(Error::Invalid("too many files"));
        }
        let mut blobs = BTreeMap::new();
        let mut total = 0i64;
        for (sha1, size) in files {
            if *size < 0
                || blobs
                    .insert(sha1.to_vec(), *size)
                    .is_some_and(|old| old != *size)
            {
                return Err(Error::Invalid("invalid blob size"));
            }
            total = total.checked_add(*size).ok_or(Error::QuotaExceeded)?;
        }
        let mut files = files.to_vec();
        files.sort_unstable();
        Ok(Self {
            files,
            blobs,
            total,
        })
    }

    async fn request_hash(
        &self,
        db: &mut PgConnection,
        target: &Target,
        version_name: &str,
        digest: &[u8; 20],
    ) -> Result<Vec<u8>> {
        sha256(db, &(target, version_name, digest, &self.files)).await
    }
}

async fn sha256(db: &mut PgConnection, payload: &impl Serialize) -> Result<Vec<u8>> {
    Ok(sqlx::query_scalar("SELECT sha256($1::bytea)")
        .bind(serde_json::to_vec(payload)?)
        .fetch_one(db)
        .await?)
}

#[derive(sqlx::FromRow)]
struct Session {
    uploader_id: Uuid,
    request_sha256: Vec<u8>,
    expired: bool,
    approved_bytes: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Version {
    id: Uuid,
    uploader_id: Option<Uuid>,
    building: bool,
    latest: Option<i32>,
}

struct CheckedTarget {
    version: Option<Version>,
    base: Option<Installation>,
}

const RECEIPT: &str = "SELECT r.publication_id, v.modpack_id, r.version_id, r.id AS rev_id,
        r.uploader_id, r.status, r.fail_reason
    FROM modpack_rev r JOIN modpack_version v ON v.id = r.version_id
    WHERE r.publication_id = $1";

const INSTALLATION: &str = "SELECT v.modpack_id, v.id AS version_id, v.name AS version_name,
        v.uploader_id AS version_uploader_id, r.id AS rev_id, r.uploader_id AS rev_uploader_id,
        r.loader_version, r.content_snapshot_id, r.file_manifest_id
    FROM modpack_version v JOIN modpack_rev r ON r.version_id = v.id";

async fn write_transaction(pool: &PgPool) -> Result<Transaction<'_, Postgres>> {
    let mut tx = pool.begin().await?;
    // The CAS backup barrier spans database writes and filesystem changes.
    sqlx::query("SELECT pg_advisory_xact_lock_shared(192673, 1)")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn lock_session(db: &mut PgConnection, id: Uuid) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(192674, hashtext($1::uuid::text))")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

async fn session(db: &mut PgConnection, id: Uuid) -> Result<Option<Session>> {
    Ok(sqlx::query_as(
        "SELECT uploader_id, request_sha256, approved_bytes,
            last_activity_at <= clock_timestamp() - interval '24 hours' AS expired
        FROM modpack_upload_session WHERE publication_id = $1 AND submitted_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

async fn receipt(db: &mut PgConnection, id: Uuid) -> Result<Option<Receipt>> {
    Ok(sqlx::query_as(RECEIPT).bind(id).fetch_optional(db).await?)
}

async fn replay(
    db: &mut PgConnection,
    id: Uuid,
    actor: Uuid,
    hash: &[u8],
) -> Result<Option<Receipt>> {
    if let Some(record) = receipt(db, id).await? {
        let matches: bool = sqlx::query_scalar(
            "SELECT request_sha256 = $2 FROM modpack_rev WHERE publication_id = $1",
        )
        .bind(id)
        .bind(hash)
        .fetch_one(db)
        .await?;
        if record.uploader_id != actor || !matches {
            return Err(Error::PublicationMismatch);
        }
        return Ok(Some(record));
    }
    Ok(None)
}

async fn lock_pack(db: &mut PgConnection, id: Uuid) -> Result<Uuid> {
    sqlx::query_scalar(
        "SELECT owner_id FROM modpack WHERE id = $1 AND owner_id IS NOT NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

async fn check_account(db: &mut PgConnection, actor: Uuid) -> Result<()> {
    let eligible: Option<bool> =
        sqlx::query_scalar("SELECT has_msid FROM modpack_upload_eligibility WHERE id = $1")
            .bind(actor)
            .fetch_optional(db)
            .await?;
    match eligible {
        Some(true) => Ok(()),
        Some(false) => Err(Error::Forbidden),
        None => Err(Error::AccountMissing),
    }
}

async fn quota_available(db: &mut PgConnection, actor: Uuid) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT count(*) < 10 FROM modpack WHERE owner_id = $1")
            .bind(actor)
            .fetch_one(db)
            .await?,
    )
}

async fn get_version(db: &mut PgConnection, pack: Uuid, name: &str) -> Result<Option<Version>> {
    Ok(sqlx::query_as("SELECT v.id, v.uploader_id,
            EXISTS (SELECT FROM modpack_rev WHERE version_id = v.id AND status = 'building') AS building,
            (SELECT max(id) FROM modpack_rev WHERE version_id = v.id AND status = 'ready') AS latest
        FROM modpack_version v WHERE v.modpack_id = $1 AND lower(btrim(name)) = lower(btrim($2))
        FOR UPDATE")
        .bind(pack).bind(name).fetch_optional(db).await?)
}

async fn installation(
    db: &mut PgConnection,
    pack: Uuid,
    version: Option<Uuid>,
    rev: Option<i32>,
) -> Result<Installation> {
    let target: Option<Installation> = sqlx::query_as(&format!(
        "{INSTALLATION}
        WHERE v.modpack_id = $1 AND ($2::uuid IS NULL OR v.id = $2)
          AND ($3::int IS NULL OR r.id = $3) AND r.status = 'ready'
        ORDER BY v.published_at DESC, v.id DESC, r.id DESC LIMIT 1"
    ))
    .bind(pack)
    .bind(version)
    .bind(rev)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(target) = target {
        return Ok(target);
    }
    let status: Option<String> = sqlx::query_scalar(
        "SELECT r.status FROM modpack_rev r
        JOIN modpack_version v ON v.id = r.version_id
        WHERE v.modpack_id = $1 AND v.id = $2 AND r.id = $3",
    )
    .bind(pack)
    .bind(version)
    .bind(rev)
    .fetch_optional(db)
    .await?;
    Err(Error::Unavailable(
        status.unwrap_or_else(|| "no_ready_revision".into()),
    ))
}

impl PgModpackRepo {
    pub(crate) fn is_admin(&self, actor: Uuid) -> bool {
        self.admins.contains(&actor)
    }

    pub fn new(pool: PgPool, admins: HashSet<Uuid>) -> Self {
        Self {
            pool,
            admins,
            host_admins: Default::default(),
        }
    }

    pub(crate) fn with_host_admins(mut self, admins: std::sync::Arc<HashSet<Uuid>>) -> Self {
        self.host_admins = admins;
        self
    }

    async fn authorize(
        &self,
        db: &mut PgConnection,
        actor: Uuid,
        target: &Target,
        version_name: &str,
    ) -> Result<CheckedTarget> {
        if version_name.trim().is_empty() {
            return Err(Error::Invalid("empty version"));
        }
        let pack = match target {
            Target::NewPack { name, .. } => {
                if name.trim().is_empty() {
                    return Err(Error::Invalid("empty modpack name"));
                }
                check_account(db, actor).await?;
                let occupied: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT FROM modpack
                    WHERE owner_id IS NOT NULL AND lower(btrim(name)) = lower(btrim($1)))",
                )
                .bind(name)
                .fetch_one(&mut *db)
                .await?;
                if occupied {
                    return Err(Error::NameTaken);
                }
                if !self.admins.contains(&actor) && !quota_available(db, actor).await? {
                    return Err(Error::PackLimit);
                }
                return Ok(CheckedTarget {
                    version: None,
                    base: None,
                });
            }
            Target::NewVersion { modpack_id } | Target::Revision { modpack_id, .. } => *modpack_id,
        };
        let owner = lock_pack(db, pack).await?;
        let (open, maintainer): (bool, bool) = sqlx::query_as(
            "SELECT open_contributions,
            EXISTS (SELECT FROM modpack_maintainer WHERE modpack_id = $1 AND account_id = $2)
            FROM modpack WHERE id = $1",
        )
        .bind(pack)
        .bind(actor)
        .fetch_one(&mut *db)
        .await?;
        let privileged = owner == actor || maintainer;
        if !privileged && !open {
            return Err(Error::Forbidden);
        }
        let version = get_version(db, pack, version_name).await?;
        check_account(db, actor).await?;
        if version.as_ref().is_some_and(|v| v.building) {
            return Err(Error::Building);
        }
        let base = match target {
            Target::NewVersion { .. } => {
                if version.as_ref().is_some_and(|v| v.uploader_id.is_some()) {
                    return Err(Error::VersionExists);
                }
                None
            }
            Target::Revision {
                version_id,
                expected_latest,
                base_rev,
                ..
            } => {
                let v = version
                    .as_ref()
                    .filter(|v| v.id == *version_id && v.uploader_id.is_some())
                    .ok_or(Error::NotFound)?;
                if !privileged && v.uploader_id != Some(actor) {
                    return Err(Error::Forbidden);
                }
                if v.latest != *expected_latest {
                    return Err(Error::StaleRevision);
                }
                match base_rev.or(*expected_latest) {
                    Some(rev) => Some(installation(db, pack, Some(v.id), Some(rev)).await?),
                    None => None,
                }
            }
            Target::NewPack { .. } => unreachable!(),
        };
        Ok(CheckedTarget { version, base })
    }

    pub async fn check_target(
        &self,
        actor: Uuid,
        target: &Target,
        version_name: &str,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        self.authorize(&mut tx, actor, target, version_name).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn preflight_digest(
        &self,
        actor: Uuid,
        id: Uuid,
        target: &Target,
        version_name: &str,
        request_digest: &[u8; 20],
        files: &[([u8; 20], i64)],
    ) -> Result<Preflight> {
        self.preflight(actor, id, target, version_name, request_digest, files, None)
            .await
    }

    pub async fn preflight_with_approval(
        &self,
        admin: Uuid,
        bytes: i64,
        actor: Uuid,
        id: Uuid,
        target: &Target,
        version_name: &str,
        request_digest: &[u8; 20],
        files: &[([u8; 20], i64)],
    ) -> Result<Preflight> {
        if !self.admins.contains(&admin) {
            return Err(Error::Forbidden);
        }
        if bytes <= DEFAULT_LIMIT {
            return Err(Error::Invalid("limit must exceed the default"));
        }
        self.preflight(
            actor,
            id,
            target,
            version_name,
            request_digest,
            files,
            Some((admin, bytes)),
        )
        .await
    }

    async fn preflight(
        &self,
        actor: Uuid,
        id: Uuid,
        target: &Target,
        version_name: &str,
        request_digest: &[u8; 20],
        files: &[([u8; 20], i64)],
        approval: Option<(Uuid, i64)>,
    ) -> Result<Preflight> {
        if id.get_version_num() != 7 {
            return Err(Error::Invalid("invalid publication id"));
        }
        let upload = Upload::new(files)?;
        let mut tx = write_transaction(&self.pool).await?;
        lock_session(&mut tx, id).await?;
        let hash = upload
            .request_hash(&mut tx, target, version_name, request_digest)
            .await?;
        if let Some(record) = replay(&mut tx, id, actor, &hash).await? {
            tx.commit().await?;
            return Ok(Preflight::Submitted(record));
        }
        self.authorize(&mut tx, actor, target, version_name).await?;
        if let Some(existing) = session(&mut tx, id).await? {
            existing.verify(actor, &hash, upload.total, approval.map(|(_, bytes)| bytes))?;
            if let Some((admin, bytes)) = approval {
                sqlx::query(
                    "UPDATE modpack_upload_session SET approved_by = $2, approved_bytes = $3,
                    approved_at = clock_timestamp() WHERE publication_id = $1",
                )
                .bind(id)
                .bind(admin)
                .bind(bytes)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            let (admin, bytes) = approval.unzip();
            if upload.total > bytes.unwrap_or(DEFAULT_LIMIT) {
                return Err(Error::QuotaExceeded);
            }
            sqlx::query("INSERT INTO modpack_upload_session (publication_id, uploader_id, request_sha256, approved_by, approved_bytes, approved_at)
                VALUES ($1,$2,$3,$4,$5,CASE WHEN $4::uuid IS NOT NULL THEN clock_timestamp() END)")
                .bind(id).bind(actor).bind(hash).bind(admin).bind(bytes).execute(&mut *tx).await?;
            let (sha1s, sizes): (Vec<_>, Vec<_>) = upload.blobs.into_iter().unzip();
            sqlx::query(
                "INSERT INTO modpack_upload_blob (publication_id, sha1, raw_size)
                SELECT $1, sha1, size FROM unnest($2::bytea[], $3::bigint[]) AS b(sha1, size)",
            )
            .bind(id)
            .bind(sha1s)
            .bind(sizes)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(Preflight::Upload)
    }
}

impl Session {
    fn verify(&self, actor: Uuid, hash: &[u8], total: i64, approval: Option<i64>) -> Result<()> {
        if self.uploader_id != actor || self.request_sha256 != hash {
            return Err(Error::PublicationMismatch);
        }
        if self.expired {
            return Err(Error::SessionExpired);
        }
        if total > approval.or(self.approved_bytes).unwrap_or(DEFAULT_LIMIT) {
            return Err(Error::QuotaExceeded);
        }
        Ok(())
    }
}

impl PgModpackRepo {
    pub async fn receipt(&self, actor: Uuid, publication_id: Uuid) -> Result<Option<Receipt>> {
        let mut db = self.pool.acquire().await?;
        let record = receipt(&mut db, publication_id).await?;
        Ok(record.filter(|record| record.uploader_id == actor))
    }

    pub async fn upload_limit(&self, actor: Uuid, publication_id: Uuid) -> Result<i64> {
        let limit: Option<i64> = sqlx::query_scalar("SELECT coalesce(approved_bytes, $3)
            FROM modpack_upload_session WHERE publication_id = $1 AND uploader_id = $2
            AND submitted_at IS NULL AND last_activity_at > clock_timestamp() - interval '24 hours'")
            .bind(publication_id).bind(actor).bind(DEFAULT_LIMIT).fetch_optional(&self.pool).await?;
        Ok(limit.unwrap_or(DEFAULT_LIMIT))
    }

    pub async fn submit(&self, actor: Uuid, request: &Publication) -> Result<Receipt> {
        let manifest = Manifest::new(request)?;
        let mut tx = write_transaction(&self.pool).await?;
        let id = request.publication_id;
        lock_session(&mut tx, id).await?;
        let hash = manifest
            .upload
            .request_hash(
                &mut tx,
                &request.target,
                &request.version_name,
                &request.request_digest,
            )
            .await?;
        let payload = sha256(
            &mut tx,
            &(
                &request.changelog,
                &request.loader_version,
                &request.note,
                &manifest.platform,
                &manifest.files,
            ),
        )
        .await?;
        if let Some(record) = replay(&mut tx, id, actor, &hash).await? {
            let matches: bool = sqlx::query_scalar(
                "SELECT payload_sha256 = $2 FROM modpack_rev WHERE publication_id = $1",
            )
            .bind(id)
            .bind(payload)
            .fetch_one(&mut *tx)
            .await?;
            if !matches {
                return Err(Error::PublicationMismatch);
            }
            tx.commit().await?;
            return Ok(record);
        }
        let session = session(&mut tx, id).await?.ok_or(Error::SessionExpired)?;
        session.verify(actor, &hash, manifest.upload.total, None)?;
        let checked = self
            .authorize(&mut tx, actor, &request.target, &request.version_name)
            .await?;
        let blobs: Vec<(Vec<u8>, i64)> = sqlx::query_as(
            "SELECT b.sha1, b.raw_size
            FROM modpack_upload_blob u JOIN modpack_blob b ON b.sha1 = u.blob_sha1
            WHERE u.publication_id = $1 AND u.raw_size = b.raw_size AND b.trashed_at IS NULL
            FOR SHARE OF b",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        if blobs.into_iter().collect::<BTreeMap<_, _>>() != manifest.upload.blobs {
            return Err(Error::MissingBlob);
        }
        let version = allocate_version(&mut tx, request, checked.version).await?;
        let snapshot = manifest.snapshot(&mut tx, checked.base.as_ref()).await?;
        let files = manifest
            .file_manifest(&mut tx, checked.base.as_ref())
            .await?;
        let initial_status = match request.target {
            Target::NewPack { visibility, .. } => Some(visibility.as_str()),
            _ => None,
        };
        let parent = checked.base.map(|base| base.rev_id);
        sqlx::query("INSERT INTO modpack_rev
            (version_id, id, publication_id, request_sha256, payload_sha256, uploader_id, initial_status,
             note, loader_version, content_snapshot_id, file_manifest_id, parent_version_id, parent_rev_id)
            SELECT $1, coalesce(max(id), 0) + 1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                CASE WHEN $11::int IS NOT NULL THEN $1 END, $11
            FROM modpack_rev WHERE version_id = $1")
            .bind(version).bind(id).bind(hash).bind(payload).bind(actor).bind(initial_status)
            .bind(&request.note).bind(&request.loader_version).bind(snapshot).bind(files).bind(parent)
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE modpack_upload_session SET submitted_at = clock_timestamp() WHERE publication_id = $1")
            .bind(id).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM modpack_upload_blob WHERE publication_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let record = receipt(&mut tx, id).await?.ok_or(Error::NotFound)?;
        tx.commit().await?;
        Ok(record)
    }
}

async fn apply_info(db: &mut PgConnection, pack: Uuid, info: &rdi_modpack::PackInfo) -> Result<()> {
    info.check().map_err(|_| Error::Invalid("整合包信息有误"))?;
    for (value, icon) in [(&info.icon_url, true), (&info.source_url, false)] {
        let Some(link) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        let url = reqwest::Url::parse(link).map_err(|_| Error::Invalid("链接无效"))?;
        let host = url.host_str().ok_or(Error::Invalid("链接缺少域名"))?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Error::Invalid("链接必须是无凭据的HTTP或HTTPS地址"));
        }
        if icon
            && !rdi_modpack::ICON_DOMAINS
                .iter()
                .any(|d| host == *d || host.ends_with(&format!(".{d}")))
        {
            return Err(Error::Invalid("只接受整合包发布网页的图标链接"));
        }
    }
    let result = sqlx::query(
        "UPDATE modpack SET name=coalesce($2,name), summary=coalesce($3,summary),
           icon_url=nullif(coalesce($4,icon_url),''), source_url=nullif(coalesce($5,source_url),'')
           WHERE id=$1",
    )
    .bind(pack)
    .bind(info.name.as_deref().map(str::trim))
    .bind(&info.summary)
    .bind(info.icon_url.as_deref().map(str::trim))
    .bind(info.source_url.as_deref().map(str::trim))
    .execute(&mut *db)
    .await;
    match result {
        Err(sqlx::Error::Database(e)) if e.constraint() == Some("uq_modpack_name") => {
            return Err(Error::NameTaken);
        }
        other => {
            other?;
        }
    }
    if let Some(categories) = &info.categories {
        sqlx::query("DELETE FROM modpack_category WHERE modpack_id=$1")
            .bind(pack)
            .execute(&mut *db)
            .await?;
        sqlx::query(
            "INSERT INTO modpack_category (modpack_id,category) SELECT $1,unnest($2::text[])",
        )
        .bind(pack)
        .bind(categories)
        .execute(db)
        .await?;
    }
    Ok(())
}

async fn allocate_version(
    db: &mut PgConnection,
    request: &Publication,
    version: Option<Version>,
) -> Result<Uuid> {
    if let Some(version) = version {
        if version.uploader_id.is_none() {
            sqlx::query("UPDATE modpack_version SET changelog = $2 WHERE id = $1")
                .bind(version.id)
                .bind(&request.changelog)
                .execute(db)
                .await?;
        }
        return Ok(version.id);
    }
    let pack = match &request.target {
        Target::NewPack { name, .. } => {
            let id = sqlx::query_scalar("INSERT INTO modpack (name) VALUES ($1) RETURNING id")
                .bind(name)
                .fetch_one(&mut *db)
                .await?;
            if let Some(info) = &request.metadata {
                apply_info(db, id, info).await?;
            }
            id
        }
        Target::NewVersion { modpack_id } => *modpack_id,
        Target::Revision { .. } => return Err(Error::NotFound),
    };
    Ok(sqlx::query_scalar(
        "INSERT INTO modpack_version (modpack_id, name, mc_version, loader, changelog)
        VALUES ($1,$2,'1.21.1','neoforge',$3) RETURNING id",
    )
    .bind(pack)
    .bind(&request.version_name)
    .bind(&request.changelog)
    .fetch_one(db)
    .await?)
}

async fn platform_items(db: &mut PgConnection, id: Uuid) -> Result<Vec<PlatformItem>> {
    Ok(sqlx::query_as(
        "SELECT platform, type, project_id, file_id, slug, hash, file_size, required, target_path
        FROM modpack_content_item WHERE snapshot_id = $1 ORDER BY target_path COLLATE \"C\"",
    )
    .bind(id)
    .fetch_all(db)
    .await?)
}

async fn overlay_files(db: &mut PgConnection, id: Uuid) -> Result<Vec<OverlayFile>> {
    Ok(sqlx::query_as(
        "SELECT e.path, encode(b.sha1,'hex') AS sha1, b.raw_size,
            CASE e.policy WHEN 0 THEN 'managed' ELSE 'if_missing' END AS policy
        FROM modpack_file_entry e JOIN modpack_blob b ON b.sha1 = e.blob_sha1
        WHERE e.manifest_id = $1 ORDER BY e.path COLLATE \"C\"",
    )
    .bind(id)
    .fetch_all(db)
    .await?)
}

impl Manifest<'_> {
    async fn snapshot(&self, db: &mut PgConnection, base: Option<&Installation>) -> Result<Uuid> {
        if let Some(base) = base {
            let items = platform_items(db, base.content_snapshot_id).await?;
            if items.iter().eq(self.platform.iter().copied()) {
                return Ok(base.content_snapshot_id);
            }
        }
        let total = self
            .platform
            .iter()
            .try_fold(0i64, |sum, item| sum.checked_add(item.file_size))
            .ok_or(Error::Invalid("platform size overflow"))?;
        let count = i32::try_from(self.platform.len())
            .map_err(|_| Error::Invalid("too many platform items"))?;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO modpack_content_snapshot (item_count, total_size)
            VALUES ($1,$2) RETURNING id",
        )
        .bind(count)
        .bind(total)
        .fetch_one(&mut *db)
        .await?;
        sqlx::query("INSERT INTO modpack_content_item
            (snapshot_id, platform, type, project_id, file_id, slug, hash, file_size, required, target_path)
            SELECT $1, platform, type, \"projectId\", \"fileId\", slug, hash, \"fileSize\", required, \"targetPath\"
            FROM jsonb_to_recordset($2::jsonb) AS item(platform text, type text, \"projectId\" text,
                \"fileId\" text, slug text, hash text, \"fileSize\" bigint, required boolean, \"targetPath\" text)")
            .bind(id).bind(sqlx::types::Json(&self.platform)).execute(db).await?;
        Ok(id)
    }

    async fn file_manifest(
        &self,
        db: &mut PgConnection,
        base: Option<&Installation>,
    ) -> Result<Uuid> {
        if let Some(base) = base {
            let files = overlay_files(db, base.file_manifest_id).await?;
            if files.iter().eq(self.files.iter().copied()) {
                return Ok(base.file_manifest_id);
            }
        }
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO modpack_file_manifest (file_count, total_raw_size, manifest_sha1)
            VALUES ($1,$2,$3) RETURNING id",
        )
        .bind(self.files.len() as i32)
        .bind(self.upload.total)
        .bind(&self.sha1)
        .fetch_one(&mut *db)
        .await?;
        sqlx::query(
            "INSERT INTO modpack_file_entry (manifest_id, path, blob_sha1, policy)
            SELECT $1, path, decode(sha1,'hex'), CASE policy WHEN 'managed' THEN 0 ELSE 1 END
            FROM jsonb_to_recordset($2::jsonb) AS entry(path text, sha1 text, policy text)",
        )
        .bind(id)
        .bind(sqlx::types::Json(&self.files))
        .execute(db)
        .await?;
        Ok(id)
    }
}

impl PgModpackRepo {
    pub async fn finish(
        &self,
        id: Uuid,
        outcome: std::result::Result<(), &str>,
    ) -> Result<Receipt> {
        let mut tx = write_transaction(&self.pool).await?;
        let initial = receipt(&mut tx, id).await?.ok_or(Error::NotFound)?;
        sqlx::query("SELECT id FROM modpack WHERE id = $1 FOR UPDATE")
            .bind(initial.modpack_id)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query("SELECT id FROM modpack_version WHERE id = $1 FOR UPDATE")
            .bind(initial.version_id)
            .fetch_one(&mut *tx)
            .await?;
        let (status, visibility): (String, Option<String>) = sqlx::query_as(
            "SELECT status, initial_status FROM modpack_rev WHERE publication_id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if status != "building" {
            let record = receipt(&mut tx, id).await?.ok_or(Error::NotFound)?;
            tx.commit().await?;
            return Ok(record);
        }
        let failure = match (outcome, visibility) {
            (Err(reason), _) if reason.trim().is_empty() => {
                return Err(Error::Invalid("empty failure reason"));
            }
            (Err(reason), _) => Some(reason),
            (Ok(()), Some(visibility)) => self.claim_pack(&mut tx, &initial, &visibility).await?,
            (Ok(()), None) => None,
        };
        if let Some(reason) = failure {
            sqlx::query("UPDATE modpack_rev SET status = 'failed', fail_reason = $2, failed_at = clock_timestamp()
                WHERE publication_id = $1")
                .bind(id).bind(reason).execute(&mut *tx).await?;
        } else {
            sqlx::query(
                "UPDATE modpack_version SET published_at = clock_timestamp(), uploader_id = $2
                WHERE id = $1 AND published_at IS NULL",
            )
            .bind(initial.version_id)
            .bind(initial.uploader_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE modpack_rev SET status = 'ready' WHERE publication_id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let record = receipt(&mut tx, id).await?.ok_or(Error::NotFound)?;
        tx.commit().await?;
        Ok(record)
    }

    async fn claim_pack(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        record: &Receipt,
        visibility: &str,
    ) -> Result<Option<&'static str>> {
        let actor = record.uploader_id;
        sqlx::query("SELECT pg_advisory_xact_lock(192675, hashtext($1::uuid::text))")
            .bind(actor)
            .execute(&mut **tx)
            .await?;
        if !self.admins.contains(&actor) && !quota_available(tx, actor).await? {
            return Ok(Some("quota_exceeded"));
        }
        // A competing claimant can win the unique index after the availability check.
        let mut savepoint = sqlx::Acquire::begin(&mut *tx).await?;
        let claimed = sqlx::query(
            "UPDATE modpack SET owner_id = $2, status = $3
            WHERE id = $1 AND owner_id IS NULL",
        )
        .bind(record.modpack_id)
        .bind(actor)
        .bind(visibility)
        .execute(&mut *savepoint)
        .await;
        match claimed {
            Ok(result) if result.rows_affected() == 1 => {
                savepoint.commit().await?;
                Ok(None)
            }
            Ok(_) => Err(Error::Invalid("already claimed")),
            Err(sqlx::Error::Database(error)) if error.constraint() == Some("uq_modpack_name") => {
                savepoint.rollback().await?;
                Ok(Some("name_taken"))
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn require_manager(&self, db: &mut PgConnection, actor: Uuid, pack: Uuid) -> Result<()> {
        let owner = lock_pack(db, pack).await?;
        if actor != owner && !self.admins.contains(&actor) {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    pub async fn set_info(
        &self,
        actor: Uuid,
        pack: Uuid,
        info: &rdi_modpack::PackInfo,
    ) -> Result<()> {
        let mut tx = write_transaction(&self.pool).await?;
        self.require_manager(&mut tx, actor, pack).await?;
        apply_info(&mut tx, pack, info).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_contributions(&self, actor: Uuid, pack: Uuid, open: bool) -> Result<()> {
        let mut tx = write_transaction(&self.pool).await?;
        self.require_manager(&mut tx, actor, pack).await?;
        sqlx::query("UPDATE modpack SET open_contributions = $2 WHERE id = $1")
            .bind(pack)
            .bind(open)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_visibility(
        &self,
        actor: Uuid,
        pack: Uuid,
        visibility: Visibility,
    ) -> Result<()> {
        let mut tx = write_transaction(&self.pool).await?;
        self.require_manager(&mut tx, actor, pack).await?;
        sqlx::query("UPDATE modpack SET status = $2 WHERE id = $1")
            .bind(pack)
            .bind(visibility.as_str())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn set_maintainer(
        &self,
        actor: Uuid,
        pack: Uuid,
        account: Uuid,
        enabled: bool,
    ) -> Result<()> {
        let mut tx = write_transaction(&self.pool).await?;
        self.require_manager(&mut tx, actor, pack).await?;
        let sql = if enabled {
            "INSERT INTO modpack_maintainer (modpack_id, account_id) VALUES ($1,$2) ON CONFLICT DO NOTHING"
        } else {
            "DELETE FROM modpack_maintainer WHERE modpack_id = $1 AND account_id = $2"
        };
        sqlx::query(sql)
            .bind(pack)
            .bind(account)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn resolve(
        &self,
        pack: Uuid,
        version: Option<Uuid>,
        rev: Option<i32>,
    ) -> Result<Installation> {
        if rev.is_some() && version.is_none() {
            return Err(Error::Invalid("revision requires a version"));
        }
        let mut db = self.pool.acquire().await?;
        installation(&mut db, pack, version, rev).await
    }

    pub async fn host_installation(&self, host: Uuid, actor: Uuid) -> Result<Installation> {
        use crate::db::{HOST_ACCESS, HOST_ACCESS_JOIN};
        sqlx::query_as(&format!("{INSTALLATION}
            JOIN host h ON h.modpack_id = v.modpack_id AND h.modpack_version_id = v.id AND h.modpack_rev_id = r.id
            {HOST_ACCESS_JOIN}
            WHERE h.id = $1 AND {HOST_ACCESS}
              AND (r.status = 'ready' OR (r.status = 'yanked' AND ($3 OR m.account_id IS NOT NULL)))"))
            .bind(host).bind(actor).bind(self.host_admins.contains(&actor))
            .fetch_optional(&self.pool).await?.ok_or(Error::NotFound)
    }

    pub async fn content(
        &self,
        target: &Installation,
    ) -> Result<(Vec<PlatformItem>, Vec<OverlayFile>)> {
        let mut tx = self.pool.begin().await?;
        let readable: Option<String> = sqlx::query_scalar(
            "SELECT status FROM modpack_rev
            WHERE version_id = $1 AND id = $2 AND content_snapshot_id = $3 AND file_manifest_id = $4
            AND status IN ('ready','yanked') FOR SHARE",
        )
        .bind(target.version_id)
        .bind(target.rev_id)
        .bind(target.content_snapshot_id)
        .bind(target.file_manifest_id)
        .fetch_optional(&mut *tx)
        .await?;
        if readable.is_none() {
            return Err(Error::NotFound);
        }
        let items = platform_items(&mut tx, target.content_snapshot_id).await?;
        let files = overlay_files(&mut tx, target.file_manifest_id).await?;
        tx.commit().await?;
        Ok((items, files))
    }

    pub async fn yank(
        &self,
        actor: Uuid,
        pack: Uuid,
        version: Uuid,
        rev: Option<i32>,
    ) -> Result<u64> {
        let mut tx = write_transaction(&self.pool).await?;
        self.require_manager(&mut tx, actor, pack).await?;
        let count = sqlx::query(
            "UPDATE modpack_rev SET status = 'yanked'
            WHERE version_id = $2 AND ($3::int IS NULL OR id = $3) AND status = 'ready'
                AND EXISTS (SELECT FROM modpack_version WHERE id = $2 AND modpack_id = $1)",
        )
        .bind(pack)
        .bind(version)
        .bind(rev)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(count)
    }

    pub async fn block(&self, admin: Uuid, revision: Revision) -> Result<()> {
        if !self.admins.contains(&admin) {
            return Err(Error::Forbidden);
        }
        let mut tx = write_transaction(&self.pool).await?;
        let status = lock_revision(&mut tx, revision).await?;
        if !matches!(status.as_str(), "ready" | "yanked" | "blocked") {
            return Err(Error::Unavailable(status));
        }
        sqlx::query("UPDATE modpack_rev SET status = 'blocked' WHERE version_id = $1 AND id = $2")
            .bind(revision.version_id)
            .bind(revision.rev_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn purge(&self, admin: Uuid, revision: Revision) -> Result<()> {
        if !self.admins.contains(&admin) {
            return Err(Error::Forbidden);
        }
        let mut tx = write_transaction(&self.pool).await?;
        let status = lock_revision(&mut tx, revision).await?;
        if !matches!(status.as_str(), "ready" | "yanked" | "blocked") {
            return Err(Error::Unavailable(status));
        }
        let bound: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM host
            WHERE modpack_version_id = $1 AND modpack_rev_id = $2)",
        )
        .bind(revision.version_id)
        .bind(revision.rev_id)
        .fetch_one(&mut *tx)
        .await?;
        if bound {
            return Err(Error::HostBound);
        }
        sqlx::query(
            "UPDATE modpack_rev SET status = 'purged', purged_at = clock_timestamp(),
            purged_by = $3, content_snapshot_id = NULL, file_manifest_id = NULL
            WHERE version_id = $1 AND id = $2",
        )
        .bind(revision.version_id)
        .bind(revision.rev_id)
        .bind(admin)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn cleanup(&self) -> Result<()> {
        let mut tx = write_transaction(&self.pool).await?;
        sqlx::query(
            "UPDATE modpack_rev SET content_snapshot_id = NULL, file_manifest_id = NULL
            WHERE status = 'failed' AND file_manifest_id IS NOT NULL
              AND failed_at <= clock_timestamp() - interval '168 hours'",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM modpack_content_snapshot s
            WHERE uuid_extract_timestamp(s.id) < clock_timestamp() - interval '24 hours'
            AND NOT EXISTS (SELECT FROM modpack_rev WHERE content_snapshot_id = s.id)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM modpack_file_manifest f
            WHERE uuid_extract_timestamp(f.id) < clock_timestamp() - interval '24 hours'
            AND NOT EXISTS (SELECT FROM modpack_rev WHERE file_manifest_id = f.id)",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn lock_revision(db: &mut PgConnection, revision: Revision) -> Result<String> {
    sqlx::query_scalar(
        "SELECT r.status FROM modpack_rev r JOIN modpack_version v ON v.id = r.version_id
        WHERE v.modpack_id = $1 AND r.version_id = $2 AND r.id = $3 FOR UPDATE OF r",
    )
    .bind(revision.modpack_id)
    .bind(revision.version_id)
    .bind(revision.rev_id)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

/// Call in the host transaction before inserting or changing its binding.
/// The caller keeps this transaction open until the host row is durable.
pub async fn lock_host_revision(
    tx: &mut Transaction<'_, Postgres>,
    revision: Revision,
) -> Result<Installation> {
    let status = lock_revision(tx, revision).await?;
    if status != "ready" {
        return Err(Error::Unavailable(status));
    }
    installation(
        tx,
        revision.modpack_id,
        Some(revision.version_id),
        Some(revision.rev_id),
    )
    .await
}

#[cfg(test)]
mod tests;
