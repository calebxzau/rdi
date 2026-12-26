use super::{
    Accounts, Body, Error, Player, Result, Service, ok,
    store::{Cloth, DEFAULT_SKIN, validate_name, validate_pwd, validate_qq},
    valid_oid,
};
use crate::model::Response;
use axum::{
    Json,
    extract::{Path, Query, State},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Clone, sqlx::FromRow, Serialize)]
pub(super) struct Profile {
    #[sqlx(rename = "legacy_oid")]
    id: String,
    #[sqlx(rename = "id")]
    uuid: Uuid,
    name: String,
    #[sqlx(flatten)]
    cloth: Cloth,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            id: "000000000000000000000000".into(),
            uuid: Uuid::nil(),
            name: "未知".into(),
            cloth: Cloth::default(),
        }
    }
}

impl Service {
    async fn profile(
        &self,
        id: Option<Uuid>,
        oid: Option<&str>,
        qq: Option<&str>,
    ) -> Result<Option<Profile>> {
        let row: Option<Profile> = sqlx::query_as(
            "SELECT id,legacy_oid,name,is_slim,skin,NULLIF(cape,'null') AS cape FROM public.account
            WHERE id=$1 OR legacy_oid=$2 OR qq=$3",
        )
        .bind(id)
        .bind(oid)
        .bind(qq)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn by_oid(&self, oid: &str) -> Result<Option<Profile>> {
        self.profile(None, Some(&normalize_oid(oid)?), None).await
    }

    async fn batch(
        &self,
        ids: &[String],
        names: &[String],
        uuids: &[Uuid],
    ) -> Result<Vec<Profile>> {
        if ids.len() + names.len() + uuids.len() > 1024 {
            return Err(Error::Invalid("查询数量过多"));
        }
        let rows = sqlx::query_as(
            "SELECT id,legacy_oid,name,is_slim,skin,NULLIF(cape,'null') AS cape FROM public.account
             WHERE legacy_oid=ANY($1::text[]) OR name=ANY($2::text[]) OR id=ANY($3::uuid[])",
        )
        .bind(ids)
        .bind(names)
        .bind(uuids)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }
}

fn normalize_oid(oid: &str) -> Result<String> {
    let oid = oid.to_ascii_lowercase();
    if !valid_oid(&oid) {
        return Err(Error::Invalid("玩家ID格式错误"));
    }
    Ok(oid)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    name: Option<String>,
    qq: Option<String>,
    pwd: Option<String>,
}

pub(super) async fn change(
    State(service): State<Accounts>,
    player: Player,
    Body(req): Body<Change>,
) -> Result<Json<Response<()>>> {
    if let Some(name) = &req.name {
        validate_name(name)?;
    }
    if let Some(qq) = &req.qq {
        validate_qq(qq)?;
    }
    let pwd = if let Some(pwd) = &req.pwd {
        validate_pwd(pwd)?;
        Some(service.encrypt(player.id, pwd)?)
    } else {
        None
    };
    sqlx::query("UPDATE public.account SET name=COALESCE($1, name), qq=COALESCE($2, qq), pwd=COALESCE($3, pwd) WHERE id=$4")
        .bind(req.name).bind(req.qq).bind(pwd).bind(player.id).execute(&service.pool).await?;
    Ok(ok(()))
}

async fn set_cloth(service: &Service, player: Player, cloth: Cloth) -> Result<Json<Response<()>>> {
    cloth.validate()?;
    sqlx::query("UPDATE public.account SET is_slim=$1, skin=$2, cape=$3 WHERE id=$4")
        .bind(cloth.is_slim)
        .bind(cloth.skin)
        .bind(cloth.cape)
        .bind(player.id)
        .execute(&service.pool)
        .await?;
    Ok(ok(()))
}

pub(super) async fn skin(
    State(service): State<Accounts>,
    player: Player,
    Body(cloth): Body<Cloth>,
) -> Result<Json<Response<()>>> {
    set_cloth(&service, player, cloth).await
}

pub(super) async fn clear_skin(
    State(service): State<Accounts>,
    player: Player,
) -> Result<Json<Response<()>>> {
    set_cloth(&service, player, Cloth::default()).await
}

pub(super) async fn name(
    State(service): State<Accounts>,
    Path(id): Path<String>,
) -> Result<Json<Response<String>>> {
    Ok(ok(service
        .by_oid(&id)
        .await?
        .map_or_else(|| "【玩家不存在】".into(), |p| p.name)))
}

pub(super) async fn get_skin(
    State(service): State<Accounts>,
    Path(id): Path<String>,
) -> Result<Json<Response<Cloth>>> {
    Ok(ok(service.by_oid(&id).await?.unwrap_or_default().cloth))
}

pub(super) async fn info(
    State(service): State<Accounts>,
    Path(id): Path<String>,
) -> Result<Json<Response<Profile>>> {
    Ok(ok(service.by_oid(&id).await?.unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    ids: Option<String>,
    names: Option<String>,
    uuids: Option<String>,
}

pub(super) async fn infos(
    State(service): State<Accounts>,
    Query(batch): Query<Batch>,
) -> Result<Json<Response<Vec<Profile>>>> {
    let profiles = match (batch.ids, batch.names, batch.uuids) {
        (Some(ids), None, None) => {
            let ids = ids.lines().map(normalize_oid).collect::<Result<Vec<_>>>()?;
            let rows = service.batch(&ids, &[], &[]).await?;
            ids.iter()
                .map(|id| {
                    rows.iter()
                        .find(|p| &p.id == id)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect()
        }
        (None, Some(names), None) => {
            let names: Vec<_> = names.lines().map(String::from).collect();
            let rows = service.batch(&[], &names, &[]).await?;
            names
                .iter()
                .map(|name| {
                    rows.iter()
                        .find(|p| &p.name == name)
                        .cloned()
                        .unwrap_or_default()
                })
                .collect()
        }
        (None, None, Some(ids)) => {
            let uuids = ids.lines().map(parse_uuid).collect::<Result<Vec<_>>>()?;
            let rows = service.batch(&[], &[], &uuids).await?;
            uuids
                .iter()
                .filter_map(|id| rows.iter().find(|p| &p.uuid == id).cloned())
                .collect()
        }
        _ => return Err(Error::Invalid("请指定一组玩家ID或昵称")),
    };
    Ok(ok(profiles))
}

pub(super) async fn unique_skins(
    State(service): State<Accounts>,
) -> Result<Json<Response<Vec<String>>>> {
    let skins = sqlx::query_scalar(
        "SELECT DISTINCT skin FROM public.account WHERE skin<>$1 ORDER BY skin LIMIT 50",
    )
    .bind(DEFAULT_SKIN)
    .fetch_all(&service.pool)
    .await?;
    Ok(ok(skins))
}

pub(super) async fn by_qq(
    State(service): State<Accounts>,
    player: Player,
    Path(qq): Path<String>,
) -> Result<Json<Response<Profile>>> {
    service.limits.lookup(player.id)?;
    if qq.is_empty() || qq.len() > 20 || !qq.bytes().all(|c| c.is_ascii_digit()) {
        return Err(Error::Invalid("QQ号格式不正确"));
    }
    Ok(ok(service
        .profile(None, None, Some(&qq))
        .await?
        .ok_or(Error::Missing("无此账号"))?))
}

#[derive(sqlx::FromRow, Serialize)]
pub(super) struct Match {
    msid: Uuid,
    #[sqlx(rename = "legacy_oid")]
    id: String,
    #[sqlx(rename = "id")]
    uuid: Uuid,
    name: String,
}

pub(super) async fn msid_match(
    State(service): State<Accounts>,
    _: Player,
    Body(ids): Body<Vec<Uuid>>,
) -> Result<Json<Response<Vec<Match>>>> {
    if ids.len() > 64 {
        return Err(Error::Invalid("一次最多查询64个玩家"));
    }
    let rows =
        sqlx::query_as("SELECT msid, legacy_oid, id, name FROM public.account WHERE msid=ANY($1)")
            .bind(ids)
            .fetch_all(&service.pool)
            .await?;
    Ok(ok(rows))
}

fn parse_uuid(input: &str) -> Result<Uuid> {
    if !matches!(input.len(), 32 | 36) {
        return Err(Error::Invalid("UUID格式不正确"));
    }
    Uuid::parse_str(input).map_err(|_| Error::Invalid("UUID格式不正确"))
}

fn textures(cloth: &Cloth) -> Value {
    let metadata = if cloth.is_slim {
        json!({"model":"slim"})
    } else {
        json!({})
    };
    let mut result = json!({"SKIN":{"url":cloth.skin,"metadata":metadata}});
    if let Some(cape) = &cloth.cape {
        result["CAPE"] = json!({"url":cape,"metadata":{}});
    }
    result
}

fn game(id: &str, name: &str, cloth: &Cloth) -> Value {
    let payload = json!({
        "timestamp":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
        "profileId":id, "profileName":name, "isPublic":true, "textures":textures(cloth)
    });
    json!({"id":id,"name":name,"properties":[{"name":"textures","value":STANDARD.encode(payload.to_string())}]})
}

pub(super) async fn game_profile(
    State(service): State<Accounts>,
    Path(uuid): Path<String>,
) -> Result<Json<Value>> {
    let id = parse_uuid(&uuid)?;
    let value = match service.profile(Some(id), None, None).await? {
        Some(p) => game(&p.uuid.simple().to_string(), &p.name, &p.cloth),
        None => game(
            &uuid,
            &format!("RDI{}", &uuid[..5]),
            &Cloth {
                is_slim: false,
                ..Default::default()
            },
        ),
    };
    Ok(Json(value))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Version {
    authlib_ver: Option<String>,
}

pub(super) async fn clothes(
    State(service): State<Accounts>,
    Path(uuid): Path<String>,
    Query(version): Query<Version>,
) -> Result<Json<Value>> {
    let id = parse_uuid(&uuid)?;
    let cloth = service
        .profile(Some(id), None, None)
        .await?
        .unwrap_or_default()
        .cloth;
    let textures = textures(&cloth);
    if version.authlib_ver.as_deref() == Some("4") {
        return Ok(Json(textures));
    }
    Ok(Json(
        json!({"skin":textures["SKIN"],"cape":textures["CAPE"],"elytra":null,"signatureState":"SIGNED"}),
    ))
}

pub(super) async fn bulk(
    State(service): State<Accounts>,
    Body(names): Body<Vec<String>>,
) -> Result<Json<Vec<Value>>> {
    let rows = service.batch(&[], &names, &[]).await?;
    let result = names
        .iter()
        .map(|name| {
            let profile = rows.iter().find(|row| row.name == *name);
            match profile {
                Some(p) => game(&p.uuid.simple().to_string(), name, &p.cloth),
                None => game(&Uuid::nil().simple().to_string(), name, &Cloth::default()),
            }
        })
        .collect();
    Ok(Json(result))
}
