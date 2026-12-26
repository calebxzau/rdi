use super::*;
use std::{future::Future, time::Duration};

#[derive(Debug, Default)]
pub struct Collection {
    pub sessions: usize,
    pub trashed: usize,
    pub purged: usize,
}

#[derive(Debug)]
pub struct Damage {
    pub sha1: Digest,
    pub revisions: Vec<(Uuid, i32)>,
    pub reason: String,
}

/// Hold the V2 write barrier only while the operator takes both snapshots.
/// Dropping the transaction on timeout, cancellation or error releases the barrier.
pub async fn coordinate_backup<T>(
    pool: &PgPool,
    timeout: Duration,
    snapshot: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(timeout, async {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(192673, 1)")
            .execute(&mut *tx)
            .await?;
        let result = snapshot.await;
        tx.rollback().await?;
        result
    })
    .await
    .context("modpack backup timed out")?
}

impl BlobStore {
    pub async fn with_backup<T>(
        &self,
        timeout: Duration,
        snapshot: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        coordinate_backup(&self.pool, timeout, snapshot).await
    }

    pub(super) async fn verify_or_quarantine(
        &self,
        db: &mut PgConnection,
        blob: &Blob,
        path: &Path,
    ) -> Result<()> {
        let base = base(db, blob).await?;
        let store = self.clone();
        let blob = blob.clone();
        let source = path.to_owned();
        let result =
            tokio::task::spawn_blocking(move || store.verify_blob(&blob, base.as_ref(), &source))
                .await?;
        if let Err(error) = result {
            // A full disk or temporary I/O error cannot establish that the blob is corrupt.
            if error.downcast_ref::<io::Error>().is_none_or(|e| {
                matches!(
                    e.kind(),
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                )
            }) {
                self.quarantine(path)?;
            }
            return Err(error);
        }
        Ok(())
    }

    /// The caller holds the digest lock. The committed row determines the expected
    /// location, including after a rename followed by an interrupted transaction.
    pub(super) async fn reconcile(
        &self,
        db: &mut PgConnection,
        sha1: Digest,
    ) -> Result<Option<Blob>> {
        let blob = lookup(db, sha1).await?;
        let live = self.path(sha1, false);
        let trash = self.path(sha1, true);
        let has_live = live.try_exists()?;
        let has_trash = trash.try_exists()?;
        ensure!(!(has_live && has_trash), "blob present in both locations");
        let Some(blob) = blob else {
            ensure!(!has_trash, "unregistered trash file");
            if has_live {
                self.quarantine(&live)?;
            }
            return Ok(None);
        };
        let (expected, other) = if blob.trashed_at.is_some() {
            (&trash, &live)
        } else {
            (&live, &trash)
        };
        if !expected.try_exists()? {
            ensure!(other.try_exists()?, "blob missing from both locations");
            self.verify_or_quarantine(db, &blob, other).await?;
            move_file(other, expected)?;
        }
        ensure!(
            expected.metadata()?.len() == blob.stored_size as u64,
            "stored size mismatch"
        );
        Ok(Some(blob))
    }

    pub async fn collect(&self) -> Result<Collection> {
        let mut result = Collection::default();
        let sessions: Vec<Uuid> = sqlx::query_scalar("SELECT publication_id FROM modpack_upload_session
            WHERE submitted_at IS NOT NULL OR last_activity_at <= clock_timestamp() - interval '24 hours'")
            .fetch_all(&self.pool).await?;
        for id in sessions {
            if self.collect_session(id, false).await? {
                result.sessions += 1;
            }
        }
        let candidates: Vec<(Vec<u8>, Option<String>)> = sqlx::query_as(
            "SELECT sha1, trashed_at::text FROM modpack_blob
            WHERE (trashed_at IS NULL AND created_at < clock_timestamp() - interval '24 hours')
            OR trashed_at <= clock_timestamp() - interval '168 hours'",
        )
        .fetch_all(&self.pool)
        .await?;
        for (sha1, timestamp) in candidates {
            let digest = sha1.as_slice().try_into()?;
            if self.collect_blob(digest, timestamp.as_deref()).await? {
                if timestamp.is_some() {
                    result.purged += 1;
                } else {
                    result.trashed += 1;
                }
            }
        }
        Ok(result)
    }

    async fn collect_session(&self, id: Uuid, missing_staging: bool) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared(192673, 1)")
            .execute(&mut *tx)
            .await?;
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(192674, hashtext($1::uuid::text))",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !locked {
            return Ok(false);
        }
        let due: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM modpack_upload_session
            WHERE publication_id = $1 AND (submitted_at IS NOT NULL OR $2 OR last_activity_at <= clock_timestamp() - interval '24 hours'))")
            .bind(id).bind(missing_staging).fetch_one(&mut *tx).await?;
        if !due {
            return Ok(false);
        }
        let path = self.staging(id);
        if path.try_exists()? {
            fs::remove_dir_all(&path)?;
            sync_parent(&path)?;
        }
        sqlx::query("DELETE FROM modpack_upload_session WHERE publication_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn collect_blob(&self, sha1: Digest, timestamp: Option<&str>) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared(192673, 1)")
            .execute(&mut *tx)
            .await?;
        let locked: bool = sqlx::query_scalar(
            "SELECT
            pg_try_advisory_xact_lock(192675, hashtext(encode($1, 'hex')))
            AND pg_try_advisory_xact_lock(192677, hashtext(encode($1, 'hex')))",
        )
        .bind(sha1.as_slice())
        .fetch_one(&mut *tx)
        .await?;
        if !locked {
            return Ok(false);
        }
        let due: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM modpack_blob b WHERE b.sha1 = $1
            AND ((b.trashed_at IS NULL AND $2::text IS NULL AND b.created_at < clock_timestamp() - interval '24 hours')
                OR (b.trashed_at = $2::text::timestamptz AND b.trashed_at <= clock_timestamp() - interval '168 hours'))
            AND NOT EXISTS (SELECT 1 FROM modpack_upload_blob u WHERE u.blob_sha1 = b.sha1)
            AND NOT EXISTS (SELECT 1 FROM modpack_file_entry e WHERE e.blob_sha1 = b.sha1)
            AND NOT EXISTS (SELECT 1 FROM modpack_blob d WHERE d.base_sha1 = b.sha1))")
            .bind(sha1.as_slice()).bind(timestamp).fetch_one(&mut *tx).await?;
        if !due {
            return Ok(false);
        }
        let live = self.path(sha1, false);
        let trash = self.path(sha1, true);
        if timestamp.is_some() {
            if live.try_exists()? || trash.try_exists()? {
                self.reconcile(&mut tx, sha1).await?;
                remove_file(&trash)?;
            }
            sqlx::query("DELETE FROM modpack_blob WHERE sha1 = $1")
                .bind(sha1.as_slice())
                .execute(&mut *tx)
                .await?;
        } else {
            self.reconcile(&mut tx, sha1).await?;
            move_file(&live, &trash)?;
            sqlx::query("UPDATE modpack_blob SET trashed_at = clock_timestamp() WHERE sha1 = $1")
                .bind(sha1.as_slice())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Run after a paired restore, before making the restored database available to players.
    pub async fn verify_recovery(&self) -> Result<Vec<Damage>> {
        let mut damage = Vec::new();
        let digests: Vec<Vec<u8>> = sqlx::query_scalar("SELECT sha1 FROM modpack_blob")
            .fetch_all(&self.pool)
            .await?;
        for digest in digests {
            let sha1: Digest = digest.as_slice().try_into()?;
            let mut tx = self.pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock_shared(192673, 1)")
                .execute(&mut *tx)
                .await?;
            lock_blob(&mut tx, sha1).await?;
            let result = async {
                let blob = self
                    .reconcile(&mut tx, sha1)
                    .await?
                    .context("missing blob")?;
                let path = self.path(sha1, blob.trashed_at.is_some());
                self.verify_or_quarantine(&mut tx, &blob, &path).await
            }
            .await;
            if let Err(error) = result {
                let revisions = sqlx::query_as(
                    "SELECT DISTINCT r.version_id, r.id FROM modpack_rev r
                    JOIN modpack_file_entry e ON e.manifest_id = r.file_manifest_id
                    JOIN modpack_blob b ON b.sha1 = e.blob_sha1
                    WHERE b.sha1 = $1 OR b.base_sha1 = $1",
                )
                .bind(sha1.as_slice())
                .fetch_all(&mut *tx)
                .await?;
                damage.push(Damage {
                    sha1,
                    revisions,
                    reason: error.to_string(),
                });
            }
            tx.commit().await?;
        }
        let partials: Vec<(Uuid, Vec<u8>, i64)> = sqlx::query_as(
            "SELECT publication_id, sha1, received_size
            FROM modpack_upload_blob WHERE blob_sha1 IS NULL AND received_size > 0",
        )
        .fetch_all(&self.pool)
        .await?;
        for (id, sha1, size) in partials {
            let path = self.staging(id).join(hex::encode(sha1));
            if !path.try_exists()? || path.metadata()?.len() < size as u64 {
                self.collect_session(id, true).await?;
            }
        }
        Ok(damage)
    }
}
