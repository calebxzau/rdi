#![cfg(feature = "client")]

use std::{
    collections::HashSet,
    env, fs,
    io::{BufReader, Read, Seek, Write},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use rdi_dm::{
    client::{
        ObjectSource,
        builder::{Input, Sealed},
        cache::{CachePaths, WorldPool},
    },
    wire::{Envelope, Key, Manifest, Records, StreamType},
};
use uuid::Uuid;

#[path = "support/live_batches.rs"]
mod live_batches;

use live_batches::{Operation, operations, replay_batches};

fn decode(
    path: &Path,
    kind: StreamType,
    base: Option<&Manifest>,
    pool: &WorldPool,
) -> Result<Envelope> {
    Envelope::decode_frames(
        BufReader::new(fs::File::open(path)?),
        kind,
        base,
        |key| pool.get(key),
        |key, raw, frame| pool.put(key, raw, frame),
    )
}

fn header_bytes(path: &Path, kind: StreamType) -> Result<u64> {
    let mut archive = BufReader::new(fs::File::open(path)?);
    Envelope::read_header(&mut archive, kind)?;
    Ok(archive.stream_position()?)
}

// Compare with identical cycle IDs without holding two full uploads in RAM.
struct Compare(BufReader<fs::File>);

impl Write for Compare {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let mut block = [0; 8192];
        let size = data.len().min(block.len());
        self.0.read_exact(&mut block[..size])?;
        if block[..size] != data[..size] {
            return Err(std::io::Error::other("archive bytes differ at fixed cycle"));
        }
        Ok(size)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn compare_records(expected: &Records, actual: &Records, what: &str) -> Result<()> {
    for name in expected.files.keys().chain(actual.files.keys()) {
        let (left, right) = (expected.files.get(name), actual.files.get(name));
        ensure!(
            left == right,
            "{what} file {name}: Kotlin {left:?}, Rust {right:?}"
        );
    }
    for group in expected.groups.keys().chain(actual.groups.keys()) {
        let (left, right) = (expected.groups.get(group), actual.groups.get(group));
        let slots = left.into_iter().chain(right).flat_map(|slots| slots.keys());
        for slot in slots {
            let left = left.and_then(|slots| slots.get(slot));
            let right = right.and_then(|slots| slots.get(slot));
            ensure!(
                left == right,
                "{what} {group:?} slot {slot}: Kotlin {left:?}, Rust {right:?}"
            );
        }
    }
    Ok(())
}

fn compare_objects(
    target: &Manifest,
    reference: &WorldPool,
    rust: &WorldPool,
    sealed: &Sealed,
) -> Result<usize> {
    let keys: HashSet<Key> = target.records.entries(None).map(|pair| pair.0).collect();
    for key in &keys {
        let original = reference.get(*key)?;
        ensure!(
            original == rust.get(*key)?,
            "decoded object differs: {key:?}"
        );
    }
    for key in sealed.objects() {
        ensure!(keys.contains(&key), "unreferenced frozen object: {key:?}");
        ensure!(
            reference.get(key)? == sealed.get(key)?,
            "frozen object differs: {key:?}"
        );
    }
    Ok(keys.len())
}

fn replay(
    op: &Operation,
    scratch: &Path,
    reference: &WorldPool,
    rust: &WorldPool,
    base: Option<&Manifest>,
) -> Result<Manifest> {
    if let Some(base) = base {
        let bytes = fs::read(op.path.join("base.dmmf"))?;
        let recorded = Manifest::decode(&bytes)?;
        compare_records(&base.records, &recorded.records, "base")?;
        ensure!(
            recorded == *base && bytes == base.encode()?,
            "checkpoint base differs from prior confirmed manifest"
        );
    }
    let archive = op.path.join("archive.bin");
    let expected = decode(&archive, op.kind, base, reference)?;
    let input = match &expected {
        Envelope::Initial { meta, .. } => Input::Initial { meta: meta.clone() },
        Envelope::Upload(info, _) => Input::Upload {
            base: base.context("missing upload base")?,
            source: rust,
            info: info.clone(),
        },
        Envelope::Patch(_) => bail!("unexpected patch"),
    };
    let seal = fs::read(op.path.join("seal.json"))?;
    let sealed = replay_batches(op, scratch, base, input, &seal)?;
    let generated_kind = match op.kind {
        StreamType::Upload(_) => StreamType::Upload(sealed.digest()),
        _ => op.kind,
    };
    let generated = decode(sealed.path(), generated_kind, base, rust)?;
    if env::var_os("RDI_DM_COMPARE_BYTES").is_some() {
        let mut same_cycle = generated.clone();
        match (&expected, &mut same_cycle) {
            (
                Envelope::Initial { manifest, .. },
                Envelope::Initial {
                    manifest: other, ..
                },
            ) => other.cycle = manifest.cycle,
            (Envelope::Upload(_, delta), Envelope::Upload(_, other)) => {
                other.target.cycle = delta.target.cycle
            }
            _ => bail!("archive types differ"),
        }
        ensure!(same_cycle == expected, "fixed-cycle metadata differs");
        let mut original = Compare(BufReader::new(fs::File::open(&archive)?));
        // Recreate the encoder choice recorded by the game for this individual upload.
        if op.path.join("upload-dictionary").try_exists()? {
            same_cycle.encode_upload_with_dictionary(
                &mut original,
                base.context("missing dictionary base")?,
                |key| sealed.get(key),
                |key| rust.get(key),
            )?;
        } else {
            same_cycle.encode(&mut original, base, |key| sealed.get(key))?;
        }
        ensure!(original.0.read(&mut [0])? == 0, "trailing archive bytes");
        println!("sequence={} fixed-cycle archive identical", op.sequence);
    }
    let (target, mut actual) = match (expected, generated) {
        (
            Envelope::Initial { meta, manifest },
            Envelope::Initial {
                meta: actual_meta,
                manifest: actual,
            },
        ) => {
            ensure!(meta == actual_meta, "initial metadata differs");
            (manifest, actual)
        }
        (Envelope::Upload(info, delta), Envelope::Upload(actual_info, actual)) => {
            ensure!(info == actual_info, "upload metadata differs");
            ensure!(
                delta.host == actual.host && delta.base == actual.base,
                "upload identity or base differs"
            );
            compare_records(&delta.records, &actual.records, "delta")?;
            let base = base.context("missing upload base")?;
            (delta.apply(base)?, actual.apply(base)?)
        }
        _ => bail!("archive types differ"),
    };
    ensure!(
        &actual == sealed.target(),
        "generated archive disagrees with sealed target"
    );
    // The Rust builder allocates a fresh cycle. Preserve every record, including
    // slot timestamps, and require the complete manifest digest to agree.
    actual.cycle = target.cycle;
    compare_records(&target.records, &actual.records, "target")?;
    ensure!(
        actual == target && actual.version()? == target.version()?,
        "target manifest differs"
    );
    let objects = compare_objects(&target, reference, rust, &sealed)?;
    let slots: usize = target
        .records
        .groups
        .values()
        .map(|slots| slots.len())
        .sum();
    println!(
        "sequence={} operation={} files={} slots={} objects={} kotlin_bytes={} rust_bytes={} kotlin_header={} rust_header={}",
        op.sequence,
        op.id,
        target.records.files.len(),
        slots,
        objects,
        fs::metadata(&archive)?.len(),
        fs::metadata(sealed.path())?.len(),
        header_bytes(&archive, op.kind)?,
        header_bytes(sealed.path(), generated_kind)?
    );
    Ok(target)
}

#[test]
#[ignore = "set RDI_DM_LIVE_CAPTURE_DIR to the closed game's captures directory"]
fn live_capture_matches_kotlin_archives() -> Result<()> {
    let root = env::var_os("RDI_DM_LIVE_CAPTURE_DIR").context("missing RDI_DM_LIVE_CAPTURE_DIR")?;
    let operations = operations(Path::new(&root))?;
    let scratch = tempfile::tempdir()?;
    let host = operations[1].host;
    let pool = |name: &str| -> Result<WorldPool> {
        let game = scratch.path().join(name);
        fs::create_dir(&game)?;
        WorldPool::open(
            CachePaths::new(&game, "http://127.0.0.1/", Uuid::now_v7(), host)?,
            || false,
        )
    };
    let reference = pool("kotlin")?;
    let rust = pool("rust")?;
    let mut base = None;
    for op in operations {
        let mut target = replay(&op, scratch.path(), &reference, &rust, base.as_ref())
            .with_context(|| format!("sequence {} operation {}", op.sequence, op.id))?;
        if op.kind == StreamType::Initial {
            target.host = host;
        }
        base = Some(target);
    }
    Ok(())
}
