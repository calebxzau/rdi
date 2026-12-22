use super::{InspectError, MAX_EXPANDED, MAX_JAR, ScanContext};
use std::collections::{BTreeMap, HashSet};
use std::io::{Cursor, Read};
use std::sync::Arc;
use zip::ZipArchive;

const MAX_ENTRY: u64 = 4 << 20;
const MAX_ENTRIES: usize = 150_000;

pub(super) fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."))
}

pub(super) fn text_path(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "json" | "mcmeta" | "toml" | "properties" | "txt" | "md" | "cfg" | "mf"
        )
    })
}

#[derive(Clone, Debug)]
pub(super) struct EntryRef {
    pub index: usize,
    pub path: String,
    pub size: u64,
    pub readable: bool,
}

struct Snapshot(Arc<Vec<u8>>);
impl AsRef<[u8]> for Snapshot {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

pub(super) struct JarReader {
    zip: ZipArchive<Cursor<Snapshot>>,
    entries: Vec<EntryRef>,
    rejected: BTreeMap<String, &'static str>,
}

fn invalid() -> InspectError {
    InspectError::new("archive_invalid", "Could not read the JAR directory.")
}

fn unreadable() -> InspectError {
    InspectError::new(
        "unreadable_entry",
        "The JAR entry could not be read safely.",
    )
}

fn limit() -> InspectError {
    InspectError::new(
        "limit_exceeded",
        "JAR inspection exceeded its size or entry budget.",
    )
}

// zip 2 reserves its central directory before len() is available. Regular
// archives have a 16-bit count. Bound the extended count before that allocation.
fn bound_zip64_count(data: &[u8]) -> Result<(), InspectError> {
    let tail = &data[data.len().saturating_sub(65535 + 22)..];
    let Some(end) = tail.windows(4).rposition(|w| w == b"PK\x05\x06") else {
        return Err(invalid());
    };
    let end = data.len() - tail.len() + end;
    if end >= 20 && data[end - 20..].starts_with(b"PK\x06\x07") {
        let loc = &data[end - 20..end];
        let offset = usize::try_from(u64::from_le_bytes(loc[8..16].try_into().unwrap()))
            .map_err(|_| invalid())?;
        let record = data
            .get(offset..)
            .and_then(|b| b.get(..56))
            .ok_or_else(invalid)?;
        if !record.starts_with(b"PK\x06\x06") {
            return Err(invalid());
        }
        let count = u64::from_le_bytes(record[32..40].try_into().unwrap());
        if count > MAX_ENTRIES as u64 {
            return Err(limit());
        }
    }
    Ok(())
}

// zip 2 stores directory records in an IndexMap keyed by name, silently replacing
// duplicates. Check the original central records before trusting an entry by name.
fn duplicates(
    data: &[u8],
    mut at: usize,
    ctx: &ScanContext,
) -> Result<HashSet<String>, InspectError> {
    let mut names = HashSet::new();
    let mut repeated = HashSet::new();
    let mut count = 0;
    while data[at..].starts_with(b"PK\x01\x02") {
        count += 1;
        if count > MAX_ENTRIES {
            return Err(limit());
        }
        if count % 256 == 0 {
            ctx.check()?;
        }
        let header = data.get(at..at + 46).ok_or_else(invalid)?;
        let len = |offset| u16::from_le_bytes([header[offset], header[offset + 1]]) as usize;
        let start = at + 46;
        let raw = data.get(start..start + len(28)).ok_or_else(invalid)?;
        if !names.insert(raw) {
            repeated.insert(std::str::from_utf8(raw).map_err(|_| invalid())?.to_owned());
        }
        at = start + len(28) + len(30) + len(32);
        if at > data.len() {
            return Err(invalid());
        }
    }
    Ok(repeated)
}

impl JarReader {
    #[cfg(test)]
    pub fn from_bytes(data: Vec<u8>) -> Result<Self, InspectError> {
        Self::open(Arc::new(data), &ScanContext::default())
    }
    pub(super) fn open(data: Arc<Vec<u8>>, ctx: &ScanContext) -> Result<Self, InspectError> {
        ctx.check()?;
        if data.len() > MAX_JAR {
            return Err(limit());
        }
        bound_zip64_count(&data)?;
        let mut zip =
            ZipArchive::new(Cursor::new(Snapshot(data.clone()))).map_err(|_| invalid())?;
        if zip.len() > MAX_ENTRIES {
            return Err(limit());
        }
        let start = usize::try_from(zip.central_directory_start()).map_err(|_| invalid())?;
        if start > data.len() {
            return Err(invalid());
        }
        let ambiguous = duplicates(&data, start, ctx)?;
        let mut entries = Vec::new();
        let mut rejected = BTreeMap::new();
        for index in 0..zip.len() {
            if index % 256 == 0 {
                ctx.check()?;
            }
            let entry = zip.by_index_raw(index).map_err(|_| invalid())?;
            if entry.is_dir() {
                continue;
            }
            let path = entry.name();
            if ambiguous.contains(path) {
                rejected.insert(path.to_owned(), "ambiguous_entry");
            } else if !valid_path(path)
                || !entry.is_file()
                || entry.encrypted()
                || entry.name_raw() != path.as_bytes()
            {
                rejected.insert(path.chars().take(512).collect(), "unreadable_entry");
            } else {
                entries.push(EntryRef {
                    index,
                    path: path.into(),
                    size: entry.size(),
                    readable: entry.size() <= MAX_ENTRY && text_path(path),
                });
            }
        }
        Ok(Self {
            zip,
            entries,
            rejected,
        })
    }
    pub(super) fn report_skips(&self, ctx: &mut ScanContext, nested: bool) {
        for (path, code) in &self.rejected {
            ctx.skip(code, path);
        }
        if nested {
            for entry in &self.entries {
                if entry.path.to_ascii_lowercase().ends_with(".jar") {
                    ctx.skip("nested_jar_skipped", &entry.path);
                }
            }
        }
    }
    pub fn entries(&self) -> &[EntryRef] {
        &self.entries
    }
    pub fn entry(&self, path: &str) -> Result<EntryRef, InspectError> {
        if let Some(code) = self.rejected.get(path) {
            return Err(InspectError::new(
                code,
                "The JAR entry is ambiguous or unsafe.",
            ));
        }
        self.entries
            .iter()
            .find(|e| e.path == path)
            .cloned()
            .ok_or_else(|| {
                InspectError::new(
                    "entry_not_found",
                    "No file with this exact path in the JAR.",
                )
            })
    }
    pub fn read(
        &mut self,
        entry: &EntryRef,
        ctx: &mut ScanContext,
    ) -> Result<Vec<u8>, InspectError> {
        ctx.check()?;
        let source = self.zip.by_index(entry.index).map_err(|_| unreadable())?;
        if source.name() != entry.path
            || source.size() != entry.size
            || self.rejected.contains_key(&entry.path)
        {
            return Err(unreadable());
        }
        if entry.size > MAX_ENTRY {
            return Err(InspectError::new(
                "entry_too_large",
                "A single JAR entry exceeds 4 MiB.",
            ));
        }
        let budget = MAX_EXPANDED.saturating_sub(ctx.expanded);
        if entry.size > budget {
            return Err(limit());
        }
        let mut bytes = Vec::with_capacity(entry.size as usize);
        let result = source.take(entry.size + 1).read_to_end(&mut bytes);
        ctx.expanded += bytes.len() as u64;
        if ctx.expanded > MAX_EXPANDED {
            return Err(limit());
        }
        if result.is_err() || bytes.len() as u64 != entry.size {
            return Err(unreadable());
        }
        ctx.scanned();
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extended_directory_limit_checked_before_archive_allocation() {
        let mut bytes = vec![0; 98];
        bytes[..4].copy_from_slice(b"PK\x06\x06");
        bytes[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
        bytes[56..60].copy_from_slice(b"PK\x06\x07");
        bytes[76..80].copy_from_slice(b"PK\x05\x06");
        let err = JarReader::from_bytes(bytes).err().unwrap();
        assert_eq!(err.code, "limit_exceeded");
    }

    #[test]
    fn cancellation_and_expansion_limits_stop_the_reader() {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(Cursor::new(vec![]));
        writer
            .start_file("a.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"hello").unwrap();
        let mut reader = JarReader::from_bytes(writer.finish().unwrap().into_inner()).unwrap();
        let entry = reader.entry("a.txt").unwrap();
        let mut ctx = ScanContext {
            expanded: MAX_EXPANDED - 4,
            ..Default::default()
        };
        assert_eq!(
            reader.read(&entry, &mut ctx).unwrap_err().code,
            "limit_exceeded"
        );
        ctx.cancel.cancel();
        assert_eq!(reader.read(&entry, &mut ctx).unwrap_err().code, "cancelled");
    }
}
