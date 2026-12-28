use super::{CachePaths, WorldPool, fs};
use crate::wire::{Digest20, Version};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

const LEGACY_ORIGIN: &str = "https://bkrdi.calebxzhou.cn:15566/";
const PRIMARY_ORIGIN: &str = "https://rdi.calebxzhou.cn:15566/";
const MAX_SESSION_META: usize = 64 << 10;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq)]
pub enum SessionState {
    Hosting,
    FinalUploadTimedOut,
    FinalSaveFailed,
    Clean,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingUpload {
    pub target: Version,
    pub sha1: Digest20,
    pub final_upload: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionMeta {
    pub state: SessionState,
    pub opened_base: Version,
    pub last_confirmed: Version,
    pub pending_upload: Option<PendingUpload>,
}

impl WorldPool {
    /// Publish metadata only while the host and account cache locks are held.
    pub(in crate::client) fn save_session_meta(&self, meta: &SessionMeta) -> Result<()> {
        let paths = self.paths();
        fs::checked_chain(&paths.dm, &paths.hosting, true)?;
        self.write_session_meta(&paths.hosting, meta)
    }

    pub(in crate::client) fn write_session_meta(
        &self,
        directory: &std::path::Path,
        meta: &SessionMeta,
    ) -> Result<()> {
        let paths = self.paths();
        let mut record = serde_json::json!({
            "hostId": paths.host,
            "accountId": paths.account,
            "origin": paths.origin,
            "openedBase": meta.opened_base,
            "lastConfirmed": meta.last_confirmed,
            "state": meta.state,
            "updatedAtMs": SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64,
        });
        if let Some(upload) = &meta.pending_upload {
            record["pendingUpload"] = serde_json::json!({
                "target": upload.target,
                "sha1": hex::encode(upload.sha1),
                "final": upload.final_upload,
            });
        }
        let bytes = serde_json::to_vec(&record)?;
        fs::publish(&directory.join("session-meta.json"), &bytes, || {
            self.active()
        })
    }
}

impl CachePaths {
    /// Reads the older game's confirmed state without changing the saved record.
    pub(in crate::client) fn read_session_meta(&self) -> Result<Option<SessionMeta>> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Record {
            host_id: String,
            account_id: String,
            origin: String,
            state: SessionState,
            opened_base: Version,
            last_confirmed: Version,
            pending_upload: Option<Pending>,
        }

        #[derive(Deserialize)]
        struct Pending {
            target: Version,
            sha1: String,
            #[serde(rename = "final")]
            final_upload: bool,
        }

        if !fs::checked_chain(&self.dm, &self.hosting, false)? {
            return Ok(None);
        }
        let path = self.hosting.join("session-meta.json");
        let bytes = match fs::read_bounded(&path, 1, MAX_SESSION_META)? {
            fs::Bounded::Missing => return Ok(None),
            fs::Bounded::InvalidSize => bail!("invalid size of session metadata"),
            fs::Bounded::Bytes(bytes) => bytes,
        };
        let record: Record = serde_json::from_slice(&bytes)?;
        let legacy = record.origin == LEGACY_ORIGIN && self.origin == PRIMARY_ORIGIN;
        ensure!(
            record.host_id == self.host.to_string()
                && record.account_id == self.account.to_string()
                && (record.origin == self.origin || legacy),
            "local DM session belongs to another account, host or server"
        );
        let pending_upload = record
            .pending_upload
            .map(|pending| -> Result<_> {
                let mut sha1 = [0; 20];
                hex::decode_to_slice(pending.sha1, &mut sha1)?;
                Ok(PendingUpload {
                    target: pending.target,
                    sha1,
                    final_upload: pending.final_upload,
                })
            })
            .transpose()?;
        Ok(Some(SessionMeta {
            state: record.state,
            opened_base: record.opened_base,
            last_confirmed: record.last_confirmed,
            pending_upload,
        }))
    }

    /// A rescued world is self-contained. Only a pending packet depends on
    /// the cache. Read its own identity record before marking that base.
    pub(super) fn protected_versions(&self) -> Result<Option<Vec<Version>>> {
        let journal = self
            .dm
            .join("locks")
            .join(self.host.to_string())
            .join("install.json");
        if fs::plain_file(&journal)?.is_some() {
            return Ok(None);
        }
        let mut versions = Vec::new();
        let mut sessions = vec![self.hosting.clone()];
        let rescue = self.dm.join("rescue");
        if fs::checked_dir(&rescue)? {
            let prefix = format!("{}-", self.host);
            for item in std::fs::read_dir(rescue)? {
                let item = item?;
                if item
                    .file_name()
                    .to_str()
                    .is_some_and(|s| s == self.host.to_string() || s.starts_with(&prefix))
                {
                    sessions.push(item.path());
                }
            }
        }
        for directory in sessions {
            if !fs::checked_chain(&self.dm, &directory, false)? {
                continue;
            }
            let pending = fs::checked_dir(&directory.join("pending-upload"))?;
            if !pending && directory != self.hosting {
                continue;
            }
            let mut paths = self.clone();
            paths.hosting = directory;
            let Some(meta) = paths.read_session_meta()? else {
                if pending {
                    return Ok(None);
                }
                continue;
            };
            if pending || meta.pending_upload.is_some() {
                versions.push(meta.last_confirmed);
                if let Some(upload) = meta.pending_upload {
                    versions.push(upload.target);
                }
            }
        }
        Ok(Some(versions))
    }
}
