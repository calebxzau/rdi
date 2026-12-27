use crate::{
    model::{HostMemberData, HostRecord, HostRole, SyncChunk, SyncChunkCoordinates},
    mods::{HostMods, ModFingerprint},
    sync_chunks::{self, MembershipRevision, MutationError, MutationOutcome, SyncChunkSnapshot},
};
use anyhow::{Context, Result, bail};
use sqlx::{PgConnection, PgPool, Row, postgres::PgPoolOptions, types::Json};
use std::{collections::HashSet, sync::Arc};
use uuid::Uuid;

#[derive(Clone)]
pub struct PgHostRepo(PgPool, Arc<HashSet<Uuid>>);

/// Shared by host access and pinned installations. $2 is the requesting account,
/// $3 is the server's configured host-admin check for that account.
pub(crate) const HOST_ACCESS_JOIN: &str = "
    JOIN account a ON a.id = $2
    LEFT JOIN host_member m ON m.host_id = h.id AND m.account_id = a.id";
pub(crate) const HOST_ACCESS: &str = "($3 OR h.is_public OR m.account_id IS NOT NULL)";
const EFFECTIVE_ROLE: &str = "CASE WHEN $3 THEN 'OWNER' WHEN m.role IS NOT NULL THEN m.role
                                  WHEN h.is_public THEN 'GUEST' END";

pub(crate) type HostListRow = (HostRecord, Option<HostRole>, i64);

#[derive(sqlx::FromRow)]
struct ChunkRow {
    dimension_id: String,
    chunk_x: i32,
    chunk_z: i32,
    owner_id: Uuid,
    added_revision: i64,
}

impl PgHostRepo {
    pub(crate) fn with_host_admins(mut self, admins: Arc<HashSet<Uuid>>) -> Self {
        self.1 = admins;
        self
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.0
    }

    pub async fn connect(options: sqlx::postgres::PgConnectOptions) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect_with(options)
            .await
            .context("connect DM PostgreSQL")?;
        Self::apply_migrations(&pool).await?;
        Ok(Self(pool, Default::default()))
    }

    pub async fn migrate(url: &str) -> Result<()> {
        let pool = PgPoolOptions::new().max_connections(1).connect(url).await?;
        Self::apply_migrations(&pool).await
    }

    async fn apply_migrations(pool: &PgPool) -> Result<()> {
        sqlx::migrate!("./migrations")
            .run(pool)
            .await
            .context("migrate DM database")?;
        Ok(())
    }

    pub async fn get(&self, id: Uuid) -> Result<Option<HostRecord>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM host WHERE id = $1")
            .bind(id)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn checkpoint_hosts(&self) -> Result<Vec<Uuid>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM host WHERE manifest_sha1 IS NOT NULL")
            .fetch_all(&self.0)
            .await
    }

    pub async fn role(&self, host: Uuid, account: Uuid) -> Result<Option<HostRole>, sqlx::Error> {
        sqlx::query_scalar("SELECT role FROM host_member WHERE host_id = $1 AND account_id = $2")
            .bind(host)
            .bind(account)
            .fetch_optional(&self.0)
            .await
    }

    pub async fn access_role(
        &self,
        host: Uuid,
        account: Uuid,
    ) -> Result<Option<HostRole>, sqlx::Error> {
        sqlx::query_scalar(&format!(
            "SELECT {EFFECTIVE_ROLE} FROM host h {HOST_ACCESS_JOIN}
             WHERE h.id = $1 AND {HOST_ACCESS}"
        ))
        .bind(host)
        .bind(account)
        .bind(self.1.contains(&account))
        .fetch_optional(&self.0)
        .await
    }

    pub(crate) async fn list(&self, account: Uuid) -> Result<Vec<HostListRow>, sqlx::Error> {
        let rows = sqlx::query("SELECT h.*, CASE WHEN $2 THEN 'OWNER' ELSE m.role END AS role,
             (SELECT count(*) FROM host_member WHERE host_id = h.id) AS member_count
             FROM host_member m JOIN host h ON h.id = m.host_id WHERE m.account_id = $1 ORDER BY h.id DESC")
            .bind(account).bind(self.1.contains(&account)).fetch_all(&self.0).await?;
        Self::brief_rows(&rows)
    }

    pub(crate) async fn list_directory(
        &self,
        account: Uuid,
        before: Option<Uuid>,
        limit: u32,
        public_only: bool,
    ) -> Result<Vec<HostListRow>, sqlx::Error> {
        let rows = sqlx::query(&format!(
            "SELECT h.*, {EFFECTIVE_ROLE} AS role,
                    (SELECT count(*) FROM host_member WHERE host_id = h.id) AS member_count
             FROM host h {HOST_ACCESS_JOIN}
             WHERE ($1::uuid IS NULL OR h.id < $1) AND (NOT $4 OR h.is_public)
             ORDER BY h.id DESC LIMIT $5"
        ))
        .bind(before)
        .bind(account)
        .bind(self.1.contains(&account))
        .bind(public_only)
        .bind(i64::from(limit))
        .fetch_all(&self.0)
        .await?;
        Self::brief_rows(&rows)
    }

    fn brief_rows(rows: &[sqlx::postgres::PgRow]) -> Result<Vec<HostListRow>, sqlx::Error> {
        rows.iter()
            .map(|row| {
                Ok((
                    sqlx::FromRow::from_row(row)?,
                    row.try_get("role")?,
                    row.try_get("member_count")?,
                ))
            })
            .collect()
    }

    pub async fn check_create(&self, creator: Uuid, pack: Uuid, limit: usize) -> Result<()> {
        Self::check_create_on(&mut *self.0.acquire().await?, creator, pack, limit).await
    }

    async fn check_create_on(
        conn: &mut PgConnection,
        creator: Uuid,
        pack: Uuid,
        limit: usize,
    ) -> Result<()> {
        let name: Option<String> =
            sqlx::query_scalar("SELECT name FROM host WHERE creator_id = $1 AND modpack_id = $2")
                .bind(creator)
                .bind(pack)
                .fetch_optional(&mut *conn)
                .await?;
        if let Some(name) = name {
            bail!("你已为该整合包创建过房间“{name}”，请先在启动器删除旧房间后再创建");
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM host WHERE creator_id = $1")
            .bind(creator)
            .fetch_one(conn)
            .await?;
        if count as usize >= limit {
            bail!("你最多只能创建{limit}个房间");
        }
        Ok(())
    }

    async fn lock_creator(conn: &mut PgConnection, creator: Uuid) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(creator.to_string())
            .execute(conn)
            .await?;
        Ok(())
    }

    pub async fn create(
        &self,
        record: &HostRecord,
        fingerprint: Option<&ModFingerprint>,
        limit: usize,
    ) -> Result<()> {
        let mut tx = self.0.begin().await?;
        Self::lock_creator(&mut tx, record.creator_id).await?;
        anyhow::ensure!(
            record.modpack_version_id.is_none() && record.modpack_rev_id.is_none(),
            "a pinned host requires an initial world"
        );
        Self::check_create_on(&mut tx, record.creator_id, record.modpack_id, limit).await?;
        sqlx::query("INSERT INTO host (id,name,creator_id,last_host_id,modpack_id,pack_ver) VALUES ($1,$2,$3,$3,$4,$5)")
            .bind(record.id).bind(&record.name).bind(record.creator_id).bind(record.modpack_id).bind(&record.pack_ver)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO host_member (host_id,account_id,role) VALUES ($1,$2,'OWNER')")
            .bind(record.id)
            .bind(record.creator_id)
            .execute(&mut *tx)
            .await?;
        if let Some(fingerprint) = fingerprint {
            Self::write_mods(&mut tx, record.id, fingerprint, record.creator_id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn creation_committed(&self, id: Uuid, creator: Uuid) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        Self::lock_creator(&mut tx, creator).await?;
        let exists = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM host WHERE id = $1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(exists)
    }

    pub async fn update_host(
        &self,
        host: Uuid,
        name: Option<&str>,
        is_public: Option<bool>,
    ) -> Result<(String, bool), sqlx::Error> {
        sqlx::query_as(
            "UPDATE host SET name = COALESCE($2, name), is_public = COALESCE($3, is_public)
             WHERE id = $1 RETURNING name, is_public",
        )
        .bind(host)
        .bind(name)
        .bind(is_public)
        .fetch_one(&self.0)
        .await
    }

    pub async fn members(&self, host: Uuid) -> Result<Vec<HostMemberData>, sqlx::Error> {
        sqlx::query_as("SELECT a.id, a.name, a.skin, a.is_slim, m.role, (extract(epoch FROM m.joined_at) * 1000)::bigint AS joined_at
             FROM host_member m JOIN account a ON a.id = m.account_id WHERE m.host_id = $1
             ORDER BY (m.role = 'OWNER') DESC, m.joined_at, a.id")
            .bind(host).fetch_all(&self.0).await
    }

    pub async fn add_member(&self, host: Uuid, qq: &str, limit: i64) -> Result<HostMemberData> {
        let mut tx = self.0.begin().await?;
        sqlx::query("SELECT id FROM host WHERE id = $1 FOR UPDATE")
            .bind(host)
            .fetch_one(&mut *tx)
            .await?;
        let account: Option<Uuid> = sqlx::query_scalar("SELECT id FROM account WHERE qq = $1")
            .bind(qq)
            .fetch_optional(&mut *tx)
            .await?;
        let account = account.context("未找到该QQ对应的账号")?;
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM host_member WHERE host_id = $1 AND account_id = $2)",
        )
        .bind(host)
        .bind(account)
        .fetch_one(&mut *tx)
        .await?;
        if present {
            bail!("该玩家已经是房间成员");
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM host_member WHERE host_id = $1")
            .bind(host)
            .fetch_one(&mut *tx)
            .await?;
        if count >= limit {
            bail!("房间成员已达上限（{limit}人）");
        }
        let member = sqlx::query_as("WITH inserted AS (
                 INSERT INTO host_member (host_id,account_id,role) VALUES ($1,$2,'MEMBER') RETURNING *
             ) SELECT a.id, a.name, a.skin, a.is_slim, m.role, (extract(epoch FROM m.joined_at) * 1000)::bigint AS joined_at
               FROM inserted m JOIN account a ON a.id = m.account_id")
            .bind(host).bind(account).fetch_one(&mut *tx).await?;
        tx.commit().await?;
        Ok(member)
    }

    pub async fn remove_member(&self, host: Uuid, account: Uuid) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "DELETE FROM host_member WHERE host_id = $1 AND account_id = $2 AND role = 'MEMBER'",
        )
        .bind(host)
        .bind(account)
        .execute(&self.0)
        .await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn set_last_host(&self, host: Uuid, player: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query("UPDATE host SET last_host_id = $2 WHERE id = $1")
            .bind(host)
            .bind(player)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn delete(&self, host: Uuid) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "WITH deleted AS (DELETE FROM host WHERE id = $1 RETURNING id)
             INSERT INTO host_cleanup (host_id) SELECT id FROM deleted",
        )
        .bind(host)
        .execute(&self.0)
        .await?;
        Ok(result.rows_affected() != 0)
    }

    pub async fn cleanup_tasks(&self) -> Result<Vec<Uuid>, sqlx::Error> {
        sqlx::query_scalar("SELECT host_id FROM host_cleanup ORDER BY host_id")
            .fetch_all(&self.0)
            .await
    }

    pub async fn finish_cleanup(&self, host: Uuid) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM host_cleanup WHERE host_id = $1")
            .bind(host)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    pub async fn mods(&self, host: Uuid) -> Result<Option<HostMods>, sqlx::Error> {
        sqlx::query_as("SELECT fingerprint,updated_by,(extract(epoch FROM updated_at) * 1000)::bigint AS updated_at FROM host_mods WHERE host_id = $1")
            .bind(host).fetch_optional(&self.0).await
    }

    async fn write_mods(
        conn: &mut PgConnection,
        host: Uuid,
        fingerprint: &ModFingerprint,
        player: Uuid,
    ) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO host_mods (host_id,overall_hash,fingerprint,updated_by) VALUES ($1,$2,$3,$4)
             ON CONFLICT (host_id) DO UPDATE SET overall_hash = excluded.overall_hash, fingerprint = excluded.fingerprint,
                 updated_by = excluded.updated_by, updated_at = now()")
            .bind(host).bind(&fingerprint.registries.overall).bind(Json(fingerprint)).bind(player).execute(conn).await?;
        Ok(())
    }

    pub async fn read_sync_chunks(&self, host: Uuid) -> Result<SyncChunkSnapshot, sqlx::Error> {
        let mut tx = self.0.begin().await?;
        let revision =
            sqlx::query_scalar("SELECT sync_chunk_revision FROM host WHERE id = $1 FOR SHARE")
                .bind(host)
                .fetch_one(&mut *tx)
                .await?;
        let snapshot = Self::read_chunks_on(&mut tx, host, revision).await?;
        tx.commit().await?;
        Ok(snapshot)
    }

    async fn read_chunks_on(
        conn: &mut PgConnection,
        host: Uuid,
        revision: i64,
    ) -> Result<SyncChunkSnapshot, sqlx::Error> {
        let rows: Vec<ChunkRow> = sqlx::query_as("SELECT * FROM sync_chunk WHERE host_id = $1")
            .bind(host)
            .fetch_all(conn)
            .await?;
        let mut snapshot = SyncChunkSnapshot {
            revision,
            ..SyncChunkSnapshot::empty()
        };
        for row in rows {
            snapshot.membership_revisions.push(MembershipRevision {
                dimension_id: row.dimension_id.clone(),
                chunk_x: row.chunk_x,
                chunk_z: row.chunk_z,
                revision: row.added_revision,
            });
            snapshot.chunks.push(SyncChunk {
                dimension_id: row.dimension_id,
                chunk_x: row.chunk_x,
                chunk_z: row.chunk_z,
                owner_id: row.owner_id,
            });
        }
        Ok(snapshot.sorted())
    }

    pub async fn mutate_sync_chunk(
        &self,
        host: Uuid,
        expected_revision: i64,
        key: &SyncChunkCoordinates,
        mutation: sync_chunks::Mutation,
        max_total: usize,
    ) -> Result<(SyncChunkSnapshot, MutationOutcome), MutationError> {
        fn storage(error: sqlx::Error) -> MutationError {
            MutationError::Storage(error.into())
        }
        let mut tx = self.0.begin().await.map_err(storage)?;
        let revision =
            sqlx::query_scalar("SELECT sync_chunk_revision FROM host WHERE id = $1 FOR UPDATE")
                .bind(host)
                .fetch_one(&mut *tx)
                .await
                .map_err(storage)?;
        let current = Self::read_chunks_on(&mut tx, host, revision)
            .await
            .map_err(storage)?;
        let (snapshot, outcome) =
            sync_chunks::mutate(current, expected_revision, key, mutation, max_total)?;
        match outcome {
            MutationOutcome::Added => {
                let sync_chunks::Mutation::Add(player) = mutation else {
                    unreachable!("only an add can create a sync chunk")
                };
                sqlx::query("INSERT INTO sync_chunk (host_id,dimension_id,chunk_x,chunk_z,owner_id,added_revision) VALUES ($1,$2,$3,$4,$5,$6)")
                    .bind(host).bind(&key.dimension_id).bind(key.chunk_x).bind(key.chunk_z)
                    .bind(player).bind(snapshot.revision).execute(&mut *tx).await.map_err(storage)?;
            }
            MutationOutcome::Removed => {
                sqlx::query("DELETE FROM sync_chunk WHERE host_id = $1 AND dimension_id = $2 AND chunk_x = $3 AND chunk_z = $4")
                    .bind(host).bind(&key.dimension_id).bind(key.chunk_x).bind(key.chunk_z).execute(&mut *tx).await.map_err(storage)?;
            }
            _ => {}
        }
        if snapshot.revision != revision {
            sqlx::query("UPDATE host SET sync_chunk_revision = $2 WHERE id = $1")
                .bind(host)
                .bind(snapshot.revision)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
        }
        tx.commit().await.map_err(storage)?;
        Ok((snapshot, outcome))
    }
}

#[cfg(test)]
impl PgHostRepo {
    pub(crate) fn test_lazy() -> Self {
        Self(
            PgPoolOptions::new()
                .connect_lazy("postgres://unused@127.0.0.1/unused")
                .unwrap(),
            Default::default(),
        )
    }

    pub(crate) async fn test_pool(pool: PgPool) -> Self {
        sqlx::raw_sql(include_str!(
            "../../master/src/main/resources/db/migration/V1__create_account_schema.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        Self::apply_migrations(&pool).await.unwrap();
        Self(pool, Default::default())
    }

    pub(crate) async fn test_account(&self, id: Uuid) {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM account")
            .fetch_one(&self.0)
            .await
            .unwrap();
        sqlx::query("INSERT INTO account (id, name, qq, pwd) VALUES ($1,$2,$3,'testonly') ON CONFLICT (id) DO NOTHING")
            .bind(id).bind(id.to_string()).bind((10000 + count).to_string()).execute(&self.0).await.unwrap();
    }

    pub(crate) async fn test_invite(&self, host: Uuid, account: Uuid) {
        self.test_account(account).await;
        sqlx::query("INSERT INTO host_member (host_id,account_id,role) VALUES ($1,$2,'MEMBER')")
            .bind(host)
            .bind(account)
            .execute(&self.0)
            .await
            .unwrap();
    }
}

#[cfg(test)]
#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL test server"]
async fn startup_migrates_once_and_rejects_changed_history(pool: PgPool) {
    sqlx::raw_sql(include_str!(
        "../../master/src/main/resources/db/migration/V1__create_account_schema.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let options = pool.connect_options();
    for _ in 0..2 {
        let repo = PgHostRepo::connect((*options).clone()).await.unwrap();
        sqlx::query("SELECT id FROM host LIMIT 0")
            .execute(&repo.0)
            .await
            .unwrap();
        repo.0.close().await;
    }
    sqlx::query("UPDATE _sqlx_migrations SET checksum = 'changed' WHERE version = 1")
        .execute(&pool)
        .await
        .unwrap();
    let Err(err) = PgHostRepo::connect((*options).clone()).await else {
        panic!("startup accepted a changed migration");
    };
    assert!(matches!(
        err.downcast_ref::<sqlx::migrate::MigrateError>(),
        Some(sqlx::migrate::MigrateError::VersionMismatch(1))
    ));
}

use crate::v3::{Version, storage::Revision};
#[derive(sqlx::FromRow)]
pub struct Receipt {
    checkpoint_sequence: i64,
    checkpoint_cycle_id: Uuid,
    manifest_sha1: String,
    pub upload_sha1: Option<String>,
    pub upload_session_id: Option<Uuid>,
}
impl Receipt {
    pub fn version(&self) -> Result<Version> {
        let mut digest = [0; 20];
        hex::decode_to_slice(&self.manifest_sha1, &mut digest)?;
        Ok(Version {
            sequence: self.checkpoint_sequence.try_into()?,
            cycle: self.checkpoint_cycle_id,
            digest,
        })
    }
}
impl PgHostRepo {
    pub async fn receipt(&self, host: Uuid) -> Result<Receipt> {
        Ok(sqlx::query_as("SELECT checkpoint_sequence,checkpoint_cycle_id,manifest_sha1,upload_session_id,upload_sha1 FROM host WHERE id=$1 AND manifest_sha1 IS NOT NULL")
           .bind(host).fetch_one(&self.0).await?)
    }
    pub async fn created(
        &self,
        creator: Uuid,
        request: Uuid,
        sha: &str,
    ) -> Result<Option<(Uuid, Version)>> {
        let row: Option<(Uuid, Uuid, String, String)> = sqlx::query_as(
            "SELECT id,first_cycle_id,first_manifest_sha1,creation_sha1
         FROM host WHERE creator_id=$1 AND create_request_id=$2",
        )
        .bind(creator)
        .bind(request)
        .fetch_optional(&self.0)
        .await?;
        row.map(|(host, cycle, hex, expected)| {
            anyhow::ensure!(sha == expected, "创建请求与首次提交不一致");
            let mut digest = [0; 20];
            hex::decode_to_slice(hex, &mut digest)?;
            Ok((
                host,
                Version {
                    sequence: 1,
                    cycle,
                    digest,
                },
            ))
        })
        .transpose()
    }
    pub async fn create_world(
        &self,
        meta: &crate::v3::Creation,
        revision: &Revision,
        sha: &str,
        limit: usize,
    ) -> Result<()> {
        let mut tx = self.0.begin().await?;
        let creator = meta.host_player_id;
        let host = revision.manifest.host;
        Self::lock_creator(&mut tx, creator).await?;
        Self::check_create_on(&mut tx, creator, meta.modpack_id, limit).await?;
        use crate::modpack::repository::{Revision as PackRevision, lock_host_revision};
        let pinned = rdi_modpack::Revision::from_host(
            meta.modpack_source,
            meta.modpack_id,
            meta.modpack_version_id,
            meta.modpack_rev_id,
        )?;
        if let Some(r) = pinned {
            let installation = lock_host_revision(
                &mut tx,
                PackRevision {
                    modpack_id: r.modpack_id,
                    version_id: r.version_id,
                    rev_id: r.rev_id,
                },
            )
            .await
            .map_err(|e| match e {
                crate::modpack::repository::Error::Database(err) => err.into(),
                _ => anyhow::anyhow!("整合包修订不可用，无法创建房间"),
            })?;
            anyhow::ensure!(
                installation.version_name == meta.pack_ver,
                "整合包版本名称与修订不符"
            );
        } else {
            // An old client has no revision fields. It may never omit the binding for a V2 pack.
            let is_v2: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT FROM modpack WHERE id = $1)")
                    .bind(meta.modpack_id)
                    .fetch_one(&mut *tx)
                    .await?;
            anyhow::ensure!(!is_v2, "V2整合包必须指定版本和修订，请升级启动器");
        }
        sqlx::query(
            "INSERT INTO host (id,name,creator_id,last_host_id,modpack_id,pack_ver,
             create_request_id,creation_sha1,first_cycle_id,first_manifest_sha1,manifest_sha1,
             checkpoint_sequence,checkpoint_cycle_id,world_bytes,baseline_complete,modpack_version_id,modpack_rev_id)
             VALUES ($1,$2,$3,$3,$4,$5,$6,$7,$8,$9,$9,1,$8,$10,true,$11,$12)",
        )
        .bind(host)
        .bind(meta.name.trim())
        .bind(creator)
        .bind(meta.modpack_id)
        .bind(&meta.pack_ver)
        .bind(meta.create_request_id)
        .bind(sha)
        .bind(revision.id.cycle)
        .bind(hex::encode(revision.id.digest))
        .bind(revision.bytes() as i64)
        .bind(meta.modpack_version_id)
        .bind(meta.modpack_rev_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO host_member(host_id,account_id,role) VALUES ($1,$2,'OWNER')")
            .bind(host)
            .bind(creator)
            .execute(&mut *tx)
            .await?;
        Self::write_mods(&mut tx, host, &meta.mod_fingerprint, creator).await?;
        tx.commit().await?;
        Ok(())
    }
    pub async fn commit_world(
        &self,
        base: Version,
        r: &Revision,
        info: &crate::v3::Upload,
        sha: &str,
        mods: Option<&ModFingerprint>,
    ) -> Result<()> {
        let mut tx = self.0.begin().await?;
        let host = r.manifest.host;
        let changed = sqlx::query(
             "UPDATE host SET checkpoint_sequence=$2,checkpoint_cycle_id=$3,manifest_sha1=$4,
              upload_session_id=$5,upload_sha1=$6,world_bytes=$7
              WHERE id=$1 AND last_host_id=$8 AND checkpoint_sequence=$9 AND checkpoint_cycle_id=$10 AND manifest_sha1=$11")
            .bind(host).bind(i64::from(r.id.sequence)).bind(r.id.cycle).bind(hex::encode(r.id.digest)).bind(info.session).bind(sha).bind(r.bytes() as i64)
            .bind(info.player).bind(i64::from(base.sequence)).bind(base.cycle).bind(hex::encode(base.digest)).execute(&mut *tx).await?;
        anyhow::ensure!(changed.rows_affected() == 1, "checkpoint base changed");
        if let Some(fp) = mods {
            let pinned: bool =
                sqlx::query_scalar("SELECT modpack_rev_id IS NOT NULL FROM host WHERE id=$1")
                    .bind(host)
                    .fetch_one(&mut *tx)
                    .await?;
            if pinned {
                let Json(recorded): Json<ModFingerprint> =
                    sqlx::query_scalar("SELECT fingerprint FROM host_mods WHERE host_id=$1")
                        .bind(host)
                        .fetch_one(&mut *tx)
                        .await?;
                anyhow::ensure!(
                    recorded.same_contents(fp),
                    "房间已锁定整合包修订，不能更改Mod"
                );
            } else {
                Self::write_mods(&mut tx, host, fp, info.player).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }
}
