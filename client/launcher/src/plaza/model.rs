//! The plaza's server models (`/modpack/{id}/detail`) and who may see or manage a version. The
//! plaza pages and the launcher MCP (`modpack_version_*`, 2026-11-28) share them.
use crate::pack_install::mods::Mod;
use serde::Deserialize;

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
