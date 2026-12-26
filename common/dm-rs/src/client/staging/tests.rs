use std::fs;
use std::io::Write;

use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};

use super::*;
use crate::{
    client::ObjectSource,
    wire::{Chunk, Envelope, Key, StreamType, Upload},
};

const OPERATION: Uuid = Uuid::from_u128(0x01900000_0000_7000_8000_000000000003);
const LEVEL: &[u8] = b"\x0a\x00\x00\x0a\x00\x04Data\x0a\x00\x06Player\x00\x00\x00";
const CLEAN_LEVEL: &[u8] = b"\x0a\x00\x00\x0a\x00\x04Data\x00\x00";
const CHUNK: &[u8] = b"\x0a\x00\x00\x00";

fn parent() -> Result<TempDir> {
    Ok(tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?)
}

fn initial() -> Input<'static> {
    Input::Initial {
        meta: serde_json::to_vec(&json!({
            "name": "P4 fixture", "packVer": "1", "modFingerprint": {},
            "createRequestId": Uuid::now_v7(), "modpackId": Uuid::now_v7(),
            "hostPlayerId": Uuid::now_v7(), "capturedAtMs": 1700000000000u64
        }))
        .unwrap(),
    }
}

fn upload<'a>(base: &'a Manifest, source: &'a dyn ObjectSource) -> Input<'a> {
    Input::Upload {
        base,
        source,
        info: Upload {
            session: Uuid::now_v7(),
            player: Uuid::now_v7(),
            captured_at: 1700000100000,
            mods: b"{}".to_vec(),
        },
    }
}

fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes)?;
    Ok(encoder.finish()?)
}

fn file(path: &str, name: &str, bytes: &[u8]) -> Value {
    json!({
        "type":"raw", "path":path, "file":name, "length": bytes.len(),
        "sha1":hex::encode(Sha1::digest(bytes))
    })
}

fn slot(index: u16) -> Value {
    json!({"dimension":"","x":-1,"z":2,"folder":0,"slot":index})
}

fn chunk(index: u16, name: &str) -> Value {
    let mut value = slot(index);
    value["type"] = json!("put");
    value["file"] = json!(name);
    value["length"] = json!(CHUNK.len());
    value["sha1"] = json!(hex::encode(Sha1::digest(CHUNK)));
    value
}

fn batch(capture: &Capture, sequence: u32, entries: Vec<Value>) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&json!({
        "operationId": OPERATION, "sequence":sequence, "entries":entries
    }))?;
    fs::write(capture.incoming().join(format!("{sequence}.ready")), &bytes)?;
    Ok(bytes)
}

fn seal(base: Option<&Manifest>, count: u32, files: &[&str], slots: &[u16]) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&json!({
        "operationId": OPERATION, "batchCount": count,
        "expectedBase":base.map(Manifest::version).transpose()?,
        "files":files, "slots":slots.iter().copied().map(slot).collect::<Vec<_>>(),
    }))?)
}

fn build_initial(parent: &Path) -> Result<Sealed> {
    let mut capture = Capture::new(parent, OPERATION, None)?;
    let bytes = gzip(LEVEL)?;
    fs::write(capture.incoming().join("0.bin"), &bytes)?;
    let mut level = file("level.dat", "0.bin", &bytes);
    level["type"] = json!("nbt");
    let descriptor = batch(
        &capture,
        0,
        vec![level, json!({"type":"dir","path":"data"})],
    )?;
    assert_eq!(capture.accept(&descriptor, || Ok(()))?, 0);
    fs::remove_file(capture.incoming().join("0.bin"))?;
    fs::remove_file(capture.incoming().join("0.ready"))?;
    assert_eq!(capture.accept(&descriptor, || Ok(()))?, 0);

    let mut entries = Vec::new();
    for index in 0..3 {
        let name = format!("{}.bin", index + 1);
        fs::write(capture.incoming().join(&name), CHUNK)?;
        entries.push(chunk(index, &name));
    }
    fs::write(capture.incoming().join("4.bin"), b"abc")?;
    entries.push(file("data/a.bin", "4.bin", b"abc"));
    let descriptor = batch(&capture, 1, entries)?;
    assert_eq!(capture.accept(&descriptor, || Ok(()))?, 1);
    let seal = seal(None, 2, &["level.dat", "data", "data/a.bin"], &[0, 1, 2])?;
    capture.seal(&seal, initial(), || Ok(()))
}

#[test]
fn dmin_and_dmup_round_trip_and_reuse() -> Result<()> {
    let parent = parent()?;
    let first = build_initial(parent.path())?;
    let bytes = fs::read(first.path())?;
    assert!(bytes.starts_with(b"DMIN\x01"));
    assert_eq!(
        Sha1::digest(&bytes[..bytes.len() - 20]).as_slice(),
        first.digest()
    );
    let initial = Envelope::decode(
        bytes.as_slice(),
        StreamType::Initial,
        None,
        |_| anyhow::bail!("unexpected base lookup"),
        |key, raw| {
            assert_eq!(raw, first.get(key)?);
            if key.0 == Kind::Nbt {
                assert_eq!(raw, CLEAN_LEVEL);
            }
            Ok(())
        },
    )?;
    let Envelope::Initial { manifest, .. } = initial else {
        unreachable!()
    };
    assert_eq!(&manifest, first.target());
    assert_eq!(first.objects().count(), 3);
    let base = Manifest {
        host: Uuid::now_v7(),
        ..manifest
    };
    let mut capture = Capture::new(parent.path(), OPERATION, Some(&base))?;
    let bytes = gzip(CLEAN_LEVEL)?;
    fs::write(capture.incoming().join("5.bin"), &bytes)?;
    let mut level = file("level.dat", "5.bin", &bytes);
    level["type"] = json!("nbt");
    let mut reuse = slot(0);
    reuse["type"] = json!("reuse");
    let mut remove = slot(1);
    remove["type"] = json!("delete");
    fs::write(capture.incoming().join("6.bin"), CHUNK)?;
    fs::write(capture.incoming().join("7.bin"), b"abc")?;
    let descriptor = batch(
        &capture,
        0,
        vec![
            level,
            reuse,
            remove,
            chunk(2, "6.bin"),
            json!({"type":"dir","path":"data"}),
            json!({"type":"removeFile","path":"data/a.bin"}),
            file("data/b.bin", "7.bin", b"abc"),
        ],
    )?;
    capture.accept(&descriptor, || Ok(()))?;
    let inventory = seal(
        Some(&base),
        1,
        &["data", "level.dat", "data/a.bin", "data/b.bin"],
        &[0, 1, 2],
    )?;
    let next = capture.seal(&inventory, upload(&base, &first), || Ok(()))?;
    assert_eq!(next.target().sequence, 2);
    let bytes = fs::read(next.path())?;
    assert!(bytes.starts_with(b"DMUP\x01"));
    assert_eq!(Sha1::digest(&bytes).as_slice(), next.digest());
    let envelope = Envelope::decode(
        bytes.as_slice(),
        StreamType::Upload(next.digest()),
        Some(&base),
        |key| first.get(key),
        |key, raw| {
            assert_eq!(raw, b"abc");
            assert_eq!(raw, next.get(key)?);
            Ok(())
        },
    )?;
    let Envelope::Upload(_, delta) = envelope else {
        unreachable!()
    };
    assert_eq!(&delta.apply(&base)?, next.target());
    assert_eq!(delta.records.files.len(), 2);
    let changes = delta.records.groups.values().next().unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[&1], Chunk::Delete);
    let slots = next.target().records.groups.values().next().unwrap();
    assert_eq!(slots[&0], slots[&2]);
    assert!(matches!(slots[&2], Chunk::Put(_, 1700000000)));
    Ok(())
}

#[test]
fn invalid_batch_poisoned_even_after_retry() -> Result<()> {
    let parent = parent()?;
    for (name, bytes) in [
        ("../0.bin", b"abc".as_slice()),
        ("0.bin", b"ab"),
        ("0.bin", b"abd"),
        ("0.bin", b"abcd"),
    ] {
        let mut capture = Capture::new(parent.path(), OPERATION, None)?;
        fs::write(capture.incoming().join("0.bin"), bytes)?;
        let descriptor = batch(&capture, 0, vec![file("data/a", name, b"abc")])?;
        assert!(capture.accept(&descriptor, || Ok(())).is_err());
        assert!(capture.accept(&descriptor, || Ok(())).is_err());
        assert!(
            capture
                .seal(&seal(None, 1, &["data/a"], &[])?, initial(), || Ok(()))
                .is_err()
        );
        assert_eq!(fs::read_dir(parent.path())?.count(), 0);
    }
    Ok(())
}

#[test]
fn invalid_marker_wrong_order_duplicate_or_changed_retry() -> Result<()> {
    let parent = parent()?;
    let mut capture = Capture::new(parent.path(), OPERATION, None)?;
    let descriptor = batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
    fs::write(capture.incoming().join("0.ready"), b"truncated")?;
    assert!(capture.accept(&descriptor, || Ok(())).is_err());
    let mut capture = Capture::new(parent.path(), OPERATION, None)?;
    let descriptor = batch(&capture, 1, vec![json!({"type":"dir","path":"data"})])?;
    assert!(capture.accept(&descriptor, || Ok(())).is_err());
    for (sequence, path) in [(0, "data2"), (1, "data")] {
        let mut capture = Capture::new(parent.path(), OPERATION, None)?;
        let descriptor = batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
        capture.accept(&descriptor, || Ok(()))?;
        let descriptor = batch(&capture, sequence, vec![json!({"type":"dir","path":path})])?;
        assert!(capture.accept(&descriptor, || Ok(())).is_err());
    }
    Ok(())
}

#[test]
fn seal_rejects_missing_inventory_and_case_aliases() -> Result<()> {
    let parent = parent()?;
    for (count, paths) in [(2, vec!["data"]), (1, vec![]), (1, vec!["data", "data"])] {
        let mut capture = Capture::new(parent.path(), OPERATION, None)?;
        let descriptor = batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
        capture.accept(&descriptor, || Ok(()))?;
        assert!(
            capture
                .seal(&seal(None, count, &paths, &[])?, initial(), || Ok(()))
                .is_err()
        );
    }
    let mut capture = Capture::new(parent.path(), OPERATION, None)?;
    let descriptor = batch(
        &capture,
        0,
        vec![
            json!({"type":"dir","path":"Data/a"}),
            json!({"type":"dir","path":"data/b"}),
        ],
    )?;
    capture.accept(&descriptor, || Ok(()))?;
    assert!(
        capture
            .seal(
                &seal(None, 1, &["Data/a", "data/b"], &[])?,
                initial(),
                || Ok(())
            )
            .is_err()
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn refuses_linked_input() -> Result<()> {
    let parent = parent()?;
    let other = parent.path().join("elsewhere");
    fs::write(&other, b"abc")?;
    for hard in [true, false] {
        let mut capture = Capture::new(parent.path(), OPERATION, None)?;
        let path = capture.incoming().join("0.bin");
        if hard {
            fs::hard_link(&other, path)?;
        } else {
            std::os::unix::fs::symlink(&other, path)?;
        }
        let descriptor = batch(&capture, 0, vec![file("data/a", "0.bin", b"abc")])?;
        assert!(capture.accept(&descriptor, || Ok(())).is_err());
        assert_eq!(fs::read(&other)?, b"abc");
    }
    Ok(())
}

struct WrongBytes;

impl ObjectSource for WrongBytes {
    fn get(&self, _: Key) -> Result<Vec<u8>> {
        Ok(b"abd".to_vec())
    }

    fn payload(&self, _: Key) -> Result<Vec<u8>> {
        anyhow::bail!("unexpected compressed lookup")
    }
}

#[test]
fn rejects_stale_base_missing_declarations_and_false_reuse() -> Result<()> {
    let parent = parent()?;
    let first = build_initial(parent.path())?;
    let base = Manifest {
        host: Uuid::now_v7(),
        ..first.target().clone()
    };
    let stale = Manifest {
        cycle: Uuid::now_v7(),
        ..base.clone()
    };
    let mut capture = Capture::new(parent.path(), OPERATION, Some(&base))?;
    let descriptor = batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
    capture.accept(&descriptor, || Ok(()))?;
    let inventory = seal(Some(&base), 1, &["data"], &[])?;
    assert!(
        capture
            .seal(&inventory, upload(&stale, &first), || Ok(()))
            .is_err()
    );

    let mut capture = Capture::new(parent.path(), OPERATION, Some(&base))?;
    let descriptor = batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
    capture.accept(&descriptor, || Ok(()))?;
    assert!(
        capture
            .seal(&inventory, upload(&base, &first), || Ok(()))
            .is_err()
    );

    let mut capture = Capture::new(parent.path(), OPERATION, Some(&base))?;
    fs::write(capture.incoming().join("0.bin"), b"abc")?;
    let mut entries = vec![
        json!({"type":"dir","path":"data"}),
        json!({"type":"removeFile","path":"level.dat"}),
        json!({"type":"removeFile","path":"data/a.bin"}),
        file("data/b.bin", "0.bin", b"abc"),
    ];
    for index in 0..3 {
        let mut entry = slot(index);
        entry["type"] = json!("reuse");
        entries.push(entry);
    }
    let descriptor = batch(&capture, 0, entries)?;
    capture.accept(&descriptor, || Ok(()))?;
    let inventory = seal(
        Some(&base),
        1,
        &["data", "level.dat", "data/a.bin", "data/b.bin"],
        &[0, 1, 2],
    )?;
    let error = capture
        .seal(&inventory, upload(&base, &WrongBytes), || Ok(()))
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("same object key, different content")
    );
    Ok(())
}

#[test]
fn rejects_wrong_operation_oversized_entries_and_invalid_nbt() -> Result<()> {
    let parent = parent()?;
    let mut capture = Capture::new(parent.path(), OPERATION, None)?;
    let descriptor = batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
    let mut changed: Value = serde_json::from_slice(&descriptor)?;
    changed["operationId"] = json!(Uuid::now_v7());
    assert!(
        capture
            .accept(&serde_json::to_vec(&changed)?, || Ok(()))
            .is_err()
    );

    let mut capture = Capture::new(parent.path(), OPERATION, None)?;
    let mut oversized = file("data/a", "0.bin", b"abc");
    oversized["length"] = json!(MAX_BATCH_BYTES + 1);
    let descriptor = batch(&capture, 0, vec![oversized])?;
    assert!(
        capture
            .accept(&descriptor, || Ok(()))
            .unwrap_err()
            .to_string()
            .contains("size exceeded")
    );

    for (kind, bytes) in [("raw", gzip(LEVEL)?), ("nbt", b"invalid".to_vec())] {
        let mut capture = Capture::new(parent.path(), OPERATION, None)?;
        fs::write(capture.incoming().join("0.bin"), &bytes)?;
        let mut entry = file("level.dat_old", "0.bin", &bytes);
        entry["type"] = json!(kind);
        let descriptor = batch(&capture, 0, vec![entry])?;
        assert!(capture.accept(&descriptor, || Ok(())).is_err());
    }
    Ok(())
}

#[test]
fn cancellation_after_batch_or_during_seal_leaves_no_bundle() -> Result<()> {
    let parent = parent()?;
    let mut capture = Capture::new(parent.path(), OPERATION, None)?;
    fs::write(capture.incoming().join("0.bin"), b"abc")?;
    let descriptor = batch(&capture, 0, vec![file("data/a", "0.bin", b"abc")])?;
    capture.accept(&descriptor, || Ok(()))?;
    let inventory = seal(None, 1, &["data/a"], &[])?;
    let mut checks = 0;
    let result = capture.seal(&inventory, initial(), || {
        checks += 1;
        anyhow::ensure!(checks < 7, "cancelled");
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(fs::read_dir(parent.path())?.count(), 0);
    Ok(())
}

#[test]
fn ipc_inventory_files_are_bounded_and_read_only_from_the_private_capture() -> Result<()> {
    let root = parent()?;
    let mut capture = Capture::new(root.path(), OPERATION, None)?;
    batch(&capture, 0, vec![json!({"type":"dir","path":"data"})])?;
    assert_eq!(capture.accept_ready(0, || Ok(()))?, 0);
    assert!(capture.accept_ready(1, || Ok(())).is_err());
    let dir = capture.incoming();
    let inventory = seal(None, 1, &["data"], &[])?;
    fs::write(dir.join("seal.json"), &inventory)?;
    assert!(capture.seal_files(|| Ok(())).is_err());
    fs::write(dir.join("meta.json"), b"{}")?;
    assert_eq!(capture.seal_files(|| Ok(()))?, (inventory, b"{}".to_vec()));
    fs::File::create(dir.join("seal.json"))?.set_len(MAX_SEAL as u64 + 1)?;
    assert!(capture.seal_files(|| Ok(())).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(dir.join("seal.json"))?;
        std::os::unix::fs::symlink(dir.join("meta.json"), dir.join("seal.json"))?;
        assert!(capture.seal_files(|| Ok(())).is_err());
    }
    Ok(())
}
