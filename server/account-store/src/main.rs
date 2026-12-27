//! Offline migration. The operator freezes all source writes before --apply.
//! Never print driver errors: PostgreSQL error details can include complete rows.
mod config;
mod source;

use anyhow::{Context, Result, bail, ensure};
use mongodb::Client;
use rdi_account_store::PasswordCipher;
use source::{Account, Snapshot};
use sqlx::{Connection, PgConnection, Row};
use std::{
    collections::HashMap,
    env,
    io::{self, Write},
    path::Path,
};
use uuid::Uuid;

const USAGE: &str = "用法  account-migration [--config 文件路径] <命令>
默认读取程序同目录的 migration.toml。请先核对源库和目标库并备份。

  check-config     只检查配置格式，不连接数据库
  audit            只读预检账号、回执、引用和角色
  migrate --apply  停写后执行，按提示输入目标PG库名，确认后只写PostgreSQL
  verify           开放新写入前只读复核

MongoDB原记录会保留。提交结果不明时先用 audit 检查，不能重复导入。";

#[derive(Clone, Copy, PartialEq)]
enum Action {
    CheckConfig,
    Audit,
    Apply,
    Verify,
}
fn action(args: &[String]) -> Result<Action> {
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["check-config"] => Ok(Action::CheckConfig),
        ["audit"] => Ok(Action::Audit),
        ["migrate", "--apply"] => Ok(Action::Apply),
        ["verify"] => Ok(Action::Verify),
        _ => bail!("{USAGE}"),
    }
}

fn required(key: &str) -> Result<String> {
    env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .with_context(|| format!("set {key}"))
}

/// Only split deployments manage database roles. A shared login keeps its existing grants.
struct SplitRoles {
    legacy: String,
    dm: String,
    owner: String,
}
impl SplitRoles {
    fn load(username: &str) -> Result<Option<Self>> {
        let name = |key: &str, default: &str| env::var(key).unwrap_or_else(|_| default.into());
        Self::resolve(
            username,
            required("ACCOUNT_LEGACY_ROLE")?,
            name("ACCOUNT_DM_ROLE", "rdi_dm"),
            env::var("ACCOUNT_OWNER_ROLE").ok(),
        )
    }

    fn resolve(
        username: &str,
        legacy: String,
        dm: String,
        owner: Option<String>,
    ) -> Result<Option<Self>> {
        if legacy == dm {
            ensure!(
                dm == username,
                "共用PG账号时，请将迁移连接的用户名也填成两个服务使用的账号"
            );
            // Existing TOML files can still contain the old template's NOLOGIN owner.
            return Ok(None);
        }
        let owner = owner.unwrap_or_else(|| "rdi_account_owner".to_owned());
        ensure!(
            owner != legacy && owner != dm,
            "分角色部署时表主须独立于两个服务"
        );
        let roles = Self { legacy, dm, owner };
        for r in roles.all() {
            ensure!(
                !r.is_empty()
                    && r.len() <= 63
                    && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "分角色部署的角色名须为1至63个英文字母、数字或下划线"
            );
        }
        Ok(Some(roles))
    }
    fn all(&self) -> [&str; 3] {
        [&self.legacy, &self.dm, &self.owner]
    }
    fn grants(&self) -> String {
        let mut script = include_str!("../split-grants.sql").to_owned();
        for (marker, role) in ["@legacy@", "@dm@", "@owner@"].into_iter().zip(self.all()) {
            script = script.replace(marker, &format!("\"{role}\""));
        }
        script
    }

    async fn check(
        &self,
        c: &mut PgConnection,
        final_state: bool,
        missing_owner: Option<Action>,
    ) -> Result<()> {
        for role in self.all() {
            let attrs: Option<(bool, bool)> = sqlx::query_as(
                "SELECT rolcanlogin, rolsuper OR rolcreaterole OR rolbypassrls FROM pg_roles WHERE rolname=$1",
            )
            .bind(role)
            .fetch_optional(&mut *c)
            .await?;
            let Some((login, admin)) = attrs else {
                ensure!(
                    !final_state && role == self.owner && missing_owner.is_some(),
                    "PG角色 {role} 不存在，请核对角色名或先准备该角色"
                );
                let can_create: bool = sqlx::query_scalar(
                    "SELECT rolsuper OR rolcreaterole FROM pg_roles WHERE rolname=current_user",
                )
                .fetch_one(&mut *c)
                .await?;
                ensure!(can_create, "请由PG管理员预先创建NOLOGIN表主 {role}");
                if missing_owner == Some(Action::Apply) {
                    // Role names have already passed the same allowlist as split-grants.sql.
                    sqlx::query(&format!(r#"CREATE ROLE "{role}" NOLOGIN"#))
                        .execute(&mut *c)
                        .await?;
                    println!("已在迁移事务内创建NOLOGIN表主 {role}");
                } else {
                    println!("正式迁移时将创建NOLOGIN表主 {role}");
                }
                continue;
            };
            ensure!(
                !admin && login == (role != self.owner),
                "PG角色 {role} 权限不符，两个服务应使用普通LOGIN角色，表主应为NOLOGIN，管理员只用于迁移连接"
            );
            if role == self.owner {
                continue;
            }
            let other = if role == self.dm {
                &self.legacy
            } else {
                &self.dm
            };
            let inherits: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_roles WHERE rolname IN ($2::name,$3::name)
                    AND pg_has_role($1::name,oid,'MEMBER'))",
            )
            .bind(role)
            .bind(&self.owner)
            .bind(other)
            .fetch_one(&mut *c)
            .await?;
            ensure!(!inherits, "unexpected role membership for {role}");
            if !final_state {
                continue;
            }
            if role == self.dm {
                rdi_account_store::check_dm_permissions(&mut *c, Some(role)).await?;
                continue;
            }
            let readonly: bool = sqlx::query_scalar(
                "SELECT (SELECT bool_and(has_column_privilege($1::name,'public.account',col,'SELECT'))
                    FROM unnest(ARRAY['id','name','qq','skin','is_slim','msid','legacy_oid','cape']) col)
                AND has_column_privilege($1::name,'public.account','id','REFERENCES')
                AND NOT has_column_privilege($1::name,'public.account','pwd','SELECT')
                AND NOT has_any_column_privilege($1::name,'public.account','INSERT,UPDATE')
                AND NOT has_table_privilege($1::name,'public.account','DELETE,TRUNCATE,TRIGGER')
                AND NOT EXISTS (
                    SELECT 1 FROM unnest(ARRAY['public.auth_log','public.receipt','public.account_crypto_meta']) t
                    WHERE has_any_column_privilege($1::name,t,'SELECT,INSERT,UPDATE')
                       OR has_table_privilege($1::name,t,'DELETE,TRUNCATE,TRIGGER')
                )",
            )
            .bind(role)
            .fetch_one(&mut *c)
            .await?;
            ensure!(readonly, "invalid legacy Master account privileges");
        }
        if final_state {
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM pg_class WHERE relnamespace='public'::regnamespace
                AND relname IN ('account','account_crypto_meta','receipt','auth_log') AND relowner=$1::regrole")
                .bind(&self.owner).fetch_one(c).await?;
            ensure!(count == 4, "incorrect account ownership");
        }
        Ok(())
    }
}

async fn upgraded(c: &mut PgConnection) -> Result<bool> {
    let (meta,mapped):(bool,bool)=sqlx::query_as("SELECT to_regclass('public.account_crypto_meta') IS NOT NULL,
        EXISTS(SELECT FROM pg_attribute WHERE attrelid='public.account'::regclass AND attname='legacy_oid' AND NOT attisdropped)")
        .fetch_one(c).await?;
    ensure!(meta == mapped, "incomplete schema, refusing operation");
    Ok(meta)
}

async fn check_references(c: &mut PgConnection) -> Result<usize> {
    let fk=sqlx::query("SELECT conrelid::regclass::text AS tbl, quote_ident(attname) AS col
        FROM pg_constraint k JOIN pg_attribute a ON a.attrelid=k.conrelid AND a.attnum=k.conkey[1]
        WHERE k.confrelid='public.account'::regclass AND k.contype='f' AND cardinality(k.conkey)=1 AND k.confkey[1]=1")
        .fetch_all(&mut *c).await?;
    for row in &fk {
        let table: &str = row.try_get("tbl")?;
        let col: &str = row.try_get("col")?;
        let orphan:bool=sqlx::query_scalar(&format!("SELECT EXISTS (SELECT FROM {table} AS r LEFT JOIN public.account AS a ON a.id=r.{col} WHERE r.{col} IS NOT NULL AND a.id IS NULL)"))
            .fetch_one(&mut *c).await?;
        ensure!(!orphan, "orphaned account references in {table}");
    }
    Ok(fk.len())
}

async fn compare(
    c: &mut PgConnection,
    source: &Snapshot,
    cipher: Option<&PasswordCipher>,
) -> Result<()> {
    let query = if cipher.is_some() {
        "SELECT id,legacy_oid,name,qq,pwd,msid,is_slim,skin,cape FROM public.account"
    } else {
        "SELECT id,NULL::text AS legacy_oid,name,qq,pwd,msid,is_slim,skin,cape FROM public.account"
    };
    let rows = sqlx::query(query).fetch_all(&mut *c).await?;
    let mut matched = 0;
    let mut changed = 0;
    let mut extra = 0;
    let mut conflicts = 0;
    let mut bad_cipher = 0;
    let mut by_name = HashMap::new();
    let mut by_qq = HashMap::new();
    let mut by_msid = HashMap::new();
    for row in &rows {
        let id: Uuid = row.try_get("id")?;
        let Some(a) = source.accounts.get(&id) else {
            extra += 1;
            eprintln!("target-only id={id}");
            continue;
        };
        let oid: Option<&str> = row.try_get("legacy_oid")?;
        if oid.is_some_and(|s| s != a.oid) || cipher.is_some() && oid.is_none() {
            conflicts += 1;
            eprintln!("identity mismatch id={id}");
        }
        let pwd = row.try_get::<&str, _>("pwd")?;
        let same = if let Some(key) = cipher {
            match key.decrypt(id, pwd) {
                Ok(plain) => plain == a.pwd,
                Err(_) => {
                    bad_cipher += 1;
                    false
                }
            }
        } else {
            pwd == a.pwd
        };
        let name: &str = row.try_get("name")?;
        let qq: &str = row.try_get("qq")?;
        let msid: Option<Uuid> = row.try_get("msid")?;
        by_name.insert(name, id);
        by_qq.insert(qq, id);
        if let Some(msid) = msid {
            by_msid.insert(msid, id);
        }
        if same
            && name == a.name
            && qq == a.qq
            && msid == a.msid
            && row.try_get::<bool, _>("is_slim")? == a.slim
            && row.try_get::<&str, _>("skin")? == a.skin
            && row.try_get::<Option<&str>, _>("cape")? == a.cape.as_deref()
        {
            matched += 1
        } else {
            changed += 1;
            eprintln!("field mismatch id={id}");
        }
    }
    for a in source.accounts.values() {
        for (field, owner) in [
            ("qq", by_qq.get(a.qq.as_str())),
            ("name", by_name.get(a.name.as_str())),
            ("msid", a.msid.and_then(|m| by_msid.get(&m))),
        ] {
            if owner.is_some_and(|id| *id != a.id) {
                conflicts += 1;
                eprintln!("conflicting {field} id={}", a.id);
            }
        }
    }
    let missing = source.accounts.len() - matched - changed;
    let fks = check_references(c).await?;
    println!(
        "source={} target={} matched={matched} source_only={missing} target_only={extra} changed={changed} conflicts={} decryption_errors={bad_cipher} pending={} legacy_orphans={} fk_columns={fks} receipts={}",
        source.accounts.len(),
        rows.len(),
        conflicts + source.conflicts,
        source.pending,
        source.orphans,
        source.receipts.len()
    );
    ensure!(
        source.conflicts == 0
            && source.pending == 0
            && source.orphans == 0
            && extra == 0
            && conflicts == 0,
        "unresolved source or identity conflicts"
    );
    if cipher.is_some() {
        ensure!(
            missing + changed + bad_cipher == 0,
            "account verification failed"
        );
        let receipts = sqlx::query("SELECT receipt_id,status,msg FROM public.receipt")
            .fetch_all(c)
            .await?;
        ensure!(
            receipts.len() == source.receipts.len(),
            "receipt count mismatch"
        );
        for row in receipts {
            let expected = source
                .receipts
                .get(row.try_get::<&str, _>("receipt_id")?)
                .context("unknown receipt")?;
            ensure!(
                row.try_get::<&str, _>("status")? == expected.0
                    && row.try_get::<Option<&str>, _>("msg")? == Some(expected.1),
                "receipt mismatch"
            );
        }
    }
    Ok(())
}

async fn upsert(c: &mut PgConnection, a: &Account, key: &PasswordCipher) -> Result<()> {
    sqlx::query(
        "INSERT INTO public.account(id,legacy_oid,name,qq,pwd,msid,is_slim,skin,cape)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(id) DO UPDATE SET
        legacy_oid=excluded.legacy_oid,name=excluded.name,qq=excluded.qq,pwd=excluded.pwd,
        msid=excluded.msid,is_slim=excluded.is_slim,skin=excluded.skin,cape=excluded.cape",
    )
    .bind(a.id)
    .bind(&a.oid)
    .bind(&a.name)
    .bind(&a.qq)
    .bind(key.encrypt(a.id, &a.pwd)?)
    .bind(a.msid)
    .bind(a.slim)
    .bind(&a.skin)
    .bind(&a.cape)
    .execute(c)
    .await?;
    Ok(())
}

fn confirm_apply(settings: &config::Settings) -> Result<()> {
    if !settings.from_file {
        ensure!(
            required("ACCOUNT_WRITES_FROZEN")? == "yes",
            "freeze source, mirror and inbox first"
        );
        return Ok(());
    }
    eprintln!("请确认已完成备份、暂停账号写入和收信，并停止旧镜像同步。");
    eprint!(
        "确认写入 PostgreSQL {}:{}/{}，请输入目标库名，直接回车取消 > ",
        settings.pg.get_host(),
        settings.pg.get_port(),
        settings.database
    );
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    ensure!(
        answer.trim_end_matches(['\r', '\n']) == settings.database,
        "未确认目标库，迁移已取消"
    );
    Ok(())
}

async fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if matches!(args.as_slice(), [help] if help == "-h" || help == "--help") {
        println!("{USAGE}");
        return Ok(());
    }
    let (path, args) = match args.as_slice() {
        [flag, path, tail @ ..] if flag == "--config" => (Some(Path::new(path)), tail),
        args => (None, args),
    };
    let action = action(args)?;
    let settings = config::Settings::load(path).await?;
    if settings.split_roles.is_none() {
        println!("共用PG账号，沿用现有表主和授权，忽略 owner_role 和 create_owner_if_missing。");
    }
    if action == Action::CheckConfig {
        println!("配置格式检查通过，尚未连接数据库。请运行 audit 核对数据库和权限。");
        return Ok(());
    }
    if settings.from_file
        && let Some(mongo) = &settings.mongo
    {
        println!(
            "源 MongoDB {}/{}  →  目标 PostgreSQL {}:{}/{}",
            mongo.hosts[0],
            mongo.default_database.as_deref().unwrap_or_default(),
            settings.pg.get_host(),
            settings.pg.get_port(),
            settings.database
        );
    }
    if action == Action::Apply {
        confirm_apply(&settings)?;
    }
    let split_roles = settings.split_roles;
    let secret = settings.password_key;
    let db = settings
        .mongo
        .map(|options| -> Result<_> {
            Client::with_options(options)
                .context("invalid MongoDB configuration")?
                .default_database()
                .context("missing MongoDB database name")
        })
        .transpose()?;
    let mut pg = PgConnection::connect_with(&settings.pg)
        .await
        .context("PostgreSQL connection failed")?;
    let mut tx = pg.begin().await?;
    if action != Action::Apply {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await?;
    } else {
        let locked: bool = sqlx::query_scalar(
            "SELECT pg_try_advisory_xact_lock(hashtextextended('rdi:account:migration',0))",
        )
        .fetch_one(&mut *tx)
        .await?;
        ensure!(locked, "another migration is running");
        sqlx::query("LOCK TABLE public.account IN ACCESS EXCLUSIVE MODE NOWAIT")
            .execute(&mut *tx)
            .await
            .context("account table busy")?;
    }
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&mut *tx)
        .await?;
    ensure!(name == settings.database, "unexpected PostgreSQL database");
    let migrated = upgraded(&mut tx).await?;
    println!(
        "mongo={} postgres={name} upgraded={migrated} read_only={}",
        db.as_ref().map_or("<empty>", |db| db.name()),
        action != Action::Apply
    );
    ensure!(
        action != Action::Apply || !migrated,
        "target already upgraded; verify instead"
    );
    ensure!(
        action != Action::Verify || migrated,
        "target not yet upgraded"
    );
    if let Some(roles) = &split_roles {
        roles
            .check(&mut tx, migrated, settings.create_owner.then_some(action))
            .await?;
    } else if migrated {
        rdi_account_store::check_dm_permissions(&mut *tx, None).await?;
    } else {
        let can_upgrade: bool = sqlx::query_scalar(
            "SELECT has_schema_privilege('public','CREATE') AND pg_has_role(relowner,'USAGE')
             FROM pg_class WHERE oid='public.account'::regclass",
        )
        .fetch_one(&mut *tx)
        .await?;
        ensure!(
            can_upgrade,
            "共用PG账号需要能修改public.account并在public下建表"
        );
    }
    let source = match &db {
        Some(db) => Snapshot::read(db)
            .await
            .context("MongoDB snapshot failed")?,
        None => Snapshot::default(),
    };
    let key = if migrated {
        Some(PasswordCipher::load_on(&mut tx, &secret).await?)
    } else {
        None
    };
    compare(&mut tx, &source, key.as_ref()).await?;
    if action == Action::Apply {
        sqlx::raw_sql(include_str!("../upgrade.sql"))
            .execute(&mut *tx)
            .await?;
        let key = PasswordCipher::initialize(&mut tx, &secret).await?;
        for a in source.accounts.values() {
            upsert(&mut tx, a, &key)
                .await
                .with_context(|| format!("cannot write account id={}", a.id))?;
        }
        for (oid, (status, msg)) in &source.receipts {
            sqlx::query("INSERT INTO public.receipt(receipt_id,status,msg,finished_at,expires_at) VALUES($1,$2,$3,now(),now()+interval '30 days')")
                .bind(oid).bind(status).bind(msg).execute(&mut *tx).await?;
        }
        sqlx::raw_sql(include_str!("../finalize.sql"))
            .execute(&mut *tx)
            .await
            .context("account constraints failed")?;
        if let Some(roles) = split_roles {
            sqlx::raw_sql(&roles.grants())
                .execute(&mut *tx)
                .await
                .context("account grants failed")?;
            roles.check(&mut tx, true, None).await?;
        } else {
            sqlx::raw_sql(include_str!("../../dm-deploy/shared-startup.sql"))
                .execute(&mut *tx)
                .await
                .context("Modpack V2 upload eligibility view failed")?;
            rdi_account_store::check_dm_permissions(&mut *tx, None).await?;
        }
        let check = PasswordCipher::load_on(&mut tx, &secret).await?;
        compare(&mut tx, &source, Some(&check)).await?;
        if let Some(db) = &db {
            ensure!(
                Snapshot::read(db).await? == source,
                "MongoDB changed during migration"
            );
        }
    }
    tx.commit()
        .await
        .context("commit result uncertain; check schema and verify before retry")?;
    match action {
        Action::Audit if migrated => println!("目标库已升级，请核实切换状态，勿重复迁移。"),
        Action::Audit => println!("预检通过。请核对库名及差异，备份并停写后再迁移。"),
        Action::Apply => println!("PG迁移已提交。请保持停写并立即执行 verify。"),
        Action::Verify => println!("复核通过，账号和回执均与冻结来源匹配。"),
        Action::CheckConfig => unreachable!(),
    }
    Ok(())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let start = std::time::Instant::now();
    if let Err(e) = run().await {
        // Avoid leaking database-provided row values, URIs or query arguments.
        if let Some(sqlx::Error::Database(db)) = e.downcast_ref::<sqlx::Error>() {
            let code = db.code();
            let hint = match code.as_deref() {
                Some("28P01" | "28000") => "请核对PG用户名、密码及登录权限",
                Some("3D000") => "请核对PG目标库名",
                Some("42501") => "请检查PG迁移用户的授权和表所有权",
                Some("42P01") => "请检查目标库是否已建立账号镜像表",
                _ => "请核对PG连接、表结构及权限",
            };
            eprintln!(
                "PostgreSQL操作失败，SQLSTATE={}。{hint}",
                code.as_deref().unwrap_or("unknown")
            );
        } else if e.is::<mongodb::error::Error>() {
            eprintln!("MongoDB操作失败，请核对地址、源库名、账号、密码、auth_source和读取权限");
        } else if e.is::<sqlx::Error>() {
            eprintln!("PostgreSQL operation failed");
        } else {
            eprintln!("{e}");
        }
        return std::process::ExitCode::FAILURE;
    }
    println!("finished in {:?}", start.elapsed());
    std::process::ExitCode::SUCCESS
}

#[test]
fn no_implicit_writes() {
    for args in [
        vec![],
        vec!["migrate".into()],
        vec!["audit".into(), "--apply".into()],
    ] {
        assert!(action(&args).is_err());
    }
}
