use super::{
    Accounts, Body, Error, Player, Result, ok,
    store::{Cloth, Registration, validate_pwd},
};
use crate::model::Response;
use axum::{Json, extract::State};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use std::time::Duration;
use uuid::Uuid;

pub(super) struct Verifier {
    client: Client,
    pub(super) url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Msa {
    uuid: Uuid,
    #[serde(rename = "name")]
    _name: String,
    token: String,
}

#[derive(Deserialize)]
struct Profile {
    id: String,
    #[serde(default)]
    skins: Vec<Texture>,
    #[serde(default)]
    capes: Vec<Texture>,
}

#[derive(Deserialize)]
struct Texture {
    state: String,
    url: String,
    variant: Option<String>,
}

fn select(textures: &[Texture]) -> Option<&Texture> {
    textures
        .iter()
        .find(|t| t.state == "ACTIVE")
        .or_else(|| textures.first())
}

impl Verifier {
    pub fn new() -> anyhow::Result<Self> {
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            client,
            url: "https://api.minecraftservices.com/minecraft/profile".into(),
        })
    }

    async fn verify(&self, msa: &Msa) -> Result<Cloth> {
        let invalid = Error::Invalid("无效的MC会话，请重新登录");
        if msa.token.is_empty()
            || msa.uuid.is_nil()
            || !msa.token.bytes().all(|c| c.is_ascii_graphic())
        {
            return Err(invalid);
        }
        let response = self
            .client
            .get(&self.url)
            .bearer_auth(&msa.token)
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                return Err(invalid);
            }
            _ => return Err(Error::Unavailable),
        }
        let profile: Profile = response.json().await.map_err(|_| Error::Unavailable)?;
        if profile.id != msa.uuid.simple().to_string() {
            return Err(Error::Invalid("登录会话不匹配 请重试"));
        }
        let mut cloth = Cloth::default();
        if let Some(skin) = select(&profile.skins) {
            cloth.skin = skin.url.clone();
            cloth.is_slim = skin.variant.as_deref() == Some("SLIM");
        }
        cloth.cape = select(&profile.capes).map(|cape| cape.url.clone());
        cloth.validate()?;
        Ok(cloth)
    }
}

#[derive(Deserialize)]
pub(super) struct Register {
    #[serde(flatten)]
    account: Registration,
    msa: Msa,
}

pub(super) async fn register(
    State(service): State<Accounts>,
    Body(req): Body<Register>,
) -> Result<Json<Response<()>>> {
    req.account.validate()?;
    let cloth = service.msa.verify(&req.msa).await?;
    let mut tx = service.pool.begin().await?;
    service
        .register(&mut tx, &req.account, Some(req.msa.uuid), &cloth)
        .await?;
    tx.commit().await?;
    Ok(ok(()))
}

pub(super) async fn bind(
    State(service): State<Accounts>,
    player: Player,
    Body(msa): Body<Msa>,
) -> Result<Json<Response<()>>> {
    let cloth = service.msa.verify(&msa).await?;
    let updated = sqlx::query(
        "UPDATE public.account SET msid=$1,is_slim=$2,skin=$3,cape=$4 WHERE id=$5 AND msid IS NULL",
    )
    .bind(msa.uuid)
    .bind(cloth.is_slim)
    .bind(cloth.skin)
    .bind(cloth.cape)
    .bind(player.id)
    .execute(&service.pool)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Invalid("此账号已绑定微软账号"));
    }
    Ok(ok(()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reset {
    new_pwd: String,
    msa: Msa,
}

pub(super) async fn reset(
    State(service): State<Accounts>,
    Body(req): Body<Reset>,
) -> Result<Json<Response<()>>> {
    validate_pwd(&req.new_pwd)?;
    service.msa.verify(&req.msa).await?;
    let mut tx = service.pool.begin().await?;
    service
        .reset(&mut tx, None, Some(req.msa.uuid), &req.new_pwd)
        .await?;
    tx.commit().await?;
    Ok(ok(()))
}
