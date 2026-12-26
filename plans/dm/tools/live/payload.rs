//! Re-encode the exact Kotlin packet and verify both directions with the shared wire crate.
use rdi_dm::wire::*;
use std::fs;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::args_os().nth(1).expect("payload workspace"));
    let read = |file: &str| fs::read(root.join(file)).unwrap();
    let raw = read("p0.bin");
    let large = read("large.bin");
    let source = |key: Key| {
        Ok(if key.1.size as usize == raw.len() {
            raw.clone()
        } else {
            large.clone()
        })
    };
    let stage = |key: Key, bytes: &[u8]| {
        assert_eq!(source(key)?.as_slice(), bytes);
        Ok(())
    };

    let cold = read("cold.response");
    let mut input = cold.as_slice();
    let (Reply::World(version), _) = Reply::read(&mut input).unwrap() else {
        panic!("cold DMWD")
    };
    let base = read_world(input, version, stage).unwrap();
    let initial = read("input.dmin");
    let create =
        Envelope::decode(initial.as_slice(), StreamType::Initial, None, source, stage).unwrap();
    let Envelope::Initial { manifest, .. } = &create else {
        panic!("initial packet")
    };
    assert_eq!(manifest.records, base.records);
    let mut created = Vec::new();
    create.encode(&mut created, None, source).unwrap();
    assert_eq!(created, initial);

    let sha = read("input.sha1");
    let digest = std::array::from_fn(|i| {
        u8::from_str_radix(std::str::from_utf8(&sha[2 * i..2 * i + 2]).unwrap(), 16).unwrap()
    });
    let upload = read("input.dmup");
    let decoded = Envelope::decode(
        upload.as_slice(),
        StreamType::Upload(digest),
        Some(&base),
        source,
        stage,
    )
    .unwrap();
    let Envelope::Upload(_, delta) = &decoded else {
        panic!("upload packet")
    };
    let target = delta.apply(&base).unwrap();
    assert_eq!(target.encode().unwrap(), read("expected.manifest"));
    let mut rebuilt = Vec::new();
    assert_eq!(
        decoded.encode(&mut rebuilt, Some(&base), source).unwrap(),
        digest
    );
    assert_eq!(rebuilt, upload);
    let mut patch = Vec::new();
    assert!(
        Envelope::Patch(delta.clone())
            .encode(&mut patch, Some(&base), source)
            .is_err()
    );

    let gap = read("gap.response");
    let mut input = gap.as_slice();
    let (Reply::Manifest(version), _) = Reply::read(&mut input).unwrap() else {
        panic!("missing gap manifest")
    };
    assert_eq!(read_manifest_body(&mut input, version).unwrap(), target);
    let entries = Entries::decode(&read("entries.request")).unwrap();
    let reply = read("entries.response");
    entries
        .receive(&mut reply.as_slice(), &target, stage)
        .unwrap();
    let mut response = Vec::new();
    entries.respond(&mut response, &target, source).unwrap();
    assert_eq!(response, reply);
    for filename in ["warm.response", "current.response"] {
        assert_eq!(
            Reply::read(&mut read(filename).as_slice()).unwrap().0,
            Reply::Current
        );
    }
    fs::write(root.join("rust.dmin"), &created).unwrap();
    fs::write(root.join("rust.dmup"), &rebuilt).unwrap();
    fs::write(root.join("rust.entries"), &response).unwrap();
    println!(
        "DMIN {} DMUP {} entries {} exact, DMPT rejected",
        created.len(),
        rebuilt.len(),
        response.len()
    );
}
