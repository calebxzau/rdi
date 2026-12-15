use crate::{ABI, audio::Decoder, guard, sys::*};
use jni::{
    JNIEnv,
    objects::{JByteBuffer, JClass, JObject, JValue},
};

#[unsafe(no_mangle)]
pub extern "system" fn Java_calebxzau_rdi_media_OpusStream_abi(_: JNIEnv, _: JClass) -> i32 {
    ABI
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_calebxzau_rdi_media_OpusStream_openNative(
    env: JNIEnv,
    _: JClass,
    input: JObject,
) -> i64 {
    guard(0, || {
        let Ok(vm) = env.get_java_vm() else {
            return 0;
        };
        let Ok(source) = env.new_global_ref(input) else {
            return 0;
        };
        let reader = Box::new(move |buf: &mut [u8]| {
            // The thread that is reading may differ from the thread that opened
            // the decoder. Never cache JNIEnv or a Java local reference.
            let mut env = vm.get_env().map_err(|_| ())?;
            let result: jni::errors::Result<i32> = env.with_local_frame(4, |env| {
                let bytes = env.new_byte_array(buf.len() as i32)?;
                let n = env
                    .call_method(
                        source.as_obj(),
                        "read",
                        "([BII)I",
                        &[
                            JValue::Object(&bytes),
                            JValue::Int(0),
                            JValue::Int(buf.len() as i32),
                        ],
                    )?
                    .i()?;
                if n > 0 && n as usize <= buf.len() {
                    // SAFETY: i8 and u8 have identical layout and all bit patterns are valid.
                    let signed = unsafe {
                        std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast(), n as usize)
                    };
                    env.get_byte_array_region(&bytes, 0, signed)?;
                }
                Ok(n)
            });
            match result {
                Ok(-1) => Ok(0),
                Ok(n) if n > 0 => Ok(n as usize),
                _ => Err(()), // a pending Java exception propagates to the original caller
            }
        });
        match Decoder::open(reader) {
            Ok(decoder) => Box::into_raw(Box::new(decoder)) as i64,
            Err(e) => i64::from(e),
        }
    })
}

// Private methods of OpusStream. Its monitor and re-entry check grant one
// caller exclusive ownership of the handle until that call returns.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_calebxzau_rdi_media_OpusStream_channelsNative(
    _: JNIEnv,
    _: JClass,
    handle: i64,
) -> i32 {
    unsafe { &*(handle as *const Decoder) }.channels() as i32
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_calebxzau_rdi_media_OpusStream_readNative(
    env: JNIEnv,
    _: JClass,
    handle: i64,
    target: JByteBuffer,
) -> i32 {
    guard(OP_EFAULT, || {
        let Ok(size) = env.get_direct_buffer_capacity(&target) else {
            return OP_EINVAL;
        };
        let Ok(dst) = env.get_direct_buffer_address(&target) else {
            return OP_EINVAL;
        };
        // The JVM wrapper owns the new direct buffer until this call returns.
        unsafe { crate::ffi::rdi_opus_read(handle as *mut Decoder, dst, size as i32) }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_calebxzau_rdi_media_OpusStream_closeNative(
    _: JNIEnv,
    _: JClass,
    handle: i64,
) {
    unsafe { crate::ffi::rdi_opus_close(handle as *mut Decoder) }
}

use crate::avif;
use jni::objects::{JByteArray, JIntArray};

#[unsafe(no_mangle)]
pub extern "system" fn Java_calebxzau_rdi_media_Avif_abi(_: JNIEnv, _: JClass) -> i32 {
    ABI
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_calebxzau_rdi_media_Avif_decodeNative<'a>(
    mut env: JNIEnv<'a>,
    _: JClass<'a>,
    input: JByteArray<'a>,
    limit: i32,
    texture: jni::sys::jboolean,
    dimensions: JIntArray<'a>,
) -> JByteArray<'a> {
    let result = guard(Err(avif::INTERNAL), || {
        let n = env.get_array_length(&input).map_err(|_| avif::INVALID)?;
        if n as usize > avif::MAX_INPUT || limit <= 0 {
            return Err(avif::LIMIT);
        }
        let bytes = env.convert_byte_array(&input).map_err(|_| avif::MEMORY)?;
        let image = avif::decode(&bytes, limit as u32, texture != 0)?;
        env.set_int_array_region(&dimensions, 0, &[image.width as i32, image.height as i32])
            .map_err(|_| avif::INVALID)?;
        env.byte_array_from_slice(&image.pixels)
            .map_err(|_| avif::MEMORY)
    });
    result.unwrap_or_else(|code| {
        if matches!(env.exception_check(), Ok(false)) {
            let _ = env.throw_new(
                "java/io/IOException",
                format!("AVIF decode failed ({code})"),
            );
        }
        JByteArray::default()
    })
}
