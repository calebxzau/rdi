//! The C contract is in include/rdi_media.h.
use crate::{ABI, audio::Decoder, guard, sys::*};
use std::ffi::c_void;

#[unsafe(no_mangle)]
pub extern "C" fn rdi_media_abi() -> i32 {
    ABI
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_opus_open(
    ctx: *mut c_void,
    read: op_read_func,
    out: *mut *mut Decoder,
) -> i32 {
    if out.is_null() {
        return OP_EINVAL;
    }
    unsafe { *out = std::ptr::null_mut() };
    let Some(read) = read else {
        return OP_EINVAL;
    };
    guard(OP_EFAULT, || {
        let reader = Box::new(move |buf: &mut [u8]| {
            // SAFETY: the caller keeps the callback and its context live until close.
            let n = unsafe { read(ctx, buf.as_mut_ptr(), buf.len() as i32) };
            usize::try_from(n).map_err(|_| ())
        });
        match Decoder::open(reader) {
            Ok(stream) => {
                let channels = stream.channels() as i32;
                unsafe { *out = Box::into_raw(Box::new(stream)) };
                channels
            }
            Err(code) => code,
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_opus_read(stream: *mut Decoder, dst: *mut u8, size: i32) -> i32 {
    if stream.is_null() || dst.is_null() || size <= 0 {
        return OP_EINVAL;
    }
    guard(OP_EFAULT, || {
        // SAFETY: the C contract requires exclusive access to both regions.
        let (decoder, buf) = unsafe {
            // A C caller may supply uninitialized output storage.
            dst.write_bytes(0, size as usize);
            (
                &mut *stream,
                std::slice::from_raw_parts_mut(dst, size as usize),
            )
        };
        decoder.read(buf).map_or_else(|e| e, |n| n as i32)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_opus_close(stream: *mut Decoder) {
    if !stream.is_null() {
        // SAFETY: consumes the unique handle from rdi_opus_open.
        guard((), || unsafe { drop(Box::from_raw(stream)) });
    }
}

use crate::avif;

#[repr(C)]
#[derive(Default)]
pub struct RdiImage {
    width: u32,
    height: u32,
    pixels: *mut u8,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_avif_decode(
    input: *const u8,
    size: usize,
    limit: u32,
    texture: u32,
    out: *mut RdiImage,
) -> i32 {
    if out.is_null() {
        return avif::INVALID;
    }
    unsafe { out.write(RdiImage::default()) };
    if input.is_null() || texture > 1 {
        return avif::INVALID;
    }
    if size > avif::MAX_INPUT {
        return avif::LIMIT;
    }
    guard(avif::INTERNAL, || {
        // SAFETY: include/rdi_media.h requires disjoint, live input and output.
        let bytes = unsafe { std::slice::from_raw_parts(input, size) };
        match avif::decode(bytes, limit, texture == 1) {
            Ok(image) => {
                let result = RdiImage {
                    width: image.width,
                    height: image.height,
                    pixels: Box::into_raw(image.pixels).cast(),
                };
                unsafe { out.write(result) };
                0
            }
            Err(code) => code,
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn rdi_image_free(out: *mut RdiImage) {
    // SAFETY: caller returns the original unique result, including dimensions.
    if let Some(image) = unsafe { out.as_mut() }
        && !image.pixels.is_null()
    {
        let len = image.width as usize * image.height as usize * 4;
        let data = std::ptr::slice_from_raw_parts_mut(image.pixels, len);
        *image = RdiImage::default();
        unsafe { drop(Box::from_raw(data)) };
    }
}
