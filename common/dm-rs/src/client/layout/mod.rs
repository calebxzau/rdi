//! Rebuild a verified v3 manifest in a directory owned by the caller's DM transaction.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use rdi_anvilrw::{NbtDocument, tag};
use tempfile::TempDir;

use super::ObjectSource;
use crate::wire::{self, Chunk, File as Record, Group, Key, Kind, Manifest, Object};

const REGION_FOLDERS: [(&str, Kind); 3] = [
    ("region", Kind::Terrain),
    ("entities", Kind::Entities),
    ("poi", Kind::Poi),
];
const SECTOR_SIZE: usize = 4096;
const HEADER_SIZE: usize = 2 * SECTOR_SIZE;
const MAX_FRAME: usize = wire::MAX_ENTRY + (1 << 20);
const WRITE_BLOCK: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorldLayout {
    Anvil1201,
    Anvil1211,
}

impl WorldLayout {
    pub fn from_id(id: &str) -> Result<Self> {
        match id {
            "1.20.1" => Ok(Self::Anvil1201),
            "1.21.1" => Ok(Self::Anvil1211),
            _ => bail!("unsupported DM world layout: {id}"),
        }
    }

    pub fn region_path(self, group: &Group) -> Result<PathBuf> {
        Ok(PathBuf::from(self.region_namer()(group)?))
    }

    // Both releases use the same Anvil paths. Keep their negotiated IDs
    // distinct so a game can never open a world for a different MC version.
    fn region_namer(self) -> fn(&Group) -> Result<String> {
        match self {
            Self::Anvil1201 | Self::Anvil1211 => anvil_region_name,
        }
    }
}

fn anvil_region_name(group: &Group) -> Result<String> {
    group.check()?;
    let (folder, _) = REGION_FOLDERS[usize::from(group.folder)];
    let file = format!("r.{}.{}.mca", group.x, group.z);
    if group.dimension.is_empty() {
        Ok(format!("{folder}/{file}"))
    } else {
        Ok(format!("{}/{folder}/{file}", group.dimension))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathKind {
    Directory,
    File,
}

fn register(
    paths: &mut BTreeMap<String, (String, PathKind)>,
    path: &str,
    kind: PathKind,
) -> Result<()> {
    for (separator, _) in path.match_indices('/') {
        insert_path(paths, &path[..separator], PathKind::Directory)?;
    }
    insert_path(paths, path, kind)
}

fn insert_path(
    paths: &mut BTreeMap<String, (String, PathKind)>,
    path: &str,
    kind: PathKind,
) -> Result<()> {
    use std::collections::btree_map::Entry;
    match paths.entry(path.to_lowercase()) {
        Entry::Vacant(entry) => {
            entry.insert((path.to_owned(), kind));
        }
        Entry::Occupied(entry) => ensure!(
            kind == PathKind::Directory && entry.get().0 == path && entry.get().1 == kind,
            "conflicting world path: {path}"
        ),
    }
    Ok(())
}

fn check_directory(path: &Path) -> Result<()> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("inspect DM materialization directory {}", path.display()))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        ensure!(
            meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "DM materialization directory must not be a reparse point: {}",
            path.display()
        );
    }
    ensure!(
        meta.file_type().is_dir(),
        "DM materialization directory must be a real directory: {}",
        path.display()
    );
    Ok(())
}

pub(super) fn private_dir(private_parent: &Path, prefix: &str) -> Result<TempDir> {
    ensure!(
        !private_parent
            .components()
            .any(|part| part == std::path::Component::ParentDir),
        "DM materialization directory contains a parent component"
    );
    let private_parent = std::path::absolute(private_parent)?;
    for directory in private_parent.ancestors() {
        check_directory(directory)?;
    }
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    Ok(builder.prefix(prefix).tempdir_in(private_parent)?)
}

fn check_file_path(path: &str, directory: bool) -> Result<PathKind> {
    let normalized = path.to_lowercase();
    ensure!(
        !normalized.ends_with(".mca")
            && !normalized.ends_with(".mcc")
            && !["session.lock", "rdi/host.json"]
                .iter()
                .any(|reserved| normalized == *reserved
                    || normalized
                        .strip_prefix(reserved)
                        .is_some_and(|tail| tail.starts_with('/'))),
        "reserved world path: {path}"
    );
    let kind = if directory {
        PathKind::Directory
    } else {
        PathKind::File
    };
    if let Some(level_name) = normalized
        .split('/')
        .next()
        .filter(|name| matches!(*name, "level.dat" | "level.dat_old"))
    {
        ensure!(
            path == level_name && kind == PathKind::File,
            "invalid level data path: {path}"
        );
    }
    Ok(kind)
}

pub(super) fn validate_file(path: &str, directory: bool) -> Result<()> {
    wire::check_path(path)?;
    check_file_path(path, directory)?;
    Ok(())
}

pub(super) fn validate_paths(
    manifest: &Manifest,
    active: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    check_paths(anvil_region_name, manifest, active)?;
    Ok(())
}

type Paths = BTreeMap<String, (String, PathKind)>;

fn check_paths(
    region_name: fn(&Group) -> Result<String>,
    manifest: &Manifest,
    active: &mut impl FnMut() -> Result<()>,
) -> Result<(Paths, Vec<String>)> {
    let mut paths = Paths::new();
    let region_paths = manifest
        .records
        .groups
        .keys()
        .map(region_name)
        .collect::<Result<Vec<_>>>()?;
    for (path, record) in &manifest.records.files {
        active()?;
        let kind = check_file_path(path, *record == Record::Dir)?;
        register(&mut paths, path, kind)?;
    }
    for path in region_paths.iter() {
        active()?;
        register(&mut paths, path, PathKind::File)?;
    }

    Ok((paths, region_paths))
}

/// Build an unpublished world in a fresh private directory. The caller must own
/// `private_parent` and prevent concurrent changes to its directory hierarchy.
/// Keep the returned directory alive until the owning transaction publishes it.
pub fn materialize(
    layout: WorldLayout,
    manifest: &Manifest,
    source: &(impl ObjectSource + ?Sized),
    private_parent: &Path,
    mut active: impl FnMut() -> Result<()>,
) -> Result<TempDir> {
    active()?;
    // Validate the untrusted paths and the record limits before touching disk.
    manifest.version()?;
    let (paths, region_paths) = check_paths(layout.region_namer(), manifest, &mut active)?;
    let candidate = private_dir(private_parent, "dm-world-")?;
    for (path, kind) in paths.values() {
        active()?;
        if *kind == PathKind::Directory {
            fs::create_dir(candidate.path().join(path))
                .with_context(|| format!("create world directory {path}"))?;
        }
    }
    for (path, record) in &manifest.records.files {
        active()?;
        write_world_file(
            &candidate.path().join(path),
            path,
            *record,
            source,
            &mut active,
        )
        .with_context(|| format!("restore world file {path}"))?;
    }
    for ((group, slots), path) in manifest.records.groups.iter().zip(region_paths) {
        active()?;
        write_region(
            &candidate.path().join(&path),
            group,
            slots,
            source,
            &mut active,
        )
        .with_context(|| format!("restore region {path}"))?;
    }
    active()?;
    Ok(candidate)
}

fn new_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().write(true).create_new(true).open(path)?)
}

fn write_checked(
    out: &mut impl Write,
    bytes: &[u8],
    active: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    for part in bytes.chunks(WRITE_BLOCK) {
        active()?;
        out.write_all(part)?;
    }
    Ok(())
}

fn read_object(
    source: &(impl ObjectSource + ?Sized),
    kind: Kind,
    object: Object,
) -> Result<Vec<u8>> {
    let key = Key(kind, object);
    let bytes = if object.size == 0 {
        Vec::new()
    } else {
        source.get(key)?
    };
    object.verify(&bytes, None)?;
    Ok(bytes)
}

fn write_world_file(
    path: &Path,
    name: &str,
    record: Record,
    source: &(impl ObjectSource + ?Sized),
    active: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    let level = matches!(name, "level.dat" | "level.dat_old");
    let bytes = match record {
        Record::Dir => return Ok(()),
        Record::Raw(object) if level => {
            let gzip = read_object(source, Kind::Raw, object)?;
            let mut reader = GzDecoder::new(gzip.as_slice());
            let mut bytes = Vec::new();
            let mut buffer = vec![0; WRITE_BLOCK];
            loop {
                active()?;
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                ensure!(
                    bytes.len() + count <= wire::MAX_ENTRY,
                    "oversized level data"
                );
                bytes.extend_from_slice(&buffer[..count]);
            }
            ensure!(reader.into_inner().is_empty(), "trailing gzip level data");
            bytes
        }
        Record::Raw(object) => {
            let bytes = read_object(source, Kind::Raw, object)?;
            active()?;
            return write_checked(&mut new_file(path)?, &bytes, active);
        }
        Record::Nbt(object) => read_object(source, Kind::Nbt, object)?,
        Record::Delete => bail!("delete in materialized manifest"),
    };
    let bytes = if level {
        strip_level_player(bytes)?
    } else {
        bytes
    };
    active()?;
    let mut encoder = GzEncoder::new(new_file(path)?, Compression::default());
    write_checked(&mut encoder, &bytes, active)?;
    encoder.finish()?;
    Ok(())
}

pub(super) fn strip_level_player(bytes: Vec<u8>) -> Result<Vec<u8>> {
    let doc = NbtDocument::open(bytes)?;
    let data = doc
        .root()
        .unique_child("Data")?
        .context("missing level Data compound")?;
    ensure!(data.kind == tag::COMPOUND, "level Data must be a compound");
    let Some(player) = data.unique_child("Player")? else {
        return Ok(doc.into_bytes());
    };
    let start = player.payload_offset - (3 + "Player".len());
    let end = player.payload_end();
    let mut bytes = doc.into_bytes();
    bytes.drain(start..end);
    Ok(bytes)
}

fn write_region(
    path: &Path,
    group: &Group,
    slots: &BTreeMap<u16, Chunk>,
    source: &(impl ObjectSource + ?Sized),
    active: &mut impl FnMut() -> Result<()>,
) -> Result<()> {
    let (_, kind) = REGION_FOLDERS[usize::from(group.folder)];
    let mut out = new_file(path)?;
    let mut header = [0; HEADER_SIZE];
    out.write_all(&header)?;
    let mut sector = 2usize;
    for (&slot, entry) in slots {
        active()?;
        let Chunk::Put(object, time) = *entry else {
            bail!("delta operation in materialized region");
        };
        let frame = source.payload(Key(kind, object))?;
        ensure!(frame.len() <= MAX_FRAME, "oversized region frame");
        object.verify(&wire::unpack_full(&frame, object.size as usize)?, None)?;
        active()?;
        let sectors = (5 + frame.len()).div_ceil(SECTOR_SIZE);
        let external = sectors >= 256;
        let count = if external { 1 } else { sectors };
        ensure!(sector <= 0xff_ffff, "Anvil sector offset overflow");
        let location = ((sector as u32) << 8) | count as u32;
        let index = usize::from(slot) * 4;
        header[index..index + 4].copy_from_slice(&location.to_be_bytes());
        header[SECTOR_SIZE + index..SECTOR_SIZE + index + 4].copy_from_slice(&time.to_be_bytes());

        out.seek(SeekFrom::Start((sector * SECTOR_SIZE) as u64))?;
        if external {
            let x = group.x * 32 + i32::from(slot % 32);
            let z = group.z * 32 + i32::from(slot / 32);
            let external_path = path.with_file_name(format!("c.{x}.{z}.mcc"));
            write_checked(&mut new_file(&external_path)?, &frame, active)?;
            out.write_all(&[0, 0, 0, 1, 0x88])?;
        } else {
            out.write_all(&((frame.len() + 1) as u32).to_be_bytes())?;
            out.write_all(&[8])?;
            write_checked(&mut out, &frame, active)?;
        }
        sector += count;
    }
    out.set_len((sector * SECTOR_SIZE) as u64)?;
    out.rewind()?;
    out.write_all(&header)?;
    Ok(())
}

#[cfg(test)]
mod tests;
