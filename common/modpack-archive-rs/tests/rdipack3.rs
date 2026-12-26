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

#[test]
#[ignore = "writes a physical 4 GiB archive in the system temporary directory"]
fn zip64_large_file_and_late_entry() -> std::io::Result<()> {
    use std::fs::{File, remove_file};
    use std::io::{Read, Seek, SeekFrom};
    use std::time::Instant;

    // Repeat a deterministic block larger than the level 7 window. Both the
    // compressed size and the offset of the second file must require ZIP64.
    struct Pattern(Vec<u8>, usize);
    impl Read for Pattern {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = (&self.0[self.1..]).read(buf)?;
            self.1 = (self.1 + n) % self.0.len();
            Ok(n)
        }
    }
    let mut block = vec![0; 16 << 20];
    let mut x = 1u64;
    for word in block.chunks_exact_mut(8) {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        word.copy_from_slice(&x.to_le_bytes());
    }
    let path = std::env::temp_dir().join(format!("zip64-{}.rdipack3", std::process::id()));
    let file = File::create_new(&path)?;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            remove_file(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(path);
    let mut file = file;
    let size = (1_u64 << 32) + 1;
    let limits = Limits::new(size + 3);
    let start = Instant::now();
    let mut writer = Writer::new(&mut file, b"{}", limits)?;
    writer.write_file("base/large", size, Pattern(block, 0).take(size))?;
    writer.write_file("base/tail", 3, &b"end"[..])?;
    let bytes = writer.finish()?.seek(SeekFrom::End(0))?;
    eprintln!("archive {bytes} bytes, write {:?}", start.elapsed());
    assert!(bytes > size);
    let start = Instant::now();
    let mut reader = Reader::open(file, limits)?;
    reader.check_files([("base/large", size), ("base/tail", 3)])?;
    let mut tail = Vec::new();
    reader.extract("base/tail", &mut tail)?;
    assert_eq!(tail, b"end");
    assert_eq!(reader.extract("base/large", std::io::sink())?, size);
    eprintln!("read and verify {:?}", start.elapsed());
    Ok(())
}
