use rdi_modpack_archive::rdipack3::{Limits, Reader, Writer};
use std::io::{Cursor, Write};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn pack() -> Vec<u8> {
    let mut writer = Writer::new(Cursor::new(Vec::new()), b"{}", Limits::new(1024)).unwrap();
    writer
        .write_file("base/mods/模组.jar", 7, &b"PK\x03\x04jar"[..])
        .unwrap();
    writer.write_file("local/config/test", 0, &b""[..]).unwrap();
    writer.finish().unwrap().into_inner()
}

#[test]
fn round_trip_and_random_access() {
    let bytes = pack();
    let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
    assert_eq!(
        zip.by_index(0).unwrap().compression(),
        CompressionMethod::Stored
    );
    assert_eq!(
        zip.by_index(1).unwrap().compression(),
        CompressionMethod::Zstd
    );
    assert_eq!(
        zip.by_index(2).unwrap().compression(),
        CompressionMethod::Zstd
    );
    let mut reader = Reader::open(Cursor::new(&bytes), Limits::new(7)).unwrap();
    assert_eq!(reader.manifest(), b"{}");
    let names = reader.files().map(|f| f.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["base/mods/模组.jar", "local/config/test"]);
    reader
        .check_files([("local/config/test", 0), ("base/mods/模组.jar", 7)])
        .unwrap();
    assert!(reader.check_files([("base/mods/模组.jar", 7)]).is_err());
    assert!(
        reader
            .check_files([("base/mods/模组.jar", 7), ("base/mods/模组.jar", 7)])
            .is_err()
    );
    assert!(
        reader
            .check_files([("base/mods/模组.jar", 7), ("local/config/test", 1)])
            .is_err()
    );
    let mut output = Vec::new();
    reader.extract("local/config/test", &mut output).unwrap();
    assert!(output.is_empty());
    reader.extract("base/mods/模组.jar", &mut output).unwrap();
    assert_eq!(output, b"PK\x03\x04jar");
}

#[test]
fn rejects_bad_paths_and_incomplete_writes() {
    for name in [
        "../bad",
        "base/../bad",
        "base//bad",
        "base/dir/",
        "local/CON.txt",
        "base/c:/x",
        "base/file\\bad",
        "base/a ",
        "base/foo.txt",
        "base/Foo.txt/a",
        "base/Foo.txt",
        "base/Foo.txt.",
    ] {
        let mut writer = Writer::new(Cursor::new(Vec::new()), b"{}", Limits::new(1)).unwrap();
        writer.write_file("base/foo.txt", 0, &b""[..]).unwrap();
        assert!(writer.write_file(name, 0, &b""[..]).is_err(), "{name}");
        assert!(writer.finish().is_err());
    }
    for bytes in [&b""[..], &b"ab"[..]] {
        let mut writer = Writer::new(Cursor::new(Vec::new()), b"{}", Limits::new(1)).unwrap();
        assert!(writer.write_file("base/a", 1, bytes).is_err());
        assert!(writer.finish().is_err());
    }
}

#[test]
fn invalid_structure_payload_and_budgets_are_rejected() {
    let bytes = pack();
    assert!(Reader::open(Cursor::new(&bytes), Limits::new(6)).is_err());
    let mut limits = Limits::new(7);
    limits.max_files = 1;
    assert!(Reader::open(Cursor::new(&bytes), limits).is_err());
    limits.max_manifest = 1;
    assert!(Reader::open(Cursor::new(&bytes), limits).is_err());
    for at in [8, 30, 43, 45 + 6, 45 + 8, 45 + 30] {
        let mut corrupt = bytes.clone();
        corrupt[at] ^= 1;
        assert!(
            Reader::open(Cursor::new(&corrupt), Limits::new(7)).is_err(),
            "{at}"
        );
    }
    let mut corrupt = bytes.clone();
    let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
    let data = zip.by_index(1).unwrap().data_start() as usize;
    corrupt[data + 1] ^= 1;
    let mut reader = Reader::open(Cursor::new(&corrupt), Limits::new(7)).unwrap();
    assert!(reader.extract("base/mods/模组.jar", Vec::new()).is_err());
}

#[test]
fn zip64_size_fields_and_offset_are_validated() {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file("manifest.json", options).unwrap();
    writer.write_all(b"{}").unwrap();
    writer
        .start_file(
            "base/test",
            options
                .compression_method(CompressionMethod::Zstd)
                .large_file(true),
        )
        .unwrap();
    writer.write_all(b"abc").unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let mut reader = Reader::open(Cursor::new(&bytes), Limits::new(3)).unwrap();
    let mut output = Vec::new();
    reader.extract("base/test", &mut output).unwrap();
    assert_eq!(output, b"abc");
    let mut corrupt = bytes;
    corrupt[45 + 30 + 9 + 4] ^= 1;
    assert!(Reader::open(Cursor::new(corrupt), Limits::new(3)).is_err());
}

#[test]
fn zip64_end_record_for_more_than_65535_entries() {
    let mut writer = Writer::new(Cursor::new(Vec::new()), b"{}", Limits::new(0)).unwrap();
    for i in 0..65_535 {
        writer
            .write_file(&format!("base/{i}"), 0, &b""[..])
            .unwrap();
    }
    let bytes = writer.finish().unwrap().into_inner();
    assert_eq!(&bytes[bytes.len() - 98..bytes.len() - 94], b"PK\x06\x06");
    let mut reader = Reader::open(Cursor::new(&bytes), Limits::new(0)).unwrap();
    assert_eq!(reader.files().len(), 65_535);
    reader.extract("base/65534", Vec::new()).unwrap();
}
