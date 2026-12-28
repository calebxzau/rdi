use anyhow::{Context, Result, ensure};
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachePaths {
    pub(super) dm: PathBuf,
    pub(super) cache: PathBuf,
    pub(in crate::client) hosting: PathBuf,
    pub(super) origin: String,
    pub(super) account: Uuid,
    pub(super) host: Uuid,
}

impl CachePaths {
    /// `origin` is the canonical server URI, including the trailing slash.
    pub fn new(game: &Path, origin: &str, account: Uuid, host: Uuid) -> Result<Self> {
        let game = game
            .canonicalize()
            .with_context(|| format!("resolve game directory {}", game.display()))?;
        ensure!(game.is_dir(), "game path is not a directory");
        let dm = game.join("rdi").join("dm");
        let cache = dm
            .join("cache")
            .join(origin_cache_key(origin)?)
            .join(account.to_string())
            .join(host.to_string());
        Ok(Self {
            hosting: dm.join("hosting").join(host.to_string()),
            dm,
            cache,
            origin: origin.to_owned(),
            account,
            host,
        })
    }

    pub fn root(&self) -> &Path {
        &self.cache
    }

    pub fn dm(&self) -> &Path {
        &self.dm
    }

    pub(in crate::client) fn game(&self) -> Result<&Path> {
        self.dm
            .parent()
            .and_then(Path::parent)
            .context("DM game path missing")
    }

    pub fn hosting(&self) -> &Path {
        &self.hosting
    }

    pub fn host(&self) -> Uuid {
        self.host
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn account(&self) -> Uuid {
        self.account
    }
}

/// Matches SHA-1 over DataOutputStream.writeUTF, including the u16 byte count.
pub fn origin_cache_key(origin: &str) -> Result<String> {
    let mut encoded = Vec::new();
    for unit in origin.encode_utf16() {
        match unit {
            1..=0x7f => encoded.push(unit as u8),
            0..=0x7ff => {
                encoded.push((0xc0 | (unit >> 6)) as u8);
                encoded.push((0x80 | (unit & 0x3f)) as u8);
            }
            _ => {
                encoded.push((0xe0 | (unit >> 12)) as u8);
                encoded.push((0x80 | ((unit >> 6) & 0x3f)) as u8);
                encoded.push((0x80 | (unit & 0x3f)) as u8);
            }
        }
        ensure!(
            encoded.len() <= u16::MAX as usize,
            "origin exceeds writeUTF limit"
        );
    }
    let mut digest = Sha1::new();
    digest.update((encoded.len() as u16).to_be_bytes());
    digest.update(encoded);
    Ok(hex::encode(digest.finalize()))
}
