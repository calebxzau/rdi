#![cfg(feature = "client")]

use std::{env, fs, path::Path};

use anyhow::{Context, Result, bail};
use rdi_dm::{
    client::{ObjectSource, builder::Input, staging::Capture},
    wire::{Chunk, Envelope, Manifest, StreamType, Upload},
};
use serde_json::json;
use uuid::Uuid;

fn accept(capture: &mut Capture, fixture: &Path) -> Result<Vec<u8>> {
    let descriptor = fs::read(fixture.join("0.ready"))?;
    for entry in fs::read_dir(fixture)? {
        let entry = entry?;
        if entry.path().extension().is_some_and(|ext| ext == "bin") {
            fs::copy(entry.path(), capture.incoming().join(entry.file_name()))?;
        }
    }
    fs::write(capture.incoming().join("0.ready"), &descriptor)?;
    assert_eq!(capture.accept(&descriptor, || Ok(()))?, 0);
    for entry in fs::read_dir(capture.incoming())? {
        fs::remove_file(entry?.path())?;
    }
    assert_eq!(capture.accept(&descriptor, || Ok(()))?, 0);
    Ok(fs::read(fixture.join("seal.json"))?)
}

#[test]
#[ignore = "export NeoForge DmFrozenBatchesTest with RDI_DM_CAPTURE_TEST_OUT first"]
fn kotlin_capture_round_trips_initial_and_checkpoint() -> Result<()> {
    let dir = env::var_os("RDI_DM_CAPTURE_TEST_OUT").context("missing RDI_DM_CAPTURE_TEST_OUT")?;
    let dir = Path::new(&dir);
    let scratch = tempfile::tempdir()?;
    let operation = Uuid::parse_str("01900000-0000-7000-8000-000000000003")?;
    let expected = Manifest::decode(&fs::read(dir.join("base.dmmf"))?)?;
    let mut capture = Capture::new(scratch.path(), operation, None)?;
    let seal = accept(&mut capture, &dir.join("initial"))?;
    let initial = capture.seal(
        &seal,
        Input::Initial {
            meta: serde_json::to_vec(&json!({
                "name":"DM Kotlin fixture", "packVer":"1", "modFingerprint":{},
                "createRequestId":Uuid::now_v7(), "modpackId":Uuid::now_v7(),
                "hostPlayerId":Uuid::now_v7(), "capturedAtMs":1700000000000u64
            }))?,
        },
        || Ok(()),
    )?;
    let packet = fs::read(initial.path())?;
    let Envelope::Initial { manifest, .. } = Envelope::decode(
        packet.as_slice(),
        StreamType::Initial,
        None,
        |_| bail!("unexpected base lookup"),
        |key, raw| {
            assert_eq!(raw, initial.get(key)?);
            Ok(())
        },
    )?
    else {
        unreachable!()
    };
    assert_eq!(&manifest, initial.target());
    // The Rust builder generates a fresh cycle. Normalize only the identity
    // before comparing the independently constructed Kotlin base manifest.
    let base = Manifest {
        host: expected.host,
        cycle: expected.cycle,
        ..manifest
    };
    assert_eq!(expected, base);
    let mut capture = Capture::new(scratch.path(), operation, Some(&base))?;
    let seal = accept(&mut capture, &dir.join("checkpoint"))?;
    let next = capture.seal(
        &seal,
        Input::Upload {
            base: &base,
            source: &initial,
            info: Upload {
                session: Uuid::now_v7(),
                player: Uuid::now_v7(),
                captured_at: 1700000100000,
                mods: b"{}".to_vec(),
            },
        },
        || Ok(()),
    )?;
    let packet = fs::read(next.path())?;
    let Envelope::Upload(_, delta) = Envelope::decode(
        packet.as_slice(),
        StreamType::Upload(next.digest()),
        Some(&base),
        |key| initial.get(key),
        |key, raw| {
            assert_eq!(raw, next.get(key)?);
            Ok(())
        },
    )?
    else {
        unreachable!()
    };
    let target = delta.apply(&base)?;
    assert_eq!(&target, next.target());
    assert_eq!(target.sequence, 2);
    assert!(!target.records.files.contains_key("data/a.bin"));
    assert!(target.records.files.contains_key("data/b.bin"));
    let slots = target.records.groups.values().next().unwrap();
    assert_eq!(slots.len(), 2);
    assert!(!slots.contains_key(&1));
    for n in [0, 2] {
        assert!(matches!(slots[&n], Chunk::Put(_, 1700000000)));
    }
    Ok(())
}
