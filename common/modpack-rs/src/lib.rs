//! Shared launcher / dm-master protocol. A Rev selects two immutable snapshots.
mod manifest;
mod metadata;
mod platform;
mod publication;
pub use manifest::*;
pub use metadata::*;
pub use platform::curseforge_download_url;
pub use publication::*;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    #[default]
    V1,
    V2,
}

impl Source {
    /// Resolve an existing pack in its own service, even for an old NeoForge pack.
    pub fn resolve(existing: Option<Self>, minecraft: &str, loader: &str) -> Result<Self> {
        let minecraft = minecraft.trim();
        let loader = loader.trim();
        ensure!(
            !minecraft.is_empty() && !loader.is_empty(),
            "缺少MC版本或加载器"
        );
        let supported = (minecraft == "1.21.1" || minecraft.eq_ignore_ascii_case("V211"))
            && loader.eq_ignore_ascii_case("neoforge");
        ensure!(
            existing != Some(Self::V2) || supported,
            "V2仅支持1.21.1 NeoForge"
        );
        Ok(existing.unwrap_or(if supported { Self::V2 } else { Self::V1 }))
    }
}

/// A host pins the revision number as well as the version's stable identity.
/// An old host carries neither field. Never resolve a partially specified revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Revision {
    pub modpack_id: Uuid,
    pub version_id: Uuid,
    pub rev_id: i32,
}

impl Revision {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.modpack_id.get_version_num() == 7
                && self.version_id.get_version_num() == 7
                && self.rev_id > 0,
            "整合包修订标识无效"
        );
        Ok(())
    }

    pub fn from_host(
        source: Source,
        modpack_id: Uuid,
        version_id: Option<Uuid>,
        rev_id: Option<i32>,
    ) -> Result<Option<Self>> {
        match (source, version_id, rev_id) {
            (Source::V1, None, None) => Ok(None),
            (Source::V2, Some(version_id), Some(rev_id)) => {
                let r = Self {
                    modpack_id,
                    version_id,
                    rev_id,
                };
                r.validate()?;
                Ok(Some(r))
            }
            _ => anyhow::bail!("整合包来源与修订标识不符"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Building,
    Ready,
    Failed,
    Yanked,
    Blocked,
    Purged,
}

impl Status {
    /// The caller verifies membership and the exact host binding in PostgreSQL.
    pub fn permits_install(self, bound_member: bool) -> bool {
        self == Self::Ready || (self == Self::Yanked && bound_member)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallManifest {
    pub revision: Revision,
    pub name: String,
    pub version_name: String,
    pub content: Content,
}
