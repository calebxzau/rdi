use crate::{guard, sys::*};
use std::ffi::c_void;
use std::ptr::{self, NonNull};

pub type Reader = Box<dyn FnMut(&mut [u8]) -> Result<usize, ()>>;

struct Input {
    read: Reader,
    failed: bool,
}

// libopusfile may classify an unsuccessful probe as a format error, or treat a
// failed read like EOF. Preserve the underlying error across the entire call.
unsafe extern "C" fn read_input(ctx: *mut c_void, dst: *mut u8, size: i32) -> i32 {
    if size <= 0 {
        return 0;
    }
    // SAFETY: libopusfile synchronously calls us with the context passed to
    // op_open_callbacks and a writable region of size bytes.
    let input = unsafe { &mut *ctx.cast::<Input>() };
    if input.failed {
        return -1;
    }
    input.failed = true;
    guard(-1, || {
        // Initialize the C scratch buffer before exposing it as a Rust slice.
        let buf = unsafe {
            dst.write_bytes(0, size as usize);
            std::slice::from_raw_parts_mut(dst, size as usize)
        };
        match (input.read)(buf) {
            Ok(n) if n <= buf.len() => {
                input.failed = false;
                n as i32
            }
            _ => -1,
        }
    })
}

pub struct Decoder {
    file: NonNull<OggOpusFile>,
    input: NonNull<Input>,
    source_channels: usize,
    samples: Vec<i16>,
    start: usize,
    end: usize,
}

impl Decoder {
    pub fn open(read: Reader) -> Result<Self, i32> {
        let callbacks = OpusFileCallbacks {
            read: Some(read_input),
            seek: None,
            tell: None,
            close: None,
        };
        let mut error = 0;
        let input = NonNull::from(Box::leak(Box::new(Input {
            read,
            failed: false,
        })));
        // SAFETY: the decoder copies the callback table. We retain the heap
        // allocation at the same address until after op_free, including on error.
        let raw = unsafe {
            op_open_callbacks(
                input.as_ptr().cast(),
                &callbacks,
                ptr::null(),
                0,
                &mut error,
            )
        };
        let Some(file) = NonNull::new(raw) else {
            let input = unsafe { Box::from_raw(input.as_ptr()) };
            return Err(if input.failed {
                OP_EREAD
            } else {
                error.min(-1)
            });
        };
        let channels = unsafe { op_channel_count(raw, -1) };
        let mut stream = Self {
            file,
            input,
            source_channels: channels as usize,
            samples: Vec::new(),
            start: 0,
            end: 0,
        };
        stream.check_input()?;
        if !(1..=8).contains(&channels) {
            return Err(OP_EBADLINK);
        }
        stream.samples.resize(5760 * channels as usize, 0);
        Ok(stream)
    }

    fn check_input(&self) -> Result<(), i32> {
        // SAFETY: the synchronous callback has returned, and the context remains live.
        if unsafe { self.input.as_ref() }.failed {
            Err(OP_EREAD)
        } else {
            Ok(())
        }
    }

    pub fn channels(&self) -> usize {
        self.source_channels.min(2)
    }

    fn refill(&mut self) -> Result<bool, i32> {
        let frames = loop {
            // SAFETY: op_read's capacity is in i16 values, its result is in frames.
            let n = unsafe {
                op_read(
                    self.file.as_ptr(),
                    self.samples.as_mut_ptr(),
                    self.samples.len() as i32,
                    ptr::null_mut(),
                )
            };
            self.check_input()?;
            match n {
                OP_HOLE => continue, // recover at the next intact Ogg page
                0 => return Ok(false),
                n if n < 0 => return Err(n),
                n => break n as usize,
            }
        };
        // A chained stream may change layout. Do not reinterpret its samples.
        if unsafe { op_channel_count(self.file.as_ptr(), -1) } as usize != self.source_channels {
            return Err(OP_EBADLINK);
        }
        if self.source_channels > 2 {
            for index in 0..frames {
                let base = index * self.source_channels;
                let stereo = downmix(&self.samples[base..base + self.source_channels]);
                self.samples[2 * index..2 * index + 2].copy_from_slice(&stereo);
            }
        }
        self.start = 0;
        self.end = frames * self.channels();
        Ok(true)
    }

    /// Returns whole interleaved PCM16LE frames, even for an odd byte budget.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, i32> {
        let frame = 2 * self.channels();
        let size = out.len() / frame * frame;
        if size == 0 {
            return Err(OP_EINVAL);
        }
        let mut written = 0;
        while written < size {
            if self.start == self.end && !self.refill()? {
                break;
            }
            let count = (self.end - self.start).min((size - written) / 2);
            for sample in &self.samples[self.start..self.start + count] {
                out[written..written + 2].copy_from_slice(&sample.to_le_bytes());
                written += 2;
            }
            self.start += count;
        }
        Ok(written)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: sole owner, release the native reader before its input.
        unsafe {
            op_free(self.file.as_ptr());
            drop(Box::from_raw(self.input.as_ptr()));
        }
    }
}

// Vorbis order. Match the old normalized stereo mix, omitting LFE. In
// particular 5.1 is L,C,R,RL,RR,LFE, unlike FFmpeg's channel order.
fn downmix(s: &[i16]) -> [i16; 2] {
    use std::f64::consts::FRAC_1_SQRT_2 as K;
    let (left, right, scale) = match *s {
        [l, c, r] => (l as f64 + K * c as f64, r as f64 + K * c as f64, 1. + K),
        [l, r, bl, br] => (l as f64 + K * bl as f64, r as f64 + K * br as f64, 1. + K),
        [l, c, r, bl, br] | [l, c, r, bl, br, _] => (
            l as f64 + K * (c as f64 + bl as f64),
            r as f64 + K * (c as f64 + br as f64),
            1. + 2. * K,
        ),
        [l, c, r, sl, sr, b, _] => (
            l as f64 + K * (c as f64 + sl as f64) + 0.5 * b as f64,
            r as f64 + K * (c as f64 + sr as f64) + 0.5 * b as f64,
            1.5 + 2. * K,
        ),
        [l, c, r, sl, sr, bl, br, _] => (
            l as f64 + K * (c as f64 + sl as f64 + bl as f64),
            r as f64 + K * (c as f64 + sr as f64 + br as f64),
            1. + 3. * K,
        ),
        _ => unreachable!(),
    };
    [left, right].map(|v| (v / scale).round() as i16)
}
