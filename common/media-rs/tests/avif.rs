use libloading::{Library, library_filename};
use std::path::Path;
use std::ptr;

#[repr(C)]
#[derive(Default)]
struct Image {
    width: u32,
    height: u32,
    pixels: *mut u8,
}

type Decode = unsafe extern "C" fn(*const u8, usize, u32, u32, *mut Image) -> i32;
type Free = unsafe extern "C" fn(*mut Image);

fn decode(bytes: &[u8], limit: u32, texture: bool) -> Result<(u32, u32, Vec<u8>), i32> {
    let path = std::env::current_exe()
        .unwrap()
        .with_file_name(library_filename("rdi_media"));
    // SAFETY: include/rdi_media.h signatures. Copy before releasing the unique image.
    unsafe {
        let lib = Library::new(path).unwrap();
        let decode = lib.get::<Decode>(b"rdi_avif_decode").unwrap();
        let free = lib.get::<Free>(b"rdi_image_free").unwrap();
        let mut image = Image::default();
        let status = decode(
            bytes.as_ptr(),
            bytes.len(),
            limit,
            u32::from(texture),
            &mut image,
        );
        if status != 0 {
            assert_eq!(image.pixels, ptr::null_mut());
            assert_eq!((image.width, image.height), (0, 0));
            return Err(status);
        }
        let (w, h) = (image.width, image.height);
        let pixels = std::slice::from_raw_parts(image.pixels, (w * h * 4) as usize).to_vec();
        free(&mut image);
        assert!(image.pixels.is_null());
        free(&mut image);
        Ok((w, h, pixels))
    }
}

const LEGACY: &str = "../../client/mediaproc/src/test/resources/legacy";

#[test]
fn legacy_rgba_matches() {
    for (base, stem, w, h) in [
        (LEGACY, "alpha-gradient-high", 64, 64),
        (LEGACY, "alpha-gradient-low", 64, 64),
        ("tests", "odd-63x63", 63, 63),
        ("tests", "odd-64x63", 64, 63),
        ("tests", "odd-63x64", 63, 64),
    ] {
        let path = Path::new(base).join(stem);
        let bytes = std::fs::read(path.with_extension("avif")).unwrap();
        let reference = std::fs::read(path.with_extension("rgba")).unwrap();
        let (width, height, rgba) = decode(&bytes, 64, true).unwrap();
        assert_eq!((width, height), (w, h));
        assert_eq!(rgba.len(), reference.len());
        let delta = rgba
            .iter()
            .zip(reference)
            .map(|(a, b)| a.abs_diff(b))
            .max()
            .unwrap();
        assert!(delta <= 2, "{stem}: {delta}");
    }
}

#[test]
fn standard_marker_takes_priority_over_legacy_metadata() {
    let mut bytes = std::fs::read(Path::new(LEGACY).join("alpha-gradient-low.avif")).unwrap();
    let standard = decode(&bytes, 64, false).unwrap();
    let legacy = decode(&bytes, 64, true).unwrap();
    assert_ne!(standard, legacy);
    bytes.extend_from_slice(b"\0\0\0\x18free\0\0\0\x10freeRDIAVIF1");
    assert_eq!(decode(&bytes, 64, true).unwrap(), legacy);
    bytes.extend_from_slice(b"\0\0\0\x10freeRDIAVIF1");
    assert_eq!(decode(&bytes, 64, true).unwrap(), standard);
}

#[test]
fn limits_and_invalid_input() {
    let bytes = include_bytes!("odd-63x63.avif");
    assert_eq!(decode(bytes, 62, true), Err(-2));
    for n in [0, 4, 36, bytes.len() / 2, bytes.len() - 1] {
        assert!(decode(&bytes[..n], 64, true).is_err());
    }
    assert!(decode(b"not an avif", 1024, false).is_err());
    let mut oversized = *bytes;
    let offset = bytes.windows(4).position(|w| w == b"ispe").unwrap() + 8;
    oversized[offset..offset + 8].copy_from_slice(b"\0\0\x40\0\0\0\x40\0");
    assert!(decode(&oversized, 16384, true).is_err());
}

#[test]
fn standard_launcher_images() {
    for (bytes, w, h, x, y, expected) in [
        (
            &include_bytes!("../../../client/launcher/assets/sponsor.avif")[..],
            256,
            256,
            128,
            128,
            [122u8, 248, 158, 255],
        ),
        (
            &include_bytes!(
                "../../../client/launcher/protocol/fixtures/avif/synthetic-709-full.avif"
            )[..],
            64,
            48,
            63,
            47,
            [255, 252, 0, 255],
        ),
    ] {
        let (width, height, rgba) = decode(bytes, 8192, false).unwrap();
        assert_eq!((width, height), (w, h));
        let at = ((y * w + x) * 4) as usize;
        assert!(
            rgba[at..at + 4]
                .iter()
                .zip(expected)
                .all(|(a, b)| a.abs_diff(b) <= 4)
        );
    }
}

#[test]
fn new_encodes_are_standard_and_preserve_alpha() {
    #[repr(C)]
    #[derive(Default)]
    struct Buffer {
        data: *mut u8,
        len: usize,
    }
    type Encode = unsafe extern "C" fn(*const u8, usize, u32, u32, u32, u32, *mut Buffer) -> i32;
    let path = std::env::current_exe()
        .unwrap()
        .with_file_name(library_filename("rdi_media"));
    let pixels: Vec<_> = (0..63 * 65).flat_map(|i| [128, 64, 200, i as u8]).collect();
    for high in [0, 1] {
        let bytes = unsafe {
            let lib = Library::new(&path).unwrap();
            let encode = lib.get::<Encode>(b"rdi_avif_encode").unwrap();
            let free = lib
                .get::<unsafe extern "C" fn(*mut Buffer)>(b"rdi_buffer_free")
                .unwrap();
            let mut out = Buffer::default();
            assert_ne!(encode(pixels.as_ptr(), 1, 63, 65, high, 1, &mut out), 0);
            assert_eq!(
                encode(pixels.as_ptr(), pixels.len(), 63, 65, high, 1, &mut out),
                0
            );
            let bytes = std::slice::from_raw_parts(out.data, out.len).to_vec();
            free(&mut out);
            bytes
        };
        assert!(bytes.ends_with(b"\0\0\0\x10freeRDIAVIF1"));
        assert!(
            bytes
                .windows(11)
                .any(|s| s == b"nclx\0\x01\0\x0d\0\x01\x80")
        );
        let (_, _, rgba) = decode(&bytes, 65, false).unwrap();
        assert_eq!(decode(&bytes, 65, true).unwrap().2, rgba);
        for (a, b) in pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgba.as_chunks::<4>().0)
        {
            assert_eq!(a[3], b[3]);
            for i in 0..3 {
                assert!(a[i].abs_diff(b[i]) <= 5, "{b:?}");
            }
        }
    }
}
