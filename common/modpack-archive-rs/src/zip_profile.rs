//! ZIP/JAR profile 1. Preserve order and entry bytes, including signatures and nested archives.
//! STORE is the Delta input. The installed archive uses raw Deflate and signed data descriptors.
//! The caller owns staging files and must discard any partial results on failure.
use crate::directory::{self, DEFLATE, DESCRIPTOR, Entry, STORE, UTF8};
use crate::{Limited, check, invalid};
use miniz_oxide::deflate::{
    core::{CompressorOxide, create_comp_flags_from_zip_params},
    stream::deflate,
};
use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};

pub const MAX_STORE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ZIP32: u64 = u32::MAX as u64 - 1;
const BLOCK: usize = 64 * 1024;
const ZSTD_LEVEL: i32 = 9;
const WINDOW_LOG: u32 = 23;

#[derive(Debug, PartialEq, Eq)]
pub enum Normalization {
    Stored(u64),
    Fallback(String),
}

/// Prepare a STORE archive in a fresh staging file, bounded by the reserved space.
/// A fallback must be handled before testing the draft. Actual I/O errors propagate.
pub fn normalize<R: Read + Seek, W: Write>(
    mut source: R,
    store: W,
    max_store: u64,
) -> io::Result<Normalization> {
    match normalize_inner(&mut source, store, max_store.min(MAX_ZIP32)) {
        Ok(size) => Ok(Normalization::Stored(size)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(Normalization::Fallback(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

fn normalize_inner(
    source: &mut (impl Read + Seek),
    store: impl Write,
    limit: u64,
) -> io::Result<u64> {
    let entries = directory::parse(source, directory::Format::Source)?;
    let size = 22
        + entries
            .iter()
            .map(|e| 76 + 2 * e.name.len() as u64 + e.size)
            .sum::<u64>();
    check(size <= limit, "STORE size exceeds the staging budget")?;
    let mut output = Limited {
        inner: store,
        remaining: limit,
    };
    let mut central = Vec::new();
    let mut input = vec![0; BLOCK];
    let mut decoded = vec![0; BLOCK];
    let mut inflater = InflateState::new_boxed(DataFormat::Raw);
    for entry in &entries {
        let offset = limit - output.remaining;
        write_header(&mut output, entry, STORE, entry.size, None)?;
        source.seek(SeekFrom::Start(entry.data))?;
        let mut reader = source.by_ref().take(entry.compressed);
        let mut crc = crc32fast::Hasher::new();
        let mut remaining = entry.size;
        let mut consume = |bytes: &[u8]| -> io::Result<()> {
            check(
                bytes.len() as u64 <= remaining,
                "ZIP expansion exceeds entry size",
            )?;
            remaining -= bytes.len() as u64;
            crc.update(bytes);
            output.write_all(bytes)
        };
        if entry.method == STORE {
            while reader.limit() > 0 {
                let n = reader.limit().min(BLOCK as u64) as usize;
                reader.read_exact(&mut input[..n])?;
                consume(&input[..n])?;
            }
        } else {
            inflater.reset(DataFormat::Raw);
            let mut pending = &input[..0];
            loop {
                if pending.is_empty() && reader.limit() > 0 {
                    let n = reader.limit().min(BLOCK as u64) as usize;
                    reader.read_exact(&mut input[..n])?;
                    pending = &input[..n];
                }
                let result = inflate(&mut inflater, pending, &mut decoded, MZFlush::None);
                pending = &pending[result.bytes_consumed..];
                consume(&decoded[..result.bytes_written])?;
                match result.status {
                    Ok(MZStatus::StreamEnd) => {
                        check(
                            pending.is_empty() && reader.limit() == 0,
                            "trailing Deflate data",
                        )?;
                        break;
                    }
                    Ok(MZStatus::Ok) if result.bytes_consumed + result.bytes_written > 0 => (),
                    _ => return Err(invalid("invalid or truncated Deflate stream")),
                }
            }
        }
        check(
            remaining == 0 && crc.finalize() == entry.crc,
            "ZIP entry size or CRC mismatch",
        )?;
        write_header(&mut central, entry, STORE, entry.size, Some(offset))?;
    }
    finish(output, limit, &central, entries.len())
}

/// Validate the entire canonical STORE structure and entry CRCs while generating the installed file.
/// The output can be a hashing writer. Callers must also verify the published size and SHA-1.
pub fn install<R: Read + Seek, W: Write>(
    mut store: R,
    output: W,
    max_output: u64,
) -> io::Result<u64> {
    let entries = directory::parse(&mut store, directory::Format::CanonicalStore)?;
    let limit = max_output.min(MAX_ZIP32);
    let mut output = Limited {
        inner: output,
        remaining: limit,
    };
    let mut central = Vec::new();
    let mut input = vec![0; BLOCK];
    let mut compressed = vec![0; BLOCK];
    // Profile 1 fixes the compressor, level, strategy, buffer sizes and flush schedule.
    let mut encoder = CompressorOxide::new(create_comp_flags_from_zip_params(6, -15, 0));
    for entry in &entries {
        let offset = limit - output.remaining;
        write_header(&mut output, entry, DEFLATE, 0, None)?;
        let before = output.remaining;
        store.seek(SeekFrom::Start(entry.data))?;
        let mut crc = crc32fast::Hasher::new();
        let mut remaining = entry.size;
        encoder.reset();
        loop {
            let n = remaining.min(BLOCK as u64) as usize;
            store.read_exact(&mut input[..n])?;
            crc.update(&input[..n]);
            remaining -= n as u64;
            let flush = if remaining == 0 {
                MZFlush::Finish
            } else {
                MZFlush::None
            };
            let mut pending = &input[..n];
            loop {
                let result = deflate(&mut encoder, pending, &mut compressed, flush);
                pending = &pending[result.bytes_consumed..];
                output.write_all(&compressed[..result.bytes_written])?;
                match result.status {
                    Ok(MZStatus::StreamEnd) if pending.is_empty() && remaining == 0 => break,
                    Ok(MZStatus::Ok) if result.bytes_consumed + result.bytes_written > 0 => {
                        if pending.is_empty() && remaining > 0 {
                            break;
                        }
                    }
                    _ => return Err(invalid("profile 1 Deflate failed")),
                }
            }
            if remaining == 0 {
                break;
            }
        }
        check(crc.finalize() == entry.crc, "STORE entry CRC mismatch")?;
        let size = before - output.remaining;
        output.write_all(&0x08074b50u32.to_le_bytes())?;
        output.write_all(&entry.crc.to_le_bytes())?;
        output.write_all(&(size as u32).to_le_bytes())?;
        output.write_all(&(entry.size as u32).to_le_bytes())?;
        write_header(&mut central, entry, DEFLATE, size, Some(offset))?;
    }
    finish(output, limit, &central, entries.len())
}

fn write_header(
    output: &mut impl Write,
    entry: &Entry,
    method: u16,
    size: u64,
    offset: Option<u64>,
) -> io::Result<()> {
    let mut header = Vec::with_capacity(46);
    if offset.is_some() {
        header.extend(0x02014b50u32.to_le_bytes());
        header.extend(20u16.to_le_bytes());
    } else {
        header.extend(0x04034b50u32.to_le_bytes());
    }
    let descriptor = method == DEFLATE;
    let flags = UTF8 | if descriptor { DESCRIPTOR } else { 0 };
    header.extend(20u16.to_le_bytes());
    header.extend(flags.to_le_bytes());
    header.extend(method.to_le_bytes());
    header.extend(0x00210000u32.to_le_bytes()); // 1980-01-01 00:00:00
    if descriptor && offset.is_none() {
        header.extend([0; 12]);
    } else {
        header.extend(entry.crc.to_le_bytes());
        header.extend((size as u32).to_le_bytes());
        header.extend((entry.size as u32).to_le_bytes());
    }
    header.extend((entry.name.len() as u16).to_le_bytes());
    header.extend(0u16.to_le_bytes());
    if let Some(offset) = offset {
        header.extend([0; 6]);
        let attributes = if entry.name.ends_with('/') { 16u32 } else { 0 };
        header.extend(attributes.to_le_bytes());
        header.extend((offset as u32).to_le_bytes());
    }
    output.write_all(&header)?;
    output.write_all(entry.name.as_bytes())
}

fn finish(
    mut output: Limited<impl Write>,
    limit: u64,
    central: &[u8],
    count: usize,
) -> io::Result<u64> {
    let start = limit - output.remaining;
    output.write_all(central)?;
    output.write_all(&0x06054b50u32.to_le_bytes())?;
    output.write_all(&[0; 4])?;
    output.write_all(&(count as u16).to_le_bytes())?;
    output.write_all(&(count as u16).to_le_bytes())?;
    output.write_all(&(central.len() as u32).to_le_bytes())?;
    output.write_all(&(start as u32).to_le_bytes())?;
    output.write_all(&[0; 2])?;
    output.flush()?;
    Ok(limit - output.remaining)
}

/// Compress the normalized STORE bytes as a single Zstd frame for transmission.
pub fn compress<R: Read, W: Write>(store: R, output: W, max_output: u64) -> io::Result<u64> {
    let writer = Limited {
        inner: output,
        remaining: max_output,
    };
    let mut encoder = zstd::stream::write::Encoder::new(writer, ZSTD_LEVEL)?;
    encoder.window_log(WINDOW_LOG)?;
    let mut source = store.take(MAX_ZIP32 + 1);
    io::copy(&mut source, &mut encoder)?;
    check(source.limit() > 0, "STORE size limit exceeded")?;
    let mut output = encoder.finish()?;
    output.flush()?;
    Ok(max_output - output.remaining)
}

/// Bound the decoder window and actual STORE output. Pass the resulting file to install.
pub fn decompress<R: Read, W: Write>(transport: R, store: W, max_store: u64) -> io::Result<u64> {
    let mut decoder = zstd::stream::read::Decoder::new(transport)?.single_frame();
    decoder.window_log_max(WINDOW_LOG)?;
    let mut output = Limited {
        inner: store,
        remaining: max_store.min(MAX_ZIP32),
    };
    let size = io::copy(&mut decoder, &mut output)?;
    check(
        decoder.finish().fill_buf()?.is_empty(),
        "trailing Zstd data",
    )?;
    output.flush()?;
    Ok(size)
}
