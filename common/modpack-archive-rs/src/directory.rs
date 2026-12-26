//! Bound metadata before allocation, then match every central entry to its local record.
use crate::{check, invalid};
use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};

pub const STORE: u16 = 0;
pub const DEFLATE: u16 = 8;
pub const UTF8: u16 = 1 << 11;
pub const DESCRIPTOR: u16 = 1 << 3;
pub const MAX_ENTRIES: usize = 65_534;
const MAX_DIRECTORY: u64 = 32 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 8 * 1024 * 1024;
const END: u32 = 0x06054b50;
const CENTRAL: u32 = 0x02014b50;
const LOCAL: u32 = 0x04034b50;
const DATA_DESCRIPTOR: u32 = 0x08074b50;

pub struct Entry {
    pub name: String,
    pub method: u16,
    pub size: u64,
    pub compressed: u64,
    pub crc: u32,
    pub offset: u64,
    pub data: u64,
    flags: u16,
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn read<const N: usize>(source: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_bytes(source: &mut impl Read, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    source.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn end_record(source: &mut (impl Read + Seek), canonical: bool) -> io::Result<(u64, usize, u64)> {
    let len = source.seek(SeekFrom::End(0))?;
    check((22..u32::MAX as u64).contains(&len), "ZIP32 size limit")?;
    let tail_len = if canonical {
        22
    } else {
        len.min(22 + u16::MAX as u64)
    };
    source.seek(SeekFrom::Start(len - tail_len))?;
    let tail = read_bytes(source, tail_len as usize)?;
    let at = (0..=tail.len() - 22)
        .rev()
        .find(|&at| {
            u32_at(&tail, at) == END && at + 22 + u16_at(&tail, at + 20) as usize == tail.len()
        })
        .ok_or_else(|| invalid("missing ZIP end record"))?;
    let end = &tail[at..];
    let count = u16_at(end, 10) as usize;
    let size = u32_at(end, 12) as u64;
    let start = u32_at(end, 16) as u64;
    check(
        u32_at(end, 4) == 0 && u16_at(end, 8) as usize == count,
        "multi-disk ZIP",
    )?;
    check(
        count <= MAX_ENTRIES && size <= MAX_DIRECTORY,
        "ZIP directory limit exceeded",
    )?;
    check(
        start + size == len - tail_len + at as u64,
        "invalid ZIP directory extent",
    )?;
    Ok((start, count, start + size))
}

fn check_extra(mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        check(bytes.len() >= 4, "truncated ZIP extra field")?;
        let tag = u16_at(bytes, 0);
        let len = u16_at(bytes, 2) as usize;
        check(
            !matches!(tag, 1 | 0x7075 | 0x9901),
            "unsupported ZIP64, Unicode path or encryption field",
        )?;
        bytes = bytes
            .get(4 + len..)
            .ok_or_else(|| invalid("truncated ZIP extra field"))?;
    }
    Ok(())
}

fn read_entry(source: &mut (impl Read + Seek), canonical: bool) -> io::Result<Entry> {
    let header = read::<46>(source)?;
    check(
        u32_at(&header, 0) == CENTRAL && u16_at(&header, 34) == 0,
        "invalid ZIP central header",
    )?;
    let flags = u16_at(&header, 8);
    let method = u16_at(&header, 10);
    check(
        flags & !(UTF8 | DESCRIPTOR | 6) == 0,
        "encrypted or unsupported ZIP flags",
    )?;
    check(matches!(method, STORE | DEFLATE), "unsupported ZIP method")?;
    let name = read_bytes(source, u16_at(&header, 28) as usize)?;
    check(
        flags & UTF8 != 0 || name.is_ascii(),
        "ambiguous ZIP filename encoding",
    )?;
    let name = String::from_utf8(name).map_err(|_| invalid("invalid ZIP filename"))?;
    check(
        !name.is_empty()
            && !name.contains(['\0', '\\'])
            && !name.starts_with('/')
            && !name
                .strip_suffix('/')
                .unwrap_or(&name)
                .split('/')
                .any(|p| matches!(p, "" | "." | "..")),
        "unsafe ZIP filename",
    )?;
    let extra = read_bytes(source, u16_at(&header, 30) as usize)?;
    check_extra(&extra)?;
    let comment = u16_at(&header, 32);
    source.seek(SeekFrom::Current(comment as i64))?;
    let attributes = u32_at(&header, 38);
    let kind = attributes >> 28;
    let directory = name.ends_with('/');
    check(
        matches!(kind, 0 | 4 | 8)
            && (kind != 4 || directory)
            && (kind != 8 || !directory)
            && (attributes & 16 == 0 || directory),
        "unsupported ZIP entry type",
    )?;
    let entry = Entry {
        name,
        method,
        flags,
        size: u32_at(&header, 24) as u64,
        compressed: u32_at(&header, 20) as u64,
        crc: u32_at(&header, 16),
        offset: u32_at(&header, 42) as u64,
        data: 0,
    };
    check(!directory || entry.size == 0, "non-empty ZIP directory")?;
    check(
        method != STORE || entry.size == entry.compressed,
        "invalid STORE length",
    )?;
    if canonical {
        check(
            method == STORE
                && flags == UTF8
                && extra.is_empty()
                && comment == 0
                && u32_at(&header, 4) == 0x00140014
                && u32_at(&header, 12) == 0x00210000
                && u16_at(&header, 36) == 0
                && attributes == if directory { 16 } else { 0 },
            "noncanonical STORE central header",
        )?;
    }
    Ok(entry)
}

fn check_local(
    source: &mut (impl Read + Seek),
    entry: &mut Entry,
    next: u64,
    canonical: bool,
) -> io::Result<()> {
    source.seek(SeekFrom::Start(entry.offset))?;
    let header = read::<30>(source)?;
    check(
        u32_at(&header, 0) == LOCAL
            && u16_at(&header, 6) == entry.flags
            && u16_at(&header, 8) == entry.method,
        "local ZIP header mismatch",
    )?;
    let name = read_bytes(source, u16_at(&header, 26) as usize)?;
    check(name == entry.name.as_bytes(), "local ZIP filename mismatch")?;
    let extra = read_bytes(source, u16_at(&header, 28) as usize)?;
    check_extra(&extra)?;
    if canonical {
        check(
            extra.is_empty() && u16_at(&header, 4) == 20 && u32_at(&header, 10) == 0x00210000,
            "noncanonical STORE local header",
        )?;
    }
    entry.data = source.stream_position()?;
    let end = entry.data + entry.compressed;
    let expected = [entry.crc, entry.compressed as u32, entry.size as u32];
    let local = [
        u32_at(&header, 14),
        u32_at(&header, 18),
        u32_at(&header, 22),
    ];
    if entry.flags & DESCRIPTOR == 0 {
        check(
            end == next && local == expected,
            "ZIP entry extent or size mismatch",
        )?;
    } else {
        check(
            local == [0; 3] || local == expected,
            "local ZIP size mismatch",
        )?;
        check(
            next == end + 12 || next == end + 16,
            "ZIP data descriptor extent mismatch",
        )?;
        source.seek(SeekFrom::Start(end))?;
        if next == end + 16 {
            check(
                u32_at(&read::<4>(source)?, 0) == DATA_DESCRIPTOR,
                "invalid ZIP descriptor",
            )?;
        }
        let descriptor = read::<12>(source)?;
        check(
            [
                u32_at(&descriptor, 0),
                u32_at(&descriptor, 4),
                u32_at(&descriptor, 8),
            ] == expected,
            "ZIP data descriptor mismatch",
        )?;
    }
    Ok(())
}

pub fn parse(source: &mut (impl Read + Seek), canonical: bool) -> io::Result<Vec<Entry>> {
    let (start, count, expected_end) = end_record(source, canonical)?;
    source.seek(SeekFrom::Start(start))?;
    let mut entries = Vec::with_capacity(count);
    let mut names = HashSet::with_capacity(count);
    let mut name_bytes = 0;
    for _ in 0..count {
        let entry = read_entry(source, canonical)?;
        name_bytes += entry.name.len();
        check(name_bytes <= MAX_NAME_BYTES, "ZIP name budget exceeded")?;
        check(names.insert(entry.name.clone()), "duplicate ZIP filename")?;
        entries.push(entry);
    }
    check(
        source.stream_position()? == expected_end,
        "ZIP directory length mismatch",
    )?;
    check(
        entries.first().map_or(start, |e| e.offset) == 0,
        "ZIP prefix or unlisted entry",
    )?;
    let mut next = start;
    for entry in entries.iter_mut().rev() {
        check(entry.offset < next, "overlapping or reordered ZIP entries")?;
        check_local(source, entry, next, canonical)?;
        next = entry.offset;
    }
    Ok(entries)
}
