//! Immutable objects. Only the per-host writer may install or sweep files.
//! Incoming objects are private until validation and the journal fsync finish.
use super::*;
use crate::snapshot_io::{atomic_write, publish_file, sync_parent};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufReader, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct ObjectStore(pub PathBuf);

pub fn name(k: Key) -> String {
    format!(
        "{:x}/{}_{:016x}_{}.obj",
        k.1.hash >> 60,
        k.0 as u8,
        k.1.hash,
        k.1.size
    )
}

impl ObjectStore {
    /// Readers must never create or fsync a host directory, even if deletion raced the response.
    pub fn reader(root: &Path) -> Self {
        Self(root.join("objects"))
    }

    pub fn open(root: &Path) -> Result<Self> {
        let dir = root.join("objects");
        fs::create_dir_all(&dir)?;
        for b in 0..16 {
            fs::create_dir_all(dir.join(format!("{b:x}")))?;
        }
        sync_parent(&dir)?;
        Ok(Self(dir))
    }
    fn path(&self, k: Key) -> PathBuf {
        self.0.join(name(k))
    }
    pub fn exists(&self, k: Key) -> Result<bool> {
        Ok(k.1.size == 0 || self.path(k).try_exists()?)
    }
    pub fn payload(&self, k: Key) -> Result<(u8, Vec<u8>)> {
        if k.1.size == 0 {
            return Ok((0, vec![]));
        }
        let path = self.path(k);
        let len = fs::metadata(&path)?.len();
        ensure!(
            (1..=MAX_ENTRY as u64 + 1048576).contains(&len),
            "invalid object length"
        );
        Ok((u8::from(k.0 != Kind::Raw), fs::read(path)?))
    }
    pub fn get(&self, k: Key) -> Result<Vec<u8>> {
        let (codec, data) = self.payload(k)?;
        let raw = if codec == 1 {
            unpack_full(&data, k.1.size as usize)?
        } else {
            data
        };
        k.1.verify(&raw, None)?;
        Ok(raw)
    }
    pub fn put(&self, k: Key, raw: &[u8], frame: Option<&[u8]>) -> Result<()> {
        k.1.verify(raw, None)?;
        if k.1.size == 0 {
            return Ok(());
        }
        if self.exists(k)? {
            return k.1.verify(raw, Some(&self.get(k)?));
        }
        let path = self.path(k);
        if k.0 == Kind::Raw {
            return atomic_write(&path, raw);
        }
        if let Some(data) = frame {
            return atomic_write(&path, data);
        }
        atomic_write(&path, &pack(raw, 7, &[], MAX_ENTRY + 1048576)?)
    }
    pub fn verify(&self, m: &Manifest) -> Result<HashMap<Key, u64>> {
        let mut sizes = HashMap::new();
        for (k, _) in m.records.entries(None) {
            if k.1.size > 0 && !sizes.contains_key(&k) {
                self.get(k)?;
                sizes.insert(k, fs::metadata(self.path(k))?.len());
            }
        }
        Ok(sizes)
    }
    pub fn gc(&self, roots: &[Arc<Revision>]) -> Result<()> {
        let live: HashSet<_> = roots
            .iter()
            .flat_map(|r| r.sizes.keys().map(|k| self.path(*k)))
            .collect();
        for b in 0..16 {
            for f in fs::read_dir(self.0.join(format!("{b:x}")))? {
                let p = f?.path();
                if p.extension().is_some_and(|e| e == "obj") && !live.contains(&p) {
                    fs::remove_file(p)?;
                }
            }
        }
        let dir = self.0.parent().unwrap().join("manifests");
        for f in fs::read_dir(&dir)? {
            let p = f?.path();
            if p.extension().is_some_and(|e| e == "bin")
                && !roots.iter().any(|r| p == dir.join(filename(r.id)))
            {
                fs::remove_file(p)?;
            }
        }
        Ok(())
    }
    pub fn respond(&self, request: &Entries, keys: Vec<Key>, out: &mut impl Write) -> Result<()> {
        ensure!(
            keys.len() == request.indices.len(),
            "entry index count changed"
        );
        out.byte(1)?;
        for (i, k) in request.indices.iter().zip(keys) {
            let (mut codec, mut bytes) = self.payload(k)?;
            if k.0 == Kind::Raw {
                k.1.verify(&bytes, None)?;
                (codec, bytes) = full(k, &bytes)?;
            } else if bytes.len() > MAX_ENTRY {
                (codec, bytes) = full(k, &self.get(k)?)?;
            }
            out.var(*i)?;
            out.byte(codec)?;
            out.blob(&bytes, MAX_ENTRY)?;
        }
        Ok(())
    }
}
pub struct Scratch(pub PathBuf);
impl Scratch {
    /// Only run during exclusive startup, before any requests. The durable journal is separate.
    pub fn clean_interrupted(parent: &Path) -> Result<()> {
        for dir in ["", "journal", "history", "manifests"] {
            crate::snapshot_io::clean_temps(&parent.join(dir))?;
        }
        let objects = parent.join("objects");
        if fs::symlink_metadata(&objects).is_ok_and(|m| m.is_dir()) {
            for bucket in 0..16 {
                crate::snapshot_io::clean_temps(&objects.join(format!("{bucket:x}")))?;
            }
        }
        for entry in fs::read_dir(parent)? {
            let item = entry?;
            let name = item.file_name();
            let name = name.to_string_lossy();
            if item.file_type()?.is_dir()
                && name
                    .strip_prefix("transfer-")
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
            {
                fs::remove_dir_all(item.path())?;
            } else if item.file_type()?.is_file()
                && name
                    .strip_suffix(".upload")
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
            {
                fs::remove_file(item.path())?;
            }
        }
        Ok(())
    }
    pub fn new(parent: &Path) -> Result<Self> {
        let dir = parent.join(format!("transfer-{}", Uuid::now_v7()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let path = std::mem::take(&mut self.0);
        crate::snapshot_io::cleanup_staging(move || fs::remove_dir_all(path));
    }
}

pub struct Prepared {
    _scratch: Scratch,
    incoming: ObjectStore,
    pub envelope: Envelope,
    pub manifest: Manifest,
    pub id: Version,
    pub packed: Vec<u8>,
}
impl Prepared {
    pub fn decode(
        root: &Path,
        host: Uuid,
        path: &Path,
        ty: StreamType,
        base: Option<&Revision>,
    ) -> Result<Self> {
        let scratch = Scratch::new(root)?;
        let incoming = ObjectStore::open(&scratch.0)?;
        // Initial uploads only own their scratch directory. The shared staging
        // root has no object pool and must never be treated as a base.
        let pool = ObjectStore::reader(root);
        let file = BufReader::new(fs::File::open(path)?);
        let mut budget = 0u64;
        let envelope = Envelope::decode_frames(
            file,
            ty,
            base.map(|r| &r.manifest),
            |k| pool.get(k),
            |k, raw, frame| {
                if base.is_some() && pool.exists(k)? {
                    k.1.verify(raw, Some(&pool.get(k)?))
                } else {
                    let bytes = raw.len() as u64 + 4096;
                    if budget < bytes {
                        budget = bytes.max(8 << 20);
                        crate::snapshot_io::check_space(root, budget)?;
                    }
                    budget -= bytes;
                    incoming.put(k, raw, frame)
                }
            },
        )?;
        let manifest = match &envelope {
            Envelope::Initial { manifest, .. } => {
                ensure!(manifest.sequence == 1, "creation must start at sequence 1");
                Manifest {
                    host,
                    ..manifest.clone()
                }
            }
            Envelope::Upload(_, d) => d.apply(&base.context("missing base")?.manifest)?,
            _ => anyhow::bail!("unexpected patch"),
        };
        ensure!(manifest.host == host, "wrong host");
        ensure!(
            manifest.records.files.contains_key("level.dat")
                && matches!(
                    manifest.records.files["level.dat"],
                    File::Nbt(_) | File::Raw(Object { size: 1.., .. })
                ),
            "missing level.dat"
        );
        for p in manifest.records.files.keys() {
            let lower = p.to_lowercase();
            ensure!(
                !matches!(lower.as_str(), "rdi/host.json" | "session.lock")
                    && !lower.ends_with(".mca")
                    && !lower.ends_with(".mcc"),
                "reserved world file"
            );
        }
        // A regular file may not shadow the directory of a generated region.
        let files: HashSet<_> = manifest
            .records
            .files
            .iter()
            .filter(|(_, f)| !matches!(f, File::Dir))
            .map(|(p, _)| p.to_lowercase())
            .collect();
        for group in manifest.records.groups.keys() {
            let folder = ["region", "entities", "poi"][group.folder as usize];
            let path = format!("{}/{folder}/", group.dimension.to_lowercase());
            let path = path.trim_start_matches('/');
            for (i, _) in path.match_indices('/') {
                ensure!(
                    !files.contains(&path[..i]),
                    "file shadows a region directory"
                );
            }
        }
        let id = manifest.version()?;
        let packed = pack_manifest(&manifest)?;
        Ok(Self {
            _scratch: scratch,
            incoming,
            envelope,
            manifest,
            id,
            packed,
        })
    }

    pub fn install(self, root: &Path, base: Option<&Revision>) -> Result<Arc<Revision>> {
        let pool = ObjectStore::open(root)?;
        let mut sizes = HashMap::new();
        for (k, _) in self.manifest.records.entries(None) {
            if k.1.size == 0 || sizes.contains_key(&k) {
                continue;
            }
            let dst = pool.path(k);
            if self.incoming.exists(k)? {
                if dst.try_exists()? {
                    k.1.verify(&self.incoming.get(k)?, Some(&pool.get(k)?))?;
                } else {
                    publish_file(&self.incoming.path(k), &dst)?;
                }
            } else if !base.is_some_and(|b| b.sizes.contains_key(&k)) {
                pool.get(k)?;
            }
            let n = fs::metadata(dst)?.len();
            ensure!(n > 0, "empty object");
            sizes.insert(k, n);
        }
        let path = root.join("manifests").join(filename(self.id));
        fs::create_dir_all(path.parent().unwrap())?;
        if path.try_exists()? {
            ensure!(
                fs::metadata(&path)?.len() <= MAX_PACKED as u64
                    && unpack_manifest(&fs::read(&path)?)? == self.manifest,
                "manifest collision"
            );
        } else {
            atomic_write(&path, &self.packed)?;
        }
        sync_parent(root)?;
        Ok(Arc::new(Revision {
            manifest: self.manifest,
            id: self.id,
            sizes,
            packed: self.packed,
        }))
    }
}
pub struct Revision {
    pub manifest: Manifest,
    pub id: Version,
    pub sizes: HashMap<Key, u64>,
    pub packed: Vec<u8>,
}
impl Revision {
    pub fn load(root: &Path, host: Uuid, id: Version) -> Result<Arc<Self>> {
        let p = root.join("manifests").join(filename(id));
        ensure!(
            fs::metadata(&p)?.len() <= MAX_PACKED as u64,
            "manifest size"
        );
        let packed = fs::read(p)?;
        let manifest = unpack_manifest(&packed)?;
        ensure!(
            manifest.host == host && manifest.version()? == id,
            "bad manifest"
        );
        let sizes = ObjectStore::open(root)?.verify(&manifest)?;
        Ok(Arc::new(Self {
            manifest,
            id,
            sizes,
            packed,
        }))
    }
    pub fn bytes(&self) -> u64 {
        self.sizes.values().sum()
    }
    pub fn added(&self, base: &Self) -> u64 {
        self.sizes
            .iter()
            .filter(|(k, _)| !base.sizes.contains_key(k))
            .map(|(_, n)| *n)
            .sum()
    }
}
fn filename(id: Version) -> String {
    format!("{}_{}.bin", id.sequence, id.cycle)
}
pub fn write_anchor(root: &Path, id: Version) -> Result<()> {
    let mut bytes = Vec::new();
    bytes.version(&id, false)?;
    bytes.extend(crc32fast::hash(&bytes).to_le_bytes());
    atomic_write(&root.join("anchor.bin"), &bytes)
}
pub fn read_anchor(root: &Path) -> Result<Version> {
    let bytes = fs::read(root.join("anchor.bin"))?;
    let mut r = bytes.as_slice();
    let v = r.version()?;
    ensure!(
        r.len() == 4 && crc32fast::hash(&bytes[..bytes.len() - 4]).to_le_bytes() == r,
        "anchor crc"
    );
    Ok(v)
}
