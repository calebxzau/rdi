//! DM v3 wire protocol. Decoders do not publish or mutate a world.
mod binary;
pub mod distribution;
mod manifest;
pub mod storage;
mod stream;
mod sync;

pub use binary::{ReadWire, WriteWire, raw_hash};
pub use manifest::*;
pub use stream::*;
pub use sync::*;

#[cfg(test)]
mod tests;
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Creation {
    pub name: String,
    pub modpack_id: uuid::Uuid,
    pub pack_ver: String,
    pub mod_fingerprint: crate::mods::ModFingerprint,
    pub host_player_id: uuid::Uuid,
    pub create_request_id: uuid::Uuid,
}
