//! Single-operation handoff of frozen game data. The game writes only in
//! `incoming`, publishes a ready marker last, and waits for acknowledgement.
use std::collections::{BTreeSet, HashSet};
use std::fs::OpenOptions;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use flate2::bufread::GzDecoder;
use rdi_anvilrw::NbtDocument;
use serde::Deserialize;
use sha1::{Digest, Sha1};
use tempfile::TempDir;
use uuid::Uuid;

use super::{
    builder::{Builder, Input, Sealed, SlotChange},
    cache::fs,
    layout,
};
use crate::wire::{self, Digest20, File, Group, Kind, Manifest, Version};

pub const MAX_BATCH_ENTRIES: usize = 256;
pub const MAX_BATCH_BYTES: usize = 64 << 20;
pub const MAX_DESCRIPTOR: usize = 1 << 20;
pub const MAX_SEAL: usize = 16 << 20;
const MAX_ENTRIES: usize = 100_000;
const MAX_CAPTURE_BYTES: u64 = 8192 << 20;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Batch {
    operation_id: Uuid,
    sequence: u32,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum Entry {
    Raw {
        path: String,
        file: String,
        length: u32,
        sha1: String,
    },
    Nbt {
        path: String,
        file: String,
        length: u32,
        sha1: String,
    },
    Dir {
        path: String,
    },
    RemoveFile {
        path: String,
    },
    Put {
        #[serde(flatten)]
        slot: Slot,
        file: String,
        length: u32,
        sha1: String,
    },
    Delete(Slot),
    Reuse(Slot),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    dimension: String,
    x: i32,
    z: i32,
    folder: u8,
    slot: u16,
}

impl Slot {
    fn key(self) -> Result<(Group, u16)> {
        let group = Group {
            dimension: self.dimension,
            x: self.x,
            z: self.z,
            folder: self.folder,
        };
        group.check()?;
        ensure!(self.slot < 1024, "invalid Anvil slot");
        Ok((group, self.slot))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Seal {
    operation_id: Uuid,
    batch_count: u32,
    expected_base: Option<Version>,
    files: Vec<String>,
    slots: Vec<Slot>,
}

/// The parent belongs to the owning transaction. The game must never write
/// outside the operation's incoming directory or modify a ready batch.
pub struct Capture {
    operation_id: Uuid,
    base: Option<(Uuid, Version)>,
    incoming: TempDir,
    builder: Builder,
    accepted: Vec<Digest20>,
    used: HashSet<String>,
    failed: bool,
    raw_bytes: u64,
}

impl Capture {
    pub fn new(parent: &Path, operation_id: Uuid, base: Option<&Manifest>) -> Result<Self> {
        wire::check_id(operation_id)?;
        let base = base
            .map(|m| -> Result<_> {
                ensure!(!m.host.is_nil(), "checkpoint requires a host");
                Ok((m.host, m.version()?))
            })
            .transpose()?;
        Ok(Self {
            operation_id,
            base,
            incoming: layout::private_dir(parent, "dm-incoming-")?,
            builder: Builder::new(parent)?,
            accepted: Vec::new(),
            used: HashSet::new(),
            failed: false,
            raw_bytes: 0,
        })
    }

    pub fn incoming(&self) -> &Path {
        self.incoming.path()
    }

    // Keep the large inventories off the control connection. No path or
    // allocation size comes from the caller. Reuse the payload handle checks.
    fn marker(
        &self,
        name: &str,
        limit: usize,
        active: &mut impl FnMut() -> Result<()>,
    ) -> Result<Vec<u8>> {
        active()?;
        ensure!(
            fs::checked_dir(self.incoming())?,
            "missing incoming directory"
        );
        let length = fs::plain_file(&self.incoming().join(name))?
            .context("missing frozen inventory")?
            .len();
        ensure!(length <= limit as u64, "oversized frozen inventory");
        read_exact_file(self.incoming(), name, length as usize, active)
    }

    pub fn accept_ready(
        &mut self,
        sequence: u32,
        mut active: impl FnMut() -> Result<()>,
    ) -> Result<u32> {
        ensure!(!self.failed, "failed DM capture");
        let bytes = self.marker(&format!("{sequence}.ready"), MAX_DESCRIPTOR, &mut active)?;
        let result = self.accept_inner(&bytes, Some(sequence), &mut active);
        self.failed = result.is_err();
        result
    }

    /// The game publishes both files before requesting a seal. The owner
    /// supplies the trusted session and account outside these two documents.
    pub fn seal_files(&self, mut active: impl FnMut() -> Result<()>) -> Result<(Vec<u8>, Vec<u8>)> {
        Ok((
            self.marker("seal.json", MAX_SEAL, &mut active)?,
            self.marker("meta.json", wire::MAX_PACKED, &mut active)?,
        ))
    }

    /// The game can release this batch's files after success. An identical
    /// retry returns the prior acknowledgement even after those files are gone.
    pub fn accept(
        &mut self,
        batch_json: &[u8],
        mut active: impl FnMut() -> Result<()>,
    ) -> Result<u32> {
        ensure!(!self.failed, "failed DM capture");
        let result = self.accept_inner(batch_json, None, &mut active);
        self.failed = result.is_err();
        result
    }

    fn accept_inner(
        &mut self,
        json: &[u8],
        sequence: Option<u32>,
        active: &mut impl FnMut() -> Result<()>,
    ) -> Result<u32> {
        active()?;
        ensure!(json.len() <= MAX_DESCRIPTOR, "oversized batch descriptor");
        let batch: Batch = serde_json::from_slice(json)?;
        ensure!(
            sequence.is_none_or(|value| batch.sequence == value),
            "wrong DM marker sequence"
        );
        ensure!(
            batch.operation_id == self.operation_id,
            "wrong DM capture operation"
        );
        let digest: Digest20 = Sha1::digest(json).into();
        if let Some(previous) = self.accepted.get(batch.sequence as usize) {
            ensure!(*previous == digest, "changed DM batch retry");
            return Ok(batch.sequence);
        }
        ensure!(
            batch.sequence as usize == self.accepted.len(),
            "missing or out-of-order DM batch"
        );
        ensure!(
            (1..=MAX_BATCH_ENTRIES).contains(&batch.entries.len()),
            "invalid batch entry count"
        );
        ensure!(
            self.builder.files.len() + self.builder.slots.len() + batch.entries.len()
                <= MAX_ENTRIES,
            "too many DM capture entries"
        );
        let marker = format!("{}.ready", batch.sequence);
        ensure!(
            read_exact_file(self.incoming(), &marker, json.len(), active)? == json,
            "DM batch marker mismatch"
        );
        let mut budget = MAX_BATCH_BYTES;
        for entry in batch.entries {
            active()?;
            self.accept_entry(entry, &mut budget, active)?;
        }
        active()?;
        self.accepted.push(digest);
        Ok(batch.sequence)
    }

    fn accept_entry(
        &mut self,
        entry: Entry,
        budget: &mut usize,
        active: &mut impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let (path, record) = match entry {
            Entry::Raw {
                path,
                file,
                length,
                sha1,
            } => {
                layout::validate_file(&path, false)?;
                let bytes = self.read_payload(&file, length, &sha1, budget, active)?;
                if matches!(path.as_str(), "level.dat" | "level.dat_old") {
                    let raw = decode_nbt(&bytes, active)?;
                    let length = raw.len();
                    ensure!(
                        layout::strip_level_player(raw)?.len() == length,
                        "raw level file contains Data.Player; submit it as NBT"
                    );
                }
                let object = self.record(Kind::Raw, &bytes)?;
                (path, File::Raw(object))
            }
            Entry::Nbt {
                path,
                file,
                length,
                sha1,
            } => {
                layout::validate_file(&path, false)?;
                let bytes = self.read_payload(&file, length, &sha1, budget, active)?;
                let mut raw = decode_nbt(&bytes, active)?;
                if matches!(path.as_str(), "level.dat" | "level.dat_old") {
                    raw = layout::strip_level_player(raw)?;
                }
                (path, File::Nbt(self.record(Kind::Nbt, &raw)?))
            }
            Entry::Dir { path } => {
                layout::validate_file(&path, true)?;
                (path, File::Dir)
            }
            Entry::RemoveFile { path } => {
                layout::validate_file(&path, false)?;
                (path, File::Delete)
            }
            Entry::Put {
                slot,
                file,
                length,
                sha1,
            } => {
                let key = slot.key()?;
                let bytes = self.read_payload(&file, length, &sha1, budget, active)?;
                let doc = NbtDocument::open(bytes)?;
                let object = self.record(key.0.kind(), doc.bytes())?;
                return self.slot(key, SlotChange::Write(object));
            }
            Entry::Delete(slot) => return self.slot(slot.key()?, SlotChange::Delete),
            Entry::Reuse(slot) => return self.slot(slot.key()?, SlotChange::Reuse),
        };
        ensure!(
            self.builder.files.insert(path, record).is_none(),
            "duplicate world file"
        );
        Ok(())
    }

    fn record(&mut self, kind: Kind, bytes: &[u8]) -> Result<wire::Object> {
        self.raw_bytes += bytes.len() as u64;
        ensure!(
            self.raw_bytes <= MAX_CAPTURE_BYTES,
            "DM capture exceeds world size limit"
        );
        self.builder.record(kind, bytes)
    }

    fn slot(&mut self, key: (Group, u16), change: SlotChange) -> Result<()> {
        ensure!(
            self.builder.slots.insert(key, change).is_none(),
            "duplicate Anvil slot"
        );
        Ok(())
    }

    fn read_payload(
        &mut self,
        file: &str,
        length: u32,
        sha1: &str,
        budget: &mut usize,
        active: &mut impl FnMut() -> Result<()>,
    ) -> Result<Vec<u8>> {
        let stem = file
            .strip_suffix(".bin")
            .context("invalid frozen file suffix")?;
        ensure!(
            (1..=16).contains(&stem.len()) && stem.bytes().all(|b| b.is_ascii_digit()),
            "invalid frozen file name"
        );
        ensure!(self.used.insert(file.to_owned()), "duplicate frozen file");
        let length = length as usize;
        ensure!(
            length <= wire::MAX_ENTRY && length <= *budget,
            "DM batch size exceeded"
        );
        *budget -= length;
        let mut expected = [0; 20];
        hex::decode_to_slice(sha1, &mut expected)?;
        let bytes = read_exact_file(self.incoming(), file, length, active)?;
        ensure!(
            Digest20::from(Sha1::digest(&bytes)) == expected,
            "frozen file digest mismatch"
        );
        Ok(bytes)
    }

    /// The inventory lists every declaration, including explicit deletions.
    /// No missing file or chunk can be interpreted as a deletion.
    pub fn seal(
        self,
        seal_json: &[u8],
        input: Input<'_>,
        active: impl FnMut() -> Result<()>,
    ) -> Result<Sealed> {
        self.seal_with_dictionary(seal_json, input, false, active)
    }

    pub fn seal_with_dictionary(
        self,
        seal_json: &[u8],
        input: Input<'_>,
        upload_dictionary: bool,
        mut active: impl FnMut() -> Result<()>,
    ) -> Result<Sealed> {
        active()?;
        ensure!(!self.failed, "failed DM capture");
        ensure!(seal_json.len() <= MAX_SEAL, "oversized seal descriptor");
        let seal: Seal = serde_json::from_slice(seal_json)?;
        ensure!(
            seal.operation_id == self.operation_id,
            "wrong capture operation"
        );
        ensure!(
            seal.batch_count as usize == self.accepted.len() && !self.accepted.is_empty(),
            "incomplete capture"
        );
        ensure!(
            seal.expected_base == self.base.map(|(_, version)| version),
            "stale capture base"
        );
        ensure!(
            seal.files.len() == self.builder.files.len()
                && seal.slots.len() == self.builder.slots.len(),
            "incomplete capture inventory"
        );
        let mut files = HashSet::new();
        for path in seal.files {
            active()?;
            ensure!(
                self.builder.files.contains_key(&path) && files.insert(path),
                "invalid seal file inventory"
            );
        }
        let mut slots = BTreeSet::new();
        for slot in seal.slots {
            active()?;
            let key = slot.key()?;
            ensure!(
                self.builder.slots.contains_key(&key) && slots.insert(key),
                "invalid seal slot inventory"
            );
        }
        match &input {
            Input::Initial { .. } => {
                ensure!(self.base.is_none(), "creation with a checkpoint base")
            }
            Input::Upload { base, .. } => {
                ensure!(
                    self.base == Some((base.host, base.version()?)),
                    "checkpoint base changed"
                );
                for path in base.records.files.keys() {
                    active()?;
                    ensure!(files.contains(path), "undeclared base file: {path}");
                }
                for (group, entries) in &base.records.groups {
                    for &slot in entries.keys() {
                        active()?;
                        ensure!(
                            slots.contains(&(group.clone(), slot)),
                            "undeclared base slot"
                        );
                    }
                }
            }
        }
        self.builder.seal(input, upload_dictionary, &mut active)
    }
}

fn read_exact_file(
    root: &Path,
    leaf: &str,
    length: usize,
    active: &mut impl FnMut() -> Result<()>,
) -> Result<Vec<u8>> {
    ensure!(fs::checked_dir(root)?, "missing incoming directory");
    let path = root.join(leaf);
    let meta = fs::plain_file(&path)?.context("missing frozen file or ready marker")?;
    ensure!(meta.len() == length as u64, "incorrect frozen file length");
    let mut file = fs::no_follow(OpenOptions::new().read(true)).open(&path)?;
    fs::check_file_handle(&file, &path)?;
    let mut bytes = vec![0; length];
    for block in bytes.chunks_mut(1 << 20) {
        active()?;
        file.read_exact(block)?;
    }
    ensure!(file.read(&mut [0])? == 0, "frozen file grew during capture");
    Ok(bytes)
}

fn decode_nbt(bytes: &[u8], active: &mut impl FnMut() -> Result<()>) -> Result<Vec<u8>> {
    let mut decoder = GzDecoder::new(bytes);
    let mut raw = Vec::new();
    let mut block = vec![0; 1 << 20];
    loop {
        active()?;
        let count = decoder.read(&mut block)?;
        if count == 0 {
            break;
        }
        ensure!(raw.len() + count <= wire::MAX_ENTRY, "oversized gzip NBT");
        raw.extend_from_slice(&block[..count]);
    }
    ensure!(decoder.into_inner().is_empty(), "trailing gzip NBT");
    Ok(NbtDocument::open(raw)?.into_bytes())
}

#[cfg(test)]
mod tests;
