//! Package frozen records without modifying the confirmed object pool or world.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

use super::{ObjectSource, layout};
use crate::wire::{
    self, Chunk, Delta, Digest20, Envelope, File, Group, Key, Kind, Manifest, Object, Records,
    Upload,
};

/// Values supplied by the owning transaction, outside the game's batch descriptors.
pub enum Input<'a> {
    Initial {
        meta: Vec<u8>,
    },
    Upload {
        base: &'a Manifest,
        source: &'a dyn ObjectSource,
        info: Upload,
    },
}

/// A private bundle. The transaction must persist the original stream before
/// releasing this handle. Dropping it discards all temporary files.
pub struct Sealed {
    target: Manifest,
    digest: Digest20,
    packet: NamedTempFile,
    objects: Objects,
}

impl Sealed {
    pub fn target(&self) -> &Manifest {
        &self.target
    }

    pub fn digest(&self) -> Digest20 {
        self.digest
    }

    pub fn path(&self) -> &Path {
        self.packet.path()
    }

    pub fn objects(&self) -> impl Iterator<Item = Key> + '_ {
        self.objects.files.keys().copied()
    }
}

impl ObjectSource for Sealed {
    fn get(&self, key: Key) -> Result<Vec<u8>> {
        self.objects.read(key)
    }

    fn payload(&self, key: Key) -> Result<Vec<u8>> {
        let bytes = self.get(key)?;
        if key.0 == Kind::Raw {
            return Ok(bytes);
        }
        wire::pack(&bytes, 7, &[], wire::MAX_ENTRY + (1 << 20))
    }
}

struct Objects {
    directory: TempDir,
    files: HashMap<Key, PathBuf>,
}

impl Objects {
    fn read(&self, key: Key) -> Result<Vec<u8>> {
        if key.0 == Kind::Raw && key.1.size == 0 {
            key.1.verify(&[], None)?;
            return Ok(Vec::new());
        }
        let path = self.files.get(&key).context("missing frozen object")?;
        let bytes = fs::read(path)?;
        key.1.verify(&bytes, None)?;
        Ok(bytes)
    }

    fn insert(&mut self, kind: Kind, bytes: &[u8]) -> Result<Object> {
        let object = Object::of(bytes)?;
        let key = Key(kind, object);
        if self.files.contains_key(&key) {
            object.verify(bytes, Some(&self.read(key)?))?;
        } else if object.size > 0 {
            let path = self.directory.path().join(self.files.len().to_string());
            let mut file = fs::File::create_new(&path)?;
            file.write_all(bytes)?;
            self.files.insert(key, path);
        }
        Ok(object)
    }

    fn verify_reuse(
        &self,
        base: &Manifest,
        source: &dyn ObjectSource,
        active: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let known: HashSet<_> = base.records.entries(None).map(|(key, _)| key).collect();
        for &key in self.files.keys() {
            if known.contains(&key) {
                active()?;
                let frozen = self.read(key)?;
                key.1.verify(&frozen, Some(&source.get(key)?))?;
            }
        }
        Ok(())
    }
}

pub(super) enum SlotChange {
    Write(Object),
    Delete,
    Reuse,
}

pub(super) struct Builder {
    objects: Objects,
    pub files: BTreeMap<String, File>,
    pub slots: BTreeMap<(Group, u16), SlotChange>,
}

impl Builder {
    pub fn new(parent: &Path) -> Result<Self> {
        Ok(Self {
            objects: Objects {
                directory: layout::private_dir(parent, "dm-frozen-")?,
                files: HashMap::new(),
            },
            files: BTreeMap::new(),
            slots: BTreeMap::new(),
        })
    }

    pub fn record(&mut self, kind: Kind, bytes: &[u8]) -> Result<Object> {
        self.objects.insert(kind, bytes)
    }

    pub fn seal(
        self,
        input: Input<'_>,
        upload_dictionary: bool,
        active: &mut impl FnMut() -> Result<()>,
    ) -> Result<Sealed> {
        active()?;
        let (base, source, captured_at) = match &input {
            Input::Initial { meta } => {
                let value: serde_json::Value = serde_json::from_slice(meta)?;
                (
                    None,
                    None,
                    value["capturedAtMs"]
                        .as_u64()
                        .context("missing capture timestamp")?,
                )
            }
            Input::Upload { base, source, info } => {
                self.objects.verify_reuse(base, *source, active)?;
                (Some(*base), Some(*source), info.captured_at)
            }
        };
        let timestamp = u32::try_from(captured_at / 1000)?;
        let mut target = Manifest {
            host: base.map_or(Uuid::nil(), |m| m.host),
            sequence: base
                .map_or(0, |m| m.sequence)
                .checked_add(1)
                .context("DM sequence exhausted")?,
            cycle: Uuid::now_v7(),
            records: Records::default(),
        };
        let mut changes = Records::default();
        for (path, record) in self.files {
            active()?;
            let old = base.and_then(|m| m.records.files.get(&path));
            if record == File::Delete {
                ensure!(old.is_some(), "cannot delete an absent file: {path}");
            } else {
                target.records.files.insert(path.clone(), record);
            }
            if old != Some(&record) {
                changes.files.insert(path, record);
            }
        }
        for ((group, slot), change) in self.slots {
            active()?;
            let old = base
                .and_then(|m| m.records.groups.get(&group))
                .and_then(|slots| slots.get(&slot));
            let record = match change {
                SlotChange::Write(object) => match old {
                    Some(Chunk::Put(prior, time)) if *prior == object => Chunk::Put(object, *time),
                    _ => Chunk::Put(object, timestamp),
                },
                SlotChange::Delete => {
                    ensure!(old.is_some(), "cannot delete an absent slot");
                    Chunk::Delete
                }
                SlotChange::Reuse => *old.context("cannot reuse an absent slot")?,
            };
            if record != Chunk::Delete {
                target
                    .records
                    .groups
                    .entry(group.clone())
                    .or_default()
                    .insert(slot, record);
            }
            if old != Some(&record) {
                changes
                    .groups
                    .entry(group)
                    .or_default()
                    .insert(slot, record);
            }
        }
        let version = target.version()?;
        layout::validate_paths(&target, active)?;
        let envelope = match input {
            Input::Initial { meta } => Envelope::Initial {
                meta,
                manifest: target.clone(),
            },
            Input::Upload { base, info, .. } => Envelope::Upload(
                info,
                Delta {
                    host: base.host,
                    base: base.version()?,
                    target: version,
                    records: changes,
                },
            ),
        };
        let mut packet = NamedTempFile::new_in(self.objects.directory.path())?;
        let mut writer = BufWriter::new(packet.as_file_mut());
        let frozen = |key| {
            active()?;
            self.objects.read(key)
        };
        let digest = match (base, source) {
            (Some(base), Some(source)) if upload_dictionary => envelope
                .encode_upload_with_dictionary(&mut writer, base, frozen, |key| source.get(key))?,
            _ => envelope.encode(&mut writer, base, frozen)?,
        };
        writer.flush()?;
        drop(writer);
        packet.as_file().sync_all()?;
        active()?;
        Ok(Sealed {
            target,
            digest,
            packet,
            objects: self.objects,
        })
    }
}
