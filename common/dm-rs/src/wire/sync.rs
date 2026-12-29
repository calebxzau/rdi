use super::{binary::*, manifest::*, stream::*};
use anyhow::{Context, Result, bail, ensure};
use std::io::{Read, Write};
use uuid::Uuid;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Mode {
    Prefetch,
    Takeover,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Cache {
    Empty,
    Ready(Version),
    Repair,
}
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub struct SyncRequest {
    pub mode: Mode,
    pub cache: Cache,
    pub candidate: Uuid,
}
impl SyncRequest {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut w = vec![
            1,
            match self.mode {
                Mode::Prefetch => 0,
                Mode::Takeover => 1,
            },
            match self.cache {
                Cache::Empty => 0,
                Cache::Ready(_) => 1,
                Cache::Repair => 2,
            },
        ];
        w.extend(self.candidate.as_bytes());
        if let Cache::Ready(v) = self.cache {
            w.version(&v, false)?
        }
        Ok(w)
    }
    pub fn decode(mut r: &[u8]) -> Result<Self> {
        ensure!(r.byte()? == 1, "sync version");
        let mode = match r.byte()? {
            0 => Mode::Prefetch,
            1 => Mode::Takeover,
            _ => bail!("sync mode"),
        };
        let state = r.byte()?;
        let candidate = r.uuid()?;
        let cache = match state {
            0 => Cache::Empty,
            1 => Cache::Ready(r.version()?),
            2 => Cache::Repair,
            _ => bail!("cache state"),
        };
        r.end()?;
        Ok(Self {
            mode,
            cache,
            candidate,
        })
    }
}
#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Entries {
    pub target: Version,
    pub indices: Vec<u32>,
}
impl Entries {
    pub fn encode(&self) -> Result<Vec<u8>> {
        ensure!((1..=256).contains(&self.indices.len()), "entry count");
        let mut w = vec![1];
        w.version(&self.target, false)?;
        w.var(self.indices.len() as u32)?;
        let mut prev = 0;
        for (i, &n) in self.indices.iter().enumerate() {
            ensure!(n < MAX_COUNT as u32 && (i == 0 || n > prev), "entry order");
            w.var(n - prev)?;
            prev = n
        }
        Ok(w)
    }
    pub fn decode(mut r: &[u8]) -> Result<Self> {
        ensure!(r.byte()? == 1, "entries version");
        let target = r.version()?;
        let n = r.count(256)?;
        ensure!(n > 0, "empty request");
        let mut indices = Vec::new();
        let mut prev = 0;
        for i in 0..n {
            let diff = r.count(MAX_COUNT - 1)? as u32;
            prev += diff;
            ensure!(
                prev < MAX_COUNT as u32 && (i == 0 || diff > 0),
                "entry order"
            );
            indices.push(prev)
        }
        r.end()?;
        Ok(Self { target, indices })
    }
    pub fn keys(&self, m: &Manifest) -> Result<Vec<Key>> {
        self.encode()?;
        check_id(m.host)?;
        ensure!(self.target == m.version()?, "target mismatch");
        let keys: Vec<_> = m.records.entries(None).map(|p| p.0).collect();
        let mut total = 0;
        self.indices
            .iter()
            .map(|&i| {
                let k = *keys.get(i as usize).context("index")?;
                total += k.1.size as usize;
                ensure!(k.1.size != 0 && total <= MAX_ENTRY, "entry batch limit");
                Ok(k)
            })
            .collect()
    }
    pub fn respond(
        &self,
        w: &mut impl Write,
        m: &Manifest,
        mut source: impl FnMut(Key) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let keys = self.keys(m)?;
        w.byte(1)?;
        for (&idx, k) in self.indices.iter().zip(keys) {
            let (codec, data) = full(k, &checked(k, source(k)?)?)?;
            w.var(idx)?;
            w.byte(codec)?;
            w.blob(&data, MAX_ENTRY)?;
        }
        Ok(())
    }
    pub fn receive(
        &self,
        r: &mut impl Read,
        m: &Manifest,
        mut stage: impl FnMut(Key, &[u8]) -> Result<()>,
    ) -> Result<()> {
        self.receive_frames(r, m, |key, raw, _| stage(key, raw))
    }

    /// Also pass the complete, verified independent frame to an object cache.
    pub fn receive_frames(
        &self,
        r: &mut impl Read,
        m: &Manifest,
        mut stage: impl FnMut(Key, &[u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<()> {
        ensure!(r.byte()? == 1, "response version");
        for (&idx, k) in self.indices.iter().zip(self.keys(m)?) {
            ensure!(r.var()? == idx, "response order");
            let size = k.1.size as usize;
            let (data, frame) = match r.byte()? {
                0 => (r.blob(size)?, None),
                1 => {
                    let frame = r.blob(MAX_ENTRY)?;
                    (
                        unpack_full(&frame, size)?,
                        (k.0 != Kind::Raw).then_some(frame),
                    )
                }
                _ => bail!("entry codec"),
            };
            stage(k, &checked(k, data)?, frame.as_deref())?;
        }
        r.end()
    }
}

/// PATCH and WORLD bodies follow the header. Each PATCH segment is decoded
/// with Envelope::decode using the previous verified manifest as base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Current,
    Patch(Version, u8),
    Manifest(Version),
    World(Version),
}
impl Reply {
    pub fn write(&self, w: &mut impl Write, poll: u16) -> Result<()> {
        let code = match self {
            Self::Current => 0,
            Self::Patch(..) => 1,
            Self::Manifest(_) => 2,
            Self::World(_) => 3,
        };
        w.write_all(&[1, code])?;
        w.write_all(&poll.to_le_bytes())?;
        match self {
            Self::Current => Ok(()),
            Self::Patch(v, n) => {
                ensure!((1..=64).contains(n), "segment count");
                w.version(v, false)?;
                w.byte(*n)
            }
            Self::Manifest(v) | Self::World(v) => w.version(v, false),
        }
    }
    pub fn read(r: &mut impl Read) -> Result<(Self, u16)> {
        ensure!(r.byte()? == 1, "response version");
        let code = r.byte()?;
        let poll = u16::from_le_bytes(r.fixed()?);
        Ok((
            match code {
                0 => {
                    r.end()?;
                    Self::Current
                }
                1 => {
                    let v = r.version()?;
                    let n = r.count(64)?;
                    ensure!(n > 0, "empty patch chain");
                    Self::Patch(v, n as u8)
                }
                2 => Self::Manifest(r.version()?),
                3 => Self::World(r.version()?),
                _ => bail!("response code"),
            },
            poll,
        ))
    }
}
pub fn read_manifest_body(r: &mut impl Read, target: Version) -> Result<Manifest> {
    let m = unpack_manifest(&r.blob(MAX_PACKED)?)?;
    check_id(m.host)?;
    ensure!(m.version()? == target, "manifest target");
    r.end()?;
    Ok(m)
}
pub fn read_patch_chain(
    r: &mut impl Read,
    target: Version,
    count: u8,
    mut base: Manifest,
    mut apply: impl FnMut(&Manifest, &[u8]) -> Result<Manifest>,
) -> Result<Manifest> {
    ensure!((1..=64).contains(&count), "segment count");
    let mut left = MAX_HISTORY;
    for _ in 0..count {
        let segment = r.blob(left)?;
        left -= segment.len();
        let next = apply(&base, &segment)?;
        ensure!(
            next.host == base.host && next.sequence > base.sequence,
            "invalid chain"
        );
        base = next;
    }
    r.end()?;
    ensure!(base.version()? == target, "chain target");
    Ok(base)
}
