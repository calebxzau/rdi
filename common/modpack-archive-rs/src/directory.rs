//! Bound metadata before allocation, then match every central entry to its local record.
use crate::{check, invalid};
use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};

pub const STORE: u16 = 0;
pub const DEFLATE: u16 = 8;
pub const UTF8: u16 = 1 << 11;
pub const DESCRIPTOR: u16 = 1 << 3;
pub const ZSTD: u16 = 93;
pub const MAX_PACK_ENTRIES: usize = 100_001;
const MAX_PROFILE_ENTRIES: usize = 65_534;
const ZIP64: u32 = u32::MAX;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Source,
    CanonicalStore,
    Pack,
}
const MAX_DIRECTORY: u64 = 32 * 1024 * 1024;
pub const MAX_NAME_BYTES: usize = 8 * 1024 * 1024;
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

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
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

fn end_record(source: &mut (impl Read + Seek), format: Format) -> io::Result<(u64, usize, u64)> {
    let len = source.seek(SeekFrom::End(0))?;
    check(len >= 22, "truncated ZIP archive")?;
    check(
        format == Format::Pack || len < u32::MAX as u64,
        "ZIP32 size limit",
    )?;
    let tail_len = if format == Format::Source {
        len.min(22 + u16::MAX as u64)
    } else {
        22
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
    let mut count = u16_at(end, 10) as u64;
    let mut size = u32_at(end, 12) as u64;
    let mut start = u32_at(end, 16) as u64;
    let mut directory_end = len - tail_len + at as u64;
    check(
        u32_at(end, 4) == 0 && u16_at(end, 8) as u64 == count,
        "multi-disk ZIP",
    )?;
    if format == Format::Pack
        && (size == ZIP64 as u64
            || start == ZIP64 as u64
            || (count == u16::MAX as u64 && start + size != directory_end))
    {
        check(directory_end >= 76, "missing ZIP64 records")?;
        directory_end -= 76;
        source.seek(SeekFrom::Start(directory_end))?;
        let records = read::<76>(source)?;
        check(
            u32_at(&records, 0) == 0x06064b50
                && u64_at(&records, 4) == 44
                && u64_at(&records, 16) == 0
                && u64_at(&records, 24) == u64_at(&records, 32)
                && u32_at(&records, 56) == 0x07064b50
                && u32_at(&records, 60) == 0
                && u64_at(&records, 64) == directory_end
                && u32_at(&records, 72) == 1,
            "invalid ZIP64 records",
        )?;
        let count64 = u64_at(&records, 32);
        let size64 = u64_at(&records, 40);
        let start64 = u64_at(&records, 48);
        check(
            count64.min(u16::MAX as u64) == count
                && size64.min(ZIP64 as u64) == size
                && start64.min(ZIP64 as u64) == start,
            "ZIP64 record mismatch",
        )?;
        (count, size, start) = (count64, size64, start64);
    }
    let limit = if format == Format::Pack {
        MAX_PACK_ENTRIES
    } else {
        MAX_PROFILE_ENTRIES
    };
    check(
        count <= limit as u64 && size <= MAX_DIRECTORY,
        "ZIP directory limit exceeded",
    )?;
    check(
        start.checked_add(size) == Some(directory_end),
        "invalid ZIP directory extent",
    )?;
    Ok((start, count as usize, directory_end))
}

fn zip64_extra(mut bytes: &[u8], format: Format) -> io::Result<&[u8]> {
    let mut zip64 = None;
    while !bytes.is_empty() {
        check(bytes.len() >= 4, "truncated ZIP extra field")?;
        let tag = u16_at(bytes, 0);
        let len = u16_at(bytes, 2) as usize;
        let field = bytes
            .get(4..4 + len)
            .ok_or_else(|| invalid("truncated ZIP extra field"))?;
        match tag {
            1 if format == Format::Pack && zip64.is_none() => zip64 = Some(field),
            1 | 0x7075 | 0x9901 => {
                return Err(invalid(
                    "unsupported ZIP64, Unicode path or encryption field",
                ));
            }
            _ => (),
        }
        bytes = &bytes[4 + len..];
    }
    Ok(zip64.unwrap_or_default())
}

fn value32(value: u32, extra: &mut &[u8]) -> io::Result<u64> {
    if value != ZIP64 {
        return Ok(value as u64);
    }
    check(extra.len() >= 8, "missing ZIP64 value")?;
    let value = u64_at(extra, 0);
    *extra = &extra[8..];
    Ok(value)
}

fn read_entry(source: &mut (impl Read + Seek), format: Format) -> io::Result<Entry> {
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
    let compressed_method = if format == Format::Pack {
        ZSTD
    } else {
        DEFLATE
    };
    check(
        method == STORE || method == compressed_method,
        "unsupported ZIP method",
    )?;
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
    let mut fields = zip64_extra(&extra, format)?;
    let size = value32(u32_at(&header, 24), &mut fields)?;
    let compressed = value32(u32_at(&header, 20), &mut fields)?;
    let offset = value32(u32_at(&header, 42), &mut fields)?;
    check(fields.is_empty(), "unexpected ZIP64 value")?;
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
        size,
        compressed,
        crc: u32_at(&header, 16),
        offset,
        data: 0,
    };
    check(!directory || entry.size == 0, "non-empty ZIP directory")?;
    check(
        method != STORE || entry.size == entry.compressed,
        "invalid STORE length",
    )?;
    if format == Format::CanonicalStore {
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
    format: Format,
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
    let mut fields = zip64_extra(&extra, format)?;
    let size = value32(u32_at(&header, 22), &mut fields)?;
    let compressed = value32(u32_at(&header, 18), &mut fields)?;
    // zip 2.4.2 includes the local header offset in both ZIP64 extra fields on large archives.
    check(
        fields.is_empty() || (fields.len() == 8 && u64_at(fields, 0) == entry.offset),
        "unexpected local ZIP64 value",
    )?;
    if format == Format::CanonicalStore {
        check(
            extra.is_empty() && u16_at(&header, 4) == 20 && u32_at(&header, 10) == 0x00210000,
            "noncanonical STORE local header",
        )?;
    }
    entry.data = source.stream_position()?;
    let end = entry
        .data
        .checked_add(entry.compressed)
        .ok_or_else(|| invalid("ZIP extent overflow"))?;
    let expected = (entry.crc, entry.compressed, entry.size);
    let local = (u32_at(&header, 14), compressed, size);
    if entry.flags & DESCRIPTOR == 0 {
        check(
            end == next && local == expected,
            "ZIP entry extent or size mismatch",
        )?;
    } else {
        check(
            local == (0, 0, 0) || local == expected,
            "local ZIP size mismatch",
        )?;
        let len = next
            .checked_sub(end)
            .ok_or_else(|| invalid("ZIP data descriptor extent mismatch"))?;
        check(
            matches!(len, 12 | 16) || (format == Format::Pack && matches!(len, 20 | 24)),
            "ZIP data descriptor extent mismatch",
        )?;
        source.seek(SeekFrom::Start(end))?;
        if len == 16 || len == 24 {
            check(
                u32_at(&read::<4>(source)?, 0) == DATA_DESCRIPTOR,
                "invalid ZIP descriptor",
            )?;
        }
        let crc = u32_at(&read::<4>(source)?, 0);
        let sizes = if len <= 16 {
            let bytes = read::<8>(source)?;
            (u32_at(&bytes, 0) as u64, u32_at(&bytes, 4) as u64)
        } else {
            let bytes = read::<16>(source)?;
            (u64_at(&bytes, 0), u64_at(&bytes, 8))
        };
        check(
            (crc, sizes.0, sizes.1) == expected,
            "ZIP data descriptor mismatch",
        )?;
    }
    Ok(())
}

pub fn parse(source: &mut (impl Read + Seek), format: Format) -> io::Result<Vec<Entry>> {
    let (start, count, expected_end) = end_record(source, format)?;
    source.seek(SeekFrom::Start(start))?;
    let mut entries = Vec::with_capacity(count);
    let mut names = HashSet::with_capacity(count);
    let mut name_bytes = 0;
    for _ in 0..count {
        let entry = read_entry(source, format)?;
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
        check_local(source, entry, next, format)?;
        next = entry.offset;
    }
    Ok(entries)
}
