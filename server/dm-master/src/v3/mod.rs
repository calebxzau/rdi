//! DM v3 server integration.
pub mod distribution;
pub mod storage;

pub use rdi_dm::wire::*;

#[cfg(test)]
mod tests;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Creation {
    pub name: String,
    pub modpack_id: uuid::Uuid,
    pub pack_ver: String,
    #[serde(default)]
    pub modpack_source: rdi_modpack::Source,
    pub modpack_version_id: Option<uuid::Uuid>,
    pub modpack_rev_id: Option<i32>,
    pub mod_fingerprint: crate::mods::ModFingerprint,
    pub host_player_id: uuid::Uuid,
    pub create_request_id: uuid::Uuid,
}
