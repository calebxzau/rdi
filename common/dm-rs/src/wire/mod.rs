//! DM v3 wire protocol. Decoders do not publish or mutate a world.
mod binary;
mod manifest;
mod stream;
mod sync;

pub use binary::{
    MAX_ENTRY, MAX_HISTORY, MAX_PACKED, MAX_UPLOAD, PatchTooLarge, ReadWire, WriteWire, pack,
    raw_hash,
};
#[cfg(feature = "client")]
pub(crate) use manifest::path as check_path;
pub use manifest::*;
pub use stream::*;
pub use sync::*;

#[cfg(test)]
mod tests;
