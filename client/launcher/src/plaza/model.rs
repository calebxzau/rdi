//! Plaza search, detail and version visibility shared by the launcher UI and MCP.
use crate::pack_install::mods::Mod;
use serde::Deserialize;

pub const PAGE_SIZE: usize = 60;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Page {
    pub items: Vec<Card>,
    pub has_more: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub id: String,
    #[serde(default = "unknown_pack_name")]
    pub name: String,
    pub icon: Option<String>,
    pub info: Option<String>,
    #[serde(default)]
    pub play_count: u64,
    #[serde(default)]
    pub last_updated_time: u64,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub author_name: String,
    #[serde(default = "crate::play::room::default_mc_ver")]
    pub mc_ver: String,
    #[serde(default = "crate::play::room::default_loader")]
    pub modloader: String,
    pub latest_version: Option<String>,
}

fn unknown_pack_name() -> String {
    "未知整合包".into()
}

pub fn pack_id(id: &str) -> bool {
    id.len() == 24 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Count raw server rows, including duplicates and rows filtered out by the client.
pub fn next_offset(offset: usize, page: &Page) -> Option<usize> {
    if page.has_more && !page.items.is_empty() {
        offset.checked_add(page.items.len())
    } else {
        None
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detail {
    pub name: String,
    pub author_id: String,
    #[serde(default)]
    pub author_name: String,
    pub info: Option<String>,
    pub source_url: Option<String>,
    /// The icon link the author set; 修改信息 starts from it.
    #[serde(default)]
    pub icon: Option<String>,
    pub modloader: String,
    pub mc_ver: String,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub versions: Vec<Version>,
    /// `ModpackDetailVo.canUploadVersion`: this player may upload a new version.
    #[serde(default)]
    pub can_upload_version: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub name: String,
    pub status: String,
    pub time: u64,
    pub uploader_id: Option<String>,
    pub total_size: Option<u64>,
    #[serde(default)]
    pub mods: Vec<Mod>,
    #[serde(default)]
    pub client_extras: Vec<Extra>,
    pub base_world: Option<BaseWorld>,
}
#[derive(Deserialize)]
pub struct Extra {
    pub slug: String,
    #[serde(rename = "type")]
    pub kind: String,
}
/// `Modpack.Version.BaseWorldBinding`.
#[derive(Clone, Deserialize, serde::Serialize)]
pub struct BaseWorld {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub required: bool,
}

/// `canManageModpackVersion`: davickk, the pack's author or the version's uploader.
pub fn can_manage(version: &Version, uid: &str, is_dav: bool, author_id: &str) -> bool {
    is_dav || author_id == uid || version.uploader_id.as_deref() == Some(uid)
}

/// Whether a player sees the version: managers see every one, others only built ones.
pub fn visible(version: &Version, uid: &str, is_author: bool) -> bool {
    is_author || version.status == "OK" || version.uploader_id.as_deref() == Some(uid)
}

pub fn visible_versions<'a>(detail: &'a Detail, uid: &str, is_author: bool) -> Vec<&'a Version> {
    let mut versions: Vec<_> = detail.versions.iter().filter(|v| visible(v, uid, is_author)).collect();
    versions.sort_by_key(|v| std::cmp::Reverse(v.time));
    versions
}
