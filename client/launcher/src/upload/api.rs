//! The server calls of the upload page before any file is sent: `loadUploadedModpacks`,
//! `loadUpdateTarget` and `preflightUpload` (`RdiModpackUploadGateway`).
use super::draft::{Draft, normalize_categories};
use crate::api::Client;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};

/// A pack the player may upload a version to.
#[derive(Clone, Debug, PartialEq)]
pub struct Uploadable {
    pub id: String,
    pub name: String,
    /// Newest first.
    pub versions: Vec<String>,
    pub categories: Vec<String>,
}

#[derive(Deserialize)]
struct PackVersion {
    #[serde(default)]
    time: i64,
    name: String,
}

#[derive(Deserialize)]
struct Pack {
    #[serde(rename = "_id")]
    id: String,
    name: String,
    #[serde(default)]
    versions: Vec<PackVersion>,
    #[serde(default)]
    categories: Vec<String>,
}

/// `GET modpack/uploadable`, the pack with the newest version first.
pub async fn uploadable(api: &Client) -> Result<Vec<Uploadable>> {
    let mut packs: Vec<Pack> = api.get("/modpack/uploadable").await.context("读取可上传整合包失败")?;
    let newest = |p: &Pack| p.versions.iter().map(|v| v.time).max().unwrap_or(0);
    packs.sort_by_key(|p| std::cmp::Reverse(newest(p)));
    Ok(packs
        .into_iter()
        .map(|mut p| {
            p.versions.sort_by_key(|v| std::cmp::Reverse(v.time));
            Uploadable { id: p.id, name: p.name, versions: p.versions.into_iter().map(|v| v.name).collect(), categories: p.categories }
        })
        .collect())
}

/// The plaza lists these independently of the player's upload permissions.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlazaPack {
    id: String,
    name: String,
    author_name: String,
}

impl PlazaPack {
    fn choice(&self) -> String {
        format!("{}（作者{}，update_modpack_id={}）", self.name, self.author_name, self.id)
    }
}

async fn plaza(api: &Client, name: &str) -> Result<Vec<PlazaPack>> {
    anyhow::ensure!(!name.is_empty(), "整合包清单缺少名称，请填写name再检查广场");
    api.get("/modpack").await.context("读取整合广场失败，请重试")
}

pub async fn match_plaza(api: &Client, name: &str, confirmed_new: bool) -> Result<Option<String>> {
    let packs = plaza(api, name).await?;
    let exact: Vec<_> = packs.iter().filter(|pack| pack.name == name).collect();
    if let [pack] = exact.as_slice() {
        return Ok(Some(pack.id.clone()));
    }
    let candidates = if exact.is_empty() {
        if confirmed_new {
            return Ok(None);
        }
        let query = name.to_lowercase();
        packs.iter().filter(|pack| {
            let other = pack.name.trim().to_lowercase();
            !other.is_empty() && (query.contains(&other) || other.contains(&query))
        }).collect()
    } else {
        exact
    };
    if candidates.is_empty() {
        return Ok(None);
    }
    let choices = candidates.into_iter().map(PlazaPack::choice).collect::<Vec<_>>().join("\n");
    bail!("请玩家确认目标整合包：\n{choices}\n更新已有包时传对应的update_modpack_id。仅在名称不同且玩家确认独立首发时传confirmed_new=true。")
}

/// A player who explicitly chooses a new pack may use a similar name.
pub(super) async fn check_new_name(api: &Client, name: &str) -> Result<()> {
    let packs = plaza(api, name).await?;
    let matches = packs.iter().filter(|pack| pack.name == name).map(PlazaPack::choice).collect::<Vec<_>>();
    anyhow::ensure!(matches.is_empty(), "整合广场已有同名整合包，请更改name或选择对应的update_modpack_id：\n{}", matches.join("\n"));
    Ok(())
}

/// The pack a new version goes to (`loadUpdateTarget`).
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub categories: Vec<String>,
    pub icon: String,
    pub info: String,
}

impl Target {
    pub(super) fn apply_metadata(&self, form: &mut Draft) {
        form.name.clone_from(&self.name);
        form.categories.clone_from(&self.categories);
        form.icon_url.clone_from(&self.icon);
        form.info.clone_from(&self.info);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Detail {
    mc_ver: String,
    modloader: String,
    #[serde(default)]
    versions: Vec<PackVersion>,
    name: String,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    info: Option<String>,
    #[serde(default)]
    categories: Vec<String>,
    #[serde(default)]
    can_upload_version: bool,
}

/// Pack ids are ObjectIds; anything else never reaches a server path.
pub fn check_pack_id(id: &str) -> Result<()> {
    if id.len() != 24 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("整合包编号无效：{id}");
    }
    Ok(())
}

/// `GET modpack/{id}/detail`; only a pack the player may add versions to.
pub async fn target(api: &Client, id: &str, summary: &super::source::Summary, version: &str) -> Result<Target> {
    check_pack_id(id)?;
    let detail: Detail = match api.get(&format!("/modpack/{id}/detail")).await {
        Ok(detail) => detail,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "上传页面更新目标加载失败");
            bail!("无法加载要更新的整合包，请返回后重试");
        }
    };
    if !detail.can_upload_version {
        bail!("没有上传「{}」新版本的权限，请联系整合包作者", detail.name);
    }
    if detail.mc_ver != summary.mc_version || detail.modloader != summary.loader {
        let label = crate::import::scanner::version_label;
        bail!("「{}」与本地文件不兼容：广场为Minecraft {} {}，本地为Minecraft {} {}",
            detail.name, label(&detail.mc_ver), detail.modloader, label(&summary.mc_version), summary.loader);
    }
    anyhow::ensure!(!detail.versions.iter().any(|v| v.name.eq_ignore_ascii_case(version)),
        "「{}」已有版本{}，请核对本地版本号", detail.name, version);
    Ok(Target {
        id: id.to_ascii_lowercase(),
        name: detail.name,
        categories: detail.categories,
        icon: detail.icon.unwrap_or_default(),
        info: detail.info.unwrap_or_default(),
    })
}

fn blank_to_null(text: &str) -> Value {
    let text = text.trim();
    if text.is_empty() { Value::Null } else { Value::String(text.to_owned()) }
}

/// `ModpackUploadPreflightDto`.
pub fn preflight_body(draft: &Draft, mc_version: &str, loader: &str, update: Option<&str>) -> Value {
    json!({
        "modpackId": update,
        "name": draft.name,
        "verName": draft.version,
        "mcVer": mc_version,
        "modLoader": loader,
        "iconUrl": blank_to_null(&draft.icon_url),
        "sourceUrl": blank_to_null(&draft.source_url),
        "info": blank_to_null(&draft.info),
        "categories": normalize_categories(&draft.categories),
    })
}

/// `POST modpack/preflight`: the server's own checks of the draft, uploading nothing.
pub async fn preflight(api: &Client, draft: &Draft, mc_version: &str, loader: &str, update: Option<&str>) -> Result<()> {
    let _: Value = api.post("/modpack/preflight", &preflight_body(draft, mc_version, loader, update)).await?;
    Ok(())
}
