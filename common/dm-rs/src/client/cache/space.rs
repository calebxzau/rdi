use super::{WorldPool, fs};
use crate::wire::{Manifest, Mode};
use anyhow::{Result, ensure};
use std::{collections::HashSet, io::ErrorKind, path::Path};

const HOST_CACHE_MAX: u64 = 512 << 20;
const TOTAL_CACHE_MAX: u64 = 2 << 30;

impl WorldPool {
    /// Validates disk and cache budgets without removing files from another cache.
    pub fn check_space(&self, manifest: &Manifest, mode: Mode) -> Result<()> {
        let _operation = self.lock_operation()?;
        self.validate_target(manifest, self.read_pointer()?)?;
        let mut estimated_world = 0u64;
        let mut missing = 0u64;
        let mut seen = HashSet::new();
        for (key, _) in manifest.records.entries(None) {
            self.active()?;
            let estimate = u64::from(key.1.size) + 4096;
            estimated_world += estimate;
            if key.1.size != 0 && seen.insert(key) && !self.objects.nonempty(key)? {
                missing += estimate;
            }
        }
        let reserve = if mode == Mode::Takeover {
            estimated_world + manifest.records.groups.len() as u64 * 8192 + (256 << 20)
        } else {
            HOST_CACHE_MAX
        };
        let mut available = fs::available_space(&self.paths.cache)?;
        let mut used = 0;
        let mut total = 0;
        if mode == Mode::Prefetch {
            used = size(&self.paths.cache, &|| self.active())?;
            total = size(&self.paths.dm.join("cache"), &|| self.active())?;
        }
        if (available < reserve + missing
            || (mode == Mode::Prefetch
                && (used.saturating_add(missing) > HOST_CACHE_MAX
                    || total.saturating_add(missing) > TOTAL_CACHE_MAX)))
            && let Some(id) = self.read_pointer()?
            && let Some(current) = self.read_manifest(&self.manifest(id))?
            && current.version()? == id
        {
            self.collect(&current, Some(manifest))?;
            available = fs::available_space(&self.paths.cache)?;
            if mode == Mode::Prefetch {
                used = size(&self.paths.cache, &|| self.active())?;
                total = size(&self.paths.dm.join("cache"), &|| self.active())?;
            }
        }
        ensure!(available >= reserve + missing, "insufficient DM disk space");
        if mode == Mode::Prefetch {
            ensure!(
                used.saturating_add(missing) <= HOST_CACHE_MAX,
                "DM host cache exceeds its size limit"
            );

            ensure!(
                total.saturating_add(missing) <= TOTAL_CACHE_MAX,
                "DM cache exceeds its total size limit"
            );
        }
        Ok(())
    }
}

fn size(root: &Path, check: &impl Fn() -> Result<()>) -> Result<u64> {
    check()?;
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let mut total = 0u64;
    for entry in entries {
        check()?;
        let entry = entry?;
        let metadata = match std::fs::symlink_metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if fs::is_link(&metadata) {
            continue;
        }
        if metadata.is_dir() {
            total = total.saturating_add(size(&entry.path(), check)?);
        } else if metadata.is_file() {
            let blocks = metadata.len().div_ceil(4096);
            total = total.saturating_add(blocks.saturating_mul(4096));
        }
    }
    Ok(total)
}
