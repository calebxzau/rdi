use super::{Accounts, Body, Error, Result, ok, store::Cloth, valid_oid};
use crate::tickets::unix_seconds;
use axum::{
    extract::{ConnectInfo, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Limits(Mutex<HashMap<Source, (Instant, u32)>>);

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Source {
    Account(Uuid),
    Ip(IpAddr),
    Lookup(Uuid),
}

impl Limits {
    fn check(&self, sources: &[Source], record: bool) -> Result<()> {
        let now = Instant::now();
        let mut buckets = self.0.lock().unwrap();
        buckets.retain(|_, (start, _)| now.duration_since(*start) < Duration::from_secs(60));
        for key in sources {
            let max = match key {
                Source::Account(_) => 8,
                Source::Ip(_) => 40,
                Source::Lookup(_) => 30,
            };
            if buckets.get(key).is_some_and(|(_, count)| *count >= max) {
                return Err(Error::Limited);
            }
        }
        if record {
            for key in sources {
                buckets.entry(*key).or_insert((now, 0)).1 += 1;
            }
        }
        Ok(())
    }

    pub(super) fn lookup(&self, id: Uuid) -> Result<()> {
        self.check(&[Source::Lookup(id)], true)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Login {
    usr: Option<String>,
    uuid: Option<Uuid>,
    pwd: String,
    #[serde(default)]
    renew: bool,
    login_id: Option<Uuid>,
    spec: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Record {
    id: Uuid,
    legacy_oid: String,
    name: String,
    qq: String,
    msid: Option<Uuid>,
    pwd: String,
    is_slim: bool,
    skin: String,
    cape: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    #[serde(rename = "_id")]
    oid: String,
    uuid: Uuid,
    name: String,
    qq: String,
    msid: Option<Uuid>,
    cloth: Cloth,
    expires_at: i64,
}

fn hardware(input: &str) -> Result<Value> {
    let invalid = || Error::Invalid("硬件信息格式错误");
    let mut value: Value = serde_json::from_str(input).map_err(|_| invalid())?;
    // Only the launcher's HwSpec fields belong in the 90-day log.
    fn valid_object(value: &Value, strings: &[&str], numbers: &[&str]) -> bool {
        value.as_object().is_some_and(|object| {
            object.len() == strings.len() + numbers.len()
                && strings
                    .iter()
                    .all(|key| object.get(*key).is_some_and(Value::is_string))
                && numbers
                    .iter()
                    .all(|key| object.get(*key).is_some_and(Value::is_i64))
        })
    }
    let fields = value.as_object_mut().ok_or_else(invalid)?;
    let list = |key: &str, strings: &[&str], numbers: &[&str]| {
        fields
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .all(|item| valid_object(item, strings, numbers))
            })
    };
    if fields.len() != 8
        || !fields.get("model").is_some_and(Value::is_string)
        || !fields.get("os").is_some_and(Value::is_string)
        || !fields
            .get("cpu")
            .is_some_and(|cpu| valid_object(cpu, &["name"], &["cores", "threads", "frequency"]))
        || !list("gpus", &["name"], &["vram"])
        || !list("mems", &["type"], &["size", "speed"])
        || !list("disk", &["name", "model"], &["size"])
        || !list("display", &["name"], &["height", "width"])
    {
        return Err(invalid());
    }
    let modes = fields
        .get_mut("videoMode")
        .and_then(Value::as_array_mut)
        .ok_or_else(invalid)?;
    if !modes.iter().all(Value::is_string) {
        return Err(invalid());
    }
    modes.truncate(10);
    Ok(value)
}

pub(super) async fn login(
    State(service): State<Accounts>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Body(req): Body<Login>,
) -> Result<Response> {
    let invalid = Error::Invalid("登录参数错误");
    if req.uuid.is_some() == req.usr.is_some()
        || (req.renew && (req.uuid.is_none() || req.login_id.is_some() || req.spec.is_some()))
        || (!req.renew
            && !req.login_id.is_some_and(|id| {
                id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122
            }))
        || req
            .usr
            .as_deref()
            .is_some_and(|usr| usr.is_empty() || usr.contains('\0'))
    {
        return Err(invalid);
    }
    let spec = req.spec.as_deref().map(hardware).transpose()?;
    let ip = peer.ip().to_canonical();
    let mut sources = vec![Source::Ip(ip)];
    service.limits.check(&sources, false)?;
    let mut tx = service.pool.begin().await?;
    let usr = req.usr.as_deref();
    let oid = usr
        .filter(|s| valid_oid(&s.to_ascii_lowercase()))
        .map(str::to_ascii_lowercase);
    let account: Option<Record> = sqlx::query_as(
        "SELECT id,legacy_oid,name,qq,msid,pwd,is_slim,skin,cape FROM public.account
         WHERE id=$1 OR legacy_oid=$2 OR qq=$3 OR name=$3
         ORDER BY (qq=$3) DESC LIMIT 1 FOR SHARE",
    )
    .bind(req.uuid)
    .bind(&oid)
    .bind(usr.filter(|_| oid.is_none()))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(account) = account else {
        service.limits.check(&sources, true)?;
        return Err(Error::Unauthorized);
    };
    sources.push(Source::Account(account.id));
    service.limits.check(&sources, false)?;
    if !service
        .matches_password(account.id, &account.pwd, &req.pwd)
        .unwrap_or(false)
    {
        service.limits.check(&sources, true)?;
        return Err(Error::Unauthorized);
    }
    if let Some(id) = req.login_id {
        let recorded: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO public.auth_log(id,account_id,ip,spec) VALUES ($1,$2,$3::inet,$4)
             ON CONFLICT (id) DO NOTHING RETURNING account_id",
        )
        .bind(id)
        .bind(account.id)
        .bind(ip.to_string())
        .bind(spec)
        .fetch_optional(&mut *tx)
        .await?;
        if recorded.is_none() {
            let owner: Uuid =
                sqlx::query_scalar("SELECT account_id FROM public.auth_log WHERE id=$1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            if owner != account.id {
                return Err(Error::Invalid("登录事件与账号不匹配"));
            }
        }
    }
    tx.commit().await?;
    let (jwt, expires_at) = service
        .keys
        .login(account.id, &account.legacy_oid, unix_seconds());
    let data = Session {
        oid: account.legacy_oid,
        uuid: account.id,
        name: account.name,
        qq: account.qq,
        msid: account.msid,
        expires_at,
        cloth: Cloth {
            is_slim: account.is_slim,
            skin: account.skin,
            cape: account.cape.filter(|v| v != "null"),
        },
    };
    Ok((
        [
            ("jwt", jwt),
            ("x-rdi-dm-list-enabled", service.list_enabled.to_string()),
            (header::CACHE_CONTROL.as_str(), "no-store".to_string()),
        ],
        ok(data),
    )
        .into_response())
}
