use anyhow::{Context, Result, ensure};
use rdi_dm::wire::*;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::path::Path;
use std::{env, fs};
use uuid::Uuid;

#[cfg(feature = "client")]
mod frozen;
#[allow(dead_code, unused_imports)]
mod wire;

type Objects = HashMap<Key, Vec<u8>>;

fn key(k: wire::Key) -> Key {
    let kind = match k.0 {
        wire::Kind::Terrain => Kind::Terrain,
        wire::Kind::Entities => Kind::Entities,
        wire::Kind::Poi => Kind::Poi,
        wire::Kind::Raw => Kind::Raw,
        wire::Kind::Nbt => Kind::Nbt,
    };
    Key(
        kind,
        Object {
            hash: k.1.hash,
            size: k.1.size,
        },
    )
}

fn get(objects: &Objects, k: Key) -> Result<Vec<u8>> {
    objects.get(&k).cloned().context("missing object")
}

fn stream_type(bytes: &[u8]) -> StreamType {
    if bytes.starts_with(b"DMIN") {
        StreamType::Initial
    } else {
        StreamType::Upload(Sha1::digest(bytes).into())
    }
}

fn legacy_type(bytes: &[u8]) -> wire::StreamType {
    match stream_type(bytes) {
        StreamType::Initial => wire::StreamType::Initial,
        StreamType::Upload(digest) => wire::StreamType::Upload(digest),
        StreamType::Patch => unreachable!(),
    }
}

fn legacy_base(base: Option<&Manifest>) -> Result<Option<wire::Manifest>> {
    base.map(|m| wire::Manifest::decode(&m.encode()?))
        .transpose()
}

fn legacy_encode(bytes: &[u8], base: Option<&Manifest>, objects: &Objects) -> Result<Vec<u8>> {
    let header = wire::Envelope::read_header(&mut &bytes[..], legacy_type(bytes))?;
    let mut out = Vec::new();
    header.encode(&mut out, legacy_base(base)?.as_ref(), |k| {
        get(objects, key(k))
    })?;
    Ok(out)
}

fn legacy_decode(bytes: &[u8], base: Option<&Manifest>, objects: &Objects) -> Result<Objects> {
    let mut staged = Objects::new();
    wire::Envelope::decode(
        bytes,
        legacy_type(bytes),
        legacy_base(base)?.as_ref(),
        |k| get(objects, key(k)),
        |k, raw| {
            staged.insert(key(k), raw.to_vec());
            Ok(())
        },
    )?;
    Ok(staged)
}

fn next(header: &Envelope, base: Option<&Manifest>) -> Result<Manifest> {
    match header {
        Envelope::Initial { manifest, .. } => Ok(manifest.clone()),
        Envelope::Upload(_, d) => d.apply(base.context("missing base")?),
        Envelope::Patch(_) => unreachable!(),
    }
}

#[derive(Default)]
struct Sizes {
    original: usize,
    raw: usize,
    dictionary: usize,
    combined: usize,
}

fn replay(
    name: &str,
    original: &[u8],
    base: Option<&Manifest>,
    objects: &mut Objects,
) -> Result<Manifest> {
    let staged = legacy_decode(original, base, objects)?;
    objects.extend(staged.clone());
    let old = legacy_encode(original, base, objects)?;
    ensure!(old == original, "legacy bytes changed");
    let mut cursor = original;
    let header = Envelope::read_header(&mut cursor, stream_type(original))?;
    let target = next(&header, base)?;
    let records = match &header {
        Envelope::Initial { manifest, .. } => &manifest.records,
        Envelope::Upload(_, delta) => &delta.records,
        _ => unreachable!(),
    };
    let mut sizes = Sizes {
        original: original.len(),
        raw: original.len(),
        dictionary: original.len(),
        combined: original.len(),
    };
    let mut candidates = Vec::new();
    for (i, (k, prior)) in records.entries(base.map(|m| &m.records)).enumerate() {
        assert_eq!(cursor.var()?, i as u32);
        let codec = cursor.byte()?;
        let body = ReadWire::blob(&mut cursor, MAX_ENTRY)?;
        let mut expected = (codec, body.clone());
        if !body.is_empty() {
            let raw = &objects[&k];
            let candidate = if k.0 == Kind::Raw {
                assert_eq!(codec, 0);
                Some((1, pack(raw, 7, &[], MAX_ENTRY + (1 << 20))?))
            } else if let Some(dict) = prior.filter(|p| p.0 == k.0) {
                Some((3, pack(raw, 3, &objects[&dict], MAX_ENTRY + (1 << 20))?))
            } else {
                None
            };
            if let Some((new_codec, bytes)) = candidate.filter(|(_, b)| b.len() < body.len()) {
                let mut old_blob = Vec::new();
                let mut new_blob = Vec::new();
                old_blob.blob(&body, MAX_ENTRY)?;
                new_blob.blob(&bytes, MAX_ENTRY)?;
                let saved = old_blob.len() - new_blob.len();
                if new_codec == 1 {
                    sizes.raw -= saved;
                } else {
                    sizes.dictionary -= saved;
                }
                sizes.combined -= saved;
                expected = (new_codec, bytes);
            }
        }
        candidates.push(expected);
    }
    let trailer = if base.is_none() { 20 } else { 0 };
    assert_eq!(cursor.len(), trailer);
    #[cfg(feature = "client")]
    compare(
        &header,
        base,
        objects,
        &staged,
        original,
        &candidates,
        &sizes,
    )?;
    println!(
        "{name} seq={} old={} raw={} dict={} both={} codec3={}",
        target.sequence,
        sizes.original,
        sizes.raw,
        sizes.dictionary,
        sizes.combined,
        candidates.iter().filter(|(codec, _)| *codec == 3).count()
    );
    Ok(target)
}

#[cfg(feature = "client")]
fn compare(
    header: &Envelope,
    base: Option<&Manifest>,
    objects: &Objects,
    staged: &Objects,
    original: &[u8],
    candidates: &[(u8, Vec<u8>)],
    sizes: &Sizes,
) -> Result<()> {
    let mut regular = Vec::new();
    let digest = header.encode(&mut regular, base, |k| get(objects, k))?;
    assert_eq!(regular.len(), sizes.raw);
    assert_eq!(legacy_decode(&regular, base, objects)?, *staged);
    let mut combined = Vec::new();
    let mut dictionaries = 0;
    if let Some(base) = base {
        let digest = header.encode_upload_with_dictionary(
            &mut combined,
            base,
            |k| get(objects, k),
            |k| {
                assert_ne!(k.0, Kind::Raw);
                assert!(base.records.entries(None).any(|(old, _)| old == k));
                dictionaries += 1;
                get(objects, k)
            },
        )?;
        assert_eq!(digest, Digest20::from(Sha1::digest(&combined)));
    } else {
        assert_eq!(regular[regular.len() - 20..], digest);
        combined.clone_from(&regular);
    }
    assert_eq!(combined.len(), sizes.combined);
    let mut cursor = combined.as_slice();
    assert_eq!(
        Envelope::read_header(&mut cursor, stream_type(&combined))?,
        *header
    );
    let mut frame_offsets = Vec::new();
    for (i, (codec, body)) in candidates.iter().enumerate() {
        assert_eq!(cursor.var()?, i as u32);
        assert_eq!(cursor.byte()?, *codec);
        let data = ReadWire::blob(&mut cursor, MAX_ENTRY)?;
        assert_eq!(data, *body);
        if *codec == 3 {
            frame_offsets.push(combined.len() - cursor.len() - 1);
        }
    }
    if frame_offsets.is_empty() {
        assert_eq!(combined, regular);
    } else {
        assert!(dictionaries >= frame_offsets.len());
        let err = legacy_decode(&combined, base, objects).unwrap_err();
        assert!(err.to_string().contains("invalid payload codec"));
        let mut corrupt = combined.clone();
        corrupt[frame_offsets[0]] ^= 1;
        assert!(
            Envelope::decode(
                corrupt.as_slice(),
                stream_type(&corrupt),
                base,
                |k| get(objects, k),
                |_, _| Ok(())
            )
            .is_err()
        );
        assert!(
            Envelope::decode(
                combined.as_slice(),
                stream_type(&combined),
                base,
                |k| {
                    let mut raw = get(objects, k)?;
                    raw[0] ^= 1;
                    Ok(raw)
                },
                |_, _| Ok(())
            )
            .is_err()
        );
    }
    for bytes in [original, &regular, &combined] {
        let mut result = Objects::new();
        let decoded = Envelope::decode_frames(
            bytes,
            stream_type(bytes),
            base,
            |k| get(objects, k),
            |k, raw, frame| {
                if let Some(frame) = frame {
                    assert_ne!(k.0, Kind::Raw);
                    assert_eq!(unpack_full(frame, raw.len())?, raw);
                }
                result.insert(k, raw.to_vec());
                Ok(())
            },
        )?;
        assert_eq!(decoded, *header);
        assert_eq!(result, *staged);
        assert!(
            Envelope::decode(
                &bytes[..bytes.len() - 1],
                stream_type(bytes),
                base,
                |k| get(objects, k),
                |_, _| Ok(())
            )
            .is_err()
        );
    }
    Ok(())
}

fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + n)
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut x = 81u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn synthetic() -> Result<()> {
    let mut objects = Objects::new();
    let mut add = |kind, raw: Vec<u8>| -> Result<File> {
        let obj = Object::of(&raw)?;
        objects.insert(Key(kind, obj), raw);
        Ok(if kind == Kind::Raw {
            File::Raw(obj)
        } else {
            File::Nbt(obj)
        })
    };
    let random = random_bytes(65536);
    let mut changed = random.clone();
    changed[120] ^= 1;
    let mut records = Records::default();
    records
        .files
        .insert("delta".into(), add(Kind::Nbt, random.clone())?);
    records
        .files
        .insert("cross".into(), add(Kind::Raw, random.clone())?);
    records
        .files
        .insert("plain".into(), add(Kind::Raw, vec![1; 32768])?);
    records
        .files
        .insert("tiny".into(), add(Kind::Raw, vec![1; 3])?);
    records
        .files
        .insert("empty".into(), add(Kind::Raw, Vec::new())?);
    records
        .files
        .insert("no-gain".into(), add(Kind::Nbt, vec![1])?);
    let base = Manifest {
        host: id(1),
        sequence: 1,
        cycle: id(2),
        records,
    };
    let mut target = base.clone();
    target.sequence = 2;
    target.cycle = id(3);
    let mut changes = Records::default();
    changes
        .files
        .insert("delta".into(), add(Kind::Nbt, changed.clone())?);
    changes
        .files
        .insert("cross".into(), add(Kind::Nbt, changed[..32768].to_vec())?);
    changes
        .files
        .insert("plain".into(), add(Kind::Raw, vec![2; 32768])?);
    changes
        .files
        .insert("tiny".into(), add(Kind::Raw, vec![2; 3])?);
    changes
        .files
        .insert("no-gain".into(), add(Kind::Nbt, vec![2])?);
    changes
        .files
        .insert("reuse".into(), base.records.files["plain"]);
    changes
        .files
        .insert("random".into(), add(Kind::Raw, changed)?);
    changes
        .files
        .insert("new".into(), add(Kind::Nbt, random[1..32768].to_vec())?);
    target.records.files.extend(changes.files.clone());
    let delta = Delta {
        host: base.host,
        base: base.version()?,
        target: target.version()?,
        records: changes,
    };
    let initial = Envelope::Initial {
        meta: serde_json::to_vec(&serde_json::json!({
            "name": "local", "packVer": "1", "modFingerprint": {},
            "createRequestId": id(4), "modpackId": id(5), "hostPlayerId": id(6),
            "capturedAtMs": 1700000000000u64
        }))?,
        manifest: Manifest {
            host: Uuid::nil(),
            ..base.clone()
        },
    };
    let upload = Envelope::Upload(
        Upload {
            session: id(7),
            player: id(6),
            captured_at: 1700000001000,
            mods: Vec::new(),
        },
        delta,
    );
    #[cfg(feature = "client")]
    {
        let (codec, frame) = full(Key(Kind::Raw, Object::of(&random)?), &random)?;
        assert_eq!(codec, 0);
        assert_eq!(frame, random);
        let raw = vec![1; 32768];
        let (codec, frame) = full(Key(Kind::Raw, Object::of(&raw)?), &raw)?;
        assert_eq!(codec, 1);
        assert_eq!(unpack_full(&frame, raw.len())?, raw);
        assert_eq!(
            full(Key(Kind::Raw, Object::of(&[])?), &[])?,
            (0, Vec::new())
        );
        let tie = vec![1; 20];
        assert_eq!(pack(&tie, 7, &[], MAX_ENTRY)?.len(), tie.len());
        assert_eq!(full(Key(Kind::Raw, Object::of(&tie)?), &tie)?, (0, tie));
        let request = Entries {
            target: base.version()?,
            indices: vec![4],
        };
        let mut response = Vec::new();
        request.respond(&mut response, &base, |k| get(&objects, k))?;
        request.receive_frames(&mut response.as_slice(), &base, |k, bytes, frame| {
            assert_eq!(k.0, Kind::Raw);
            assert_eq!(bytes, raw);
            assert!(frame.is_none());
            Ok(())
        })?;
        let old_request = wire::Entries::decode(&request.encode()?)?;
        old_request.receive(
            &mut response.as_slice(),
            &legacy_base(Some(&base))?.unwrap(),
            |k, raw| {
                assert_eq!(raw, objects[&key(k)]);
                Ok(())
            },
        )?;
    }
    for (header, prior) in [(&initial, None), (&upload, Some(&base))] {
        let mut bytes = Vec::new();
        header.encode(&mut bytes, prior, |k| get(&objects, k))?;
        let original = legacy_encode(&bytes, prior, &objects)?;
        replay("synthetic", &original, prior, &mut objects)?;
    }
    Ok(())
}

fn main() -> Result<()> {
    synthetic()?;
    #[cfg(feature = "client")]
    frozen::check()?;
    let files: Vec<_> = env::args_os().skip(1).collect();
    ensure!(
        files.is_empty() || files.len() == 6,
        "expected six captures"
    );
    for (name, captures) in ["dm9", "dm14"].into_iter().zip(files.chunks_exact(3)) {
        let mut objects = Objects::new();
        let mut base: Option<Manifest> = None;
        for path in captures {
            let original = fs::read(Path::new(path))?;
            if let Some(b) = base.as_mut() {
                let Envelope::Upload(_, d) =
                    Envelope::read_header(&mut &original[..], stream_type(&original))?
                else {
                    anyhow::bail!("expected upload");
                };
                b.host = d.host;
            }
            base = Some(replay(name, &original, base.as_ref(), &mut objects)?);
        }
    }
    Ok(())
}
