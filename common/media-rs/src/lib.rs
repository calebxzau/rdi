//! Shared local media decoder for the launcher and Minecraft.
mod audio;
mod avif;
#[allow(non_camel_case_types, non_snake_case, dead_code)]
mod avif_sys;
mod encode;
mod ffi;
mod java;
#[allow(non_camel_case_types)]
mod sys;

// The old FFmpeg shim exports ABI 1. Its encoders have a different contract.
const ABI: i32 = 2;

fn guard<T>(failure: T, f: impl FnOnce() -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(failure)
}
