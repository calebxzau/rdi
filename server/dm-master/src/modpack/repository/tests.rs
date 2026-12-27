use super::*;

const ACCOUNT: &str = include_str!(
    "../../../../master/src/main/resources/db/migration/V1__create_account_schema.sql"
);
const GRANTS: &str = include_str!("../../../../dm-deploy/grant-startup.sql");

async fn account(pool: &PgPool) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO account (id, name, qq, pwd, msid)
        SELECT uuidv7(), uuidv7()::text, (10000 + count(*))::text, 'testonly', uuidv7()
        FROM account RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn setup(pool: &PgPool) -> (PgModpackRepo, Uuid, Uuid) {
    sqlx::raw_sql(ACCOUNT).execute(pool).await.unwrap();
    sqlx::raw_sql("CREATE VIEW modpack_upload_eligibility AS SELECT id, msid IS NOT NULL AS has_msid FROM account")
        .execute(pool).await.unwrap();
    sqlx::migrate!("./migrations").run(pool).await.unwrap();
    let owner = account(pool).await;
    let admin = account(pool).await;
    (
        PgModpackRepo::new(pool.clone(), HashSet::from([admin])),
        owner,
        admin,
    )
}

fn draft(name: &str) -> Publication {
    Publication {
        metadata: None,
        publication_id: Uuid::now_v7(),
        request_digest: [42; 20],
        target: Target::NewPack {
            name: name.into(),
            visibility: Visibility::Unlisted,
        },
        version_name: "1.0".into(),
        changelog: String::new(),
        loader_version: "21.1.265".into(),
        note: String::new(),
        platform: Vec::new(),
        files: Vec::new(),
    }
}

async fn prepare(repo: &PgModpackRepo, actor: Uuid, request: &Publication) -> Result<Preflight> {
    let manifest = Manifest::new(request)?;
    repo.preflight_digest(
        actor,
        request.publication_id,
        &request.target,
        &request.version_name,
        &request.request_digest,
        &manifest.upload.files,
    )
    .await
}

async fn publish(repo: &PgModpackRepo, actor: Uuid, request: &Publication) -> Receipt {
    prepare(repo, actor, request).await.unwrap();
    repo.submit(actor, request).await.unwrap();
    repo.finish(request.publication_id, Ok(())).await.unwrap()
}

fn revision(receipt: &Receipt) -> Revision {
    Revision {
        modpack_id: receipt.modpack_id,
        version_id: receipt.version_id,
        rev_id: receipt.rev_id,
    }
}

fn update(base: &Receipt, request: &Publication) -> Publication {
    Publication {
        publication_id: Uuid::now_v7(),
        target: Target::Revision {
            modpack_id: base.modpack_id,
            version_id: base.version_id,
            expected_latest: Some(base.rev_id),
            base_rev: Some(base.rev_id),
        },
        ..request.clone()
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn upgrade_legacy_host_and_check_grants(pool: PgPool) {
    sqlx::raw_sql(ACCOUNT).execute(&pool).await.unwrap();
    let owner = account(&pool).await;
    sqlx::raw_sql(include_str!("../../../migrations/0001_init.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0002_world_v3.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let host: Uuid = sqlx::query_scalar(
        "INSERT INTO host (creator_id,last_host_id,name,modpack_id,pack_ver)
        VALUES ($1,$1,'legacy',uuidv7(),'1.0') RETURNING id",
    )
    .bind(owner)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0003_modpack_v2.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0004_host_modpack_v2.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0005_host_visibility.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let row: (Option<Uuid>, Option<i32>, String, bool) = sqlx::query_as(
        "UPDATE host SET name = 'renamed'
        WHERE id = $1 RETURNING modpack_version_id, modpack_rev_id, pack_ver, is_public",
    )
    .bind(host)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, (None, None, "1.0".into(), false));
    for column in ["modpack_version_id = uuidv7()", "modpack_rev_id = 1"] {
        assert!(
            sqlx::query(&format!("UPDATE host SET {column} WHERE id = $1"))
                .bind(host)
                .execute(&pool)
                .await
                .is_err()
        );
    }
    // Test the production grant script with a disposable role and roll back all changes.
    let mut tx = pool.begin().await.unwrap();
    let role = format!("dm_test_{}", Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE ROLE {role} LOGIN"))
        .execute(&mut *tx)
        .await
        .unwrap();
    let grants = GRANTS
        .replace("rdi_dm", &role)
        .replace("BEGIN;", "")
        .replace("COMMIT;", "");
    // The existing DM tables have a different owner. The ownership guard must reject them.
    let mut savepoint = sqlx::Acquire::begin(&mut tx).await.unwrap();
    let error = sqlx::raw_sql(&grants)
        .execute(&mut *savepoint)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("must own"));
    savepoint.rollback().await.unwrap();
    sqlx::query("DROP SCHEMA public CASCADE")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("CREATE SCHEMA public")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(ACCOUNT).execute(&mut *tx).await.unwrap();
    sqlx::raw_sql(&grants).execute(&mut *tx).await.unwrap();
    sqlx::query(&format!("SET LOCAL ROLE {role}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0001_init.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0002_world_v3.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0003_modpack_v2.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../../../migrations/0004_host_modpack_v2.sql"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id,has_msid FROM modpack_upload_eligibility")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert!(
        sqlx::query("SELECT msid FROM account")
            .execute(&mut *tx)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn platform_hashes(pool: PgPool) {
    setup(&pool).await;
    let id: Uuid =
        sqlx::query_scalar("INSERT INTO modpack_content_snapshot DEFAULT VALUES RETURNING id")
            .fetch_one(&pool)
            .await
            .unwrap();
    let cases = [
        ("curseforge", "0".into(), true),
        ("curseforge", "4294967295".into(), true),
        ("curseforge", "4294967296".into(), false),
        ("curseforge", "-1".into(), false),
        ("curseforge", "a".repeat(40), false),
        ("modrinth", "a".repeat(40), true),
        ("modrinth", "A".repeat(40), false),
        ("modrinth", "a".repeat(64), false),
        ("github", "f".repeat(64), true),
        ("github", "a".repeat(40), false),
    ];
    for (platform, hash, valid) in cases {
        let result = sqlx::query("INSERT INTO modpack_content_item
            (snapshot_id, platform, type, project_id, file_id, slug, hash, file_size, target_path)
            VALUES ($1,$2,'mod','owner/repo',uuidv7()::text || '/file.jar','mod',$3,1,'mods/file.jar')")
            .bind(id).bind(platform).bind(&hash).execute(&pool).await;
        assert_eq!(result.is_ok(), valid, "{platform} {hash}: {result:?}");
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn publish_races_and_replay(pool: PgPool) {
    let (repo, actor, _) = setup(&pool).await;
    let other = account(&pool).await;
    let draft_a = draft("Alpha");
    let draft_b = draft(" alpha ");
    prepare(&repo, actor, &draft_a).await.unwrap();
    prepare(&repo, other, &draft_b).await.unwrap();
    let (a, b) = tokio::join!(repo.submit(actor, &draft_a), repo.submit(actor, &draft_a));
    assert_eq!(a.unwrap(), b.unwrap());
    repo.submit(other, &draft_b).await.unwrap();
    let (a, b) = tokio::join!(
        repo.finish(draft_a.publication_id, Ok(())),
        repo.finish(draft_b.publication_id, Ok(()))
    );
    let records = [a.unwrap(), b.unwrap()];
    assert_eq!(records.iter().filter(|r| r.status == "ready").count(), 1);
    let failed = records.iter().find(|r| r.status == "failed").unwrap();
    assert_eq!(failed.fail_reason.as_deref(), Some("name_taken"));
    let owner = records.iter().find(|r| r.status == "ready").unwrap();
    assert!(matches!(
        prepare(&repo, other, &draft("Alpha")).await,
        Err(Error::NameTaken)
    ));
    assert!(matches!(
        repo.submit(other, &draft_a).await,
        Err(Error::PublicationMismatch)
    ));
    let mut changed = draft_a.clone();
    changed.note = "altered".into();
    assert!(matches!(
        repo.submit(actor, &changed).await,
        Err(Error::PublicationMismatch)
    ));
    assert_eq!(
        repo.finish(failed.publication_id, Ok(())).await.unwrap(),
        *failed
    );
    assert_eq!(
        repo.finish(owner.publication_id, Err("late callback"))
            .await
            .unwrap(),
        *owner
    );
    let status: String = sqlx::query_scalar("SELECT status FROM modpack WHERE id = $1")
        .bind(owner.modpack_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "unlisted");
    assert!(matches!(
        repo.check_target(
            other,
            &Target::NewVersion {
                modpack_id: failed.modpack_id
            },
            "2.0"
        )
        .await,
        Err(Error::NotFound)
    ));
    sqlx::query("DELETE FROM modpack_upload_session WHERE publication_id = $1")
        .bind(draft_a.publication_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(repo.submit(actor, &draft_a).await.unwrap(), records[0]);
    assert!(
        repo.receipt(other, draft_a.publication_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn quota_first_release_and_failed_reuse(pool: PgPool) {
    let (repo, owner, _) = setup(&pool).await;
    sqlx::query(
        "INSERT INTO modpack(owner_id,name,status)
        SELECT $1, i::text, 'listed' FROM generate_series(1,9) i",
    )
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    let a = draft("first");
    let b = draft("second");
    let failed = draft("failed");
    prepare(&repo, owner, &failed).await.unwrap();
    repo.submit(owner, &failed).await.unwrap();
    repo.finish(failed.publication_id, Err("platform unavailable"))
        .await
        .unwrap();
    prepare(&repo, owner, &a).await.unwrap();
    prepare(&repo, owner, &b).await.unwrap();
    repo.submit(owner, &a).await.unwrap();
    repo.submit(owner, &b).await.unwrap();
    let (a, b) = tokio::join!(
        repo.finish(a.publication_id, Ok(())),
        repo.finish(b.publication_id, Ok(()))
    );
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(results.iter().filter(|r| r.status == "ready").count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| r.fail_reason.as_deref() == Some("quota_exceeded"))
            .count(),
        1
    );
    let other = account(&pool).await;
    let success = publish(&repo, other, &draft("failed")).await;
    assert_eq!(success.status, "ready");
    assert_eq!(repo.submit(owner, &failed).await.unwrap().status, "failed");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn contributor_revision_and_default_selection(pool: PgPool) {
    let (repo, owner, _) = setup(&pool).await;
    let contributor = account(&pool).await;
    let maintainer = account(&pool).await;
    let first = draft("pack");
    let pack = publish(&repo, owner, &first).await;
    let mut second = draft("pack");
    second.target = Target::NewVersion {
        modpack_id: pack.modpack_id,
    };
    second.version_name = "2.0".into();
    prepare(&repo, owner, &second).await.unwrap();
    let failed = repo.submit(owner, &second).await.unwrap();
    repo.finish(second.publication_id, Err("invalid platform file"))
        .await
        .unwrap();
    second.publication_id = Uuid::now_v7();
    second.changelog = "new contributor".into();
    let released = publish(&repo, contributor, &second).await;
    assert_eq!(failed.version_id, released.version_id);
    assert_eq!(released.rev_id, 2);
    let change = update(&released, &second);
    assert!(matches!(
        prepare(&repo, maintainer, &change).await,
        Err(Error::Forbidden)
    ));
    repo.set_maintainer(owner, pack.modpack_id, maintainer, true)
        .await
        .unwrap();
    prepare(&repo, maintainer, &change).await.unwrap();
    repo.set_maintainer(owner, pack.modpack_id, maintainer, false)
        .await
        .unwrap();
    assert!(matches!(
        repo.submit(maintainer, &change).await,
        Err(Error::Forbidden)
    ));
    repo.set_maintainer(owner, pack.modpack_id, maintainer, true)
        .await
        .unwrap();
    let changed = publish(&repo, maintainer, &change).await;
    assert_eq!(changed.rev_id, 3);
    let fixed = update(&changed, &change);
    prepare(&repo, contributor, &fixed).await.unwrap();
    repo.set_contributions(owner, pack.modpack_id, false)
        .await
        .unwrap();
    assert!(matches!(
        repo.submit(contributor, &fixed).await,
        Err(Error::Forbidden)
    ));
    repo.set_contributions(owner, pack.modpack_id, true)
        .await
        .unwrap();
    sqlx::query("UPDATE account SET msid = NULL WHERE id = $1")
        .bind(contributor)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        repo.submit(contributor, &fixed).await,
        Err(Error::Forbidden)
    ));
    sqlx::query("UPDATE account SET msid = uuidv7() WHERE id = $1")
        .bind(contributor)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(publish(&repo, contributor, &fixed).await.rev_id, 4);
    let older = publish(&repo, owner, &update(&pack, &first)).await;
    assert_eq!(older.rev_id, 2);
    let default = repo.resolve(pack.modpack_id, None, None).await.unwrap();
    assert_eq!(default.rev_id, 4);
    assert_eq!(default.version_uploader_id, contributor);
    assert_eq!(default.version_id, released.version_id);
    assert!(matches!(
        prepare(&repo, owner, &update(&released, &second)).await,
        Err(Error::StaleRevision)
    ));
    assert!(matches!(
        repo.yank(maintainer, pack.modpack_id, released.version_id, None)
            .await,
        Err(Error::Forbidden)
    ));
    repo.yank(owner, pack.modpack_id, released.version_id, None)
        .await
        .unwrap();
    assert_eq!(
        repo.resolve(pack.modpack_id, None, None)
            .await
            .unwrap()
            .version_id,
        pack.version_id
    );
    assert!(matches!(
        prepare(
            &repo,
            owner,
            &Publication {
                publication_id: Uuid::now_v7(),
                ..second
            }
        )
        .await,
        Err(Error::VersionExists)
    ));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn concurrent_revisions_and_retention(pool: PgPool) {
    let (repo, owner, _) = setup(&pool).await;
    let first = draft("pack");
    let baseline = publish(&repo, owner, &first).await;
    let a = update(&baseline, &first);
    let b = update(&baseline, &first);
    prepare(&repo, owner, &a).await.unwrap();
    prepare(&repo, owner, &b).await.unwrap();
    let (a, b) = tokio::join!(repo.submit(owner, &a), repo.submit(owner, &b));
    let records = [a, b];
    assert_eq!(
        records
            .iter()
            .filter(|r| matches!(r, Err(Error::Building)))
            .count(),
        1
    );
    let accepted = records.iter().find_map(|r| r.as_ref().ok()).unwrap();
    assert_eq!(accepted.rev_id, 2);
    repo.finish(accepted.publication_id, Err("invalid content"))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE modpack_rev SET failed_at = clock_timestamp() - interval '167 hours'
        WHERE publication_id = $1",
    )
    .bind(accepted.publication_id)
    .execute(&pool)
    .await
    .unwrap();
    repo.cleanup().await.unwrap();
    let retained: bool = sqlx::query_scalar(
        "SELECT file_manifest_id IS NOT NULL FROM modpack_rev WHERE publication_id = $1",
    )
    .bind(accepted.publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(retained);
    sqlx::query(
        "UPDATE modpack_rev SET failed_at = clock_timestamp() - interval '168 hours'
        WHERE publication_id = $1",
    )
    .bind(accepted.publication_id)
    .execute(&pool)
    .await
    .unwrap();
    repo.cleanup().await.unwrap();
    repo.cleanup().await.unwrap();
    let cleared: bool = sqlx::query_scalar(
        "SELECT file_manifest_id IS NULL AND content_snapshot_id IS NULL
        FROM modpack_rev WHERE publication_id = $1",
    )
    .bind(accepted.publication_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(cleared);
    assert_eq!(
        publish(&repo, owner, &update(&baseline, &first))
            .await
            .rev_id,
        3
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn snapshot_reuse_and_upload_guards(pool: PgPool) {
    let (repo, owner, admin) = setup(&pool).await;
    let mut first = draft("pack");
    let blob = [10u8; 20];
    first.files = vec![
        OverlayFile {
            path: "config/a".into(),
            sha1: hex::encode(blob),
            raw_size: DEFAULT_LIMIT / 2,
            policy: "managed".into(),
        },
        OverlayFile {
            path: "config/b".into(),
            sha1: hex::encode(blob),
            raw_size: DEFAULT_LIMIT / 2,
            policy: "managed".into(),
        },
    ];
    first.platform.push(PlatformItem {
        platform: "modrinth".into(),
        r#type: "mod".into(),
        project_id: "a".into(),
        file_id: "b".into(),
        slug: "m".into(),
        hash: "a".repeat(40),
        file_size: 10,
        required: true,
        target_path: "mods/m.jar".into(),
    });
    prepare(&repo, owner, &first).await.unwrap();
    assert!(matches!(
        repo.submit(owner, &first).await,
        Err(Error::MissingBlob)
    ));
    let mut collision = first.clone();
    collision.files[0].path = "MODS/M.JAR".into();
    assert!(matches!(
        repo.submit(owner, &collision).await,
        Err(Error::Invalid(_))
    ));
    sqlx::query(
        "INSERT INTO modpack_blob (sha1,raw_size,content_size,stored_size,codec)
        VALUES ($1,$2,$2,$2,0)",
    )
    .bind(blob.to_vec())
    .bind(DEFAULT_LIMIT / 2)
    .execute(&pool)
    .await
    .unwrap();
    let registered =
        sqlx::query("UPDATE modpack_upload_blob SET blob_sha1 = sha1 WHERE publication_id = $1")
            .bind(first.publication_id)
            .execute(&pool)
            .await
            .unwrap();
    assert_eq!(registered.rows_affected(), 1);
    let original = publish(&repo, owner, &first).await;
    let current = repo.resolve(original.modpack_id, None, None).await.unwrap();
    let (platform, files) = repo.content(&current).await.unwrap();
    assert!(platform == first.platform && files == first.files);
    let (count, total, digest): (i32, i64, Vec<u8>) = sqlx::query_as(
        "SELECT file_count, total_raw_size, manifest_sha1
        FROM modpack_file_manifest WHERE id = $1",
    )
    .bind(current.file_manifest_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (count, total, digest),
        (2, DEFAULT_LIMIT, Manifest::new(&first).unwrap().sha1)
    );
    let mut updated = update(&original, &first);
    updated.platform[0].file_id = "c".into();
    prepare(&repo, owner, &updated).await.unwrap();
    sqlx::query("UPDATE modpack_upload_blob SET blob_sha1 = sha1 WHERE publication_id = $1")
        .bind(updated.publication_id)
        .execute(&pool)
        .await
        .unwrap();
    let next = publish(&repo, owner, &updated).await;
    let changed = repo.resolve(next.modpack_id, None, None).await.unwrap();
    assert_eq!(current.file_manifest_id, changed.file_manifest_id);
    assert_ne!(current.content_snapshot_id, changed.content_snapshot_id);
    let mut large = update(&next, &first);
    large.files.push(OverlayFile {
        path: "config/c".into(),
        sha1: hex::encode(blob),
        raw_size: DEFAULT_LIMIT / 2,
        policy: "managed".into(),
    });
    assert!(matches!(
        prepare(&repo, owner, &large).await,
        Err(Error::QuotaExceeded)
    ));
    let upload = Manifest::new(&large).unwrap().upload;
    repo.preflight_with_approval(
        admin,
        upload.total,
        owner,
        large.publication_id,
        &large.target,
        &large.version_name,
        &large.request_digest,
        &upload.files,
    )
    .await
    .unwrap();
    assert_eq!(
        repo.upload_limit(owner, large.publication_id)
            .await
            .unwrap(),
        upload.total
    );
    large.request_digest = [7; 20];
    assert!(matches!(
        prepare(&repo, owner, &large).await,
        Err(Error::PublicationMismatch)
    ));
    large.request_digest = [42; 20];
    sqlx::query("UPDATE modpack_upload_session SET last_activity_at = clock_timestamp() - interval '24 hours'
        WHERE publication_id = $1").bind(large.publication_id).execute(&pool).await.unwrap();
    assert!(matches!(
        repo.submit(owner, &large).await,
        Err(Error::SessionExpired)
    ));
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn host_binding_blocks_purge(pool: PgPool) {
    let (repo, owner, admin) = setup(&pool).await;
    let first = draft("pack");
    let receipt = publish(&repo, owner, &first).await;
    let target = revision(&receipt);
    let mut tx = pool.begin().await.unwrap();
    let binding = lock_host_revision(&mut tx, target).await.unwrap();
    let host: Uuid = sqlx::query_scalar(
        "INSERT INTO host (creator_id,last_host_id,name,modpack_id,pack_ver,
        modpack_version_id,modpack_rev_id) VALUES ($1,$1,'host',$2,$3,$4,$5) RETURNING id",
    )
    .bind(owner)
    .bind(target.modpack_id)
    .bind(binding.version_name)
    .bind(target.version_id)
    .bind(target.rev_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    sqlx::query("INSERT INTO host_member(host_id,account_id,role) VALUES ($1,$2,'OWNER')")
        .bind(host)
        .bind(owner)
        .execute(&mut *tx)
        .await
        .unwrap();
    let (purge, commit) = tokio::join!(repo.purge(admin, target), tx.commit());
    commit.unwrap();
    assert!(matches!(purge, Err(Error::HostBound)));
    assert!(
        sqlx::query("UPDATE host SET modpack_id = uuidv7() WHERE id = $1")
            .bind(host)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE host SET modpack_rev_id = 99 WHERE id = $1")
            .bind(host)
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("DELETE FROM modpack_rev WHERE version_id = $1")
            .bind(target.version_id)
            .execute(&pool)
            .await
            .is_err()
    );
    let updated = publish(&repo, owner, &update(&receipt, &first)).await;
    assert_eq!(updated.rev_id, 2);
    assert!(repo.host_installation(host, admin).await.is_err());
    let host_admin = account(&pool).await;
    let elevated = repo
        .clone()
        .with_host_admins(HashSet::from([host_admin]).into());
    assert!(!elevated.is_admin(host_admin));
    assert!(repo.host_installation(host, host_admin).await.is_err());
    assert_eq!(
        elevated
            .host_installation(host, host_admin)
            .await
            .unwrap()
            .rev_id,
        1
    );
    sqlx::query("UPDATE host SET is_public = true WHERE id = $1")
        .bind(host)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(repo.host_installation(host, admin).await.unwrap().rev_id, 1);
    repo.yank(
        owner,
        target.modpack_id,
        target.version_id,
        Some(target.rev_id),
    )
    .await
    .unwrap();
    assert_eq!(repo.host_installation(host, owner).await.unwrap().rev_id, 1);
    assert!(repo.host_installation(host, admin).await.is_err());
    assert_eq!(
        elevated
            .host_installation(host, host_admin)
            .await
            .unwrap()
            .rev_id,
        1
    );
    assert!(repo.host_installation(host, host_admin).await.is_err());
    repo.block(admin, target).await.unwrap();
    assert!(elevated.host_installation(host, host_admin).await.is_err());
    assert!(repo.host_installation(host, owner).await.is_err());
    assert!(repo.host_installation(host, admin).await.is_err());
    assert!(matches!(
        repo.purge(owner, target).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        repo.purge(admin, target).await,
        Err(Error::HostBound)
    ));
    sqlx::query("DELETE FROM host WHERE id = $1")
        .bind(host)
        .execute(&pool)
        .await
        .unwrap();
    repo.purge(admin, target).await.unwrap();
    assert_eq!(repo.submit(owner, &first).await.unwrap().status, "purged");
    let mut tx = pool.begin().await.unwrap();
    assert!(
        matches!(lock_host_revision(&mut tx,target).await,Err(Error::Unavailable(s)) if s == "purged")
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires an isolated local PostgreSQL 18 test server"]
async fn metadata_permission_and_name_conflicts_are_atomic(pool: PgPool) {
    let (repo, owner, admin) = setup(&pool).await;
    let other = account(&pool).await;
    let id = publish(&repo, owner, &draft("original")).await.modpack_id;
    publish(&repo, other, &draft("occupied")).await;
    repo.set_maintainer(owner, id, other, true).await.unwrap();
    let mut patch = rdi_modpack::PackInfo {
        name: Some(" OCCUPIED ".to_owned()),
        summary: Some("edited".to_owned()),
        ..Default::default()
    };
    assert!(matches!(
        repo.set_info(other, id, &patch).await,
        Err(Error::Forbidden)
    ));
    assert!(matches!(
        repo.set_info(owner, id, &patch).await,
        Err(Error::NameTaken)
    ));
    let name_and_summary = || {
        sqlx::query_as::<_, (String, String)>("SELECT name,summary FROM modpack WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
    };
    assert_eq!(
        name_and_summary().await.unwrap(),
        ("original".to_owned(), String::new())
    );
    patch.name = Some("renamed".to_owned());
    repo.set_info(admin, id, &patch).await.unwrap();
    assert_eq!(
        name_and_summary().await.unwrap(),
        ("renamed".to_owned(), "edited".to_owned())
    );
}
