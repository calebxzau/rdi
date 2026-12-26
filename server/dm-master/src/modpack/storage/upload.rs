use super::*;
use sqlx::Connection;
use std::io::{Read, Seek};

const MAX_CHUNK: usize = 4 * 1024 * 1024;

#[derive(sqlx::FromRow)]
struct Progress {
    raw_size: i64,
    received_size: i64,
    wire_size: Option<i64>,
    zip_profile: Option<i16>,
    complete: bool,
}

async fn check_session(db: &mut PgConnection, upload: Upload) -> Result<()> {
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS (
        SELECT 1 FROM modpack_upload_session WHERE publication_id = $1 AND uploader_id = $2
        AND submitted_at IS NULL AND last_activity_at > clock_timestamp() - interval '24 hours')",
    )
    .bind(upload.publication_id)
    .bind(upload.uploader_id)
    .fetch_one(db)
    .await?;
    ensure!(valid, "upload session missing, expired or unauthorized");
    Ok(())
}

async fn progress(db: &mut PgConnection, upload: Upload, sha1: Digest) -> Result<Progress> {
    check_session(db, upload).await?;
    sqlx::query_as(
        "SELECT raw_size, received_size, wire_size, zip_profile, blob_sha1 IS NOT NULL AS complete
        FROM modpack_upload_blob WHERE publication_id = $1 AND sha1 = $2",
    )
    .bind(upload.publication_id)
    .bind(sha1.as_slice())
    .fetch_optional(db)
    .await?
    .context("blob not declared in upload")
}

async fn activity(db: &mut PgConnection, upload: Upload) -> Result<()> {
    sqlx::query("UPDATE modpack_upload_session SET last_activity_at = clock_timestamp() WHERE publication_id = $1")
        .bind(upload.publication_id).execute(db).await?;
    Ok(())
}

async fn attach(db: &mut PgConnection, upload: Upload, sha1: Digest) -> Result<()> {
    sqlx::query(
        "UPDATE modpack_upload_blob SET blob_sha1 = sha1 WHERE publication_id = $1 AND sha1 = $2",
    )
    .bind(upload.publication_id)
    .bind(sha1.as_slice())
    .execute(db)
    .await?;
    Ok(())
}

async fn lock_upload(db: &mut PgConnection, upload: Upload, sha1: Digest) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock_shared(192673, 1),
        pg_advisory_xact_lock_shared(192674, hashtext($1::uuid::text)),
        pg_advisory_xact_lock(192676, hashtext($1::uuid::text || encode($2, 'hex')))",
    )
    .bind(upload.publication_id)
    .bind(sha1.as_slice())
    .execute(db)
    .await?;
    Ok(())
}

impl BlobStore {
    pub async fn progress(&self, upload: Upload, sha1: Digest) -> Result<u64> {
        let mut db = self.pool.acquire().await?;
        Ok(progress(&mut db, upload, sha1)
            .await?
            .received_size
            .try_into()?)
    }

    pub async fn missing(&self, upload: Upload) -> Result<Vec<Digest>> {
        let mut db = self.pool.acquire().await?;
        check_session(&mut db, upload).await?;
        let rows: Vec<(Vec<u8>, bool)> = sqlx::query_as(
            "SELECT u.sha1, b.sha1 IS NOT NULL
            FROM modpack_upload_blob u LEFT JOIN modpack_blob b ON b.sha1 = u.sha1
            WHERE u.publication_id = $1 AND u.blob_sha1 IS NULL ORDER BY u.sha1",
        )
        .bind(upload.publication_id)
        .fetch_all(&mut *db)
        .await?;
        drop(db);
        let mut missing = Vec::new();
        for (sha1, exists) in rows {
            let sha1: Digest = sha1.as_slice().try_into()?;
            if !exists {
                missing.push(sha1);
                continue;
            }
            let mut tx = self.pool.begin().await?;
            lock_upload(&mut tx, upload, sha1).await?;
            let state = progress(&mut tx, upload, sha1).await?;
            lock_blob(&mut tx, sha1).await?;
            if !self.reuse(&mut tx, upload, sha1, state.raw_size).await? {
                missing.push(sha1);
            }
            tx.commit().await?;
        }
        Ok(missing)
    }

    async fn reuse(
        &self,
        db: &mut PgConnection,
        upload: Upload,
        sha1: Digest,
        raw_size: i64,
    ) -> Result<bool> {
        let Some(blob) = self.reconcile(db, sha1).await? else {
            return Ok(false);
        };
        ensure!(blob.raw_size == raw_size, "conflicting blob size");
        if blob.trashed_at.is_some() {
            let path = self.path(sha1, true);
            self.verify_or_quarantine(db, &blob, &path).await?;
            move_file(&path, &self.path(sha1, false))?;
            sqlx::query("UPDATE modpack_blob SET trashed_at = NULL WHERE sha1 = $1")
                .bind(sha1.as_slice())
                .execute(&mut *db)
                .await?;
        }
        attach(db, upload, sha1).await?;
        Ok(true)
    }

    pub async fn append(
        &self,
        upload: Upload,
        sha1: Digest,
        offset: u64,
        wire_size: u64,
        zip_profile: Option<i16>,
        bytes: Vec<u8>,
    ) -> Result<u64> {
        ensure!(bytes.len() <= MAX_CHUNK, "chunk too large");
        ensure!(
            matches!(zip_profile, None | Some(1)),
            "unsupported ZIP profile"
        );
        let end = offset
            .checked_add(bytes.len() as u64)
            .context("invalid chunk offset")?;
        ensure!(
            end <= wire_size && (!bytes.is_empty() || wire_size == 0),
            "invalid chunk size"
        );
        let wire_size = i64::try_from(wire_size)?;
        let mut tx = self.pool.begin().await?;
        lock_upload(&mut tx, upload, sha1).await?;
        let state = progress(&mut tx, upload, sha1).await?;
        if state.complete {
            return Ok(state.received_size.try_into()?);
        }
        if zip_profile.is_none() {
            ensure!(
                state.raw_size == wire_size,
                "wire size differs from raw size"
            );
        } else {
            let bound = zstd::zstd_safe::compress_bound(
                rdi_modpack_archive::zip_profile::MAX_STORE_BYTES as usize,
            );
            ensure!(
                wire_size > 0 && wire_size <= bound as i64,
                "invalid ZIP transfer size"
            );
        }
        if let Some(size) = state.wire_size {
            ensure!(
                wire_size == size && zip_profile == state.zip_profile,
                "upload format changed"
            );
        }
        let received = u64::try_from(state.received_size)?;
        ensure!(
            offset == received || end <= received,
            "expected contiguous chunk"
        );
        let path = self.staging(upload.publication_id).join(hex::encode(sha1));
        let space = self.space.clone();
        let tx = tokio::task::spawn_blocking(move || -> Result<_> {
            fs::create_dir_all(path.parent().unwrap())?;
            if received == 0 {
                remove_file(&path)?;
            }
            let mut file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&path)?;
            let length = file.metadata()?.len();
            ensure!(
                length >= received,
                "staging file shorter than committed progress"
            );
            if length > received {
                file.set_len(received)?;
            }
            file.seek(io::SeekFrom::Start(offset))?;
            if offset < received {
                let mut old = vec![0; bytes.len()];
                file.read_exact(&mut old)?;
                ensure!(old == bytes, "repeated chunk does not match");
            } else {
                space
                    .reserve(bytes.len() as u64)?
                    .writer(&mut file, bytes.len() as u64)
                    .write_all(&bytes)?;
                file.sync_all()?;
                sync_parent(&path)?;
            }
            Ok(tx)
        })
        .await??;
        if offset < received || state.wire_size.is_some() && end == 0 {
            return Ok(received);
        }
        let mut tx = tx;
        sqlx::query(
            "UPDATE modpack_upload_blob SET wire_size = $3, zip_profile = $4, received_size = $5
            WHERE publication_id = $1 AND sha1 = $2",
        )
        .bind(upload.publication_id)
        .bind(sha1.as_slice())
        .bind(wire_size)
        .bind(zip_profile)
        .bind(i64::try_from(end)?)
        .execute(&mut *tx)
        .await?;
        if end > received {
            activity(&mut tx, upload).await?;
        }
        tx.commit().await?;
        Ok(end)
    }

    /// The caller can reset a failed verification without extending the session lifetime.
    pub async fn reset(&self, upload: Upload, sha1: Digest) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        lock_upload(&mut tx, upload, sha1).await?;
        let state = progress(&mut tx, upload, sha1).await?;
        ensure!(!state.complete, "blob already registered");
        sqlx::query(
            "UPDATE modpack_upload_blob SET received_size = 0, wire_size = NULL, zip_profile = NULL
            WHERE publication_id = $1 AND sha1 = $2",
        )
        .bind(upload.publication_id)
        .bind(sha1.as_slice())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn finish(
        &self,
        upload: Upload,
        sha1: Digest,
        compress: bool,
        baseline: Option<Baseline>,
    ) -> Result<()> {
        let worker = self.workers.clone().acquire_owned().await?;
        let mut db = self.pool.acquire().await?;
        // Session locks cover encoding outside the registration transaction. Closing the
        // connection on every exit also releases them when the request is cancelled.
        db.close_on_drop();
        sqlx::query(
            "SELECT pg_advisory_lock_shared(192673, 1),
            pg_advisory_lock_shared(192674, hashtext($1::uuid::text)),
            pg_advisory_lock(192676, hashtext($1::uuid::text || encode($2, 'hex')))",
        )
        .bind(upload.publication_id)
        .bind(sha1.as_slice())
        .execute(&mut *db)
        .await?;
        let state = progress(&mut db, upload, sha1).await?;
        if state.complete {
            return Ok(());
        }
        ensure!(
            state.wire_size == Some(state.received_size),
            "incomplete upload"
        );
        let spec = FileSpec {
            sha1,
            raw_size: state.raw_size.try_into()?,
            zip_profile: state.zip_profile,
            compress,
        };
        let base = match baseline {
            Some(baseline) => self.base_for(&mut db, baseline, spec).await?,
            None => None,
        };
        let wire = self.staging(upload.publication_id).join(hex::encode(sha1));
        let store = self.clone();
        let (mut db, encoded, wire) = tokio::task::spawn_blocking(move || -> Result<_> {
            let _worker = worker;
            let len = wire.metadata()?.len();
            ensure!(
                len == state.received_size as u64,
                "staging file size differs from committed progress"
            );
            let encoded = store.encode(spec, &wire, base.as_ref())?;
            Ok((db, encoded, wire))
        })
        .await??;
        let mut tx = db.begin().await?;
        lock_blob(&mut tx, sha1).await?;
        if !self.reuse(&mut tx, upload, sha1, state.raw_size).await? {
            if let Some(base_sha1) = encoded.base {
                let available: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                    SELECT 1 FROM modpack_blob WHERE sha1 = $1 AND trashed_at IS NULL
                    AND codec IN (0, 1) AND zip_profile IS NOT DISTINCT FROM $2)",
                )
                .bind(base_sha1.as_slice())
                .bind(spec.zip_profile)
                .fetch_one(&mut *tx)
                .await?;
                ensure!(available, "delta base is no longer available");
            }
            let target = self.path(sha1, false);
            fs::create_dir_all(target.parent().unwrap())?;
            let source = encoded
                .file
                .as_ref()
                .map_or(wire.as_path(), |file| file.path());
            let file = OpenOptions::new().write(true).open(source)?;
            file.sync_all()?;
            let stored_size = i64::try_from(file.metadata()?.len())?;
            // Linking the synced file publishes it atomically, and fails if a competing
            // writer already installed this digest. Staging survives a failed transaction.
            fs::hard_link(source, &target)?;
            sync_parent(&target)?;
            sqlx::query("INSERT INTO modpack_blob (sha1, raw_size, content_size, stored_size, codec, zip_profile, base_sha1)
                VALUES ($1, $2, $3, $4, $5, $6, $7)")
                .bind(sha1.as_slice()).bind(state.raw_size).bind(i64::try_from(encoded.content_size)?)
                .bind(stored_size).bind(encoded.codec).bind(spec.zip_profile).bind(encoded.base.as_ref().map(|d| d.as_slice()))
                .execute(&mut *tx).await?;
            attach(&mut tx, upload, sha1).await?;
        }
        activity(&mut tx, upload).await?;
        tx.commit().await?;
        remove_file(&wire)?;
        Ok(())
    }

    async fn base_for(
        &self,
        db: &mut PgConnection,
        baseline: Baseline,
        spec: FileSpec,
    ) -> Result<Option<Blob>> {
        let digest: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT COALESCE(b.base_sha1, b.sha1)
            FROM modpack_rev r JOIN modpack_version v ON v.id = r.version_id
            JOIN modpack_file_entry e ON e.manifest_id = r.file_manifest_id
            JOIN modpack_blob b ON b.sha1 = e.blob_sha1
            WHERE v.modpack_id = $1 AND r.version_id = $2 AND r.id = $3 AND r.status = 'ready'
            AND e.path = $4 AND b.trashed_at IS NULL AND b.zip_profile IS NOT DISTINCT FROM $5",
        )
        .bind(baseline.modpack_id)
        .bind(baseline.version_id)
        .bind(baseline.rev_id)
        .bind(baseline.path)
        .bind(spec.zip_profile)
        .fetch_optional(&mut *db)
        .await?;
        let Some(digest) = digest else {
            return Ok(None);
        };
        if digest == spec.sha1 {
            return Ok(None);
        }
        sqlx::query("SELECT pg_advisory_lock_shared(192677, hashtext(encode($1, 'hex')))")
            .bind(&digest)
            .execute(&mut *db)
            .await?;
        let blob = lookup(db, digest.as_slice().try_into()?).await?;
        Ok(blob.filter(|b| {
            b.trashed_at.is_none() && b.codec != DELTA && b.zip_profile == spec.zip_profile
        }))
    }
}
