//! Client-side DM operations. The game adapter alone holds the live Minecraft world.
use crate::wire::Key;
use anyhow::Result;

pub mod builder;
pub mod cache;
pub mod create;
pub mod layout;
pub mod remote;
pub mod session;
pub mod staging;
pub mod submit;
pub mod sync_chunks;
pub mod takeover;
pub mod transfer;
pub mod tunnel;

/// Read from verified cache objects or an isolated staging overlay.
pub trait ObjectSource {
    fn get(&self, key: Key) -> Result<Vec<u8>>;
    /// Return the original complete Zstd frame for a region slot.
    fn payload(&self, key: Key) -> Result<Vec<u8>>;
}
