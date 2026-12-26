use super::*;
use rdi_modpack_archive::zip_profile;
use sha1::{Digest as _, Sha1};
use std::io::Cursor;
use std::time::Duration;

async fn setup(pool: &PgPool) -> Result<(tempfile::TempDir, BlobStore)> {
    sqlx::query("CREATE TABLE account (id UUID PRIMARY KEY DEFAULT uuidv7())")
        .execute(pool)
        .await?;
    sqlx::migrate!("./migrations").run(pool).await?;
    let dir = tempfile::tempdir()?;
    let store = BlobStore::open(
        pool.clone(),
        &dm_config::Modpack {
            data_dir: dir.path().into(),
            min_free_mib: 0,
            ..Default::default()
        },
    )?;
    Ok((dir, store))
}

async fn session(pool: &PgPool, data: &[u8]) -> Result<(Upload, Digest)> {
    let sha1: Digest = Sha1::digest(data).into();
    let uploader_id: Uuid = sqlx::query_scalar("INSERT INTO account DEFAULT VALUES RETURNING id")
        .fetch_one(pool)
        .await?;
    let publication_id: Uuid = sqlx::query_scalar(
        "INSERT INTO modpack_upload_session (uploader_id, request_sha256)
        VALUES ($1, sha256(''::bytea)) RETURNING publication_id",
    )
    .bind(uploader_id)
    .fetch_one(pool)
    .await?;
    sqlx::query(
        "INSERT INTO modpack_upload_blob (publication_id, sha1, raw_size) VALUES ($1, $2, $3)",
    )
    .bind(publication_id)
    .bind(sha1.as_slice())
    .bind(data.len() as i64)
    .execute(pool)
    .await?;
    Ok((
        Upload {
            publication_id,
            uploader_id,
        },
        sha1,
    ))
}

async fn download(store: &BlobStore, sha1: Digest) -> Result<(Option<i16>, Vec<u8>)> {
    let mut file = tempfile::tempfile()?;
    let profile = store.read(sha1, file.try_clone()?).await?;
    use std::io::{Read, Seek};
    file.rewind()?;
    let mut output = Vec::new();
    file.read_to_end(&mut output)?;
    Ok((profile, output))
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn resume_without_extending_replays(pool: PgPool) -> Result<()> {
    let (dir, store) = setup(&pool).await?;
    let data = b"minecraft";
    let (upload, sha1) = session(&pool, data).await?;
    assert_eq!(store.missing(upload).await?, [sha1]);
    let size = data.len() as u64;
    assert_eq!(
        store
            .append(upload, sha1, 0, size, None, data[..4].to_vec())
            .await?,
        4
    );
    let path = store.staging(upload.publication_id).join(hex::encode(sha1));
    OpenOptions::new()
        .append(true)
        .open(path)?
        .write_all(b"uncommitted")?;
    drop(store);
    let store = BlobStore::open(
        pool.clone(),
        &dm_config::Modpack {
            data_dir: dir.path().into(),
            min_free_mib: 0,
            ..Default::default()
        },
    )?;
    sqlx::query("UPDATE modpack_upload_session SET last_activity_at = now() - interval '23 hours'")
        .execute(&pool)
        .await?;
    assert_eq!(store.progress(upload, sha1).await?, 4);
    assert_eq!(
        store
            .append(upload, sha1, 0, size, None, data[..4].to_vec())
            .await?,
        4
    );
    let unchanged: bool = sqlx::query_scalar(
        "SELECT last_activity_at < now() - interval '22 hours' FROM modpack_upload_session",
    )
    .fetch_one(&pool)
    .await?;
    assert!(unchanged);
    assert!(
        store
            .append(upload, sha1, 0, size, None, b"wrong".to_vec())
            .await
            .is_err()
    );
    assert!(
        store
            .append(upload, sha1, 5, size, None, data[5..].to_vec())
            .await
            .is_err()
    );
    assert!(
        store
            .progress(
                Upload {
                    uploader_id: Uuid::now_v7(),
                    ..upload
                },
                sha1
            )
            .await
            .is_err()
    );
    store
        .append(upload, sha1, 4, size, None, data[4..].to_vec())
        .await?;
    store.finish(upload, sha1, false, None).await?;
    assert_eq!(download(&store, sha1).await?, (None, data.to_vec()));
    assert!(store.missing(upload).await?.is_empty());
    assert!(store.verify_recovery().await?.is_empty());
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn deduplicate_verify_and_gc(pool: PgPool) -> Result<()> {
    let (_dir, store) = setup(&pool).await?;
    let data = vec![b'a'; 128 * 1024];
    let (one, sha1) = session(&pool, &data).await?;
    let (two, _) = session(&pool, &data).await?;
    let size = data.len() as u64;
    store.append(one, sha1, 0, size, None, data.clone()).await?;
    store.append(two, sha1, 0, size, None, data.clone()).await?;
    let (a, b) = tokio::join!(
        store.finish(one, sha1, true, None),
        store.finish(two, sha1, true, None)
    );
    a?;
    b?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM modpack_upload_blob WHERE blob_sha1 IS NOT NULL")
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 2);
    let codec: i16 = sqlx::query_scalar("SELECT codec FROM modpack_blob")
        .fetch_one(&pool)
        .await?;
    assert_eq!(codec, ZSTD);
    sqlx::query("UPDATE modpack_blob SET created_at = now() - interval '25 hours'")
        .execute(&pool)
        .await?;
    assert_eq!(store.collect().await?.trashed, 0);
    sqlx::query("UPDATE modpack_upload_session SET last_activity_at = now() - interval '24 hours'")
        .execute(&pool)
        .await?;
    let result = store.collect().await?;
    assert_eq!((result.sessions, result.trashed), (2, 1));
    assert!(store.read(sha1, io::sink()).await.is_err());
    let trash = store.path(sha1, true);
    let live = store.path(sha1, false);
    move_file(&trash, &live)?;
    let (again, _) = session(&pool, &data).await?;
    assert!(store.missing(again).await?.is_empty());
    assert_eq!(download(&store, sha1).await?, (None, data));
    sqlx::query("UPDATE modpack_upload_session SET last_activity_at = now() - interval '25 hours'")
        .execute(&pool)
        .await?;
    assert_eq!(store.collect().await?.trashed, 1);
    sqlx::query("UPDATE modpack_blob SET trashed_at = now() - interval '168 hours'")
        .execute(&pool)
        .await?;
    remove_file(&trash)?;
    assert_eq!(store.collect().await?.purged, 1);
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn reject_corruption_and_recover_missing_staging(pool: PgPool) -> Result<()> {
    let (_dir, store) = setup(&pool).await?;
    let (upload, sha1) = session(&pool, b"abcd").await?;
    store
        .append(upload, sha1, 0, 4, None, b"efgh".to_vec())
        .await?;
    assert!(store.finish(upload, sha1, false, None).await.is_err());
    assert!(!store.path(sha1, false).exists());
    store.reset(upload, sha1).await?;
    store
        .append(upload, sha1, 0, 4, None, b"abcd".to_vec())
        .await?;
    store.finish(upload, sha1, false, None).await?;
    let (partial, other) = session(&pool, b"efgh").await?;
    store
        .append(partial, other, 0, 4, None, b"ef".to_vec())
        .await?;
    fs::remove_dir_all(store.staging(partial.publication_id))?;
    fs::write(store.path(sha1, false), b"efgh")?;
    let damage = store.verify_recovery().await?;
    assert_eq!(damage.len(), 1);
    assert_eq!(damage[0].sha1, sha1);
    assert!(store.progress(partial, other).await.is_err());
    assert!(store.read(sha1, io::sink()).await.is_err());
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn backup_releases_write_barrier_on_failure_and_timeout(pool: PgPool) -> Result<()> {
    let (_dir, store) = setup(&pool).await?;
    let timeout = Duration::from_secs(2);
    assert!(
        store
            .with_backup::<()>(timeout, async { anyhow::bail!("snapshot failed") })
            .await
            .is_err()
    );
    assert!(
        store
            .with_backup(
                Duration::from_millis(50),
                std::future::pending::<Result<()>>()
            )
            .await
            .is_err()
    );
    let (upload, sha1) = session(&pool, b"abc").await?;
    tokio::time::timeout(
        timeout,
        store.append(upload, sha1, 0, 3, None, b"abc".to_vec()),
    )
    .await??;
    Ok(())
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn archive_transport_and_installation_hash(pool: PgPool) -> Result<()> {
    let (_dir, store) = setup(&pool).await?;
    let mut source = [0; 22];
    source[..4].copy_from_slice(b"PK\x05\x06");
    let mut normalized = Vec::new();
    zip_profile::normalize(Cursor::new(source), &mut normalized, 1024)?;
    let mut install = Vec::new();
    zip_profile::install(Cursor::new(&normalized), &mut install, 1024)?;
    let mut wire = Vec::new();
    zip_profile::compress(normalized.as_slice(), &mut wire, 1024)?;
    let (upload, sha1) = session(&pool, &install).await?;
    store
        .append(upload, sha1, 0, wire.len() as u64, Some(1), wire)
        .await?;
    store.finish(upload, sha1, false, None).await?;
    let (profile, wire) = download(&store, sha1).await?;
    assert_eq!(profile, Some(1));
    let mut decoded = Vec::new();
    zip_profile::decompress(wire.as_slice(), &mut decoded, 1024)?;
    assert_eq!(decoded, normalized);
    Ok(())
}

#[tokio::test]
async fn delta_roundtrip_and_reject_invalid_base() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = PgPool::connect_lazy("postgres://localhost/unused")?;
    let store = BlobStore::open(
        pool,
        &dm_config::Modpack {
            data_dir: dir.path().into(),
            min_free_mib: 0,
            ..Default::default()
        },
    )?;
    let mut data = vec![0; 8 * 1024 * 1024 + 128];
    let mut seed = 7_u32;
    for byte in &mut data {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *byte = (seed >> 24) as u8;
    }
    let base_id: Digest = Sha1::digest(&data).into();
    let path = store.path(base_id, false);
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(&path, &data)?;
    let size = data.len() as i64;
    let base = Blob {
        sha1: base_id.to_vec(),
        raw_size: size,
        content_size: size,
        stored_size: size,
        codec: RAW,
        zip_profile: None,
        base_sha1: None,
        trashed_at: None,
    };
    data[8 * 1024 * 1024 - 1] = 0;
    let sha1: Digest = Sha1::digest(&data).into();
    let spec = FileSpec {
        sha1,
        raw_size: size as u64,
        zip_profile: None,
        compress: true,
    };
    let wire = dir.path().join("wire");
    fs::write(&wire, &data)?;
    let encoded = store.encode(spec, &wire, Some(&base))?;
    assert_eq!(encoded.codec, DELTA);
    assert_eq!(encoded.base, Some(base_id));
    let delta = encoded.file.unwrap();
    let delta_blob = Blob {
        sha1: sha1.to_vec(),
        raw_size: size,
        content_size: size,
        stored_size: delta.as_file().metadata()?.len() as i64,
        codec: DELTA,
        base_sha1: Some(base_id.to_vec()),
        zip_profile: None,
        trashed_at: None,
    };
    store.verify_blob(&delta_blob, Some(&base), delta.path())?;
    assert!(
        store
            .verify_blob(&delta_blob, Some(&delta_blob), delta.path())
            .is_err()
    );
    fs::write(&path, vec![0; data.len()])?;
    assert!(
        store
            .verify_blob(&delta_blob, Some(&base), delta.path())
            .is_err()
    );
    Ok(())
}
