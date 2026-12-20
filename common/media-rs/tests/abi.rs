//! Exercise the real cdylib via the same libloading version as the launcher.
mod support;

use libloading::Library;
use std::ffi::c_void;
use std::ptr;

type Stream = *mut c_void;
type Callback = unsafe extern "C" fn(Stream, *mut u8, i32) -> i32;
type Open = unsafe extern "C" fn(Stream, Callback, *mut Stream) -> i32;
type Read = unsafe extern "C" fn(Stream, *mut u8, i32) -> i32;
type Close = unsafe extern "C" fn(Stream);

unsafe extern "C" fn feed(context: Stream, dst: *mut u8, size: i32) -> i32 {
    let source = unsafe { &mut *context.cast::<&[u8]>() };
    let n = source.len().min(size as usize).min(17);
    unsafe { ptr::copy_nonoverlapping(source.as_ptr(), dst, n) };
    *source = &source[n..];
    n as i32
}

fn decode(mut source: &[u8]) -> Result<(i32, Vec<u8>), i32> {
    let library = support::library_path();
    // SAFETY: include/rdi_media.h signatures. The library and input both
    // outlive every call. No callback touches the same stream recursively.
    unsafe {
        let lib = Library::new(library).unwrap();
        let abi = lib.get::<extern "C" fn() -> i32>(b"rdi_media_abi").unwrap();
        assert_eq!(abi(), 2);
        let open = lib.get::<Open>(b"rdi_opus_open").unwrap();
        let read = lib.get::<Read>(b"rdi_opus_read").unwrap();
        let close = lib.get::<Close>(b"rdi_opus_close").unwrap();
        let mut handle = ptr::null_mut();
        let channels = open(ptr::from_mut(&mut source).cast(), feed, &mut handle);
        if channels < 0 {
            assert!(handle.is_null());
            return Err(channels);
        }
        let mut dst = [0; 4099];
        let mut pcm = vec![];
        loop {
            let n = read(handle, dst.as_mut_ptr(), dst.len() as i32);
            if n <= 0 {
                close(handle);
                return if n == 0 { Ok((channels, pcm)) } else { Err(n) };
            }
            assert_eq!(n % (2 * channels), 0);
            pcm.extend_from_slice(&dst[..n as usize]);
        }
    }
}

fn sample(file: &str) -> Vec<u8> {
    std::fs::read(format!(
        "../../client/mediaproc/src/test/resources/legacy/{file}"
    ))
    .unwrap()
}

#[test]
fn legacy_pcm_matches() {
    for (name, channels) in [("mono-tone", 1), ("dual-tone", 2), ("surround-tone", 2)] {
        let (actual, pcm) = decode(&sample(&format!("{name}.ogg"))).unwrap();
        assert_eq!(channels, actual);
        let reference = sample(&format!("{name}.pcm"));
        assert_eq!(pcm.len(), reference.len());
        let signed = |b: &[u8]| i16::from_le_bytes([b[0], b[1]]) as f64;
        let squares: f64 = pcm
            .as_chunks::<2>()
            .0
            .iter()
            .zip(reference.as_chunks::<2>().0)
            .map(|(a, b)| (signed(a) - signed(b)).powi(2))
            .sum();
        let rms = (squares / (pcm.len() / 2) as f64).sqrt() / 32768.;
        assert!(rms <= 0.01, "{name} RMS error {rms}");
    }
}

#[test]
fn rejects_other_formats() {
    for file in [
        "vorbis-tone.ogg",
        "flac-tone.ogg",
        "alpha-gradient-low.avif",
    ] {
        assert!(decode(&sample(file)).is_err());
    }
}

#[test]
fn legacy_multi_page_length() {
    let (channels, pcm) = decode(&sample("silence-11s.ogg")).unwrap();
    assert_eq!(channels, 2);
    assert_eq!(pcm.len(), 2_113_296);
}

#[test]
fn rejects_other_first_page_offsets() {
    // Change only a copy of the first audio page and recompute its Ogg CRC.
    let mut file = sample("silence-11s.ogg");
    let page = &mut file[127..358];
    assert_eq!(&page[..4], b"OggS");
    assert_eq!(i64::from_le_bytes(page[6..14].try_into().unwrap()), 48480);
    page[6..14].copy_from_slice(&48479_i64.to_le_bytes());
    page[22..26].fill(0);
    let mut crc = 0_u32;
    for &byte in page.iter() {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 0 { 0 } else { 0x04c11db7 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    assert_eq!(decode(&file).unwrap_err(), -139);
}

#[repr(C)]
#[derive(Default)]
struct Buffer {
    data: *mut u8,
    len: usize,
}

fn transcode(bytes: &[u8]) -> Result<Vec<u8>, i32> {
    type Transcode = unsafe extern "C" fn(*const u8, usize, *mut Buffer) -> i32;
    let path = support::library_path();
    unsafe {
        let lib = Library::new(path).unwrap();
        let convert = lib.get::<Transcode>(b"rdi_ogg_transcode").unwrap();
        let free = lib
            .get::<unsafe extern "C" fn(*mut Buffer)>(b"rdi_buffer_free")
            .unwrap();
        let mut out = Buffer::default();
        let code = convert(bytes.as_ptr(), bytes.len(), &mut out);
        if code != 0 {
            assert!(out.data.is_null());
            return Err(code);
        }
        let result = std::slice::from_raw_parts(out.data, out.len).to_vec();
        free(&mut out);
        assert!(out.data.is_null());
        free(&mut out);
        Ok(result)
    }
}

#[test]
fn rejects_long_and_invalid_sounds() {
    assert_eq!(transcode(&sample("silence-11s.ogg")), Err(1));
    assert_eq!(transcode(b"broken"), Err(2));
    assert_eq!(transcode(&sample("flac-tone.ogg")[..60]), Err(2));
}

#[test]
fn ogg_bytes_are_stable_across_repeated_and_concurrent_uploads() {
    use sha2::{Digest, Sha256};
    for name in [
        "dual-tone",
        "mono-tone",
        "surround-tone",
        "vorbis-tone",
        "flac-tone",
    ] {
        let input = sample(&format!("{name}.ogg"));
        let expected = transcode(&input).unwrap();
        assert_eq!(&expected[14..18], &Sha256::digest(&input)[..4], "{name}");
        assert!(
            transcode(&input).unwrap() == expected,
            "{name}: repeated encoding differs"
        );
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert!(
                        transcode(&input).unwrap() == expected,
                        "{name}: concurrent encoding differs"
                    );
                });
            }
        });
    }
}

#[test]
fn transcode_matches_legacy_sound() {
    use base64::Engine;
    for name in [
        "dual-tone",
        "mono-tone",
        "surround-tone",
        "vorbis-tone",
        "flac-tone",
        "mono-vorbis",
    ] {
        let input = if name == "mono-vorbis" {
            let b64 = sample("../audio/mono-vorbis-44100.ogg.b64");
            base64::engine::general_purpose::STANDARD
                .decode(
                    b64.into_iter()
                        .filter(|b| !b.is_ascii_whitespace())
                        .collect::<Vec<_>>(),
                )
                .unwrap()
        } else {
            sample(&format!("{name}.ogg"))
        };
        let encoded = transcode(&input).unwrap_or_else(|e| panic!("{name}: status {e}"));
        let header = 27 + encoded[26] as usize;
        assert_eq!(&encoded[header..header + 8], b"OpusHead");
        assert_eq!(&encoded[header + 12..header + 16], &24000u32.to_le_bytes());
        let (channels, pcm) = decode(&encoded).unwrap();
        assert_eq!(channels, 2);
        let reference = sample(&format!("{name}.transcoded.pcm"));
        assert!(pcm.len().abs_diff(reference.len()) <= 960 * 4);
        for ch in [0, 2] {
            let read = |data: &[u8]| {
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| i16::from_le_bytes([p[ch], p[ch + 1]]) as f64)
                    .collect::<Vec<_>>()
            };
            let a = read(&pcm);
            let b = read(&reference);
            let energy = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
            let ea = energy(&a);
            let eb = energy(&b);
            let volume = ea / eb * (b.len() as f64 / a.len() as f64).sqrt();
            let similarity = (-960i32..=960)
                .map(|shift| {
                    let x = &a[(-shift).max(0) as usize..];
                    let y = &b[shift.max(0) as usize..];
                    x.iter().zip(y).map(|(x, y)| x * y).sum::<f64>() / (ea * eb)
                })
                .fold(0., f64::max);
            println!(
                "{name} ch{} volume={volume:.5} similarity={similarity:.5}",
                ch / 2
            );
            assert!((volume - 1.).abs() <= 0.05 && similarity >= 0.95);
        }
    }
}
