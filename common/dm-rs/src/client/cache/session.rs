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
    pub(super) fn read_session_meta(&self) -> Result<Option<SessionMeta>> {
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

    pub(super) fn has_preserved_world(&self) -> Result<bool> {
        if fs::checked_chain(&self.dm, &self.hosting, false)? {
            return Ok(true);
        }
        let rescue = self.dm.join("rescue");
        if !fs::checked_dir(&rescue)? {
            return Ok(false);
        }
        let host = self.host.to_string();
        let prefix = format!("{host}-");
        for entry in std::fs::read_dir(rescue)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name == host || name.starts_with(&prefix))
                && fs::checked_dir(&entry.path())?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
