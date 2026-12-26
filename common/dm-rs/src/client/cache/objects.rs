use super::fs::{self, Bounded};
use crate::wire::{Key, Kind, MAX_ENTRY, pack, unpack_full};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    fs::{OpenOptions, read_dir},
    path::{Path, PathBuf},
};

const MAX_PAYLOAD: usize = MAX_ENTRY + (1 << 20);

#[derive(Debug)]
pub struct ObjectCollision(pub Key);

impl std::fmt::Display for ObjectCollision {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "different contents for DM object {:?}", self.0)
    }
}

impl std::error::Error for ObjectCollision {}

pub(in crate::client) struct FileObjects {
    dir: PathBuf,
}

impl FileObjects {
    // The game holds the cache locks during dm.inspect. Opening a writer here
    // would delete temporary files that still belong to that game.
    pub(super) fn reader(root: &Path) -> Result<impl Fn(Key) -> Result<Vec<u8>>> {
        let dir = root.join("objects");
        ensure!(fs::checked_dir(&dir)?, "missing DM objects directory");
        let store = Self { dir };
        Ok(move |key| store.get(key))
    }

    pub(in crate::client) fn open(root: &Path) -> Result<Self> {
        let dir = root.join("objects");
        fs::create_dir(&dir)?;
        for bucket in 0..16 {
            let bucket = dir.join(format!("{bucket:x}"));
            fs::create_dir(&bucket)?;
            fs::clean_object_parts(&bucket)?;
        }
        let tmp = dir.join(".tmp");
        fs::create_dir(&tmp)?;
        fs::clean_object_parts(&tmp)?;
        Ok(Self { dir })
    }

    fn path(&self, key: Key) -> Result<PathBuf> {
        ensure!(
            key.1.size as usize <= MAX_ENTRY,
            "DM cache object exceeds size limit"
        );
        let name = format!(
            "{:x}/{}_{:016x}_{}.obj",
            key.1.hash >> 60,
            key.0 as u8,
            key.1.hash,
            key.1.size
        );
        let path = self.dir.join(name);
        fs::checked_dir(path.parent().unwrap())?;
        Ok(path)
    }

    pub(super) fn nonempty(&self, key: Key) -> Result<bool> {
        Ok(fs::plain_file(&self.path(key)?)?
            .is_some_and(|m| (1..=MAX_PAYLOAD as u64).contains(&m.len())))
    }

    fn read_payload(&self, key: Key) -> Result<Bounded> {
        if key.1.size == 0 {
            return Ok(Bounded::Bytes(vec![]));
        }
        fs::read_bounded(&self.path(key)?, 1, MAX_PAYLOAD)
    }

    fn raw(key: Key, payload: Vec<u8>) -> Result<Vec<u8>> {
        let raw = if key.0 == Kind::Raw || key.1.size == 0 {
            payload
        } else {
            unpack_full(&payload, key.1.size as usize)?
        };
        key.1.verify(&raw, None)?;
        Ok(raw)
    }

    fn require_payload(&self, key: Key) -> Result<Vec<u8>> {
        match self.read_payload(key)? {
            Bounded::Bytes(payload) => Ok(payload),
            Bounded::Missing => bail!("DM object missing: {key:?}"),
            Bounded::InvalidSize => bail!("invalid size of DM object {key:?}"),
        }
    }

    pub(in crate::client) fn get(&self, key: Key) -> Result<Vec<u8>> {
        Self::raw(key, self.require_payload(key)?)
    }

    pub(in crate::client) fn payload(&self, key: Key) -> Result<Vec<u8>> {
        let payload = self.require_payload(key)?;
        if key.0 == Kind::Raw || key.1.size == 0 {
            key.1.verify(&payload, None)?;
        } else {
            key.1
                .verify(&unpack_full(&payload, key.1.size as usize)?, None)?;
        }
        Ok(payload)
    }

    fn valid(&self, key: Key, check: &impl Fn() -> Result<()>) -> Result<Option<Vec<u8>>> {
        check()?;
        match self.read_payload(key)? {
            Bounded::Missing => return Ok(None),
            Bounded::Bytes(payload) => {
                if let Ok(raw) = Self::raw(key, payload) {
                    return Ok(Some(raw));
                }
            }
            Bounded::InvalidSize => {}
        }
        check()?;
        if key.1.size != 0 {
            fs::remove_file(&self.path(key)?)?;
        }
        Ok(None)
    }

    pub(super) fn verify(&self, key: Key, check: &impl Fn() -> Result<()>) -> Result<bool> {
        Ok(self.valid(key, check)?.is_some())
    }

    pub(in crate::client) fn put(
        &self,
        key: Key,
        raw: &[u8],
        frame: Option<&[u8]>,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        check()?;
        key.1.verify(raw, None)?;
        if key.1.size == 0 {
            return Ok(());
        }
        if let Some(existing) = self.valid(key, &check)? {
            ensure!(existing == raw, ObjectCollision(key));
            return Ok(());
        }
        let compressed;
        let payload = if key.0 == Kind::Raw {
            raw
        } else if let Some(frame) = frame {
            ensure!(frame.len() <= MAX_PAYLOAD, "invalid DM frame length");
            let decoded = unpack_full(frame, raw.len())?;
            ensure!(decoded == raw, "DM frame does not contain verified object");
            frame
        } else {
            compressed = pack(raw, 7, &[], MAX_PAYLOAD)?;
            &compressed
        };
        fs::publish(&self.path(key)?, payload, check)
    }

    pub(super) fn flush(
        &self,
        keys: impl IntoIterator<Item = Key>,
        check: &impl Fn() -> Result<()>,
    ) -> Result<()> {
        let mut dirs = HashSet::new();
        for key in keys {
            if key.1.size != 0 {
                check()?;
                let path = self.path(key)?;
                let file = fs::no_follow(OpenOptions::new().write(true))
                    .open(&path)
                    .with_context(|| format!("sync DM object at {}", path.display()))?;
                fs::check_file_handle(&file, &path)?;
                file.sync_all()?;
                dirs.insert(path.parent().unwrap().to_path_buf());
            }
        }
        for dir in dirs {
            fs::sync_dir(&dir)?;
        }
        Ok(())
    }

    pub(super) fn gc(&self, keys: &HashSet<Key>, check: &impl Fn() -> Result<()>) -> Result<()> {
        let live = keys
            .iter()
            .map(|key| self.path(*key))
            .collect::<Result<HashSet<_>>>()?;
        for bucket in 0..16 {
            let dir = self.dir.join(format!("{bucket:x}"));
            fs::checked_dir(&dir)?;
            for entry in read_dir(dir)? {
                check()?;
                let path = entry?.path();
                if !live.contains(&path) && path.extension().is_some_and(|s| s == "obj") {
                    fs::remove_file(&path)?;
                }
            }
        }
        Ok(())
    }
}
