use anyhow::{Context, Result, ensure};
use dm_master::v3::{
    Cache, Chunk, Delta, Entries, Envelope, File, Group, Key, Kind, Manifest, Mode, Object,
    Records, Reply, StreamType, SyncRequest, Upload, WriteWire, pack_manifest, read_manifest_body,
    read_patch_chain, read_world, write_world,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use uuid::Uuid;

type Objects = HashMap<Key, Vec<u8>>;

fn id(index: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + index)
}

fn raw(seed: u32) -> Vec<u8> {
    (0..4096u32)
        .map(|index| (index.wrapping_mul(123_456_789).rotate_right(index % 31) ^ seed) as u8)
        .collect()
}

fn record(objects: &mut Objects, kind: Kind, bytes: Vec<u8>) -> Result<Object> {
    let object = Object::of(&bytes)?;
    let key = Key(kind, object);
    object.verify(&bytes, objects.get(&key).map(Vec::as_slice))?;
    objects.insert(key, bytes);
    Ok(object)
}

fn initial(objects: &mut Objects) -> Result<(Manifest, Group)> {
    let terrain = record(objects, Kind::Terrain, raw(1))?;
    let poi = record(objects, Kind::Poi, raw(2))?;
    let file = record(objects, Kind::Raw, raw(3))?;
    let empty = Object::of(&[])?;
    let group = Group {
        dimension: String::new(),
        x: -1,
        z: 0,
        folder: 0,
    };
    let other = Group {
        dimension: "dimensions/probe/secondary".into(),
        x: 0,
        z: -1,
        folder: 2,
    };
    let manifest = Manifest {
        host: id(1),
        sequence: 1,
        cycle: id(2),
        records: Records {
            groups: BTreeMap::from([
                (group.clone(), BTreeMap::from([(0, Chunk::Put(terrain, 1))])),
                (other, BTreeMap::from([(1023, Chunk::Put(poi, 1))])),
            ]),
            files: BTreeMap::from([
                ("data".into(), File::Dir),
                ("data/原始.bin".into(), File::Raw(file)),
                ("empty".into(), File::Raw(empty)),
            ]),
        },
    };
    Ok((manifest, group))
}

fn checkpoint(
    base: &Manifest,
    group: &Group,
    sequence: u32,
    objects: &mut Objects,
) -> Result<(Delta, Manifest)> {
    let (path, file) = if sequence == 2 {
        ("data/原始.bin", File::Delete)
    } else {
        let object = record(objects, Kind::Nbt, b"synthetic opaque NBT bytes".to_vec())?;
        ("level.dat", File::Nbt(object))
    };
    let mut terrain = raw(1);
    terrain[100] = sequence as u8;
    let chunk = Chunk::Put(record(objects, Kind::Terrain, terrain)?, sequence);
    let mut target = base.clone();
    target.sequence = sequence;
    target.cycle = id(u128::from(sequence) + 1);
    target
        .records
        .groups
        .get_mut(group)
        .context("group")?
        .insert(0, chunk);
    if file == File::Delete {
        target.records.files.remove(path);
    } else {
        target.records.files.insert(path.into(), file);
    }
    let changes = Delta {
        host: base.host,
        base: base.version()?,
        target: target.version()?,
        records: Records {
            groups: BTreeMap::from([(group.clone(), BTreeMap::from([(0, chunk)]))]),
            files: BTreeMap::from([(path.into(), file)]),
        },
    };
    ensure!(changes.apply(base)? == target);
    Ok((changes, target))
}

fn object_path(directory: &Path, key: Key) -> PathBuf {
    directory.join(format!("{:?}-{:016x}-{}", key.0, key.1.hash, key.1.size))
}

fn stage(directory: &Path, key: Key, raw: &[u8]) -> Result<()> {
    if key.1.size == 0 {
        return key.1.verify(raw, None);
    }
    let path = object_path(directory, key);
    match fs::read(&path) {
        Ok(previous) => key.1.verify(raw, Some(&previous)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            key.1.verify(raw, None)?;
            fs::write(path, raw)?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn keys(manifest: &Manifest) -> HashSet<Key> {
    manifest
        .records
        .entries(None)
        .map(|(key, _)| key)
        .filter(|key| key.1.size > 0)
        .collect()
}

fn verify(directory: &Path, manifest: &Manifest, source: &Objects) -> Result<()> {
    let expected = keys(manifest);
    ensure!(fs::read_dir(directory)?.count() == expected.len());
    for key in expected {
        ensure!(fs::read(object_path(directory, key))? == source[&key]);
    }
    Ok(())
}

struct ShortRead<R>(R);
impl<R: Read> Read for ShortRead<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let limit = buffer.len().min(17);
        self.0.read(&mut buffer[..limit])
    }
}

fn repair(
    directory: &Path,
    manifest: &Manifest,
    source: &Objects,
    evidence: &Path,
    name: &str,
) -> Result<Value> {
    let mut pending = HashSet::new();
    let mut indices = Vec::new();
    for (index, (key, _)) in manifest.records.entries(None).enumerate() {
        if key.1.size > 0 && !object_path(directory, key).exists() && pending.insert(key) {
            indices.push(u32::try_from(index)?);
        }
    }
    ensure!(!indices.is_empty(), "expected missing entries");
    let entries = Entries {
        target: manifest.version()?,
        indices,
    };
    let request = entries.encode()?;
    let mut response = Vec::new();
    Entries::decode(&request)?.respond(&mut response, manifest, |key| Ok(source[&key].clone()))?;
    entries.receive(&mut ShortRead(response.as_slice()), manifest, |key, raw| {
        stage(directory, key, raw)
    })?;
    verify(directory, manifest, source)?;
    fs::write(evidence.join(format!("{name}.entries-request")), &request)?;
    fs::write(evidence.join(format!("{name}.entries-response")), &response)?;
    Ok(json!({
        "requested_objects": entries.indices.len(),
        "request": request.len(),
        "response": response.len()
    }))
}

fn request(
    cache: Cache,
    reply: Reply,
    directory: &Path,
    label: &str,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let sync = SyncRequest {
        candidate: id(10),
        mode: Mode::Prefetch,
        cache,
    };
    let bytes = sync.encode()?;
    ensure!(SyncRequest::decode(&bytes)? == sync);
    fs::write(directory.join(format!("{label}.sync-request")), &bytes)?;
    let mut response = Vec::new();
    reply.write(&mut response, 180)?;
    Ok((bytes, response))
}

fn replay(directory: &Path) -> Result<()> {
    fs::create_dir(directory)?;
    let mut source = Objects::new();
    let (first, group) = initial(&mut source)?;
    let (changes_2, second) = checkpoint(&first, &group, 2, &mut source)?;
    let (changes_3, third) = checkpoint(&second, &group, 3, &mut source)?;
    let first_version = first.version()?;
    let third_version = third.version()?;
    let lookup = |key| Ok(source[&key].clone());

    let create = Envelope::Initial {
        meta: serde_json::to_vec(&json!({
            "capturedAtMs": 1700000000000u64,
            "createRequestId": id(20), "hostPlayerId": id(21),
            "modFingerprint": {}, "modpackId": id(22),
            "name": "P0 synthetic", "packVer": "1"
        }))?,
        manifest: Manifest {
            host: Uuid::nil(),
            ..first.clone()
        },
    };
    let create_objects = directory.join("create-objects");
    fs::create_dir(&create_objects)?;
    let mut create_body = Vec::new();
    create.encode(&mut create_body, None, lookup)?;
    ensure!(
        Envelope::decode(
            ShortRead(create_body.as_slice()),
            StreamType::Initial,
            None,
            lookup,
            |key, raw| stage(&create_objects, key, raw)
        )? == create
    );
    verify(&create_objects, &first, &source)?;
    fs::write(directory.join("create.dmin"), &create_body)?;

    let patch_objects = directory.join("patch-objects");
    fs::create_dir(&patch_objects)?;
    for key in keys(&first) {
        stage(&patch_objects, key, &lookup(key)?)?;
    }
    let (patch_request, mut chain) = request(
        Cache::Ready(first_version),
        Reply::Patch(third_version, 2),
        directory,
        "patch",
    )?;
    let mut patch_sizes = Vec::new();
    let mut upload_sizes = Vec::new();
    for (base, target, delta) in [(&first, &second, changes_2), (&second, &third, changes_3)] {
        let upload = Envelope::Upload(
            Upload {
                session: id(23),
                player: id(21),
                captured_at: 1700000000000,
                mods: b"{}".to_vec(),
            },
            delta.clone(),
        );
        let upload_dir = directory.join(format!("upload-{}-objects", target.sequence));
        fs::create_dir(&upload_dir)?;
        let mut bytes = Vec::new();
        let digest = upload.encode(&mut bytes, Some(base), lookup)?;
        ensure!(
            Envelope::decode(
                ShortRead(bytes.as_slice()),
                StreamType::Upload(digest),
                Some(base),
                lookup,
                |key, raw| stage(&upload_dir, key, raw)
            )? == upload
        );
        for key in keys(target).intersection(&keys(base)) {
            stage(&upload_dir, *key, &lookup(*key)?)?;
        }
        verify(&upload_dir, target, &source)?;
        let upload_name = format!("upload-{}", target.sequence);
        fs::write(directory.join(format!("{upload_name}.dmup")), &bytes)?;
        fs::write(
            directory.join(format!("{upload_name}.sha1")),
            hex::encode(digest),
        )?;
        upload_sizes.push(bytes.len());

        let mut patch = Vec::new();
        Envelope::Patch(delta).encode(&mut patch, Some(base), lookup)?;
        chain.blob(&patch, 32 << 20)?;
        fs::write(
            directory.join(format!("patch-{}.dmpt", target.sequence)),
            &patch,
        )?;
        patch_sizes.push(patch.len());
    }
    let mut short_chain = ShortRead(chain.as_slice());
    ensure!(Reply::read(&mut short_chain)? == (Reply::Patch(third_version, 2), 180));
    let patched = read_patch_chain(
        &mut short_chain,
        third_version,
        2,
        first.clone(),
        |base, bytes| {
            let lookup_cache = |key| Ok(fs::read(object_path(&patch_objects, key))?);
            let Envelope::Patch(change) = Envelope::decode(
                ShortRead(bytes),
                StreamType::Patch,
                Some(base),
                lookup_cache,
                |key, raw| stage(&patch_objects, key, raw),
            )?
            else {
                anyhow::bail!("expected patch");
            };
            let next = change.apply(base)?;
            for retired in keys(base).difference(&keys(&next)) {
                fs::remove_file(object_path(&patch_objects, *retired))?;
            }
            verify(&patch_objects, &next, &source)?;
            Ok(next)
        },
    )?;
    ensure!(patched.encode()? == third.encode()?);
    fs::write(directory.join("patch.sync-response"), &chain)?;

    let cold_objects = directory.join("cold-objects");
    fs::create_dir(&cold_objects)?;
    let (cold_request, mut cold) =
        request(Cache::Empty, Reply::World(third_version), directory, "cold")?;
    let header = cold.len();
    write_world(&mut cold, &third, lookup)?;
    let mut cold_input = ShortRead(cold.as_slice());
    ensure!(Reply::read(&mut cold_input)? == (Reply::World(third_version), 180));
    let loaded = read_world(cold_input, third_version, |key, raw| {
        stage(&cold_objects, key, raw)
    })?;
    ensure!(loaded.encode()? == patched.encode()?);
    verify(&cold_objects, &third, &source)?;
    fs::write(directory.join("cold.sync-response"), &cold)?;
    fs::write(directory.join("cold.dmwd"), &cold[header..])?;

    let (warm_request, warm) = request(
        Cache::Ready(third_version),
        Reply::Current,
        directory,
        "warm",
    )?;
    ensure!(Reply::read(&mut warm.as_slice())? == (Reply::Current, 180));
    fs::write(directory.join("warm.sync-response"), &warm)?;

    let (repair_request, mut repair_sync) = request(
        Cache::Repair,
        Reply::Manifest(third_version),
        directory,
        "repair",
    )?;
    repair_sync.blob(&pack_manifest(&third)?, 8 << 20)?;
    let mut repair_input = ShortRead(repair_sync.as_slice());
    ensure!(Reply::read(&mut repair_input)? == (Reply::Manifest(third_version), 180));
    let repair_manifest = read_manifest_body(&mut repair_input, third_version)?;
    ensure!(repair_manifest.encode()? == third.encode()?);
    fs::write(directory.join("repair.sync-response"), &repair_sync)?;

    let repair_objects = directory.join("repair-objects");
    fs::create_dir(&repair_objects)?;
    let omitted = Key(Kind::Nbt, Object::of(b"synthetic opaque NBT bytes")?);
    ensure!(keys(&third).contains(&omitted));
    for key in keys(&third) {
        if key != omitted {
            stage(&repair_objects, key, &lookup(key)?)?;
        }
    }
    let gap = repair(
        &repair_objects,
        &repair_manifest,
        &source,
        directory,
        "repair",
    )?;

    let resume_objects = directory.join("resume-objects");
    fs::create_dir(&resume_objects)?;
    let mut interrupted = None;
    for end in (header + 1..cold.len()).step_by(101) {
        let mut prefix = ShortRead(&cold[..end]);
        Reply::read(&mut prefix)?;
        if read_world(prefix, third_version, |key, raw| {
            stage(&resume_objects, key, raw)
        })
        .is_err()
            && fs::read_dir(&resume_objects)?.count() == 1
        {
            interrupted = Some(end);
            break;
        }
    }
    let interrupted = interrupted.context("no cutoff with one verified object")?;
    fs::write(
        directory.join("interrupted.sync-response"),
        &cold[..interrupted],
    )?;
    let resumed = repair(
        &resume_objects,
        &repair_manifest,
        &source,
        directory,
        "resume",
    )?;

    for manifest in [&first, &second, &third] {
        let version = manifest.version()?;
        fs::write(
            directory.join(format!("v{}.manifest", version.sequence)),
            manifest.encode()?,
        )?;
    }
    let report = json!({
        "sample": "synthetic; opaque bytes; no Minecraft, HTTP or sockets",
        "unit": "application payload bytes",
        "initial_dmin": create_body.len(),
        "checkpoint_dmup": upload_sizes,
        "patch_dmpt": patch_sizes,
        "patch": {"request": patch_request.len(), "response": chain.len()},
        "cold": {"request": cold_request.len(), "response": cold.len(), "dmwd": cold.len() - header},
        "warm": {"request": warm_request.len(), "response": warm.len()},
        "repair_manifest": {"request": repair_request.len(), "response": repair_sync.len()},
        "repair_entries": gap,
        "interrupted_prefix": interrupted,
        "resume_entries": resumed,
        "v3_manifest_sha1": hex::encode(third_version.digest),
        "final_unique_objects": keys(&third).len(),
        "final_raw_object_bytes": keys(&third).iter().map(|key| key.1.size).sum::<u32>()
    });
    fs::write(
        directory.join("report.json"),
        serde_json::to_string_pretty(&report)? + "\n",
    )?;
    Ok(())
}

#[test]
fn reset_and_replay() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("DM_P0_OUTPUT").context("DM_P0_OUTPUT")?);
    replay(&root.join("run-1"))?;
    replay(&root.join("run-2"))?;
    Ok(())
}
