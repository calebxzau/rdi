use super::binary::*;
use anyhow::{Context, Result, bail, ensure};
use sha1::{Digest, Sha1};
use std::{
    collections::{BTreeMap, HashMap},
    io::Write,
};
use uuid::Uuid;

pub type Digest20 = [u8; 20];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub sequence: u32,
    pub cycle: Uuid,
    pub digest: Digest20,
}
pub(crate) fn check_id(id: Uuid) -> Result<()> {
    ensure!(
        id.get_version_num() == 7 && id.get_variant() == uuid::Variant::RFC4122,
        "expected UUIDv7"
    );
    Ok(())
}
impl Version {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(self.sequence > 0, "zero sequence");
        check_id(self.cycle)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Group {
    pub dimension: String,
    pub x: i32,
    pub z: i32,
    pub folder: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Object {
    pub hash: u64,
    pub size: u32,
}
impl Object {
    pub fn of(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() <= MAX_ENTRY, "entry too large");
        Ok(Self {
            hash: raw_hash(raw),
            size: raw.len() as u32,
        })
    }
    /// Compare to an already stored or staged object before accepting the same key.
    pub fn verify(&self, raw: &[u8], existing: Option<&[u8]>) -> Result<()> {
        ensure!(Self::of(raw)? == *self, "object mismatch");
        ensure!(
            existing.is_none_or(|prior| prior == raw),
            "same object key, different content"
        );
        Ok(())
    }
    fn check(&self, allow_empty: bool) -> Result<()> {
        ensure!(
            self.size as usize <= MAX_ENTRY
                && (self.size > 0 || (allow_empty && self.hash == raw_hash(&[]))),
            "invalid object"
        );
        Ok(())
    }
    fn write(&self, w: &mut impl WriteWire, canonical: bool) -> Result<()> {
        w.write_all(&self.hash.to_le_bytes())?;
        w.number(self.size, canonical)
    }
    fn read(r: &mut impl ReadWire) -> Result<Self> {
        Ok(Self {
            hash: u64::from_le_bytes(r.fixed()?),
            size: r.var()?,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chunk {
    Put(Object, u32),
    Delete,
    Meta(u32),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum File {
    Raw(Object),
    Nbt(Object),
    Dir,
    Delete,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Terrain,
    Entities,
    Poi,
    Raw,
    Nbt,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key(pub Kind, pub Object);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Records {
    pub groups: BTreeMap<Group, BTreeMap<u16, Chunk>>,
    pub files: BTreeMap<String, File>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub host: Uuid,
    pub sequence: u32,
    pub cycle: Uuid,
    pub records: Records,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delta {
    pub host: Uuid,
    pub base: Version,
    pub target: Version,
    pub records: Records,
}

pub(crate) fn path(s: &str) -> Result<()> {
    ensure!(
        !s.is_empty() && s.len() <= 1024 && s.split('/').count() <= 64,
        "path limits"
    );
    for p in s.split('/') {
        ensure!(
            !p.is_empty()
                && !p.ends_with(['.', ' '])
                && !p.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                && !p.chars().any(char::is_control),
            "unsafe path"
        );
        let name = p.split('.').next().unwrap().trim_end().to_ascii_uppercase();
        ensure!(
            !matches!(
                name.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            ),
            "reserved name"
        );
        if let Some(n) = name
            .strip_prefix("COM")
            .or_else(|| name.strip_prefix("LPT"))
        {
            ensure!(
                n.chars().count() != 1 || !"123456789¹²³".contains(n),
                "reserved device"
            );
        }
    }
    Ok(())
}
impl Group {
    pub(crate) fn check(&self) -> Result<()> {
        ensure!(
            self.folder < 3 && [self.x, self.z].iter().all(|n| n.checked_mul(32).is_some()),
            "invalid group"
        );
        if !matches!(self.dimension.as_str(), "" | "DIM-1" | "DIM1") {
            path(&self.dimension)?;
            let (ns, p) = self
                .dimension
                .strip_prefix("dimensions/")
                .and_then(|s| s.split_once('/'))
                .context("dimension")?;
            ensure!(
                !ns.is_empty()
                    && !p.is_empty()
                    && self.dimension.bytes().all(|c| c.is_ascii_lowercase()
                        || c.is_ascii_digit()
                        || b"/_.-".contains(&c)),
                "dimension"
            );
        }
        Ok(())
    }
    pub(crate) fn kind(&self) -> Kind {
        match self.folder {
            0 => Kind::Terrain,
            1 => Kind::Entities,
            _ => Kind::Poi,
        }
    }
}
impl File {
    fn key(self) -> Option<Key> {
        match self {
            File::Raw(o) => Some(Key(Kind::Raw, o)),
            File::Nbt(o) => Some(Key(Kind::Nbt, o)),
            _ => None,
        }
    }
}
impl Records {
    /// Index order for both full entries and delta payloads, with same-location base for dictionaries.
    pub fn entries<'a>(
        &'a self,
        base: Option<&'a Records>,
    ) -> impl Iterator<Item = (Key, Option<Key>)> + 'a {
        let chunks = self.groups.iter().flat_map(move |(g, slots)| {
            let old = base.and_then(|b| b.groups.get(g));
            slots.iter().filter_map(move |(s, c)| {
                if let Chunk::Put(o, _) = c {
                    let key = |o| Key(g.kind(), o);
                    let prior = match old.and_then(|m| m.get(s)) {
                        Some(Chunk::Put(v, _)) => Some(key(*v)),
                        _ => None,
                    };
                    Some((key(*o), prior))
                } else {
                    None
                }
            })
        });
        chunks.chain(self.files.iter().filter_map(move |(p, f)| {
            f.key()
                .map(|k| (k, base.and_then(|b| b.files.get(p)).and_then(|f| f.key())))
        }))
    }
    fn check(&self, delta: bool) -> Result<()> {
        ensure!(
            self.groups.len() <= 16384
                && self.files.len() + self.groups.values().map(|s| s.len()).sum::<usize>()
                    <= MAX_COUNT,
            "record limits"
        );
        for (g, slots) in &self.groups {
            g.check()?;
            ensure!(!slots.is_empty(), "empty group");
            for (s, c) in slots {
                ensure!(*s < 1024, "slot");
                if let Chunk::Put(o, _) = c {
                    o.check(false)?
                } else {
                    ensure!(delta, "delta operation in manifest")
                }
            }
        }
        let mut paths = HashMap::new();
        for (p, f) in &self.files {
            path(p)?;
            ensure!(
                paths.insert(p.to_lowercase(), *f).is_none(),
                "case conflict"
            );
            match f {
                File::Raw(o) => o.check(true)?,
                File::Nbt(o) => o.check(false)?,
                File::Delete => ensure!(delta, "delete in manifest"),
                _ => {}
            }
        }
        if !delta {
            let group_dirs = self.groups.keys().map(|g| {
                let folder = ["region", "entities", "poi"][g.folder as usize];
                if g.dimension.is_empty() {
                    format!("{folder}/")
                } else {
                    format!("{}/{folder}/", g.dimension.to_lowercase())
                }
            });
            let check_parents = |p: &str| -> Result<()> {
                for (i, _) in p.match_indices('/') {
                    ensure!(
                        matches!(paths.get(&p[..i]), None | Some(File::Dir)),
                        "file parent"
                    )
                }
                Ok(())
            };
            for p in paths.keys() {
                check_parents(p)?;
            }
            for p in group_dirs {
                check_parents(&p)?;
            }
            ensure!(
                self.entries(None)
                    .map(|(k, _)| u64::from(k.1.size))
                    .sum::<u64>()
                    <= MAX_WORLD,
                "world too large"
            );
        }
        Ok(())
    }

    fn write(&self, w: &mut impl WriteWire, delta: bool, canonical: bool) -> Result<()> {
        self.check(delta)?;
        w.number(self.groups.len() as u32, canonical)?;
        for (g, slots) in &self.groups {
            w.number(g.dimension.len() as u32, canonical)?;
            w.write_all(g.dimension.as_bytes())?;
            for n in [g.x, g.z] {
                if canonical {
                    w.write_all(&n.to_le_bytes())?
                } else {
                    w.zig(n)?
                }
            }
            w.byte(g.folder)?;
            w.number(slots.len() as u32, canonical)?;
            let mut last = 0;
            for (&slot, c) in slots {
                let op = match c {
                    Chunk::Put(..) => 0,
                    Chunk::Delete => 1,
                    Chunk::Meta(_) => 2,
                };
                if canonical {
                    if delta {
                        w.byte(op)?
                    }
                    w.write_all(&slot.to_le_bytes())?
                } else {
                    let d = u32::from(slot - last);
                    w.var(if delta { d * 4 + u32::from(op) } else { d })?
                }
                last = slot;
                if let Chunk::Put(o, _) = c {
                    o.write(w, canonical)?
                }
                if let Chunk::Put(_, t) | Chunk::Meta(t) = c {
                    w.write_all(&t.to_le_bytes())?
                }
            }
        }
        w.number(self.files.len() as u32, canonical)?;
        let mut prev: &[u8] = &[];
        for (p, f) in &self.files {
            let b = p.as_bytes();
            let op = match f {
                File::Raw(_) => 0,
                File::Nbt(_) => 1,
                File::Dir => 2,
                File::Delete => 3,
            };
            if canonical {
                if delta {
                    w.byte(op)?
                }
                w.write_all(&(b.len() as u32).to_le_bytes())?;
                w.write_all(b)?;
            } else {
                let n = prev.iter().zip(b).take_while(|(a, b)| a == b).count();
                w.var(n as u32)?;
                w.blob(&b[n..], 1024)?;
            }
            if !canonical || !delta {
                w.byte(op)?
            }
            if let Some(Key(_, o)) = f.key() {
                o.write(w, canonical)?
            }
            prev = b;
        }
        Ok(())
    }
    fn read(r: &mut impl ReadWire, delta: bool) -> Result<Self> {
        let mut records = Self::default();
        let mut left = MAX_COUNT;
        for _ in 0..r.count(16384)? {
            let g = Group {
                dimension: String::from_utf8(r.blob(1024)?)?,
                x: r.zig()?,
                z: r.zig()?,
                folder: r.byte()?,
            };
            g.check()?;
            ensure!(
                records.groups.last_key_value().is_none_or(|(k, _)| k < &g),
                "group order"
            );
            let mut slots = BTreeMap::new();
            let count = r.count(left.min(1024))?;
            ensure!(count > 0, "empty group");
            left -= count;
            let mut slot = 0;
            for i in 0..count {
                let tag = r.var()?;
                let (d, op) = if delta { (tag >> 2, tag & 3) } else { (tag, 0) };
                ensure!(
                    (d > 0 || i == 0) && d < 1024 && slot + d < 1024,
                    "slot order"
                );
                slot += d;
                let c = match op {
                    0 => Chunk::Put(Object::read(r)?, u32::from_le_bytes(r.fixed()?)),
                    1 => Chunk::Delete,
                    2 => Chunk::Meta(u32::from_le_bytes(r.fixed()?)),
                    _ => bail!("reserved op"),
                };
                slots.insert(slot as u16, c);
            }
            records.groups.insert(g, slots);
        }
        let mut prev = Vec::new();
        for _ in 0..r.count(left)? {
            let n = r.count(prev.len())?;
            let mut b = prev[..n].to_vec();
            b.extend(r.blob(1024 - n)?);
            ensure!(b > prev, "path order");
            prev = b;
            let p = String::from_utf8(prev.clone())?;
            let f = match r.byte()? {
                0 => File::Raw(Object::read(r)?),
                1 => File::Nbt(Object::read(r)?),
                2 => File::Dir,
                3 if delta => File::Delete,
                _ => bail!("file operation"),
            };
            records.files.insert(p, f);
        }
        records.check(delta)?;
        r.end()?;
        Ok(records)
    }
}

impl Manifest {
    fn check(&self) -> Result<()> {
        check_id(self.cycle)?;
        ensure!(self.sequence > 0, "zero sequence");
        if self.host.is_nil() {
            ensure!(self.sequence == 1, "creation sequence")
        } else {
            check_id(self.host)?
        }
        Ok(())
    }
    pub fn version(&self) -> Result<Version> {
        self.check()?;
        let mut h = Sha1::new();
        h.update(b"RDI-DM-MANIFEST-V3\0");
        h.update(self.host.as_bytes());
        self.records.write(&mut h, false, true)?;
        Ok(Version {
            sequence: self.sequence,
            cycle: self.cycle,
            digest: h.finalize().into(),
        })
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.check()?;
        let mut w = Limited::new(Vec::new(), MAX_MANIFEST as u64);
        w.write_all(b"DMMF\x01")?;
        w.write_all(self.host.as_bytes())?;
        w.var(self.sequence)?;
        w.write_all(self.cycle.as_bytes())?;
        self.records.write(&mut w, false, false)?;
        Ok(w.writer)
    }
    pub fn decode(mut r: &[u8]) -> Result<Self> {
        ensure!(
            r.len() <= MAX_MANIFEST && r.fixed::<5>()? == *b"DMMF\x01",
            "manifest header"
        );
        let m = Self {
            host: r.uuid()?,
            sequence: r.var()?,
            cycle: r.uuid()?,
            records: Records::read(&mut r, false)?,
        };
        m.check()?;
        Ok(m)
    }
}
impl Delta {
    fn check(&self) -> Result<()> {
        check_id(self.host)?;
        ensure!(self.base.sequence < self.target.sequence, "delta sequence");
        Ok(())
    }
    fn write(&self, w: &mut impl WriteWire, canonical: bool) -> Result<()> {
        self.check()?;
        w.write_all(self.host.as_bytes())?;
        w.version(&self.base, canonical)?;
        w.version(&self.target, canonical)?;
        self.records.write(w, true, canonical)
    }
    pub fn digest(&self) -> Result<Digest20> {
        let mut h = Sha1::new();
        h.update(b"RDI-DM-CHANGES-V3\0");
        self.write(&mut h, true)?;
        Ok(h.finalize().into())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut w = Limited::new(Vec::new(), MAX_MANIFEST as u64);
        w.write_all(b"DMDL\x01")?;
        self.write(&mut w, false)?;
        Ok(w.writer)
    }
    pub fn decode(mut r: &[u8]) -> Result<Self> {
        ensure!(
            r.len() <= MAX_MANIFEST && r.fixed::<5>()? == *b"DMDL\x01",
            "delta header"
        );
        let d = Self {
            host: r.uuid()?,
            base: r.version()?,
            target: r.version()?,
            records: Records::read(&mut r, true)?,
        };
        d.check()?;
        Ok(d)
    }
    pub fn apply(&self, base: &Manifest) -> Result<Manifest> {
        self.check()?;
        self.records.check(true)?;
        ensure!(
            self.host == base.host && self.base == base.version()?,
            "wrong base"
        );
        let mut out = base.clone();
        out.sequence = self.target.sequence;
        out.cycle = self.target.cycle;
        for (g, changes) in &self.records.groups {
            let slots = out.records.groups.entry(g.clone()).or_default();
            for (&slot, c) in changes {
                match c {
                    Chunk::Delete => ensure!(slots.remove(&slot).is_some(), "missing chunk"),
                    Chunk::Meta(t) => {
                        let Some(Chunk::Put(_, old)) = slots.get_mut(&slot) else {
                            bail!("missing META base")
                        };
                        *old = *t;
                    }
                    Chunk::Put(..) => {
                        slots.insert(slot, *c);
                    }
                }
            }
            if slots.is_empty() {
                out.records.groups.remove(g);
            }
        }
        for (p, f) in &self.records.files {
            if *f == File::Delete {
                ensure!(out.records.files.remove(p).is_some(), "missing file")
            } else {
                out.records.files.insert(p.clone(), *f);
            }
        }
        ensure!(out.version()? == self.target, "target mismatch");
        Ok(out)
    }
}

impl serde::Serialize for Version {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut v = s.serialize_struct("Version", 3)?;
        v.serialize_field("sequence", &self.sequence)?;
        v.serialize_field("cycleId", &self.cycle)?;
        v.serialize_field("manifestSha1", &hex::encode(self.digest))?;
        v.end()
    }
}
impl<'de> serde::Deserialize<'de> for Version {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            sequence: u32,
            cycle_id: Uuid,
            manifest_sha1: String,
        }
        let w = Wire::deserialize(d)?;
        let mut digest = [0; 20];
        hex::decode_to_slice(w.manifest_sha1, &mut digest).map_err(D::Error::custom)?;
        let v = Self {
            sequence: w.sequence,
            cycle: w.cycle_id,
            digest,
        };
        v.validate().map_err(D::Error::custom)?;
        Ok(v)
    }
}
