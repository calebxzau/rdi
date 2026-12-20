use crate::{audio::Decoder, avif, guard};
use sha2::{Digest, Sha256};
use std::ffi::c_void;
use std::io::Read;

const TOO_LONG: i32 = 1;
const BAD_INPUT: i32 = 2;
const FAILED: i32 = 3;
type Sink = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> i32;

unsafe extern "C" {
    fn encode_image(
        input: *const u8,
        w: u32,
        h: u32,
        high: u32,
        threads: u32,
        sink: Sink,
        ctx: *mut c_void,
    ) -> i32;
    fn encode_sound(
        pcm: *const f32,
        frames: u32,
        rate: u32,
        serial: i32,
        sink: Sink,
        ctx: *mut c_void,
    ) -> i32;
    fn convert_sound(
        input: *const u8,
        n: usize,
        flac: i32,
        serial: i32,
        sink: Sink,
        ctx: *mut c_void,
    ) -> i32;
}

// The adapters synchronously supply one AVIF or a sequence of Ogg pages.
unsafe extern "C" fn append(ctx: *mut c_void, p: *const u8, n: usize) -> i32 {
    guard(FAILED, || {
        let v = unsafe { &mut *ctx.cast::<Vec<u8>>() };
        if p.is_null() || n > avif::MAX_INPUT - v.len() || v.try_reserve(n).is_err() {
            return FAILED;
        }
        v.extend_from_slice(unsafe { std::slice::from_raw_parts(p, n) });
        0
    })
}

#[repr(C)]
#[derive(Default)]
pub struct Buffer {
    data: *mut u8,
    len: usize,
}

unsafe fn output(out: *mut Buffer, f: impl FnOnce(&mut Vec<u8>) -> i32) -> i32 {
    if out.is_null() {
        return avif::INVALID;
    }
    unsafe { out.write(Buffer::default()) };
    guard(FAILED, || {
        let mut bytes = Vec::new();
        let status = f(&mut bytes);
        if status != 0 {
            return status;
        }
        if bytes.is_empty() {
            return FAILED;
        }
        let len = bytes.len();
        unsafe {
            out.write(Buffer {
                data: Box::into_raw(bytes.into_boxed_slice()).cast(),
                len,
            })
        };
        0
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_buffer_free(out: *mut Buffer) {
    if let Some(b) = unsafe { out.as_mut() }
        && !b.data.is_null()
    {
        let data = std::ptr::slice_from_raw_parts_mut(b.data, b.len);
        *b = Buffer::default();
        unsafe { drop(Box::from_raw(data)) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_avif_encode(
    input: *const u8,
    n: usize,
    w: u32,
    h: u32,
    high: u32,
    threads: u32,
    out: *mut Buffer,
) -> i32 {
    // SAFETY: the C contract guarantees n readable bytes and a separate writable result.
    unsafe {
        output(out, |v| {
            if input.is_null() || w == 0 || h == 0 || high > 1 || !(1..=4).contains(&threads) {
                return avif::INVALID;
            }
            if w.max(h) > avif::MAX_DIMENSION || w * h > avif::MAX_PIXELS {
                return avif::LIMIT;
            }
            if n != (w * h * 4) as usize {
                return avif::INVALID;
            }
            let code = encode_image(
                input,
                w,
                h,
                high,
                threads,
                append,
                std::ptr::from_mut(v).cast(),
            );
            if code == 0 {
                if v.len() > avif::MAX_INPUT - avif::STANDARD_MARK.len() {
                    return avif::LIMIT;
                }
                v.extend_from_slice(avif::STANDARD_MARK);
            }
            code
        })
    }
}

fn opus_pcm(bytes: &[u8]) -> Result<Vec<f32>, i32> {
    let mut src = std::io::Cursor::new(bytes.to_owned());
    let mut decoder =
        Decoder::open(Box::new(move |dst| src.read(dst).map_err(|_| ()))).map_err(|_| BAD_INPUT)?;
    let mut data = [0u8; 16384];
    let mut pcm = Vec::new();
    loop {
        let n = decoder.read(&mut data).map_err(|_| BAD_INPUT)?;
        if n == 0 {
            break;
        }
        if pcm.len() + n / decoder.channels() > 48000 * 10 * 2 {
            return Err(TOO_LONG);
        }
        for sample in data[..n].as_chunks::<2>().0 {
            let v = i16::from_le_bytes(*sample) as f32 / 32768.;
            if decoder.channels() == 1 {
                pcm.extend([v * std::f32::consts::FRAC_1_SQRT_2; 2]);
            } else {
                pcm.push(v);
            }
        }
    }
    Ok(pcm)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_ogg_transcode(input: *const u8, n: usize, out: *mut Buffer) -> i32 {
    // SAFETY: input and the temporary stereo vector stay live until the adapter returns.
    unsafe {
        output(out, |v| {
            if input.is_null() || !(28..=avif::MAX_INPUT).contains(&n) {
                return BAD_INPUT;
            }
            let bytes = std::slice::from_raw_parts(input, n);
            if !bytes.starts_with(b"OggS") {
                return BAD_INPUT;
            }
            let Some(header) = bytes.get(27 + bytes[26] as usize..) else {
                return BAD_INPUT;
            };
            let ctx = std::ptr::from_mut(v).cast();
            // The Ogg page stores this field little-endian. Keep the first four
            // digest bytes unchanged, independently of path, thread and host order.
            let serial = || {
                let hash = Sha256::digest(bytes);
                i32::from_le_bytes([hash[0], hash[1], hash[2], hash[3]])
            };
            if header.starts_with(b"OpusHead") {
                match opus_pcm(bytes) {
                    Ok(pcm) => encode_sound(
                        pcm.as_ptr(),
                        (pcm.len() / 2) as u32,
                        48000,
                        serial(),
                        append,
                        ctx,
                    ),
                    Err(code) => code,
                }
            } else if header.starts_with(b"\x01vorbis") || header.starts_with(b"\x7fFLAC") {
                convert_sound(input, n, i32::from(header[0] == 127), serial(), append, ctx)
            } else {
                BAD_INPUT
            }
        })
    }
}
