//! The launcher owns data.db. Only startup, under the data directory lock, can create or upgrade it.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::time::Duration;

const APPLICATION_ID: i64 = 0x524449;
// SQLDelight versions 1 and 2 have the same installation tables. Append one entry per new version.
const MIGRATIONS: &[&str] = &[
    include_str!("data_db/installations.sql"),
    "",
    include_str!("data_db/player_info.sql"),
    include_str!("data_db/launch_options.sql"),
    include_str!("data_db/jvm_options.sql"),
    include_str!("data_db/mod_sides.sql"),
    include_str!("data_db/mod_scan.sql"),
    include_str!("data_db/local_account.sql"),
];
pub(crate) const VERSION: i64 = MIGRATIONS.len() as i64;

pub fn path(data: &Path) -> PathBuf {
    data.join("data.db")
}

pub fn current_path() -> PathBuf {
    path(&crate::paths::data_dir())
}

/// Reject accidentally bundled launcher files, including copies inside overrides.
/// Mods may have an unrelated data.db, so check the SQLite application ID without
/// opening an untrusted file as a database or creating journal files beside it.
pub(crate) fn check_pack_file(file: &Path) -> Result<()> {
    use std::io::Read;
    let Some(name) = file.file_name().and_then(|s| s.to_str()) else { return Ok(()) };
    let name = name.to_ascii_lowercase();
    ensure!(
        !matches!(name.as_str(), "local_credentials.json" | "msa_sessions.json" | "msa_game_sessions.json"),
        "整合包包含启动器账号文件，请移出后重试"
    );
    if matches!(name.as_str(), "data.db-wal" | "data.db-shm" | "data.db-journal") {
        let main = file.with_file_name("data.db");
        ensure!(main.is_file(), "整合包包含来源不明的数据库日志，请移出后重试");
        return check_pack_file(&main);
    }
    if name == "data.db" || name.starts_with("data.db.") {
        let mut header = [0u8; 72];
        let mut input = std::fs::File::open(file)?;
        match input.read_exact(&mut header) {
            Ok(()) => ensure!(
                !header.starts_with(b"SQLite format 3\0") || header[68..] != (APPLICATION_ID as u32).to_be_bytes(),
                "整合包包含启动器账号数据库，请移出后重试"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn connect(file: &Path, flags: OpenFlags) -> Result<Connection> {
    let db = Connection::open_with_flags(file, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.pragma_update(None, "foreign_keys", true)?;
    if flags.contains(OpenFlags::SQLITE_OPEN_READ_WRITE) {
        db.pragma_update(None, "secure_delete", true)?;
    }
    Ok(db)
}

fn version(db: &Connection) -> Result<i64> {
    let app: i64 = db.pragma_query_value(None, "application_id", |r| r.get(0))?;
    ensure!(app == APPLICATION_ID, "启动器数据文件不属于RDI");
    let version = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    ensure!((1..=VERSION).contains(&version), "启动器数据版本不兼容，请更新启动器");
    Ok(version)
}

fn existing(file: &Path, flags: OpenFlags) -> Result<Connection> {
    ensure!(file.is_file(), "启动器数据文件不存在");
    let db = connect(file, flags)?;
    ensure!(version(&db)? == VERSION, "启动器数据库尚未升级");
    Ok(db)
}

pub fn open(file: &Path) -> Result<Connection> {
    existing(file, OpenFlags::SQLITE_OPEN_READ_WRITE)
}

pub fn read_only(file: &Path) -> Result<Connection> {
    existing(file, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

/// Verify the tables that other launcher features rely on before committing a migration.
fn validate(db: &Connection) -> Result<()> {
    for sql in [
        "SELECT environment, uuid, legacy_oid, qq, name, pwd, last_logged_time, confirmed, needs_password FROM local_account",
        "SELECT environment, current_uuid, auto_login_disabled FROM local_account_state",
        "SELECT id, environment, verified FROM local_account_import",
        "SELECT path, first_discovered_at, last_seen_at FROM minecraft_installation",
        "SELECT id, last_full_scan_at FROM minecraft_scan_state",
        "SELECT player_id, name, is_slim, skin_url, cape_url, updated_at FROM player_info_cache",
        "SELECT version_id, java_path, max_memory_mb, jdwp_enabled, jdwp_param, custom_jvm_params, forgeguard_disabled FROM modpack_launch_options",
        "SELECT id, draft_id, run_number, modpack_name, modpack_id, version, mc_version, loader, mods_signature, tested_at, duration_ms FROM mod_side_test_run",
        "SELECT digest, bytes, modified, sha1 FROM mod_scan_file",
        "SELECT sha1, scanner_version, facts FROM mod_bytecode_scan",
        "SELECT sha1, loader, mc, kind, evidence FROM mod_compatibility",
        "SELECT run_id, platform, project_id, file_id, slug, hash, original_side, tested_side, source, reusable FROM mod_side_history",
    ] {
        db.prepare(sql)?;
    }
    Ok(())
}

fn migrate(db: &mut Connection, new: bool) -> Result<()> {
    if !new && version(db)? == VERSION {
        return validate(db);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let from = if new {
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        0
    } else {
        let from = version(&tx)?;
        let check: String = tx.pragma_query_value(None, "quick_check", |r| r.get(0))?;
        ensure!(check == "ok", "启动器数据库完整性检查失败：{check}");
        from
    };
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(from as usize) {
        tx.execute_batch(sql)
            .with_context(|| format!("升级启动器数据库至v{}失败", index + 1))?;
    }
    validate(&tx)?;
    tx.pragma_update(None, "user_version", VERSION)?;
    tx.commit()?;
    tracing::info!(from, to = VERSION, "启动器数据库已初始化");
    Ok(())
}

pub fn initialize(file: &Path) -> Result<()> {
    #[cfg(unix)]
    if file.try_exists()? {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600))?;
    }
    if file.try_exists()? {
        let mut db = connect(file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        return migrate(&mut db, false);
    }
    // A crash during first launch must not leave an unowned or partial data.db.
    let staging = file.with_file_name(format!(".data-{}.tmp", uuid::Uuid::now_v7()));
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.write(true).create_new(true).open(&staging)?;
    let result = (|| {
        let mut db = connect(&staging, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        migrate(&mut db, true)?;
        db.close().map_err(|(_, e)| e)?;
        ensure!(!file.try_exists()?, "启动器数据文件已存在");
        std::fs::rename(&staging, file)?;
        Ok(())
    })();
    if result.is_err()
        && let Err(error) = std::fs::remove_file(&staging)
    {
        tracing::warn!(%error, "清理临时数据库失败");
    }
    result
}

#[cfg(test)]
mod tests;
