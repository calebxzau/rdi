use super::binary::*;
use super::*;
use anyhow::{Result, bail, ensure};
use std::collections::BTreeMap;
use uuid::Uuid;

const META: &str = r#"{"createRequestId":"01900000-0000-7000-8000-000000000001","name":"基地","modpackId":"01900000-0000-7000-8000-000000000002","packVer":"1","modFingerprint":{},"hostPlayerId":"01900000-0000-7000-8000-000000000003","capturedAtMs":1700000000000}"#;

fn id(i: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + i)
}
fn data(i: u8) -> Vec<u8> {
    match i {
        0 => vec![],
        1 | 2 => {
            let mut b: Vec<_> = (0..512u32).map(|j| (j * j / 13 + j * 3) as u8).collect();
            b[200] = i;
            b
        }
        _ => vec![i, 0, 254],
    }
}
fn obj(i: u8) -> Object {
    Object::of(&data(i)).unwrap()
}
fn source(k: Key) -> Result<Vec<u8>> {
    for i in 1..=5 {
        if k.1 == obj(i) {
            return Ok(data(i));
        }
    }
    bail!("unknown object")
}
fn stage(k: Key, raw: &[u8]) -> Result<()> {
    ensure!(source(k)? == raw);
    Ok(())
}
fn manifests() -> (Manifest, Delta, Manifest) {
    let g = Group {
        dimension: String::new(),
        x: -2,
        z: 127,
        folder: 0,
    };
    let second = Group {
        dimension: "dimensions/mod/a".into(),
        x: 2,
        z: -1,
        folder: 1,
    };
    let base = Manifest {
        host: id(4),
        sequence: 127,
        cycle: id(5),
        records: Records {
            groups: BTreeMap::from([
                (
                    g.clone(),
                    BTreeMap::from([
                        (0, Chunk::Put(obj(1), 5)),
                        (8, Chunk::Put(obj(3), 6)),
                        (1023, Chunk::Put(obj(4), 7)),
                    ]),
                ),
                (second, BTreeMap::from([(3, Chunk::Put(obj(3), 10))])),
            ]),
            files: BTreeMap::from([
                ("data".into(), File::Dir),
                ("data/猫".into(), File::Raw(obj(3))),
                ("data/猪".into(), File::Raw(obj(0))),
            ]),
        },
    };
    let mut target = base.clone();
    target.sequence = 128;
    target.cycle = id(6);
    let slots = target.records.groups.get_mut(&g).unwrap();
    slots.insert(0, Chunk::Put(obj(2), u32::MAX));
    slots.remove(&8);
    slots.insert(1023, Chunk::Put(obj(4), 9));
    target.records.files.remove("data/猫");
    target
        .records
        .files
        .insert("data/熊".into(), File::Raw(obj(3)));
    target
        .records
        .files
        .insert("level.dat".into(), File::Nbt(obj(5)));
    target.records.files.insert("empty".into(), File::Dir);
    let d = Delta {
        host: base.host,
        base: base.version().unwrap(),
        target: target.version().unwrap(),
        records: Records {
            groups: BTreeMap::from([(
                g,
                BTreeMap::from([
                    (0, Chunk::Put(obj(2), u32::MAX)),
                    (8, Chunk::Delete),
                    (1023, Chunk::Meta(9)),
                ]),
            )]),
            files: BTreeMap::from([
                ("data/猫".into(), File::Delete),
                ("data/熊".into(), File::Raw(obj(3))),
                ("level.dat".into(), File::Nbt(obj(5))),
                ("empty".into(), File::Dir),
            ]),
        },
    };
    (base, d, target)
}

type Samples = BTreeMap<String, Vec<u8>>;
fn samples() -> Result<Samples> {
    let (b, d, t) = manifests();
    let mut out = Samples::new();
    let mut nums = Vec::new();
    for x in [0, 1, 127, 128, 16384, u32::MAX as u64, u64::MAX] {
        nums.var64(x)?
    }
    for x in [i32::MIN, -1, 0, 1, i32::MAX] {
        nums.zig(x)?
    }
    out.insert("numbers".into(), nums);
    out.insert("base".into(), b.encode()?);
    out.insert("target".into(), t.encode()?);
    out.insert("delta".into(), d.encode()?);
    out.insert("manifestSha1".into(), d.target.digest.to_vec());
    out.insert("changesSha1".into(), d.digest()?.to_vec());
    let initial = Envelope::Initial {
        meta: META.as_bytes().into(),
        manifest: Manifest {
            host: Uuid::nil(),
            sequence: 1,
            ..b.clone()
        },
    };
    let upload = Envelope::Upload(
        Upload {
            session: id(7),
            player: id(3),
            captured_at: 1700000000000,
            mods: b"{}".to_vec(),
        },
        d.clone(),
    );
    for (name, header, base) in [
        ("initial", initial, None),
        ("upload", upload, Some(&b)),
        ("patch", Envelope::Patch(d.clone()), Some(&b)),
    ] {
        let mut bytes = Vec::new();
        let digest = header.encode(&mut bytes, base, source)?;
        if name == "upload" {
            out.insert("uploadSha1".into(), digest.to_vec());
        }
        out.insert(name.into(), bytes);
    }
    let mut world = Vec::new();
    write_world(&mut world, &t, source)?;
    out.insert("world".into(), world);
    let request = SyncRequest {
        candidate: id(9),
        mode: Mode::Takeover,
        cache: Cache::Ready(d.base),
    };
    out.insert("sync".into(), request.encode()?);
    let entries = Entries {
        target: d.target,
        indices: vec![0, 2, 5],
    };
    out.insert("entries".into(), entries.encode()?);
    let mut response = Vec::new();
    entries.respond(&mut response, &t, source)?;
    out.insert("batch".into(), response);
    Ok(out)
}

fn verify(s: &Samples) -> Result<()> {
    let (base, d, target) = manifests();
    for (name, b) in samples()? {
        if !matches!(
            name.as_str(),
            "initial" | "upload" | "uploadSha1" | "world" | "patch" | "batch"
        ) {
            assert_eq!(s[&name], b, "{name}")
        }
    }
    assert_eq!(Manifest::decode(&s["base"])?, base);
    assert_eq!(Manifest::decode(&s["target"])?, target);
    assert_eq!(Delta::decode(&s["delta"])?.apply(&base)?, target);
    let ty = StreamType::Upload(s["uploadSha1"].as_slice().try_into()?);
    for (name, kind, b) in [
        ("initial", StreamType::Initial, None),
        ("upload", ty, Some(&base)),
        ("patch", StreamType::Patch, Some(&base)),
    ] {
        let bytes = &s[name];
        match Envelope::decode(bytes.as_slice(), kind, b, source, stage)? {
            Envelope::Initial { meta, manifest } => {
                assert_eq!(manifest.records, base.records);
                assert_eq!(meta, META.as_bytes())
            }
            Envelope::Patch(changes) => assert_eq!(changes, d),
            Envelope::Upload(info, changes) => {
                assert_eq!(info.captured_at, 1700000000000);
                assert_eq!(info.session, id(7));
                assert_eq!(changes, d)
            }
        }
        assert!(Envelope::decode(&bytes[..bytes.len() - 1], kind, b, source, stage).is_err());
    }
    assert_eq!(read_world(s["world"].as_slice(), d.target, stage)?, target);
    let entries = Entries::decode(&s["entries"])?;
    entries.receive(&mut s["batch"].as_slice(), &target, stage)?;
    assert_eq!(SyncRequest::decode(&s["sync"])?.cache, Cache::Ready(d.base));
    Ok(())
}

#[test]
fn bounded_frames_declare_their_input_size() -> Result<()> {
    let dictionary = data(1);
    for raw in [data(0), data(2), vec![3; 256 * 1024]] {
        for dict in [&[][..], dictionary.as_slice()] {
            let packed = pack(&raw, 3, dict, MAX_PACKED)?;
            assert_eq!(
                zstd::zstd_safe::get_frame_content_size(&packed).unwrap(),
                Some(raw.len() as u64)
            );
            assert_eq!(unpack(&packed, dict, raw.len())?, raw);
            assert!(pack(&raw, 3, dict, packed.len() - 1).is_err());
        }
    }
    Ok(())
}

#[test]
fn interoperability() -> Result<()> {
    let generated = samples()?;
    if let Some(path) = std::env::var_os("DM_V3_EXPORT") {
        let bytes = generated
            .iter()
            .map(|(k, v)| format!("{k}={}\n", hex::encode(v)))
            .collect::<String>();
        std::fs::write(path, bytes)?;
    }
    verify(&generated)?;
    for name in ["rust", "kotlin"] {
        let text = std::fs::read_to_string(format!("../dm-v3-vectors/{name}.txt"))?;
        let s = text
            .lines()
            .map(|line| {
                let (k, v) = line.split_once('=').unwrap();
                (k.to_string(), hex::decode(v).unwrap())
            })
            .collect();
        verify(&s)?;
    }
    Ok(())
}

#[test]
fn rejects_malformed_fields() -> Result<()> {
    for b in [
        &[0x80, 0][..],
        &[0x80],
        &[0xff; 10],
        &[0x80, 0x80, 0x80, 0x80, 16],
    ] {
        assert!(ReadWire::var(&mut &*b).is_err())
    }
    let mut numbers = samples()?.remove("numbers").unwrap();
    let mut r = numbers.as_slice();
    for x in [0, 1, 127, 128, 16384, u32::MAX as u64, u64::MAX] {
        assert_eq!(r.var64()?, x)
    }
    for x in [i32::MIN, -1, 0, 1, i32::MAX] {
        assert_eq!(r.zig()?, x)
    }
    r.end()?;
    let (base, mut d, t) = manifests();
    for p in [
        "a/../b",
        "c:bad",
        "a\\b",
        "/x",
        "NUL.cfg",
        "data/猪/x",
        "DATA",
        "d//f",
        "trailing.",
    ] {
        let mut bad = t.clone();
        bad.records.files.insert(p.into(), File::Dir);
        assert!(bad.encode().is_err(), "{p}");
    }
    let b = base.encode()?;
    for i in 0..b.len() {
        assert!(Manifest::decode(&b[..i]).is_err())
    }
    numbers = d.encode()?;
    for i in 0..numbers.len() {
        assert!(Delta::decode(&numbers[..i]).is_err())
    }
    d.target.digest[0] ^= 1;
    assert!(d.apply(&base).is_err());
    assert!(unpack(&pack(&[0; 100], 3, &[], 100)?, &[], 99).is_err());
    Ok(())
}

#[test]
fn sync_modes_batch_limits_and_replies() -> Result<()> {
    let (b, d, t) = manifests();
    for mode in [Mode::Prefetch, Mode::Takeover] {
        for cache in [
            Cache::Empty,
            Cache::Repair,
            Cache::Ready(d.base),
            Cache::Ready(Version {
                sequence: u32::MAX,
                ..d.target
            }),
        ] {
            let request = SyncRequest {
                candidate: id(9),
                mode,
                cache,
            };
            let mut raw = request.encode()?;
            assert_eq!(SyncRequest::decode(&raw)?, request);
            raw.push(0);
            assert!(SyncRequest::decode(&raw).is_err());
        }
    }
    for reply in [
        Reply::Current,
        Reply::Patch(d.target, 64),
        Reply::World(d.target),
        Reply::Manifest(d.target),
    ] {
        let mut bytes = Vec::new();
        reply.write(&mut bytes, 900)?;
        let mut r = bytes.as_slice();
        assert_eq!(Reply::read(&mut r)?, (reply, 900));
        r.end()?;
    }
    let mut body = Vec::new();
    body.blob(&pack_manifest(&t)?, MAX_PACKED)?;
    assert_eq!(read_manifest_body(&mut body.as_slice(), d.target)?, t);
    assert!(read_manifest_body(&mut body.as_slice(), d.base).is_err());
    let mut chain = Vec::new();
    chain.blob(&samples()?["patch"], MAX_HISTORY)?;
    let result = read_patch_chain(&mut chain.as_slice(), d.target, 1, b, |base, bytes| {
        let Envelope::Patch(changes) =
            Envelope::decode(bytes, StreamType::Patch, Some(base), source, stage)?
        else {
            bail!("wrong type")
        };
        changes.apply(base)
    })?;
    assert_eq!(result, t);
    let req = Entries {
        target: d.base,
        indices: (0..256).collect(),
    };
    assert_eq!(req.encode()?.len(), 296);
    assert_eq!(Entries::decode(&req.encode()?)?, req);
    for indices in [
        vec![],
        vec![0, 0],
        vec![2, 1],
        (0..257).collect(),
        vec![100000],
    ] {
        assert!(
            Entries {
                target: d.target,
                indices
            }
            .encode()
            .is_err()
        );
    }
    let empty = t
        .records
        .entries(None)
        .position(|(k, _)| k.1.size == 0)
        .unwrap();
    assert!(
        Entries {
            target: d.target,
            indices: vec![empty as u32]
        }
        .respond(&mut Vec::new(), &t, source)
        .is_err()
    );
    Ok(())
}

#[test]
fn stream_integrity_and_reuse() -> Result<()> {
    let (b, d, t) = manifests();
    let s = samples()?;
    let mut patch = s["patch"].clone();
    let mut r = &patch[5..];
    r.blob(MAX_PACKED)?;
    r.fixed::<20>()?;
    let first = patch.len() - r.len();
    assert_eq!(r.var()?, 0);
    assert_eq!(r.byte()?, 3);
    r.blob(MAX_ENTRY)?;
    assert_eq!(r.var()?, 1);
    assert_eq!(r.byte()?, 2);
    assert_eq!(r.var()?, 0);
    for (offset, value) in [(first, 1), (first + 1, 2), (first + 1, 4), (first - 1, 0)] {
        let mut bad = patch.clone();
        bad[offset] = if offset == first - 1 {
            bad[offset] ^ 1
        } else {
            value
        };
        assert!(
            Envelope::decode(bad.as_slice(), StreamType::Patch, Some(&b), source, stage).is_err()
        );
    }
    // A fake zero-length REUSE for a key absent from the base must not call lookup.
    patch.splice(first + 1..first + 3, [2, 0]);
    assert!(
        Envelope::decode(
            patch.as_slice(),
            StreamType::Patch,
            Some(&b),
            |_| panic!("out-of-base lookup"),
            stage
        )
        .is_err()
    );
    assert!(
        Envelope::decode(
            s["upload"].as_slice(),
            StreamType::Upload([0; 20]),
            Some(&b),
            source,
            stage
        )
        .is_err()
    );
    assert!(
        Envelope::decode(
            s["patch"].as_slice(),
            StreamType::Patch,
            Some(&t),
            source,
            stage
        )
        .is_err()
    );
    let mut initial = s["initial"].clone();
    *initial.last_mut().unwrap() ^= 1;
    assert!(
        Envelope::decode(initial.as_slice(), StreamType::Initial, None, source, stage).is_err()
    );
    let mut world = s["world"].clone();
    *world.last_mut().unwrap() ^= 1;
    assert!(read_world(world.as_slice(), d.target, stage).is_err());
    let world = &s["world"];
    assert!(read_world(&world[..world.len() - 1], d.target, stage).is_err());
    assert!(
        read_world(
            [world.as_slice(), &pack(&[], 3, &[], 100)?]
                .concat()
                .as_slice(),
            d.target,
            stage
        )
        .is_err()
    );
    obj(3).verify(&data(3), Some(&data(3)))?;
    assert!(obj(3).verify(&data(3), Some(&data(4))).is_err());
    Ok(())
}

#[test]
fn group_parents_cannot_be_files() {
    for parent in ["Region", "dimensions/mod", "dimensions/mod/a/entities"] {
        let (mut m, _, _) = manifests();
        m.records.files.insert(parent.into(), File::Raw(obj(1)));
        assert!(m.encode().is_err());
        m.records.files.insert(parent.into(), File::Dir);
        assert!(m.encode().is_ok());
    }
}

#[test]
fn bounds_and_deletion_rules() -> Result<()> {
    let (base, d, t) = manifests();
    let mut bad = d.clone();
    bad.records.files.insert("absent".into(), File::Delete);
    assert!(bad.apply(&base).is_err());
    for c in [Chunk::Meta(0), Chunk::Delete] {
        let mut bad = d.clone();
        bad.records.groups.values_mut().next().unwrap().insert(9, c);
        assert!(bad.apply(&base).is_err());
    }
    let mut bad = t.clone();
    bad.records.files.insert(
        "oversize".into(),
        File::Raw(Object {
            hash: 0,
            size: MAX_ENTRY as u32 + 1,
        }),
    );
    assert!(bad.encode().is_err());
    let mut request = Vec::from(b"DMIN\x01");
    request.var(MAX_PACKED as u32 + 1)?;
    assert!(
        Envelope::decode(request.as_slice(), StreamType::Initial, None, source, stage).is_err()
    );
    let mut frame = pack(&[0; 32], 3, &[], 128)?;
    frame.extend_from_within(..);
    assert!(unpack(&frame, &[], MAX_MANIFEST).is_err());
    let mut malformed = base.encode()?;
    malformed[38] = 0xff;
    malformed[39] = 0xff;
    malformed[40] = 0x7f;
    assert!(Manifest::decode(&malformed).is_err());
    assert!(
        Reply::Patch(d.target, 65)
            .write(&mut Vec::new(), 180)
            .is_err()
    );
    Ok(())
}

#[test]
fn only_full_frames_can_be_retained() -> Result<()> {
    let (b, _, _) = manifests();
    let s = samples()?;
    for (name, ty, count) in [
        (
            "upload",
            StreamType::Upload(s["uploadSha1"].as_slice().try_into()?),
            2,
        ),
        ("patch", StreamType::Patch, 1),
    ] {
        let mut kept = 0;
        Envelope::decode_frames(s[name].as_slice(), ty, Some(&b), source, |k, raw, frame| {
            if let Some(frame) = frame {
                assert_eq!(unpack_full(frame, raw.len())?, raw);
                assert!(s[name].windows(frame.len()).any(|window| window == frame));
                kept += 1;
            }
            stage(k, raw)
        })?;
        assert_eq!(kept, count);
    }
    Ok(())
}

#[test]
fn streamed_world_blocks_and_empty_world() -> Result<()> {
    for size in [0, 512 * 1024] {
        let bytes: Vec<u8> = (0..size)
            .map(|i: usize| (i.wrapping_mul(1234567) >> 15) as u8)
            .collect();
        let mut records = Records::default();
        if size != 0 {
            records
                .files
                .insert("large".into(), File::Raw(Object::of(&bytes)?));
        }
        let m = Manifest {
            host: id(1),
            sequence: u32::MAX,
            cycle: id(2),
            records,
        };
        let mut world = Vec::new();
        write_world(&mut world, &m, |_| Ok(bytes.clone()))?;
        assert_eq!(
            read_world(world.as_slice(), m.version()?, |_, raw| {
                ensure!(bytes == raw);
                Ok(())
            })?,
            m
        );
    }
    Ok(())
}

#[test]
fn raw_network_payload_only_compresses_when_smaller() -> Result<()> {
    for (raw, expected) in [(vec![], 0), (vec![1, 2, 3], 0), (vec![9; 4096], 1)] {
        let key = Key(Kind::Raw, Object::of(&raw)?);
        let (codec, data) = full(key, &raw)?;
        assert_eq!(codec, expected);
        if codec == 1 {
            assert!(data.len() < raw.len());
            assert_eq!(unpack_full(&data, raw.len())?, raw);
        } else {
            assert_eq!(data, raw);
        }
    }
    Ok(())
}

#[test]
fn upload_dictionary_is_opt_in_and_verified_against_the_same_slot() -> Result<()> {
    let (base, delta, _) = manifests();
    let upload = Envelope::Upload(
        Upload {
            session: id(7),
            player: id(3),
            captured_at: 1,
            mods: vec![],
        },
        delta,
    );
    let mut legacy = Vec::new();
    let legacy_sha = upload.encode(&mut legacy, Some(&base), source)?;
    let mut bytes = Vec::new();
    let sha = upload.encode_upload_with_dictionary(&mut bytes, &base, source, source)?;
    assert!(bytes.len() < legacy.len());
    let mut body = bytes.as_slice();
    let ty = StreamType::Upload(sha);
    assert_eq!(Envelope::read_header(&mut body, ty)?, upload);
    assert_eq!(body.var()?, 0);
    assert_eq!(body.byte()?, 3);
    let mut independent = Vec::new();
    assert_eq!(
        Envelope::decode_frames(
            bytes.as_slice(),
            ty,
            Some(&base),
            source,
            |k, raw, frame| {
                stage(k, raw)?;
                independent.push(frame.is_some());
                Ok(())
            }
        )?,
        upload
    );
    assert_eq!(independent, [false, false, true]);
    assert_eq!(
        Envelope::decode(
            legacy.as_slice(),
            StreamType::Upload(legacy_sha),
            Some(&base),
            source,
            stage
        )?,
        upload
    );
    assert!(Envelope::decode(bytes.as_slice(), ty, Some(&base), |_| Ok(data(2)), stage).is_err());
    assert!(
        upload
            .encode_upload_with_dictionary(Vec::new(), &base, source, |_| Ok(data(2)))
            .is_err()
    );
    assert!(
        Envelope::decode(
            bytes.as_slice(),
            StreamType::Upload(legacy_sha),
            Some(&base),
            source,
            stage
        )
        .is_err()
    );
    Ok(())
}
