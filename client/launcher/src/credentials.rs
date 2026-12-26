//! The launcher's local RDI accounts live in data.db. Never print or send saved passwords to Slint.
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Credentials {
    pub login_infos: BTreeMap<String, LoginInfo>,
    #[serde(default)]
    pub auto_login_disabled: bool,
    #[serde(skip)]
    pub current_uuid: Option<String>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LoginInfo {
    pub qq: String,
    #[serde(default = "default_name")]
    pub name: Option<String>,
    pub pwd: String,
    #[serde(default)]
    pub last_logged_time: i64,
    #[serde(skip)]
    pub uuid: String,
    #[serde(skip)]
    pub confirmed: bool,
    #[serde(skip)]
    pub needs_password: bool,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

fn default_name() -> Option<String> {
    Some("RDI玩家".into())
}

pub fn now_ms() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis().try_into()?)
}

impl Credentials {
    pub fn sorted(&self) -> Vec<(&String, &LoginInfo)> {
        let mut entries = self.login_infos.iter().collect::<Vec<_>>();
        entries.sort_by(|a, b| {
            b.1.last_logged_time.cmp(&a.1.last_logged_time).then(a.0.cmp(b.0))
        });
        entries
    }
}

#[derive(Clone)]
pub struct Store {
    pub(crate) database: PathBuf,
    pub(crate) environment: String,
}

impl Store {
    pub fn current(environment: String) -> Self {
        Self { database: crate::data_db::current_path(), environment }
    }

    pub fn load(&self) -> Result<Credentials> {
        let db = crate::data_db::read_only(&self.database)?;
        let mut data = Credentials::default();
        if let Some((current, disabled)) = db.query_row(
            "SELECT current_uuid, auto_login_disabled FROM local_account_state WHERE environment=?",
            [&self.environment], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()? {
            data.current_uuid = current;
            data.auto_login_disabled = disabled;
        }
        let mut stmt = db.prepare(
            "SELECT legacy_oid, uuid, qq, name, pwd, last_logged_time, confirmed, needs_password
             FROM local_account WHERE environment=?"
        )?;
        let rows = stmt.query_map([&self.environment], |row| Ok((row.get(0)?, LoginInfo {
            uuid: row.get(1)?,
            qq: row.get(2)?,
            name: row.get(3)?,
            pwd: row.get(4)?,
            last_logged_time: row.get(5)?,
            confirmed: row.get(6)?,
            needs_password: row.get(7)?,
            extra: Default::default(),
        })))?;
        for entry in rows {
            let (id, info) = entry?;
            data.login_infos.insert(id, info);
        }
        Ok(data)
    }

    pub fn saved(&self, id: &str) -> Result<LoginInfo> {
        self.load()?.login_infos.remove(id).context("历史账号已不存在，请重新输入账号和密码")
    }

    pub fn save_account(&self, account: &serde_json::Value, pwd: &str) -> Result<()> {
        let field = |key: &str| account[key].as_str().context("服务器数据格式不兼容");
        let (id, uuid) = (field("_id")?, field("uuid")?);
        let mut db = crate::data_db::open(&self.database)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = tx.execute(
            "INSERT INTO local_account (environment,uuid,legacy_oid,qq,name,pwd,last_logged_time,confirmed)
             VALUES (?,?,?,?,?,?,?,1)
             ON CONFLICT(environment,uuid) DO UPDATE SET qq=excluded.qq,name=excluded.name,
                pwd=excluded.pwd,last_logged_time=excluded.last_logged_time,confirmed=1,needs_password=0
             WHERE local_account.legacy_oid=excluded.legacy_oid",
            params![self.environment, uuid, id, field("qq")?, field("name")?, pwd, i64::try_from(now_ms()?)?],
        )?;
        ensure!(count == 1, "本机账号与服务器身份不一致");
        tx.execute(
            "INSERT INTO local_account_state VALUES(?,?,0)
             ON CONFLICT(environment) DO UPDATE SET current_uuid=excluded.current_uuid,auto_login_disabled=0",
            params![self.environment, uuid],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn needs_password(&self, uuid: Uuid) -> Result<()> {
        let db = crate::data_db::open(&self.database)?;
        db.execute(
            "UPDATE local_account SET needs_password=1 WHERE environment=? AND uuid=?",
            params![self.environment, uuid.to_string()],
        )?;
        Ok(())
    }

    pub fn disable_auto_login(&self) -> Result<()> {
        let db = crate::data_db::open(&self.database)?;
        db.execute(
            "UPDATE local_account_state SET auto_login_disabled=1 WHERE environment=?",
            [&self.environment],
        )?;
        Ok(())
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let mut db = crate::data_db::open(&self.database)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "UPDATE local_account_state SET current_uuid=NULL, auto_login_disabled=1
             WHERE environment=? AND current_uuid=(SELECT uuid FROM local_account WHERE environment=? AND legacy_oid=?)",
            params![self.environment, self.environment, id],
        )?;
        tx.execute("DELETE FROM local_account WHERE environment=? AND legacy_oid=?", params![self.environment, id])?;
        tx.commit()?;
        Ok(())
    }

    pub fn import_legacy(&self, path: &Path) -> Result<()> {
        if !path.try_exists()? {
            return Ok(());
        }
        let mut db = crate::data_db::open(&self.database)?;
        let marker: Option<(String, bool)> = db.query_row(
            "SELECT environment, verified FROM local_account_import WHERE id=1", [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?;
        let bytes = fs::read(path).context("读取历史账号失败")?;
        let mut data: Credentials = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("历史账号文件格式错误，请检查local_credentials.json"))?;
        ensure!(!data.login_infos.is_empty(), "历史账号文件没有可导入的账号");
        for (id, info) in &mut data.login_infos {
            ensure!(id.len() == 24 && id.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "历史账号ID无效，请检查local_credentials.json");
            // Only historical ObjectIds have the zero-padded candidate UUID. Login must confirm it.
            info.uuid = Uuid::parse_str(&format!("{id}00000000"))?.to_string();
        }
        // Compose writes the last host alongside the saved accounts.
        data.extra.remove("lastPlayHost");
        ensure!(data.extra.is_empty() && data.login_infos.values().all(|info| info.extra.is_empty()),
            "历史账号包含未知字段，请检查local_credentials.json");
        data.current_uuid = data.sorted().first().map(|(_, info)| info.uuid.clone());
        // Even after the first verification, the file may have been replaced by
        // a different legacy launcher. Recheck before retrying cleanup.
        if let Some((environment, _)) = marker {
            ensure!(environment == self.environment, "历史账号属于另一服务环境");
        } else {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (id, info) in &data.login_infos {
                tx.execute(
                    "INSERT INTO local_account VALUES(?,?,?,?,?,?,?,0,0)",
                    params![self.environment, info.uuid, id, info.qq, info.name, info.pwd, info.last_logged_time],
                ).with_context(|| format!("导入历史账号{id}失败"))?;
            }
            tx.execute("INSERT INTO local_account_state VALUES(?,?,?)",
                params![self.environment, data.current_uuid, data.auto_login_disabled])?;
            tx.execute("INSERT INTO local_account_import VALUES(1,?,0)", [&self.environment])?;
            tx.commit()?;
        }
        drop(db);
        let saved = self.load()?;
        ensure!(saved.current_uuid == data.current_uuid && saved.auto_login_disabled == data.auto_login_disabled
            && saved.login_infos.len() == data.login_infos.len(), "历史账号数量或登录状态核对失败");
        for (id, info) in data.login_infos {
            ensure!(saved.login_infos.get(&id) == Some(&info), "历史账号{id}资料或密码核对失败");
        }
        ensure!(fs::read(path)? == bytes, "历史账号文件已更改");
        let db = crate::data_db::open(&self.database)?;
        db.execute("UPDATE local_account_import SET verified=1 WHERE id=1", [])?;
        fs::remove_file(path).context("历史账号已导入，旧文件清理失败")
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("文件目录无效")?;
    fs::create_dir_all(parent).context("创建目录失败")?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".rdi-atomic-{}-{}-{}.tmp",
        std::process::id(),
        now_ms()?,
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .context("创建临时文件失败")?;
    let result = replace_from_temp(file, &temp, path, bytes);
    // A failed write must not leave sensitive temporary files behind.
    if result.is_err()
        && let Err(error) = fs::remove_file(&temp)
    {
        tracing::warn!(%error, "清理临时文件失败");
    }
    result
}
fn replace_from_temp(mut file: fs::File, temp: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    file.write_all(bytes).context("写入文件失败")?;
    file.sync_all().context("保存文件失败")?;
    drop(file);
    for attempt in 0..=3 {
        match fs::rename(temp, path) {
            Ok(()) => return Ok(()),
            Err(error) if attempt == 3 => return Err(error).context("替换文件失败"),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use serde_json::json;

    const OLD: &str = "66a000000000000000000001";
    const NEW: &str = "6b36ec80c0804a2bd5000001";
    const UUID: &str = "01a2ce8b-d541-7345-8abc-5f23ac19105f";

    fn setup() -> Result<(TestDir, Store, PathBuf)> {
        let dir = TestDir::new("local-account");
        let database = crate::data_db::path(&dir);
        crate::data_db::initialize(&database)?;
        let legacy = dir.join("local_credentials.json");
        Ok((dir, Store { database, environment: "test".into() }, legacy))
    }

    fn legacy() -> String {
        json!({"loginInfos":{
            OLD: {"qq":"12345", "pwd":"旧密码\n ", "lastLoggedTime":99},
            "66a000000000000000000002":{"qq":"12346","name":"玩家乙","pwd":"other"}
        }, "autoLoginDisabled":true}).to_string()
    }

    #[test]
    fn shared_fixture_defaults_order_and_preservation() -> Result<()> {
        let (_dir, store, path) = setup()?;
        let source = include_str!("../protocol/fixtures/local_credentials.json");
        let data: Credentials = serde_json::from_str(source)?;
        assert_eq!(data.sorted()[0].0, "0123456789abcdef01234567");
        assert_eq!(data.login_infos["older"].name.as_deref(), Some("RDI玩家"));
        fs::write(&path, source)?;
        assert!(store.import_legacy(&path).is_err());
        assert_eq!(fs::read_to_string(&path)?, source);
        assert!(store.load()?.login_infos.is_empty());
        let mut unknown: serde_json::Value = serde_json::from_str(&legacy())?;
        unknown["loginInfos"][OLD]["extra"] = json!(1);
        fs::write(&path, unknown.to_string())?;
        assert!(store.import_legacy(&path).is_err());
        assert_eq!(fs::read_to_string(&path)?, unknown.to_string());
        Ok(())
    }

    #[test]
    fn imports_multiple_accounts_once_and_reopens_before_cleanup() -> Result<()> {
        let (_dir, store, path) = setup()?;
        fs::write(&path, legacy())?;
        store.import_legacy(&path)?;
        assert!(!path.exists());
        let data = store.load()?;
        assert!(data.auto_login_disabled);
        assert_eq!(data.sorted()[0].0, OLD);
        assert_eq!(data.login_infos.len(), 2);
        let info = &data.login_infos[OLD];
        assert!(!info.confirmed);
        assert_eq!(info.uuid, "66a00000-0000-0000-0000-000100000000");
        assert_eq!(info.pwd, "旧密码\n ");
        let db = crate::data_db::read_only(&store.database)?;
        let pwd: String = db.query_row("SELECT pwd FROM local_account WHERE legacy_oid=?", [OLD], |r| r.get(0))?;
        assert_eq!(pwd, "旧密码\n ");
        store.remove(OLD)?;
        fs::write(&path, legacy())?;
        assert!(store.import_legacy(&path).is_err());
        assert_eq!(fs::read_to_string(&path)?, legacy());
        assert!(!store.load()?.login_infos.contains_key(OLD));
        Ok(())
    }

    #[test]
    fn cleanup_retry_never_deletes_a_replaced_file() -> Result<()> {
        let (_dir, store, path) = setup()?;
        fs::write(&path, legacy())?;
        store.import_legacy(&path)?;
        fs::write(&path, legacy())?;
        store.import_legacy(&path)?;
        assert!(!path.exists());
        fs::write(&path, "replaced")?;
        assert!(store.import_legacy(&path).is_err());
        assert_eq!(fs::read_to_string(&path)?, "replaced");
        Ok(())
    }

    #[test]
    fn missing_empty_corrupt_and_failed_write() -> Result<()> {
        let (_dir, store, path) = setup()?;
        store.import_legacy(&path)?;
        assert!(!path.exists());
        for source in ["", "broken", "{}", "{\"loginInfos\":{\"bad\":{}}}"] {
            fs::write(&path, source)?;
            assert!(store.import_legacy(&path).is_err());
            assert_eq!(fs::read_to_string(&path)?, source);
        }
        let db = crate::data_db::open(&store.database)?;
        db.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON local_account WHEN NEW.qq='12346'
            BEGIN SELECT RAISE(ABORT, 'disk full'); END;")?;
        fs::write(&path, legacy())?;
        assert!(store.import_legacy(&path).is_err());
        assert!(store.load()?.login_infos.is_empty());
        assert_eq!(fs::read_to_string(&path)?, legacy());
        db.execute_batch("DROP TRIGGER fail;")?;
        store.import_legacy(&path)?;
        Ok(())
    }

    #[test]
    fn failed_replace_leaves_no_temp_file() -> Result<()> {
        let dir = TestDir::new("atomic");
        let target = dir.join("cannot-replace");
        fs::create_dir(&target)?;
        assert!(write_atomic(&target, b"{}").is_err());
        assert_eq!(fs::read_dir(&dir)?.count(), 1);
        assert!(target.is_dir());
        Ok(())
    }

    #[test]
    fn disabling_auto_login_keeps_accounts_and_never_replaces_a_corrupt_file() -> Result<()> {
        let (_dir, store, path) = setup()?;
        fs::write(&path, "broken")?;
        assert!(store.import_legacy(&path).is_err());
        store.save_account(&json!({"_id":NEW,"uuid":UUID,"name":"New_1","qq":"12345"}), "first")?;
        store.disable_auto_login()?;
        assert!(store.load()?.auto_login_disabled);
        assert_eq!(store.saved(NEW)?.pwd, "first");
        assert_eq!(fs::read_to_string(&path)?, "broken");
        Ok(())
    }

    #[test]
    fn failed_verification_retains_file_without_overwriting_local_changes() -> Result<()> {
        let (_dir, store, path) = setup()?;
        fs::write(&path, legacy())?;
        let db = crate::data_db::open(&store.database)?;
        db.execute_batch("CREATE TRIGGER corrupt AFTER INSERT ON local_account
             BEGIN UPDATE local_account SET pwd='changed' WHERE legacy_oid=NEW.legacy_oid; END;")?;
        assert!(store.import_legacy(&path).is_err());
        assert!(store.import_legacy(&path).is_err());
        assert_eq!(store.saved(OLD)?.pwd, "changed");
        assert_eq!(fs::read_to_string(&path)?, legacy());
        Ok(())
    }

    #[test]
    fn logout_removal_and_password_changes_are_local_to_one_environment() -> Result<()> {
        let (_dir, store, path) = setup()?;
        fs::write(&path, legacy())?;
        store.import_legacy(&path)?;
        let account = json!({"_id":NEW,"uuid":UUID,"name":"New_1","qq":"12345"});
        store.save_account(&account, "first")?;
        store.needs_password(UUID.parse()?)?;
        assert!(store.saved(NEW)?.needs_password);
        store.save_account(&account, "new")?;
        store.disable_auto_login()?;
        assert_eq!(store.saved(NEW)?.pwd, "new");
        assert!(!store.saved(NEW)?.needs_password);
        assert!(store.load()?.auto_login_disabled);
        let other = Store { database: store.database.clone(), environment: "other".into() };
        assert!(other.load()?.login_infos.is_empty());
        other.save_account(&account, "other")?;
        store.remove(NEW)?;
        assert_eq!(other.saved(NEW)?.pwd, "other");
        assert!(store.saved(NEW).is_err());
        assert_eq!(store.load()?.login_infos.len(), 2);
        assert!(!path.exists());
        Ok(())
    }
}
