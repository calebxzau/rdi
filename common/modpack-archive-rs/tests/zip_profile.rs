use rdi_modpack_archive::zip_profile::{self, Normalization};
use sha1::{Digest, Sha1};
use std::io::{self, Cursor, Read, Write};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn source(method: CompressionMethod) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(method);
    zip.add_directory("META-INF/", options).unwrap();
    let mut nested = ZipWriter::new(Cursor::new(Vec::new()));
    nested
        .start_file("x", options.compression_method(CompressionMethod::Stored))
        .unwrap();
    nested.write_all(b"nested payload").unwrap();
    let nested = nested.finish().unwrap().into_inner();
    let data: Vec<u8> = (0..196_621u32)
        .map(|i| (i.wrapping_mul(1_234_567) >> 12) as u8)
        .collect();
    for (name, bytes) in [
        (
            "META-INF/MANIFEST.MF",
            b"Manifest-Version: 1.0\r\n\r\n".as_slice(),
        ),
        ("META-INF/TEST.SF", b"signature\r\n"),
        ("META-INF/TEST.RSA", b"\x00\xff\x00"),
        ("内嵌/inner.jar", &nested),
        ("inner.zip", &nested),
        ("data.bin", &data),
        ("empty", b""),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.set_comment("ignored archive comment");
    zip.finish().unwrap().into_inner()
}

fn normalized(bytes: &[u8]) -> Vec<u8> {
    let mut store = Vec::new();
    let status = zip_profile::normalize(Cursor::new(bytes), &mut store, 1 << 20).unwrap();
    assert_eq!(status, Normalization::Stored(store.len() as u64));
    store
}

#[test]
fn profile_1_vectors_preserve_names_order_contents_and_inner_archives() {
    let original = source(CompressionMethod::Deflated);
    let store = normalized(&original);
    assert_eq!(store, normalized(&source(CompressionMethod::Stored)));
    let mut transport = Vec::new();
    zip_profile::compress(&store[..], &mut transport, 1 << 20).unwrap();
    let mut restored = Vec::new();
    zip_profile::decompress(&transport[..], &mut restored, store.len() as u64).unwrap();
    assert_eq!(restored, store);
    let mut installed = Vec::new();
    let size = zip_profile::install(Cursor::new(&restored), &mut installed, 1 << 20).unwrap();
    assert_eq!(size, installed.len() as u64);
    assert_eq!(normalized(&installed), store);
    let mut input = ZipArchive::new(Cursor::new(original)).unwrap();
    let mut output = ZipArchive::new(Cursor::new(&installed)).unwrap();
    assert_eq!(input.len(), output.len());
    for i in 0..input.len() {
        let mut a = input.by_index(i).unwrap();
        let mut b = output.by_index(i).unwrap();
        assert_eq!(a.name(), b.name());
        assert_eq!(b.compression(), CompressionMethod::Deflated);
        let mut left = Vec::new();
        let mut right = Vec::new();
        a.read_to_end(&mut left).unwrap();
        b.read_to_end(&mut right).unwrap();
        assert_eq!(left, right);
    }
    assert_eq!(store.len(), 197_718);
    assert_eq!(
        format!("{:x}", Sha1::digest(&store)),
        "e9667aa7ddf72cc11de1c1570c8df5ff055cf561"
    );
    assert_eq!(size, 5283);
    assert_eq!(
        format!("{:x}", Sha1::digest(&installed)),
        "7cd27e40f350691d2dfafdbc714043760d40517a"
    );
}

#[test]
fn rejects_mutated_store_metadata_crc_and_trailing_bytes() {
    let store = normalized(&source(CompressionMethod::Stored));
    let end = store.len() - 22;
    let central = u32::from_le_bytes(store[end + 16..end + 20].try_into().unwrap()) as usize;
    for offset in [
        4,
        6,
        8,
        10,
        14,
        30,
        30 + 9 + 30 + 20,
        central + 4,
        central + 12,
        central + 38,
        end + 10,
    ] {
        let mut changed = store.clone();
        changed[offset] ^= 1;
        assert!(
            zip_profile::install(Cursor::new(changed), io::sink(), 1 << 20).is_err(),
            "offset {offset}"
        );
    }
    let mut extra = store;
    extra.push(0);
    assert!(zip_profile::install(Cursor::new(extra), io::sink(), 1 << 20).is_err());
}

#[test]
fn normalization_falls_back_before_testing_but_io_errors_propagate() {
    let bytes = source(CompressionMethod::Deflated);
    let mut oversized = bytes.clone();
    let end = bytes.len() - 22 - "ignored archive comment".len();
    let central = u32::from_le_bytes(bytes[end + 16..end + 20].try_into().unwrap()) as usize;
    oversized[central + 24..central + 28].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut encrypted = bytes.clone();
    encrypted[central + 8] |= 1;
    let mut duplicate = bytes.clone();
    let first = central + 46;
    let second = first + 9 + 46 + 20 + 46;
    duplicate[second..second + 16].copy_from_slice(&bytes[second + 16 + 46..second + 16 + 46 + 16]);
    for source in [&bytes[..100], &oversized, &encrypted, &duplicate] {
        let mut out = Vec::new();
        assert!(matches!(
            zip_profile::normalize(Cursor::new(source), &mut out, 1 << 20).unwrap(),
            Normalization::Fallback(_)
        ));
        assert!(out.is_empty());
    }
    let mut out = Vec::new();
    assert!(matches!(
        zip_profile::normalize(Cursor::new(&bytes), &mut out, 64).unwrap(),
        Normalization::Fallback(_)
    ));
    assert!(out.is_empty());
    assert!(zip_profile::normalize(Cursor::new(&bytes), &mut [0u8; 1][..], 1 << 20).is_err());
}

#[test]
fn output_limits_apply_to_actual_bytes() {
    let store = normalized(&source(CompressionMethod::Stored));
    let mut transport = Vec::new();
    zip_profile::compress(&store[..], &mut transport, 1 << 20).unwrap();
    let mut out = Vec::new();
    assert!(zip_profile::decompress(&transport[..], &mut out, 64).is_err());
    assert!(out.len() <= 64);
    let mut trailing = transport.clone();
    trailing.push(0);
    assert!(zip_profile::decompress(&trailing[..], io::sink(), 1 << 20).is_err());
    assert!(
        zip_profile::decompress(&transport[..transport.len() - 1], io::sink(), 1 << 20).is_err()
    );
    let size = zip_profile::install(Cursor::new(&store), io::sink(), 1 << 20).unwrap();
    out.clear();
    assert!(zip_profile::install(Cursor::new(&store), &mut out, size - 1).is_err());
    assert!(out.len() as u64 <= size - 1);
}
