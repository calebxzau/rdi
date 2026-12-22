//! Low-level JVM class reading shared by inspection and upload preflight.
use anyhow::{Context, Result, bail, ensure};
use std::borrow::Cow;

pub(crate) struct Bytes<'a>(pub(crate) &'a [u8]);

impl<'a> Bytes<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).context("truncated class")?;
        self.0 = b;
        Ok(a)
    }

    pub(crate) fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<usize> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?) as usize)
    }

    pub(crate) fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    pub(crate) fn block(&mut self) -> Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }

    pub(crate) fn list(&mut self) -> Result<&'a [u8]> {
        let n = self.u16()?;
        self.take(n * 2)
    }
}

#[derive(Default, Clone)]
pub(crate) struct Entry<'a> {
    pub(crate) tag: u8,
    pub(crate) a: usize,
    pub(crate) b: usize,
    pub(crate) bits: u64,
    text: Cow<'a, str>,
}

pub(crate) struct Pool<'a>(pub(crate) Vec<Entry<'a>>);

impl<'a> Pool<'a> {
    pub(crate) fn read(b: &mut Bytes<'a>) -> Result<Self> {
        Self::read_with(b, |text| {
            Ok(std::str::from_utf8(text).unwrap_or_default().into())
        })
    }

    pub(super) fn read_jvm(b: &mut Bytes<'a>) -> Result<Self> {
        Self::read_with(b, modified_utf8)
    }

    fn read_with(
        b: &mut Bytes<'a>,
        utf8: impl Fn(&'a [u8]) -> Result<Cow<'a, str>>,
    ) -> Result<Self> {
        let n = b.u16()?;
        // CONSTANT_Long and CONSTANT_Double occupy two slots but consume nine bytes.
        ensure!(n > 0 && n - 1 <= b.0.len(), "invalid constant pool");
        let mut pool = vec![Entry::default(); n];
        let mut i = 1;
        while i < n {
            let tag = b.u8()?;
            let e = &mut pool[i];
            e.tag = tag;
            match tag {
                1 => {
                    let len = b.u16()?;
                    e.text = utf8(b.take(len)?)?;
                }
                3 | 4 => e.bits = b.u32()? as u64,
                5 | 6 => {
                    ensure!(i + 1 < n, "invalid double-slot constant");
                    e.bits = u64::from_be_bytes(b.take(8)?.try_into()?);
                    i += 1;
                }
                7 | 8 | 16 | 19 | 20 => e.a = b.u16()?,
                9..=12 | 17 | 18 => {
                    e.a = b.u16()?;
                    e.b = b.u16()?;
                }
                15 => {
                    e.a = b.u8()? as usize;
                    e.b = b.u16()?;
                }
                _ => bail!("unsupported class constant {tag}"),
            }
            i += 1;
        }
        Ok(Self(pool))
    }

    pub(crate) fn get(&self, i: usize) -> &Entry<'a> {
        self.0.get(i).unwrap_or(&self.0[0])
    }

    pub(crate) fn text(&self, i: usize) -> &str {
        &self.get(i).text
    }

    pub(crate) fn member(&self, i: usize) -> (&str, &str, &str) {
        let e = self.get(i);
        let nt = self.get(e.b);
        (self.text(self.get(e.a).a), self.text(nt.a), self.text(nt.b))
    }

    pub(super) fn utf8(&self, i: usize) -> Result<&str> {
        ensure!(self.get(i).tag == 1, "invalid UTF-8 constant reference");
        Ok(self.text(i))
    }

    pub(super) fn class(&self, i: usize) -> Result<&str> {
        let e = self.get(i);
        ensure!(e.tag == 7, "invalid class constant reference");
        self.utf8(e.a)
    }

    pub(super) fn name_and_type(&self, i: usize) -> Result<(&str, &str)> {
        let e = self.get(i);
        ensure!(e.tag == 12, "invalid name and type reference");
        Ok((self.utf8(e.a)?, self.utf8(e.b)?))
    }

    pub(super) fn symbol(&self, i: usize, tags: &[u8]) -> Result<(&str, &str, &str)> {
        let e = self.get(i);
        ensure!(tags.contains(&e.tag), "invalid JVM member reference");
        let (name, descriptor) = self.name_and_type(e.b)?;
        Ok((self.class(e.a)?, name, descriptor))
    }

    pub(crate) fn methods(&self, b: &mut Bytes<'a>, fields: bool) -> Result<Vec<(&str, &'a [u8])>> {
        let mut out = Vec::new();
        for _ in 0..b.u16()? {
            b.take(2)?;
            let name = self.text(b.u16()?);
            b.take(2)?;
            for _ in 0..b.u16()? {
                let key = self.text(b.u16()?);
                let data = b.block()?;
                if !fields && key == "Code" {
                    let mut code = Bytes(data);
                    code.take(4)?;
                    let bytes = code.block()?;
                    ensure!(bytes.len() <= 65535, "oversized method");
                    out.push((name, bytes));
                }
            }
        }
        Ok(out)
    }
}

fn modified_utf8(bytes: &[u8]) -> Result<Cow<'_, str>> {
    if let Ok(text) = std::str::from_utf8(bytes)
        && bytes.iter().all(|&b| b != 0 && b < 0xf0)
    {
        return Ok(Cow::Borrowed(text));
    }
    let mut bytes = Bytes(bytes);
    let mut units = Vec::new();
    while !bytes.0.is_empty() {
        let first = bytes.u8()?;
        let mut continuation = || -> Result<u16> {
            let b = bytes.u8()?;
            ensure!(b & 0xc0 == 0x80, "invalid modified UTF-8 continuation");
            Ok((b & 0x3f) as u16)
        };
        let unit = match first {
            1..=0x7f => first as u16,
            0xc0..=0xdf => {
                let unit = (((first & 0x1f) as u16) << 6) | continuation()?;
                ensure!(unit == 0 || unit >= 0x80, "overlong modified UTF-8");
                unit
            }
            0xe0..=0xef => {
                let unit =
                    (((first & 0xf) as u16) << 12) | (continuation()? << 6) | continuation()?;
                ensure!(unit >= 0x800, "overlong modified UTF-8");
                unit
            }
            _ => bail!("invalid modified UTF-8 lead byte"),
        };
        units.push(unit);
    }
    Ok(Cow::Owned(
        String::from_utf16(&units).context("unpaired UTF-16 surrogate")?,
    ))
}

// Decode instruction boundaries even when the operand happens to look like an opcode.
pub(crate) fn next(code: &[u8], pc: usize) -> Result<(usize, usize)> {
    let mut b = Bytes(code.get(pc..).context("invalid instruction offset")?);
    let op = b.u8()?;
    let arg = match op {
        0x12 => b.u8()? as usize,
        0x13 | 0x14 | 0xb2..=0xb8 | 0xbb | 0xbd | 0xc0 | 0xc1 => b.u16()?,
        0xb9 | 0xba => {
            let a = b.u16()?;
            b.take(2)?;
            a
        }
        0xaa | 0xab => {
            b.take((4 - (pc + 1) % 4) % 4 + 4)?;
            let n = if op == 0xaa {
                let lo = b.u32()? as i32 as i64;
                let hi = b.u32()? as i32 as i64;
                ensure!(hi >= lo, "invalid table switch bounds");
                (hi - lo + 1) * 4
            } else {
                b.u32()? as i32 as i64 * 8
            };
            ensure!((0..=65535).contains(&n), "invalid switch");
            b.take(n as usize)?;
            0
        }
        0xc4 => {
            let wide = b.u8()?;
            ensure!(
                matches!(wide, 0x15..=0x19 | 0x36..=0x3a | 0x84 | 0xa9),
                "invalid wide opcode"
            );
            b.take(if wide == 0x84 { 4 } else { 2 })?;
            0
        }
        0xca..=0xff => bail!("reserved JVM opcode"),
        _ => {
            b.take(match op {
                0x10 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 1,
                0x11 | 0x84 | 0x99..=0xa8 | 0xc6 | 0xc7 => 2,
                0xc5 => 3,
                0xc8 | 0xc9 => 4,
                _ => 0,
            })?;
            0
        }
    };
    Ok((code.len() - b.0.len(), arg))
}
