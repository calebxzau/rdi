use super::jvm::{Bytes, Pool, next};
use anyhow::{Context, Result, ensure};

pub(super) struct Class<'a> {
    pub pool: Pool<'a>,
    pub major: u16,
    pub flags: u16,
    this: usize,
    parent: usize,
    interfaces: &'a [u8],
    pub fields: Vec<Member<'a>>,
    pub methods: Vec<Member<'a>>,
    pub annotations: Vec<Attribute<'a>>,
}

pub(super) struct Member<'a> {
    pub flags: u16,
    name: usize,
    descriptor: usize,
    pub code: Option<Code<'a>>,
    pub annotations: Vec<Attribute<'a>>,
}

impl Member<'_> {
    pub fn name<'a>(&self, pool: &'a Pool) -> &'a str {
        pool.text(self.name)
    }

    pub fn descriptor<'a>(&self, pool: &'a Pool) -> &'a str {
        pool.text(self.descriptor)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Attribute<'a> {
    pub name: &'static str,
    pub data: &'a [u8],
}

pub(super) struct Code<'a> {
    pub bytes: &'a [u8],
    pub exception_handlers: bool,
}

pub(super) struct Instruction {
    pub offset: usize,
    pub end: usize,
    pub opcode: u8,
    pub operand: usize,
}

impl Code<'_> {
    pub fn instructions(&self) -> impl Iterator<Item = Result<Instruction>> + '_ {
        let mut offset = 0;
        std::iter::from_fn(move || {
            let opcode = *self.bytes.get(offset)?;
            let result = next(self.bytes, offset).map(|(end, operand)| Instruction {
                offset,
                end,
                opcode,
                operand,
            });
            offset = result.as_ref().map_or(self.bytes.len(), |insn| insn.end);
            Some(result)
        })
    }
}

impl Instruction {
    pub fn call<'a>(&self, pool: &'a Pool) -> Result<Option<(&'a str, &'a str, &'a str)>> {
        let tags: &[u8] = match self.opcode {
            0xb6 => &[10],
            0xb7 | 0xb8 => &[10, 11],
            0xb9 => &[11],
            _ => return Ok(None),
        };
        pool.symbol(self.operand, tags).map(Some)
    }

    pub fn mnemonic(&self) -> &'static str {
        match self.opcode {
            0x12 => "ldc",
            0x13 => "ldc_w",
            0xb6 => "invokevirtual",
            0xb7 => "invokespecial",
            0xb8 => "invokestatic",
            0xb9 => "invokeinterface",
            _ => unreachable!("mnemonic only requested for emitted instructions"),
        }
    }

    pub fn string<'a>(&self, pool: &'a Pool) -> Result<Option<&'a str>> {
        if matches!(self.opcode, 0x12 | 0x13) {
            let constant = pool.get(self.operand);
            ensure!(
                matches!(constant.tag, 3 | 4 | 7 | 8 | 15 | 16 | 17),
                "invalid ldc constant"
            );
            if constant.tag == 8 {
                return pool.utf8(constant.a).map(Some);
            }
        }
        Ok(None)
    }
}

impl<'a> Class<'a> {
    pub fn read(data: &'a [u8]) -> Result<Self> {
        let mut b = Bytes(data);
        ensure!(b.u32()? == 0xcafe_babe, "invalid class magic");
        b.u16()?;
        let major = b.u16()? as u16;
        let pool = Pool::read_jvm(&mut b)?;
        let flags = b.u16()? as u16;
        let this = b.u16()?;
        let parent = b.u16()?;
        ensure!(!pool.class(this)?.is_empty(), "empty class name");
        if parent != 0 {
            pool.class(parent)?;
        }
        let interfaces = b.list()?;
        for i in interfaces.chunks_exact(2) {
            pool.class(u16::from_be_bytes([i[0], i[1]]) as usize)?;
        }
        let fields = members(&pool, &mut b, false)?;
        let methods = members(&pool, &mut b, true)?;
        let (_, annotations) = attributes(&pool, &mut b, false)?;
        ensure!(b.0.is_empty(), "trailing class bytes");
        Ok(Self {
            pool,
            major,
            flags,
            this,
            parent,
            interfaces,
            fields,
            methods,
            annotations,
        })
    }

    pub fn name(&self) -> &str {
        self.pool.text(self.pool.get(self.this).a)
    }

    pub fn parent(&self) -> Option<&str> {
        (self.parent != 0).then(|| self.pool.text(self.pool.get(self.parent).a))
    }

    pub fn interfaces(&self) -> impl Iterator<Item = &str> {
        self.interfaces.chunks_exact(2).map(|i| {
            let index = u16::from_be_bytes([i[0], i[1]]) as usize;
            self.pool.text(self.pool.get(index).a)
        })
    }
}

fn members<'a>(pool: &Pool, bytes: &mut Bytes<'a>, methods: bool) -> Result<Vec<Member<'a>>> {
    let mut members = Vec::new();
    for _ in 0..bytes.u16()? {
        let flags = bytes.u16()? as u16;
        let name = bytes.u16()?;
        let descriptor = bytes.u16()?;
        ensure!(!pool.utf8(name)?.is_empty(), "empty member name");
        ensure!(
            !pool.utf8(descriptor)?.is_empty(),
            "empty member descriptor"
        );
        let (code, annotations) = attributes(pool, bytes, methods)?;
        members.push(Member {
            flags,
            name,
            descriptor,
            code,
            annotations,
        });
    }
    Ok(members)
}

fn attributes<'a>(
    pool: &Pool,
    bytes: &mut Bytes<'a>,
    method: bool,
) -> Result<(Option<Code<'a>>, Vec<Attribute<'a>>)> {
    let mut code = None;
    let mut annotations = Vec::new();
    for _ in 0..bytes.u16()? {
        let name = pool.utf8(bytes.u16()?)?;
        let data = bytes.block()?;
        let annotation = match name {
            "Code" if method => {
                ensure!(code.is_none(), "duplicate Code attribute");
                let mut b = Bytes(data);
                b.take(4)?; // max_stack and max_locals
                let instructions = b.block()?;
                ensure!(
                    (1..=65535).contains(&instructions.len()),
                    "invalid Code size"
                );
                let handlers = b.u16()?;
                b.take(handlers * 8)?;
                for _ in 0..b.u16()? {
                    pool.utf8(b.u16()?)?;
                    b.block()?;
                }
                ensure!(b.0.is_empty(), "trailing Code bytes");
                code = Some(Code {
                    bytes: instructions,
                    exception_handlers: handlers > 0,
                });
                None
            }
            "RuntimeVisibleAnnotations" => Some("RuntimeVisibleAnnotations"),
            "RuntimeInvisibleAnnotations" => Some("RuntimeInvisibleAnnotations"),
            "RuntimeVisibleParameterAnnotations" if method => {
                Some("RuntimeVisibleParameterAnnotations")
            }
            "RuntimeInvisibleParameterAnnotations" if method => {
                Some("RuntimeInvisibleParameterAnnotations")
            }
            _ => None,
        };
        if let Some(name) = annotation {
            annotations.push(Attribute { name, data });
        }
    }
    Ok((code, annotations))
}

// Parses one field type (or a return type) and returns its JVM stack width.
pub(super) fn type_width(descriptor: &mut &str, allow_void: bool) -> Result<usize> {
    let s = *descriptor;
    let dimensions = s.bytes().take_while(|&b| b == b'[').count();
    ensure!(dimensions <= 255, "invalid array dimensions");
    let s = &s[dimensions..];
    let (end, width) = match s.as_bytes().first() {
        Some(b'J' | b'D') => (1, 2),
        Some(b'Z' | b'B' | b'C' | b'S' | b'I' | b'F') => (1, 1),
        Some(b'V') if allow_void && dimensions == 0 => (1, 0),
        Some(b'L') => {
            let end = s.find(';').context("unterminated reference descriptor")?;
            ensure!(end > 1, "missing reference type");
            (end + 1, 1)
        }
        _ => anyhow::bail!("invalid JVM descriptor"),
    };
    *descriptor = &s[end..];
    Ok(if dimensions == 0 { width } else { 1 })
}
