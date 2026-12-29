use super::{ObjectSource, WorldPool};
use crate::{
    client::cache::{ObjectCollision, PendingUpload, fs, objects::FileObjects},
    wire::{Envelope, Key, Manifest, StreamType},
};
use anyhow::{Result, ensure};
use std::{collections::HashSet, fs::OpenOptions, io::BufReader};

pub(in crate::client) struct Overlay {
    pub target: Manifest,
    objects: FileObjects,
    pub(in crate::client) keys: HashSet<Key>,
    pub(in crate::client) session: uuid::Uuid,
    pub(in crate::client) uses_dictionary: bool,
    _temporary: tempfile::TempDir,
}

impl Overlay {
    pub(super) fn contains(&self, key: Key) -> bool {
        self.keys.contains(&key)
    }

    pub(in crate::client) fn get(&self, key: Key) -> Result<Vec<u8>> {
        self.objects.get(key)
    }

    pub(in crate::client) fn payload(&self, key: Key) -> Result<Vec<u8>> {
        self.objects.payload(key)
    }
}

/// Invalid or missing archives have no restoration option. Preserve the original
/// file and the last confirmed cache until the player makes a new decision.
pub(in crate::client) fn verify(
    pool: &WorldPool,
    base: &Manifest,
    pending: &PendingUpload,
) -> Result<Option<Overlay>> {
    let directory = pool.paths().hosting().join("pending-upload");
    if !fs::checked_dir(&directory)? {
        return Ok(None);
    }
    let path = directory.join("upload.dmup");
    if fs::plain_file(&path)?.is_none() {
        return Ok(None);
    }
    let file = fs::no_follow(OpenOptions::new().read(true)).open(&path)?;
    fs::check_file_handle(&file, &path)?;
    let temporary = tempfile::Builder::new()
        .prefix("recover-")
        .tempdir_in(pool.paths().root())?;
    let objects = FileObjects::open(temporary.path())?;
    let prior = base
        .records
        .entries(None)
        .map(|(key, _)| key)
        .collect::<HashSet<_>>();
    let mut keys = HashSet::new();
    let mut storage_failure = None;
    let decoded = Envelope::decode_with_dictionary_flag(
        BufReader::new(file),
        StreamType::Upload(pending.sha1),
        Some(base),
        |key| pool.get(key),
        |header| {
            let Envelope::Upload(info, delta) = header else {
                anyhow::bail!("expected DMUP")
            };
            ensure!(
                info.player == pool.paths().account()
                    && delta.host == pool.paths().host()
                    && delta.target == pending.target,
                "pending upload identification mismatch"
            );
            Ok(())
        },
        |key, raw, frame| {
            if prior.contains(&key) {
                if pool.get(key)? != raw {
                    storage_failure = Some(ObjectCollision(key).into());
                    anyhow::bail!("conflict with confirmed DM object")
                }
                return Ok(());
            }
            if let Err(error) = objects.put(key, raw, frame, || pool.active()) {
                storage_failure = Some(error);
                anyhow::bail!("failed to stage pending upload")
            }
            keys.insert(key);
            Ok(())
        },
    );
    if let Some(error) = storage_failure {
        return Err(error);
    }
    pool.active()?;
    let Ok((Envelope::Upload(info, delta), uses_dictionary)) = decoded else {
        return Ok(None);
    };
    let target = delta.apply(base)?;
    Ok(Some(Overlay {
        target,
        session: info.session,
        uses_dictionary,
        objects,
        keys,
        _temporary: temporary,
    }))
}
