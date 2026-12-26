//! ZIP64 container for an externally supplied Modpack V2 manifest.
//! Validate the manifest against dm-master before trusting its names and digests.
//! Callers must stage both exports and imports and discard partial output on error.
use crate::directory::{self, Entry, Format, STORE, ZSTD};
use crate::{Limited, check, invalid};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const MANIFEST: &str = "manifest.json";
const ZSTD_LEVEL: i64 = 7;

#[derive(Clone, Copy)]
pub struct Limits {
    /// Combined uncompressed size of base/ and local/.
    pub max_payload: u64,
    pub max_manifest: u64,
    pub max_files: usize,
}

impl Limits {
    pub fn new(max_payload: u64) -> Self {
        Self {
            max_payload,
            max_manifest: 32 * 1024 * 1024,
            max_files: directory::MAX_PACK_ENTRIES - 1,
        }
    }

    fn check_manifest(&self, size: u64) -> io::Result<()> {
        check(
            size > 0 && size <= self.max_manifest.min(32 * 1024 * 1024),
            "invalid manifest size",
        )
    }
}

#[derive(Default)]
struct Paths {
    files: HashSet<String>,
    directories: HashMap<String, String>,
    names: usize,
    prefixes: usize,
}

impl Paths {
    fn insert(&mut self, path: &str) -> io::Result<()> {
        check(
            path.starts_with("base/") || path.starts_with("local/"),
            "unknown rdipack3 root",
        )?;
        check(
            path.len() <= 1024 && path.split('/').count() <= 64,
            "rdipack3 path limit",
        )?;
        self.names += path.len();
        check(
            self.names + MANIFEST.len() <= directory::MAX_NAME_BYTES,
            "rdipack3 name budget exceeded",
        )?;
        for part in path.split('/') {
            let device = part
                .split('.')
                .next()
                .unwrap()
                .trim_end()
                .to_ascii_uppercase();
            check(
                !part.is_empty()
                    && !part.ends_with(['.', ' '])
                    && !part.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                    && !part.chars().any(char::is_control)
                    && !matches!(
                        device.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                    )
                    && !device
                        .strip_prefix("COM")
                        .or_else(|| device.strip_prefix("LPT"))
                        .is_some_and(|suffix| {
                            suffix.chars().count() == 1
                                && suffix.contains([
                                    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '¹', '²', '³',
                                ])
                        }),
                "unsafe rdipack3 path",
            )?;
        }
        let folded = path.to_lowercase();
        check(
            !self.directories.contains_key(&folded) && self.files.insert(folded),
            "conflicting rdipack3 file",
        )?;
        for (at, _) in path.match_indices('/') {
            let name = &path[..at];
            let key = name.to_lowercase();
            check(
                !self.files.contains(&key),
                "rdipack3 file/directory conflict",
            )?;
            if let Some(actual) = self.directories.get(&key) {
                check(actual == name, "rdipack3 directory case conflict")?;
            } else {
                self.prefixes += name.len() + key.len() + 64;
                check(
                    self.prefixes <= 32 * 1024 * 1024,
                    "rdipack3 directory budget exceeded",
                )?;
                self.directories.insert(key, name.to_owned());
            }
        }
        Ok(())
    }
}

pub struct Writer<W: Write + Seek> {
    zip: ZipWriter<W>,
    paths: Paths,
    remaining: u64,
    max_files: usize,
    failed: bool,
}

impl<W: Write + Seek> Writer<W> {
    pub fn new(mut output: W, manifest: &[u8], limits: Limits) -> io::Result<Self> {
        limits.check_manifest(manifest.len() as u64)?;
        check(
            output.seek(SeekFrom::End(0))? == 0,
            "rdipack3 output must be empty",
        )?;
        let mut zip = ZipWriter::new(output);
        zip.start_file(
            MANIFEST,
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )?;
        zip.write_all(manifest)?;
        Ok(Self {
            zip,
            paths: Paths::default(),
            remaining: limits.max_payload,
            max_files: limits.max_files.min(directory::MAX_PACK_ENTRIES - 1),
            failed: false,
        })
    }

    pub fn write_file(&mut self, name: &str, size: u64, mut source: impl Read) -> io::Result<()> {
        check(!self.failed, "previous rdipack3 write failed")?;
        self.failed = true;
        check(
            self.paths.files.len() < self.max_files && size <= self.remaining,
            "rdipack3 file budget exceeded",
        )?;
        self.paths.insert(name)?;
        // An incompressible entry can grow slightly. Reserve the ZIP64 fields before streaming.
        let large = size >= u32::MAX as u64
            || zstd::zstd_safe::compress_bound(size as usize) >= u32::MAX as usize;
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Zstd)
            .compression_level(Some(ZSTD_LEVEL))
            .large_file(large);
        self.zip.start_file(name, options)?;
        let n = io::copy(&mut source.by_ref().take(size), &mut self.zip)?;
        check(
            n == size && source.read(&mut [0])? == 0,
            "rdipack3 source size mismatch",
        )?;
        self.remaining -= size;
        self.failed = false;
        Ok(())
    }

    pub fn finish(self) -> io::Result<W> {
        check(!self.failed, "incomplete rdipack3 export")?;
        let mut output = self.zip.finish()?;
        output.flush()?;
        Ok(output)
    }
}

pub struct File {
    pub name: String,
    pub size: u64,
}

pub struct Reader<R> {
    source: R,
    manifest: Vec<u8>,
    files: Vec<File>,
    index: HashMap<String, usize>,
    entries: Vec<Entry>,
}

impl<R: Read + Seek> Reader<R> {
    pub fn open(mut source: R, limits: Limits) -> io::Result<Self> {
        let entries = directory::parse(&mut source, Format::Pack)?;
        let first = entries
            .first()
            .ok_or_else(|| invalid("missing manifest.json"))?;
        check(
            first.name == MANIFEST && first.method == STORE,
            "manifest.json must be the first STORE entry",
        )?;
        limits.check_manifest(first.size)?;
        check(
            entries.len() - 1 <= limits.max_files,
            "rdipack3 file count exceeded",
        )?;
        let mut remaining = limits.max_payload;
        let mut paths = Paths::default();
        let mut files = Vec::with_capacity(entries.len() - 1);
        let mut index = HashMap::with_capacity(entries.len() - 1);
        for (i, entry) in entries.iter().enumerate().skip(1) {
            check(
                entry.method == ZSTD && entry.size <= remaining,
                "rdipack3 payload format or size mismatch",
            )?;
            remaining -= entry.size;
            paths.insert(&entry.name)?;
            index.insert(entry.name.clone(), i);
            files.push(File {
                name: entry.name.clone(),
                size: entry.size,
            });
        }
        let mut manifest = vec![0; first.size as usize];
        source.seek(SeekFrom::Start(first.data))?;
        source.read_exact(&mut manifest)?;
        check(
            crc32fast::hash(&manifest) == first.crc,
            "manifest.json CRC mismatch",
        )?;
        Ok(Self {
            source,
            manifest,
            files,
            index,
            entries,
        })
    }

    pub fn manifest(&self) -> &[u8] {
        &self.manifest
    }

    /// Physical archive order. Random access is available through extract.
    pub fn files(&self) -> impl ExactSizeIterator<Item = &File> {
        self.files.iter()
    }

    /// Check the exact file set and declared sizes before staging any payload.
    pub fn check_files<'a>(
        &self,
        expected: impl IntoIterator<Item = (&'a str, u64)>,
    ) -> io::Result<()> {
        let mut seen = HashSet::new();
        for (name, size) in expected {
            let i = self
                .index
                .get(name)
                .ok_or_else(|| invalid(format!("missing rdipack3 entry: {name}")))?;
            if self.entries[*i].size != size || !seen.insert(name) {
                return Err(invalid(format!(
                    "duplicate or incorrect rdipack3 entry: {name}"
                )));
            }
        }
        check(
            seen.len() == self.files.len(),
            "undeclared rdipack3 payload",
        )
    }

    /// Stream one entry. Verify the actual length, CRC and complete Zstd frame before use.
    pub fn extract(&mut self, name: &str, output: impl Write) -> io::Result<u64> {
        let i = self
            .index
            .get(name)
            .ok_or_else(|| invalid(format!("missing rdipack3 entry: {name}")))?;
        let entry = &self.entries[*i];
        self.source.seek(SeekFrom::Start(entry.data))?;
        let input = self.source.by_ref().take(entry.compressed);
        let mut decoder = zstd::stream::read::Decoder::new(input)?.single_frame();
        decoder.window_log_max(27)?;
        let mut out = Limited {
            inner: output,
            remaining: entry.size,
        };
        let mut crc = crc32fast::Hasher::new();
        let mut block = [0; 64 * 1024];
        loop {
            let n = decoder.read(&mut block)?;
            if n == 0 {
                break;
            }
            out.write_all(&block[..n])?;
            crc.update(&block[..n]);
        }
        let mut input = decoder.finish();
        check(
            input.fill_buf()?.is_empty() && input.get_ref().limit() == 0,
            "trailing rdipack3 compressed data",
        )?;
        check(
            out.remaining == 0 && crc.finalize() == entry.crc,
            "rdipack3 payload length or CRC mismatch",
        )?;
        out.flush()?;
        Ok(entry.size)
    }
}
