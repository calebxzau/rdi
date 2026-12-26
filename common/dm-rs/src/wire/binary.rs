use super::Version;
use anyhow::{Result, bail, ensure};
use std::io::{self, Read, Write};
use uuid::Uuid;

pub const MAX_ENTRY: usize = 64 << 20;
pub const MAX_MANIFEST: usize = 16 << 20;
pub const MAX_PACKED: usize = 8 << 20;
pub const MAX_COUNT: usize = 100_000;
pub const MAX_UPLOAD: u64 = 512 << 20;
pub const MAX_WORLD: u64 = 8192 << 20;
pub const MAX_HISTORY: usize = 32 << 20;
pub fn raw_hash(bytes: &[u8]) -> u64 {
    rapidhash::v3::rapidhash_v3(bytes)
}

fn read_uleb(r: &mut (impl ReadWire + ?Sized), limit: u32, max_end: u8) -> Result<u64> {
    let mut v = 0;
    for i in 0..limit {
        let b = r.byte()?;
        ensure!(i + 1 != limit || b <= max_end, "ULEB128 overflow");
        v |= u64::from(b & 127) << (7 * i);
        if b < 128 {
            ensure!(i == 0 || b != 0, "nonminimal ULEB128");
            return Ok(v);
        }
    }
    bail!("invalid ULEB128")
}

pub trait ReadWire: Read {
    fn fixed<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut a = [0; N];
        self.read_exact(&mut a)?;
        Ok(a)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.fixed::<1>()?[0])
    }
    fn var64(&mut self) -> Result<u64> {
        read_uleb(self, 10, 1)
    }
    fn var(&mut self) -> Result<u32> {
        Ok(read_uleb(self, 5, 15)? as u32)
    }
    fn count(&mut self, max: usize) -> Result<usize> {
        let n = self.var()? as usize;
        ensure!(n <= max, "count {n} exceeds {max}");
        Ok(n)
    }
    fn zig(&mut self) -> Result<i32> {
        let v = self.var()?;
        Ok((v >> 1) as i32 ^ -((v & 1) as i32))
    }
    fn bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        let mut b = Vec::new();
        self.take(n as u64).read_to_end(&mut b)?;
        ensure!(
            b.len() == n,
            io::Error::new(io::ErrorKind::UnexpectedEof, "truncated field")
        );
        Ok(b)
    }
    fn blob(&mut self, max: usize) -> Result<Vec<u8>> {
        let n = self.count(max)?;
        self.bytes(n)
    }
    fn uuid(&mut self) -> Result<Uuid> {
        Ok(Uuid::from_bytes(self.fixed()?))
    }
    fn version(&mut self) -> Result<Version> {
        let v = Version {
            sequence: self.var()?,
            cycle: self.uuid()?,
            digest: self.fixed()?,
        };
        v.validate()?;
        Ok(v)
    }
    fn end(&mut self) -> Result<()> {
        ensure!(self.read(&mut [0])? == 0, "trailing data");
        Ok(())
    }
}
impl<R: Read + ?Sized> ReadWire for R {}
pub trait WriteWire: Write {
    fn byte(&mut self, b: u8) -> Result<()> {
        Ok(self.write_all(&[b])?)
    }
    fn var64(&mut self, mut v: u64) -> Result<()> {
        while v >= 128 {
            self.byte(v as u8 | 128)?;
            v >>= 7;
        }
        self.byte(v as u8)
    }
    fn var(&mut self, v: u32) -> Result<()> {
        self.var64(v.into())
    }
    fn zig(&mut self, v: i32) -> Result<()> {
        self.var(((v << 1) ^ (v >> 31)) as u32)
    }
    fn number(&mut self, v: u32, canonical: bool) -> Result<()> {
        if canonical {
            self.write_all(&v.to_le_bytes())?;
        } else {
            self.var(v)?;
        }
        Ok(())
    }
    fn blob(&mut self, b: &[u8], max: usize) -> Result<()> {
        ensure!(b.len() <= max, "field too long");
        self.var(b.len().try_into()?)?;
        Ok(self.write_all(b)?)
    }
    fn version(&mut self, v: &Version, canonical: bool) -> Result<()> {
        v.validate()?;
        self.number(v.sequence, canonical)?;
        self.write_all(v.cycle.as_bytes())?;
        Ok(self.write_all(&v.digest)?)
    }
}
impl<W: Write + ?Sized> WriteWire for W {}

#[derive(Debug)]
pub struct PatchTooLarge;

impl std::fmt::Display for PatchTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("encoded patch exceeds history limit")
    }
}

impl std::error::Error for PatchTooLarge {}

pub(super) struct Limited<W> {
    pub writer: W,
    remaining: u64,
    patch: bool,
}

impl<W> Limited<W> {
    pub fn new(writer: W, max: u64) -> Self {
        Self {
            writer,
            remaining: max,
            patch: false,
        }
    }

    pub fn patch(writer: W) -> Self {
        Self {
            writer,
            remaining: MAX_HISTORY as u64,
            patch: true,
        }
    }
}

impl<W: Write> Write for Limited<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.len() as u64 > self.remaining {
            return Err(if self.patch {
                io::Error::other(PatchTooLarge)
            } else {
                io::Error::other("DM size limit")
            });
        }
        let n = self.writer.write(b)?;
        self.remaining -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

pub fn pack(raw: &[u8], level: i32, dict: &[u8], max: usize) -> Result<Vec<u8>> {
    let mut enc =
        zstd::stream::Encoder::with_dictionary(Limited::new(Vec::new(), max as u64), level, dict)?;
    enc.include_checksum(true)?;
    enc.window_log(23)?;
    // Kotlin's single-shot encoder knows the source length. Give Zstd the
    // same input size for bounded frames, including dictionary-backed ones.
    enc.set_pledged_src_size(Some(raw.len() as u64))?;
    enc.write_all(raw)?;
    Ok(enc.finish()?.writer)
}
pub(super) fn unpack(frame: &[u8], dict: &[u8], max: usize) -> Result<Vec<u8>> {
    ensure!(
        frame.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]),
        "not a zstd frame"
    );
    let mut dec = zstd::stream::read::Decoder::with_dictionary(frame, dict)?.single_frame();
    dec.window_log_max(23)?;
    let mut bytes = Vec::new();
    (&mut dec).take(max as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= max && dec.finish().is_empty(),
        "oversized or trailing frame"
    );
    Ok(bytes)
}
