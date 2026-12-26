//! Offline migration. The operator freezes all source writes before --apply.
//! Never print driver errors: PostgreSQL error details can include complete rows.
mod source;

use anyhow::{Context, Result, bail, ensure};
use mongodb::Client;
use rdi_account_store::PasswordCipher;
use source::{Account, Snapshot};
use sqlx::{Connection, PgConnection, Row};
use std::{
    collections::{HashMap, HashSet},
    env,
};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq)]
enum Action {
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
        ["audit"] => Ok(Action::Audit),
        ["migrate", "--apply"] => Ok(Action::Apply),
        ["verify"] => Ok(Action::Verify),
        _ => bail!("usage: account-migration audit | migrate --apply | verify"),
    }
}

fn required(key: &str) -> Result<String> {
    env::var(key)
        .ok()
        .filter(|v| !v.is_empty())
        .with_context(|| format!("set {key}"))
}

struct Roles {
    legacy: String,
    dm: String,
    auth: String,
    owner: String,
}
impl Roles {
    fn load() -> Result<Self> {
        let name = |key: &str, default: &str| env::var(key).unwrap_or_else(|_| default.into());
        let roles = Self {
            legacy: required("ACCOUNT_LEGACY_ROLE")?,
            dm: name("ACCOUNT_DM_ROLE", "rdi_dm"),
            auth: name("ACCOUNT_AUTH_ROLE", "rdi_account"),
            owner: name("ACCOUNT_OWNER_ROLE", "rdi_account_owner"),
        };
        let mut unique = HashSet::new();
        for r in roles.all() {
            ensure!(
                !r.is_empty()
                    && r.len() <= 63
                    && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && unique.insert(r),
                "invalid or duplicate role"
            );
        }
        Ok(roles)
    }
    fn all(&self) -> [&str; 4] {
        [&self.legacy, &self.dm, &self.auth, &self.owner]
    }
    fn grants(&self) -> String {
        let mut script = include_str!("../finalize.sql").to_owned();
        for (marker, role) in ["@legacy@", "@dm@", "@auth@", "@owner@"]
            .into_iter()
            .zip(self.all())
        {
            script = script.replace(marker, &format!("\"{role}\""));
        }
        script
    }

    async fn check(&self, c: &mut PgConnection, final_state: bool) -> Result<()> {
        for role in self.all() {
            let (login, admin): (bool, bool) = sqlx::query_as(
                "SELECT rolcanlogin, rolsuper OR rolcreaterole FROM pg_roles WHERE rolname=$1",
            )
            .bind(role)
            .fetch_optional(&mut *c)
            .await?
            .with_context(|| format!("missing role {role}"))?;
            ensure!(
                !admin && login == (role != self.owner),
                "invalid role attributes for {role}"
            );
            if role == self.owner {
                continue;
            }
            let can_become_owner: bool =
                sqlx::query_scalar("SELECT pg_has_role($1::name,$2::name,'MEMBER')")
                    .bind(role)
                    .bind(&self.owner)
                    .fetch_one(&mut *c)
                    .await?;
            ensure!(!can_become_owner, "runtime role inherits owner");
            if !final_state {
                continue;
            }
            let (pwd,write,change_id,destroy,secret):(bool,bool,bool,bool,bool)=sqlx::query_as(
                "SELECT has_column_privilege($1::name,'public.account','pwd','SELECT'),
                has_any_column_privilege($1::name,'public.account','INSERT,UPDATE'),
                has_column_privilege($1::name,'public.account','id','UPDATE') OR has_column_privilege($1::name,'public.account','legacy_oid','UPDATE'),
                has_table_privilege($1::name,'public.account','DELETE,TRUNCATE,TRIGGER'),
                has_any_column_privilege($1::name,'public.account_crypto_meta','SELECT')")
                .bind(role).fetch_one(&mut *c).await?;
            let readable: bool = sqlx::query_scalar(
                "SELECT bool_and(has_column_privilege($1::name,'public.account',c,'SELECT'))
                FROM unnest($2::text[]) AS t(c)",
            )
            .bind(role)
            .bind(if role == self.dm {
                vec!["id", "name", "qq", "skin", "is_slim"]
            } else {
                vec![
                    "id",
                    "name",
                    "qq",
                    "skin",
                    "is_slim",
                    "msid",
                    "legacy_oid",
                    "cape",
                ]
            })
            .fetch_one(&mut *c)
            .await?;
            ensure!(readable, "missing read permissions for {role}");
            let auth = role == self.auth;
            ensure!(
                pwd == auth && write == auth && secret == auth && !change_id && !destroy,
                "unexpected effective permissions for {role}"
            );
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

async fn run() -> Result<()> {
    let action = action(&env::args().skip(1).collect::<Vec<_>>())?;
    if action == Action::Apply {
        ensure!(
            required("ACCOUNT_WRITES_FROZEN")? == "yes",
            "freeze source, mirror and inbox first"
        );
    }
    let roles = Roles::load()?;
    let secret = required("ACCOUNT_PASSWORD_KEY")?;
    let db = if env::var("ACCOUNT_EMPTY_SOURCE").as_deref() == Ok("yes") {
        ensure!(
            env::var_os("ACCOUNT_MONGO_URI").is_none(),
            "unset ACCOUNT_MONGO_URI for empty initialization"
        );
        None
    } else {
        Some(
            Client::with_uri_str(required("ACCOUNT_MONGO_URI")?)
                .await
                .context("invalid MongoDB configuration")?
                .default_database()
                .context("set database name in ACCOUNT_MONGO_URI")?,
        )
    };
    let mut pg = PgConnection::connect(&required("ACCOUNT_DATABASE_URL")?)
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
    ensure!(
        name == required("ACCOUNT_DATABASE_NAME")?,
        "unexpected PostgreSQL database"
    );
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
    roles.check(&mut tx, migrated).await?;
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
        sqlx::raw_sql(&roles.grants())
            .execute(&mut *tx)
            .await
            .context("account grants failed")?;
        roles.check(&mut tx, true).await?;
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
    Ok(())
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let start = std::time::Instant::now();
    if let Err(e) = run().await {
        // Avoid leaking database-provided row values, URIs or query arguments.
        if let Some(sqlx::Error::Database(db)) = e.downcast_ref::<sqlx::Error>() {
            eprintln!(
                "database operation failed SQLSTATE={}",
                db.code().unwrap_or_default()
            );
        } else if e.is::<mongodb::error::Error>() {
            eprintln!("MongoDB operation failed");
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
