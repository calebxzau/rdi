//! One entry in memory at a time. Receivers must stage verified entries until
//! this function succeeds (the outer digest/checksum can fail at EOF).
use super::{binary::*, manifest::*};
use anyhow::{Context, Result, bail, ensure};
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::io::{self, BufReader, Read, Write};
use uuid::Uuid;

const JSON_LIMIT: usize = MAX_PACKED;
const ZSTD: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upload {
    pub session: Uuid,
    pub player: Uuid,
    pub captured_at: u64,
    pub mods: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Envelope {
    Initial { meta: Vec<u8>, manifest: Manifest },
    Upload(Upload, Delta),
    Patch(Delta),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamType {
    Initial,
    Upload(Digest20),
    Patch,
}

fn json(bytes: &[u8], initial: bool) -> Result<()> {
    ensure!(bytes.len() <= JSON_LIMIT, "metadata limit");
    if !initial && bytes.is_empty() {
        return Ok(());
    }
    let v: serde_json::Value = serde_json::from_slice(bytes)?;
    ensure!(v.is_object(), "expected JSON object");
    if initial {
        for field in ["createRequestId", "modpackId", "hostPlayerId"] {
            let field_value = v[field].as_str().context("missing UUID")?;
            let id = Uuid::parse_str(field_value)?;
            ensure!(
                id.to_string().eq_ignore_ascii_case(field_value),
                "expected hyphenated UUID"
            );
            if field == "createRequestId" {
                check_id(id)?
            }
        }
        ensure!(
            v["name"].is_string()
                && v["packVer"].is_string()
                && v["modFingerprint"].is_object()
                && v["capturedAtMs"].is_u64(),
            "invalid creation metadata"
        );
    }
    Ok(())
}
struct Hashed<T>(T, Sha1);
impl<R: Read> Read for Hashed<R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(b)?;
        self.1.update(&b[..n]);
        Ok(n)
    }
}
impl<W: Write> Write for Hashed<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.0.write(b)?;
        self.1.update(&b[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

pub fn pack_manifest(m: &Manifest) -> Result<Vec<u8>> {
    pack(&m.encode()?, 3, &[], MAX_PACKED)
}
pub fn unpack_manifest(frame: &[u8]) -> Result<Manifest> {
    ensure!(frame.len() <= MAX_PACKED, "manifest limit");
    Manifest::decode(&unpack(frame, &[], MAX_MANIFEST)?)
}

impl Envelope {
    fn write_header(&self, w: &mut impl WriteWire) -> Result<()> {
        match self {
            Self::Initial { meta, manifest } => {
                ensure!(manifest.host.is_nil(), "DMIN host");
                json(meta, true)?;
                w.write_all(b"DMIN\x01")?;
                w.blob(meta, JSON_LIMIT)?;
                w.blob(&pack_manifest(manifest)?, MAX_PACKED)?;
            }
            Self::Upload(_, d) | Self::Patch(d) => {
                if let Self::Upload(info, _) = self {
                    ensure!(
                        d.base.sequence.checked_add(1) == Some(d.target.sequence),
                        "upload sequence"
                    );
                    json(&info.mods, false)?;
                    w.write_all(b"DMUP\x01")?;
                    w.write_all(d.host.as_bytes())?;
                    w.write_all(info.session.as_bytes())?;
                    w.write_all(info.player.as_bytes())?;
                    w.write_all(&info.captured_at.to_le_bytes())?;
                    w.blob(&info.mods, JSON_LIMIT)?;
                } else {
                    w.write_all(b"DMPT\x01")?;
                }
                w.blob(&pack(&d.encode()?, 3, &[], MAX_PACKED)?, MAX_PACKED)?;
                w.write_all(&d.digest()?)?;
            }
        }
        Ok(())
    }
    /// Reads only the header. Payloads and the outer digest still require full decoding.
    pub fn read_header(r: &mut impl ReadWire, ty: StreamType) -> Result<Self> {
        let magic = r.fixed::<5>()?;
        let upload = match ty {
            StreamType::Initial => {
                ensure!(magic == *b"DMIN\x01", "DMIN header");
                let meta = r.blob(JSON_LIMIT)?;
                json(&meta, true)?;
                let manifest = unpack_manifest(&r.blob(MAX_PACKED)?)?;
                ensure!(manifest.host.is_nil(), "DMIN host");
                return Ok(Self::Initial { meta, manifest });
            }
            StreamType::Upload(_) => {
                ensure!(magic == *b"DMUP\x01", "DMUP header");
                let host = r.uuid()?;
                let info = Upload {
                    session: r.uuid()?,
                    player: r.uuid()?,
                    captured_at: u64::from_le_bytes(r.fixed()?),
                    mods: r.blob(JSON_LIMIT)?,
                };
                json(&info.mods, false)?;
                Some((host, info))
            }
            StreamType::Patch => {
                ensure!(magic == *b"DMPT\x01", "DMPT header");
                None
            }
        };
        let d = Delta::decode(&unpack(&r.blob(MAX_PACKED)?, &[], MAX_MANIFEST)?)?;
        ensure!(r.fixed::<20>()? == d.digest()?, "changes digest");
        if let Some((host, info)) = upload {
            ensure!(
                d.host == host && d.base.sequence.checked_add(1) == Some(d.target.sequence),
                "upload identity"
            );
            Ok(Self::Upload(info, d))
        } else {
            Ok(Self::Patch(d))
        }
    }
    fn records(&self, base: Option<&Manifest>) -> Result<&Records> {
        match self {
            Self::Initial { manifest, .. } => {
                ensure!(base.is_none(), "unexpected base");
                Ok(&manifest.records)
            }
            Self::Patch(d) | Self::Upload(_, d) => {
                d.apply(base.context("missing base")?)?;
                Ok(&d.records)
            }
        }
    }

    /// The source resolves both target keys and old dictionary keys. For DMUP
    /// the digest is the HTTP header, for DMIN it precedes the appended trailer.
    pub fn encode(
        &self,
        out: impl Write,
        base: Option<&Manifest>,
        source: impl FnMut(Key) -> Result<Vec<u8>>,
    ) -> Result<Digest20> {
        self.encode_with_frames(out, base, source, |_| Ok(None))
    }

    pub fn encode_with_frames(
        &self,
        out: impl Write,
        base: Option<&Manifest>,
        source: impl FnMut(Key) -> Result<Vec<u8>>,
        existing: impl FnMut(Key) -> Result<Option<Vec<u8>>>,
    ) -> Result<Digest20> {
        self.encode_payloads(out, base, source, existing, None)
    }

    /// Use only after the current server advertised uploadDictionary.
    /// The dictionary lookup must resolve the confirmed base, never the capture.
    pub fn encode_upload_with_dictionary(
        &self,
        out: impl Write,
        base: &Manifest,
        source: impl FnMut(Key) -> Result<Vec<u8>>,
        mut dictionary: impl FnMut(Key) -> Result<Vec<u8>>,
    ) -> Result<Digest20> {
        ensure!(matches!(self, Self::Upload(..)), "expected DMUP");
        self.encode_payloads(out, Some(base), source, |_| Ok(None), Some(&mut dictionary))
    }

    fn encode_payloads(
        &self,
        out: impl Write,
        base: Option<&Manifest>,
        mut source: impl FnMut(Key) -> Result<Vec<u8>>,
        mut existing: impl FnMut(Key) -> Result<Option<Vec<u8>>>,
        mut upload_dictionary: Option<&mut dyn FnMut(Key) -> Result<Vec<u8>>>,
    ) -> Result<Digest20> {
        let records = self.records(base)?;
        let patch = matches!(self, Self::Patch(_));
        let mut w = Hashed(
            if patch {
                Limited::patch(out)
            } else {
                Limited::new(out, MAX_UPLOAD)
            },
            Sha1::new(),
        );
        self.write_header(&mut w)?;
        let available = base_keys(base);
        for (i, (k, old)) in records.entries(base.map(|m| &m.records)).enumerate() {
            w.var(i as u32)?;
            let (codec, data) = if k.1.size == 0 {
                (0, Vec::new())
            } else if available.contains(&k) {
                (2, Vec::new())
            } else {
                let raw = checked(k, source(k)?)?;
                let (mut codec, mut bytes) = match existing(k)? {
                    Some(frame) if k.0 != Kind::Raw && frame.len() <= MAX_ENTRY => {
                        k.1.verify(&unpack_full(&frame, k.1.size as usize)?, Some(&raw))?;
                        (1, frame)
                    }
                    _ => full(k, &raw)?,
                };
                if (patch || upload_dictionary.is_some())
                    && k.0 != Kind::Raw
                    && let Some(dict) = old.filter(|o| o.0 == k.0)
                {
                    let prior = match upload_dictionary.as_mut() {
                        Some(lookup) => lookup(dict)?,
                        None => source(dict)?,
                    };
                    let dictionary = checked(dict, prior)?;
                    let compressed = pack(&raw, 3, &dictionary, MAX_ENTRY + 1024 * 1024)?;
                    if compressed.len() < bytes.len() {
                        codec = 3;
                        bytes = compressed;
                    }
                }
                (codec, bytes)
            };
            w.byte(codec)?;
            w.blob(&data, MAX_ENTRY)?;
        }
        let digest: Digest20 = w.1.finalize().into();
        if matches!(self, Self::Initial { .. }) {
            w.0.write_all(&digest)?
        }
        Ok(digest)
    }

    pub fn decode(
        input: impl Read,
        ty: StreamType,
        base: Option<&Manifest>,
        lookup: impl FnMut(Key) -> Result<Vec<u8>>,
        mut stage: impl FnMut(Key, &[u8]) -> Result<()>,
    ) -> Result<Self> {
        Self::decode_frames(input, ty, base, lookup, |k, raw, _| stage(k, raw))
    }

    /// The optional third argument borrows the original independent L7 frame.
    /// Dictionary frames must never be copied into an independent object.
    pub fn decode_frames(
        input: impl Read,
        ty: StreamType,
        base: Option<&Manifest>,
        lookup: impl FnMut(Key) -> Result<Vec<u8>>,
        stage: impl FnMut(Key, &[u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<Self> {
        Self::decode_frames_checked(input, ty, base, lookup, |_| Ok(()), stage)
    }

    /// Validate the header and its base before allowing the caller to reserve
    /// space or stage the target. An error after this callback leaves objects
    /// eligible for reuse, but the caller must not publish the target yet.
    pub fn decode_frames_checked(
        input: impl Read,
        ty: StreamType,
        base: Option<&Manifest>,
        lookup: impl FnMut(Key) -> Result<Vec<u8>>,
        prepare: impl FnOnce(&Self) -> Result<()>,
        stage: impl FnMut(Key, &[u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<Self> {
        Self::decode_with_dictionary_flag(input, ty, base, lookup, prepare, stage)
            .map(|(header, _)| header)
    }

    /// Detect dictionary use during the existing verification pass for frozen retries.
    pub(crate) fn decode_with_dictionary_flag(
        input: impl Read,
        ty: StreamType,
        base: Option<&Manifest>,
        mut lookup: impl FnMut(Key) -> Result<Vec<u8>>,
        prepare: impl FnOnce(&Self) -> Result<()>,
        mut stage: impl FnMut(Key, &[u8], Option<&[u8]>) -> Result<()>,
    ) -> Result<(Self, bool)> {
        let mut uses_dictionary = false;
        let limit = if ty == StreamType::Patch {
            MAX_HISTORY as u64
        } else {
            MAX_UPLOAD
        };
        let mut r = Hashed(input.take(limit + 1), Sha1::new());
        let header = Self::read_header(&mut r, ty)?;
        let records = header.records(base)?;
        prepare(&header)?;
        let available = base_keys(base);
        for (i, (k, old)) in records.entries(base.map(|m| &m.records)).enumerate() {
            ensure!(r.var()? == i as u32, "payload order");
            let codec = r.byte()?;
            let n = r.count(MAX_ENTRY)?;
            let size = k.1.size as usize;
            ensure!(size != 0 || (codec == 0 && n == 0), "inline empty");
            let mut independent = None;
            let raw = match codec {
                0 if n == size => ReadWire::bytes(&mut r, n)?,
                1 => {
                    let frame = ReadWire::bytes(&mut r, n)?;
                    let bytes = unpack_full(&frame, size)?;
                    if k.0 != Kind::Raw {
                        independent = Some(frame);
                    }
                    bytes
                }
                2 if n == 0 && available.contains(&k) => lookup(k)?,
                3 if ty != StreamType::Initial && k.0 != Kind::Raw => {
                    uses_dictionary = true;
                    let dict = old.filter(|o| o.0 == k.0).context("missing dictionary")?;
                    let bytes = checked(dict, lookup(dict)?)?;
                    let frame = ReadWire::bytes(&mut r, n)?;
                    ensure!(
                        frame.get(4).is_some_and(|b| b & 4 != 0),
                        "dictionary frame checksum required"
                    );
                    unpack(&frame, &bytes, size)?
                }
                _ => bail!("invalid payload codec or length"),
            };
            let raw = checked(k, raw)?;
            if size > 0 {
                stage(k, &raw, independent.as_deref())?;
            }
        }
        let actual: Digest20 = r.1.finalize().into();
        match ty {
            StreamType::Initial => ensure!(actual == r.0.fixed::<20>()?, "initial digest"),
            StreamType::Upload(expected) => ensure!(actual == expected, "upload digest"),
            StreamType::Patch => {}
        }
        ensure!(r.0.limit() > 0, "stream too large");
        r.0.end()?;
        Ok((header, uses_dictionary))
    }
}
fn base_keys(base: Option<&Manifest>) -> HashSet<Key> {
    base.into_iter()
        .flat_map(|m| m.records.entries(None).map(|p| p.0))
        .collect()
}
pub(super) fn checked(k: Key, bytes: Vec<u8>) -> Result<Vec<u8>> {
    k.1.verify(&bytes, None)?;
    Ok(bytes)
}
pub fn unpack_full(frame: &[u8], size: usize) -> Result<Vec<u8>> {
    ensure!(
        frame.get(4).is_some_and(|b| b & 4 != 0),
        "L7 frame checksum required"
    );
    unpack(frame, &[], size)
}
pub fn full(k: Key, raw: &[u8]) -> Result<(u8, Vec<u8>)> {
    if raw.is_empty() {
        return Ok((0, Vec::new()));
    }
    let b = pack(raw, 7, &[], MAX_ENTRY + 1024 * 1024)?;
    if b.len() > MAX_ENTRY || (k.0 == Kind::Raw && b.len() >= raw.len()) {
        Ok((0, raw.to_vec()))
    } else {
        Ok((1, b))
    }
}

pub fn write_world(
    mut w: impl Write,
    m: &Manifest,
    mut source: impl FnMut(Key) -> Result<Vec<u8>>,
) -> Result<()> {
    check_id(m.host)?;
    w.write_all(b"DMWD\x01")?;
    w.blob(&pack_manifest(m)?, MAX_PACKED)?;
    let mut enc = zstd::stream::Encoder::new(w, 3)?;
    enc.window_log(23)?;
    enc.include_checksum(true)?;
    for (i, (k, _)) in m.records.entries(None).enumerate() {
        enc.var(i as u32)?;
        if k.1.size > 0 {
            enc.write_all(&checked(k, source(k)?)?)?;
        }
    }
    enc.finish()?;
    Ok(())
}
pub fn read_world(
    input: impl Read,
    expected: Version,
    stage: impl FnMut(Key, &[u8]) -> Result<()>,
) -> Result<Manifest> {
    read_world_staged(input, expected, |_| Ok(()), stage)
}

/// Stage a verified manifest before reading frames so that a later transfer
/// can revalidate the target and reuse the fully decoded objects.
pub fn read_world_staged(
    mut input: impl Read,
    expected: Version,
    prepare: impl FnOnce(&Manifest) -> Result<()>,
    mut stage: impl FnMut(Key, &[u8]) -> Result<()>,
) -> Result<Manifest> {
    ensure!(input.fixed::<5>()? == *b"DMWD\x01", "DMWD header");
    let m = unpack_manifest(&input.blob(MAX_PACKED)?)?;
    check_id(m.host)?;
    ensure!(expected == m.version()?, "world version");
    prepare(&m)?;
    let header = input.fixed::<5>()?;
    ensure!(
        header[..4] == ZSTD && header[4] & 4 != 0,
        "world frame checksum required"
    );
    let mut dec =
        zstd::stream::read::Decoder::with_buffer(BufReader::new(header.as_slice().chain(input)))?
            .single_frame();
    dec.window_log_max(23)?;
    for (i, (k, _)) in m.records.entries(None).enumerate() {
        ensure!(dec.var()? == i as u32, "world order");
        if k.1.size > 0 {
            let raw = checked(k, ReadWire::bytes(&mut dec, k.1.size as usize)?)?;
            stage(k, &raw)?;
        }
    }
    dec.end()?;
    dec.finish().end()?;
    Ok(m)
}
