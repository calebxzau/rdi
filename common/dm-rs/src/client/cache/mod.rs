//! The Java-compatible DM object pool and its recovery records.

pub(super) mod fs;
mod inspect;
pub(super) mod lock;
pub(super) mod objects;
mod paths;
mod session;
mod space;
#[cfg(test)]
mod tests;

pub use lock::LockBusy;
pub use objects::ObjectCollision;
pub use paths::{CachePaths, origin_cache_key};
pub use session::{PendingUpload, SessionMeta, SessionState};

use super::ObjectSource;
use crate::wire::{
    Key, MAX_PACKED, Manifest, ReadWire, Version, WriteWire, pack_manifest, unpack_manifest,
};
use anyhow::{Result, ensure};
use std::{collections::HashSet, path::PathBuf, sync::Mutex};

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("DM cache operation cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// Holds exclusive access to one cache and to its host storage in the game instance.
pub struct WorldPool {
    paths: CachePaths,
    objects: objects::FileObjects,
    cancelled: Box<dyn Fn() -> bool + Send + Sync>,
    operation: Mutex<()>,
    pub(super) registered: Mutex<Option<super::remote::Session>>,
    _host_lock: lock::Lock,
    _cache_lock: lock::Lock,
}

impl CachePaths {
    fn manifest(&self, id: Version) -> PathBuf {
        self.cache
            .join("manifests")
            .join(format!("{}_{}.bin", id.sequence, id.cycle))
    }

    fn read_manifest(&self, path: &std::path::Path) -> Result<Option<Manifest>> {
        let fs::Bounded::Bytes(bytes) = fs::read_bounded(path, 1, MAX_PACKED)? else {
            return Ok(None);
        };
        Ok(unpack_manifest(&bytes)
            .ok()
            .filter(|manifest| manifest.host == self.host))
    }

    fn read_pointer(&self) -> Result<Option<Version>> {
        let fs::Bounded::Bytes(bytes) = fs::read_bounded(&self.cache.join("current.bin"), 57, 61)?
        else {
            return Ok(None);
        };
        let (mut data, crc) = bytes.split_at(bytes.len() - 4);
        if crc32fast::hash(data).to_le_bytes() != crc || data.uuid().ok() != Some(self.host) {
            return Ok(None);
        }
        let version = data.version().ok();
        Ok(version.filter(|_| data.is_empty()))
    }
}

impl WorldPool {
    pub fn open(
        paths: CachePaths,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(!cancelled(), Cancelled);
        let game = paths.game()?;
        fs::checked_chain(game, &paths.cache, true)?;
        let cache_lock = lock::Lock::acquire(&paths.cache)?;
        ensure!(!cancelled(), Cancelled);
        let host_lock_dir = paths.dm.join("locks").join(paths.host.to_string());
        fs::checked_chain(game, &host_lock_dir, true)?;
        let host_lock = lock::Lock::acquire(&host_lock_dir)?;
        ensure!(!cancelled(), Cancelled);
        for dir in [paths.cache.join("staging"), paths.cache.join("manifests")] {
            fs::create_dir(&dir)?;
            fs::clean_object_parts(&dir)?;
        }
        fs::clean_object_parts(&paths.cache)?;
        let objects = objects::FileObjects::open(&paths.cache)?;
        Ok(Self {
            paths,
            objects,
            cancelled: Box::new(cancelled),
            operation: Mutex::new(()),
            registered: Mutex::new(None),
            _host_lock: host_lock,
            _cache_lock: cache_lock,
        })
    }

    pub fn paths(&self) -> &CachePaths {
        &self.paths
    }

    pub fn active(&self) -> Result<()> {
        ensure!(!(self.cancelled)(), Cancelled);
        Ok(())
    }

    fn lock_operation(&self) -> Result<std::sync::MutexGuard<'_, ()>> {
        self.active()?;
        let guard = self
            .operation
            .lock()
            .map_err(|_| anyhow::anyhow!("DM cache operation interrupted"))?;
        self.active()?;
        Ok(guard)
    }

    pub fn read_session_meta(&self) -> Result<Option<SessionMeta>> {
        let _operation = self.lock_operation()?;
        self.paths.read_session_meta()
    }

    pub fn store(&self) -> &impl ObjectSource {
        self
    }

    pub fn put(&self, key: Key, raw: &[u8], frame: Option<&[u8]>) -> Result<()> {
        let _operation = self.lock_operation()?;
        self.objects.put(key, raw, frame, || self.active())
    }

    pub fn verify(&self, key: Key) -> Result<bool> {
        let _operation = self.lock_operation()?;
        self.objects.verify(key, &|| self.active())
    }

    fn target(&self) -> PathBuf {
        self.paths.cache.join("staging/target.manifest.bin")
    }

    fn pointer(&self) -> PathBuf {
        self.paths.cache.join("current.bin")
    }

    fn repair(&self) -> PathBuf {
        self.paths.cache.join("repair")
    }

    fn manifest(&self, id: Version) -> PathBuf {
        self.paths.manifest(id)
    }

    fn read_manifest(&self, path: &std::path::Path) -> Result<Option<Manifest>> {
        self.paths.read_manifest(path)
    }

    fn read_pointer(&self) -> Result<Option<Version>> {
        self.paths.read_pointer()
    }

    pub fn current(&self, full: bool) -> Result<Option<Manifest>> {
        let _operation = self.lock_operation()?;
        if fs::plain_file(&self.pointer())?.is_none() {
            return Ok(None);
        }
        if let Some(id) = self.read_pointer()?
            && let Some(manifest) = self.read_manifest(&self.manifest(id))?
            && manifest.version()? == id
        {
            let mut complete = true;
            let mut seen = HashSet::new();
            for (key, _) in manifest.records.entries(None) {
                self.active()?;
                if key.1.size == 0 || !seen.insert(key) {
                    continue;
                }
                if !(if full {
                    self.objects.verify(key, &|| self.active())?
                } else {
                    self.objects.nonempty(key)?
                }) {
                    complete = false;
                    break;
                }
            }
            if complete {
                return Ok(Some(manifest));
            }
        }
        self.mark_repair()?;
        Ok(None)
    }

    fn mark_repair(&self) -> Result<()> {
        fs::publish(&self.repair(), &[1], || self.active())?;
        self.active()?;
        fs::remove_file(&self.pointer())?;
        fs::sync_dir(&self.paths.cache)
    }

    pub fn invalidate(&self) -> Result<()> {
        let _operation = self.lock_operation()?;
        self.mark_repair()
    }

    pub fn repairing(&self) -> Result<bool> {
        let _operation = self.lock_operation()?;
        Ok(fs::plain_file(&self.repair())?.is_some() || fs::plain_file(&self.target())?.is_some())
    }

    pub fn resume(&self) -> Result<Option<Manifest>> {
        let _operation = self.lock_operation()?;
        let manifest = self.read_manifest(&self.target())?;
        if manifest.is_none() {
            self.active()?;
            fs::remove_file(&self.target())?;
        }
        Ok(manifest)
    }

    pub fn discard_target(&self) -> Result<()> {
        let _operation = self.lock_operation()?;
        fs::remove_file(&self.target())
    }

    fn validate_target(&self, manifest: &Manifest, previous: Option<Version>) -> Result<Version> {
        ensure!(manifest.host == self.paths.host, "wrong DM host for cache");
        let id = manifest.version()?;
        ensure!(
            previous.is_none_or(|p| id == p || id.sequence > p.sequence),
            "DM cache target is older than its current version"
        );
        Ok(id)
    }

    pub fn stage(&self, manifest: &Manifest) -> Result<()> {
        let _operation = self.lock_operation()?;
        self.validate_target(manifest, self.read_pointer()?)?;
        fs::publish(&self.target(), &pack_manifest(manifest)?, || self.active())
    }

    pub fn missing(&self, manifest: &Manifest) -> Result<Vec<u32>> {
        let _operation = self.lock_operation()?;
        self.validate_target(manifest, self.read_pointer()?)?;
        let mut seen = HashSet::new();
        let mut missing = Vec::new();
        for (index, (key, _)) in manifest.records.entries(None).enumerate() {
            self.active()?;
            if key.1.size != 0
                && seen.insert(key)
                && !self.objects.verify(key, &|| self.active())?
            {
                missing.push(u32::try_from(index)?);
            }
        }
        Ok(missing)
    }

    pub fn publish(&self, manifest: &Manifest) -> Result<()> {
        let _operation = self.lock_operation()?;
        let previous = self.read_pointer()?;
        let id = self.validate_target(manifest, previous)?;
        if let Some(staged) = self.read_manifest(&self.target())? {
            ensure!(staged.version()? == id, "another DM target is staged");
        }
        let live: HashSet<_> = manifest.records.entries(None).map(|(key, _)| key).collect();
        for key in &live {
            ensure!(
                self.objects.verify(*key, &|| self.active())?,
                "DM cache object missing or damaged: {key:?}"
            );
        }
        let mut previous_live = HashSet::new();
        if let Some(previous) = previous
            && let Some(old) = self.read_manifest(&self.manifest(previous))?
            && old.version()? == previous
        {
            previous_live.extend(old.records.entries(None).map(|(key, _)| key));
        }
        self.objects
            .flush(live.difference(&previous_live).copied(), &|| self.active())?;
        fs::publish(&self.manifest(id), &pack_manifest(manifest)?, || {
            self.active()
        })?;
        let mut head = self.paths.host.as_bytes().to_vec();
        head.version(&id, false)?;
        head.extend(crc32fast::hash(&head).to_le_bytes());
        fs::publish(&self.pointer(), &head, || self.active())?;
        Ok(())
    }

    /// Completes cleanup after publication, including after a restart.
    pub fn finish_publication(&self, manifest: &Manifest) -> Result<()> {
        let _operation = self.lock_operation()?;
        let id = self.validate_target(manifest, None)?;
        ensure!(
            self.read_pointer()? == Some(id),
            "DM manifest is not current"
        );
        if let Some(staged) = self.read_manifest(&self.target())?
            && staged.sequence >= id.sequence
            && staged.version()? != id
        {
            return Ok(());
        }
        fs::remove_file(&self.target())?;
        fs::remove_file(&self.repair())?;
        self.collect(manifest, None)
    }

    // Caller holds operation. Keep both the published head and any download
    // that has already started or is about to be admitted under the quota.
    fn collect(&self, manifest: &Manifest, incoming: Option<&Manifest>) -> Result<()> {
        let Some(mut protected) = self.paths.protected_versions()? else {
            return Ok(());
        };
        let staged = self.read_manifest(&self.target())?;
        if staged.is_none() && fs::plain_file(&self.target())?.is_some() {
            return Ok(());
        }
        let mut live = HashSet::new();
        let mut files = HashSet::new();
        for m in [Some(manifest), incoming, staged.as_ref()]
            .into_iter()
            .flatten()
        {
            files.insert(self.manifest(m.version()?));
            live.extend(m.records.entries(None).map(|(key, _)| key));
        }
        protected.dedup();
        for version in protected {
            let path = self.manifest(version);
            if files.insert(path.clone()) && fs::plain_file(&path)?.is_some() {
                let Some(m) = self.read_manifest(&path)? else {
                    return Ok(());
                };
                ensure!(m.version()? == version, "DM recovery manifest changed");
                live.extend(m.records.entries(None).map(|(key, _)| key));
            }
        }
        self.objects.gc(&live, &|| self.active())?;
        for entry in std::fs::read_dir(self.paths.cache.join("manifests"))? {
            self.active()?;
            let path = entry?.path();
            if !files.contains(&path) && path.extension().is_some_and(|s| s == "bin") {
                fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
}

impl ObjectSource for WorldPool {
    fn get(&self, key: Key) -> Result<Vec<u8>> {
        let _operation = self.lock_operation()?;
        self.objects.get(key)
    }

    fn payload(&self, key: Key) -> Result<Vec<u8>> {
        let _operation = self.lock_operation()?;
        self.objects.payload(key)
    }
}
