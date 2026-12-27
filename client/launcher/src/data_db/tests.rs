use super::*;
use crate::test_dir::TestDir;

#[test]
fn pack_files_reject_credentials_and_database_journals_but_preserve_mod_data() -> Result<()> {
    let dir = TestDir::new("pack-credentials");
    let file = path(&dir);
    initialize(&file)?;
    for name in ["data.db", "data.db-shm", "data.db-wal", "data.db-journal", "local_credentials.json",
                 "msa_sessions.json", "msa_game_sessions.json"] {
        assert!(check_pack_file(&dir.join(name)).is_err(), "{name}");
    }
    let copy = dir.join("data.db.bak");
    std::fs::copy(&file, &copy)?;
    assert!(check_pack_file(&copy).is_err());
    let other = dir.join("mod");
    std::fs::create_dir(&other)?;
    Connection::open(path(&other))?.execute("CREATE TABLE mod_settings(value TEXT)", [])?;
    check_pack_file(&path(&other))?;
    check_pack_file(&other.join("data.db-wal"))?;
    Ok(())
}

#[test]
fn first_start_and_reopen_use_the_same_schema() -> Result<()> {
    let dir = TestDir::new("launcher-db");
    let file = path(&dir);
    assert!(read_only(&file).is_err());
    assert!(open(&file).is_err());
    assert!(!file.exists());
    initialize(&file)?;
    let db = open(&file)?;
    assert_eq!(version(&db)?, 8);
    assert!(db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?);
    db.execute("INSERT INTO minecraft_scan_state VALUES(1, 123)", [])?;
    drop(db);
    initialize(&file)?;
    let reader = read_only(&file)?;
    assert_eq!(
        reader.query_row("SELECT last_full_scan_at FROM minecraft_scan_state", [], |r| r.get::<_, i64>(0))?,
        123
    );
    assert!(reader.execute("DELETE FROM minecraft_scan_state", []).is_err());
    Ok(())
}

#[test]
fn legacy_versions_keep_existing_rows_and_supply_defaults() -> Result<()> {
    let dir = TestDir::new("launcher-legacy");
    for old in 1..=7 {
        let file = dir.join(format!("v{old}.db"));
        if old == 5 {
            std::fs::copy("protocol/fixtures/data_v5.db", &file)?;
        }
        let db = Connection::open(&file)?;
        if old != 5 {
            for sql in &MIGRATIONS[..old] {
                db.execute_batch(sql)?;
            }
            db.pragma_update(None, "application_id", APPLICATION_ID)?;
            db.pragma_update(None, "user_version", old as i64)?;
        }
        db.execute_batch(
            "INSERT INTO minecraft_installation VALUES('C:/Minecraft', 10, 20);
                          INSERT INTO minecraft_scan_state VALUES(1, 30);",
        )?;
        if old >= 3 {
            db.execute("INSERT INTO player_info_cache VALUES('id', 'Alex', 1, 'skin', NULL, 40)", [])?;
        }
        if old >= 4 {
            db.execute(
                "INSERT INTO modpack_launch_options(version_id, max_memory_mb) VALUES('existing', 6144)",
                [],
            )?;
        }
        drop(db);
        initialize(&file)?;
        let db = read_only(&file)?;
        validate(&db)?;
        assert_eq!(
            db.query_row(
                "SELECT last_seen_at FROM minecraft_installation WHERE path='c:/minecraft'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            20
        );
        assert_eq!(
            db.query_row("SELECT last_full_scan_at FROM minecraft_scan_state", [], |r| r.get::<_, i64>(0))?,
            30
        );
        if old >= 3 {
            assert_eq!(
                db.query_row("SELECT name FROM player_info_cache", [], |r| r.get::<_, String>(0))?,
                "Alex"
            );
        }
        if old >= 4 {
            let row = crate::pack_options::snapshot_row(&file, "existing")?.unwrap();
            assert_eq!(row.max_memory_mb, Some(6144));
            assert!(row.custom_jvm_params.is_empty() && !row.forgeguard_disabled);
        }
        if old == 5 {
            assert!(crate::pack_options::snapshot_row(&file, "fixture_custom")?.is_some());
        }
    }
    Ok(())
}

#[test]
fn failed_upgrade_rolls_back_tables_and_version() -> Result<()> {
    let dir = TestDir::new("launcher-rollback");
    let file = path(&dir);
    std::fs::copy("protocol/fixtures/data_v5.db", &file)?;
    let db = Connection::open(&file)?;
    db.execute_batch(
        "CREATE TABLE mod_side_history(original TEXT);
                      INSERT INTO mod_side_history VALUES('saved');",
    )?;
    assert!(initialize(&file).is_err());
    assert_eq!(version(&db)?, 5);
    assert!(!db.table_exists(None, "mod_side_test_run")?);
    assert_eq!(
        db.query_row("SELECT original FROM mod_side_history", [], |r| r.get::<_, String>(0))?,
        "saved"
    );
    Ok(())
}

#[test]
fn foreign_damaged_and_unsupported_files_are_not_replaced() -> Result<()> {
    let dir = TestDir::new("launcher-refuse");
    for (app, v) in [(1, 5), (APPLICATION_ID, 0), (APPLICATION_ID, VERSION + 1), (APPLICATION_ID, 5)] {
        let file = dir.join(format!("{app}-{v}.db"));
        let db = Connection::open(&file)?;
        db.pragma_update(None, "application_id", app)?;
        db.pragma_update(None, "user_version", v)?;
        drop(db);
        let before = std::fs::read(&file)?;
        assert!(initialize(&file).is_err());
        assert_eq!(std::fs::read(&file)?, before);
    }
    let file = path(&dir);
    std::fs::write(&file, b"broken")?;
    assert!(initialize(&file).is_err());
    assert_eq!(std::fs::read(&file)?, b"broken");
    Ok(())
}
