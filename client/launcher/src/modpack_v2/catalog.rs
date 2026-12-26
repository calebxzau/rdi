use crate::api::Client;
use anyhow::{Result, ensure};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub modpack_id: Uuid,
    pub name: String,
    pub summary: String,
    pub icon_url: Option<String>,
    pub source_url: Option<String>,
    #[serde(default)]
    pub categories: Vec<String>,
    pub owner_id: Uuid,
    pub open_contributions: bool,
    pub status: String,
    pub can_manage: bool,
    pub can_contribute: bool,
    pub version_id: Option<Uuid>,
    pub version_name: Option<String>,
    pub rev_id: Option<i32>,
    pub published_at: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub version_id: Uuid,
    pub name: String,
    pub uploader_id: Uuid,
    pub rev_id: i32,
    pub rev_uploader_id: Uuid,
    pub uploader_name: String,
    pub rev_uploader_name: String,
    pub loader_version: String,
    pub note: String,
    pub can_revise: bool,
    pub published_at: i64,
    pub size: i64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Page {
    pub items: Vec<Summary>,
    pub next: Option<Uuid>,
}
pub async fn list(
    api: &Client,
    scope: &str,
    query: &str,
    before: Option<Uuid>,
    limit: u32,
) -> Result<Page> {
    ensure!(
        matches!(scope, "listed" | "mine" | "uploadable"),
        "不支持的整合包查询范围"
    );
    let mut path = format!(
        "/modpacks?scope={scope}&query={}&limit={}",
        crate::pack_install::encode_segment(query),
        limit.clamp(1, 100)
    );
    if let Some(id) = before {
        path.push_str(&format!("&before={id}"));
    }
    api.pack_request(Method::GET, &path, None).await
}
pub async fn versions(api: &Client, pack: Uuid) -> Result<Vec<Version>> {
    api.pack_request(Method::GET, &format!("/modpacks/{pack}/versions"), None)
        .await
}
