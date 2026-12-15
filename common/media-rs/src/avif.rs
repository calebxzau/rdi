//! Single-frame AVIF decoding. All borrowed planes die with the decoder.
use crate::avif_sys::*;
use std::ptr::NonNull;

pub const MAX_INPUT: usize = 64 * 1024 * 1024;
pub const MAX_DIMENSION: u32 = 16384;
pub const MAX_PIXELS: u32 = 64 * 1024 * 1024;
pub const INVALID: i32 = -1;
pub const LIMIT: i32 = -2;
pub const MEMORY: i32 = -3;
pub const INTERNAL: i32 = -4;

pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Box<[u8]>,
}

struct Decoder(NonNull<avifDecoder>);

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: sole owner, only constructed from a successful create.
        unsafe { avifDecoderDestroy(self.0.as_ptr()) };
    }
}

fn check(result: avifResult) -> Result<(), i32> {
    match result {
        AVIF_RESULT_OK => Ok(()),
        AVIF_RESULT_OUT_OF_MEMORY => Err(MEMORY),
        code => Err(-(100 + code as i32)),
    }
}

fn dimensions(image: &avifImage, limit: u32) -> Result<usize, i32> {
    if image.width == 0
        || image.height == 0
        || image.width.max(image.height) > limit
        || image.width * image.height > MAX_PIXELS
    {
        return Err(LIMIT);
    }
    Ok((image.width * image.height * 4) as usize)
}

pub fn decode(bytes: &[u8], limit: u32, texture: bool) -> Result<Rgba, i32> {
    if bytes.is_empty() || limit == 0 {
        return Err(INVALID);
    }
    if bytes.len() > MAX_INPUT {
        return Err(LIMIT);
    }
    let limit = limit.min(MAX_DIMENSION);
    // SAFETY: the decoder never escapes this function. Input is live through
    // destruction, and image pointers are reacquired after each decoder call.
    let decoder = Decoder(NonNull::new(unsafe { avifDecoderCreate() }).ok_or(MEMORY)?);
    let ptr = decoder.0.as_ptr();
    let image = unsafe {
        (*ptr).codecChoice = AVIF_CODEC_CHOICE_DAV1D;
        (*ptr).maxThreads = 1; // textures already decode in parallel
        (*ptr).ignoreExif = 1;
        (*ptr).ignoreXMP = 1;
        (*ptr).imageSizeLimit = MAX_PIXELS;
        (*ptr).imageDimensionLimit = MAX_DIMENSION;
        (*ptr).imageCountLimit = 1;
        check(avifDecoderSetIOMemory(ptr, bytes.as_ptr(), bytes.len()))?;
        check(avifDecoderParse(ptr))?;
        dimensions((*ptr).image.as_ref().ok_or(INVALID)?, limit)?;
        check(avifDecoderNextImage(ptr))?;
        (*ptr).image.as_ref().ok_or(INVALID)?
    };
    let len = dimensions(image, limit)?;
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(len).map_err(|_| MEMORY)?;
    pixels.resize(len, 0);
    if texture && legacy_texture(bytes, image) {
        legacy_pixels(image, &mut pixels)?;
    } else {
        // SAFETY: libavif initializes RGB defaults. The destination contains
        // exactly height tightly packed rows of straight, 8-bit RGBA.
        unsafe {
            let mut rgb = std::mem::zeroed::<avifRGBImage>();
            avifRGBImageSetDefaults(&mut rgb, image);
            rgb.format = AVIF_RGB_FORMAT_RGBA;
            rgb.depth = 8;
            // Match the launcher’s pixel-art sampling for ordinary AVIFs.
            rgb.chromaUpsampling = AVIF_CHROMA_UPSAMPLING_NEAREST;
            rgb.alphaPremultiplied = 0;
            rgb.rowBytes = image.width * 4;
            rgb.pixels = pixels.as_mut_ptr();
            check(avifImageYUVToRGB(image, &mut rgb))?;
        }
    }
    Ok(Rgba {
        width: image.width,
        height: image.height,
        pixels: pixels.into_boxed_slice(),
    })
}

// M4 will append this top-level ISO BMFF free box after mdat. Only count a
// complete box, never a byte sequence within an AV1 payload.
pub const STANDARD_MARK: &[u8; 16] = b"\0\0\0\x10freeRDIAVIF1";

fn marked(mut bytes: &[u8]) -> bool {
    while bytes.len() >= 8 {
        if bytes.starts_with(STANDARD_MARK) {
            return true;
        }
        let size = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        if size < 8 || size > bytes.len() {
            return false;
        }
        bytes = &bytes[size..];
    }
    false
}

fn legacy_texture(bytes: &[u8], image: &avifImage) -> bool {
    // The old encoder set BT.709/full/sRGB on limited-range BT.601 planes.
    // These tags alone are also legal in ordinary AVIFs. Require both the
    // caller's texture context and the old FFmpeg container layout.
    let brand = match image.yuvFormat {
        AVIF_PIXEL_FORMAT_YUV444 => b"MA1A",
        AVIF_PIXEL_FORMAT_YUV420 => b"MA1B",
        _ => return false,
    };
    let tags = (
        image.yuvRange,
        image.colorPrimaries,
        image.transferCharacteristics,
        image.matrixCoefficients,
    );
    // Older untagged limited-range pack textures also used the packed 420 path.
    const FTYP: &[u8] = b"\0\0\0\x20ftypavif\0\0\0\0avifmif1miaf";
    const HANDLER: &[u8] =
        b"meta\0\0\0\0\0\0\0\x2fhdlr\0\0\0\0\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0PictureHandler\0";
    image.depth == 10
        && matches!(
            tags,
            (AVIF_RANGE_FULL, 1, 13, 1) | (AVIF_RANGE_LIMITED, 2, 2, 2)
        )
        && image.alphaPremultiplied == 0
        && bytes.starts_with(FTYP)
        && bytes.get(28..32) == Some(brand.as_slice())
        && bytes
            .get(36..)
            .is_some_and(|meta| meta.starts_with(HANDLER))
        && !marked(bytes)
}

struct Plane<'a> {
    data: *const u16,
    width: usize,
    height: usize,
    lifetime: std::marker::PhantomData<&'a u16>,
    stride: usize,
}

impl<'a> Plane<'a> {
    /// SAFETY: a decoded libavif 10-bit plane live for 'a, with the supplied height.
    unsafe fn new(
        _owner: &'a avifImage,
        ptr: *const u8,
        bytes: u32,
        width: usize,
        height: usize,
    ) -> Result<Self, i32> {
        if ptr.is_null()
            || !ptr.cast::<u16>().is_aligned()
            || !bytes.is_multiple_of(2)
            || (bytes as usize) < width * 2
        {
            return Err(INVALID);
        }
        let stride = bytes as usize / 2;
        Ok(Self {
            data: ptr.cast(),
            stride,
            width,
            height,
            lifetime: std::marker::PhantomData,
        })
    }

    fn get(&self, x: usize, y: usize) -> i32 {
        assert!(x < self.width && y < self.height);
        // Read initialized samples only. Padding between rows may be uninitialized.
        unsafe { *self.data.add(y * self.stride + x) as i32 }
    }
}

// Chroma sample positions at pixel centers, using a rounded Q16 step.
// For even dimensions the fractional weights alternate between 1/4 and 3/4.
// Odd dimensions drift across the row because the plane is rounded up.
#[derive(Clone, Copy)]
struct Tap {
    first: usize,
    second: usize,
    weight: i32,
}

impl Tap {
    fn new(index: usize, size: usize) -> Self {
        let count = size.div_ceil(2);
        let step = (count * 65536 + size / 2) / size;
        let pos = (index * step + step / 2).saturating_sub(32768);
        let first = (pos >> 16).min(count - 1);
        Self {
            first,
            second: (first + 1).min(count - 1),
            // Negligible end taps collapse to a single row in the old scaler.
            weight: match ((pos & 65535) as i32 + 8) >> 4 {
                0..=8 => 0,
                4088.. => 4096,
                weight => weight,
            },
        }
    }

    fn mix(self, a: i32, b: i32) -> i32 {
        (a << 12) + (b - a) * self.weight
    }
}

// swscale's packed 420 path repeats horizontal chroma, interpolates the
// two adjacent rows at pixel centers, then rounds YUV to 8 bits before
// the limited-range matrix. Its 444 path retains the full 10-bit precision.
fn legacy_pixels(image: &avifImage, out: &mut [u8]) -> Result<(), i32> {
    let (w, h) = (image.width as usize, image.height as usize);
    let sub = image.yuvFormat == AVIF_PIXEL_FORMAT_YUV420;
    let (cw, ch) = if sub {
        (w.div_ceil(2), h.div_ceil(2))
    } else {
        (w, h)
    };
    // SAFETY: legacy_texture checked the format/depth. libavif guarantees
    // matching full-size alpha and decoded chroma plane dimensions.
    let (y, u, v, a) = unsafe {
        let p = image.yuvPlanes;
        let s = image.yuvRowBytes;
        (
            Plane::new(image, p[0], s[0], w, h)?,
            Plane::new(image, p[1], s[1], cw, ch)?,
            Plane::new(image, p[2], s[2], cw, ch)?,
            if image.alphaPlane.is_null() {
                None
            } else {
                Some(Plane::new(
                    image,
                    image.alphaPlane,
                    image.alphaRowBytes,
                    w,
                    h,
                )?)
            },
        )
    };
    // Odd widths force full-resolution chroma interpolation in both axes.
    let packed = sub && w.is_multiple_of(2);
    let fractional = packed && !h.is_multiple_of(2);
    let horizontal: Vec<_> = if sub && !packed {
        (0..w).map(|x| Tap::new(x, w)).collect()
    } else {
        Vec::new()
    };
    for (row, line) in out.chunks_exact_mut(w * 4).enumerate() {
        let vtap = Tap::new(row, h);
        for (x, pixel) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let luma = y.get(x, row);
            let chroma = |p: &Plane| {
                if !sub {
                    return p.get(x, row) - 512;
                }
                if packed {
                    let scaled = vtap.mix(p.get(x / 2, vtap.first), p.get(x / 2, vtap.second));
                    // On odd heights, the fixed-point step drifts. Keep the
                    // midpoint near a rounding boundary instead of jumping a
                    // whole 8-bit chroma level (up to 3 output levels).
                    let rounded = (scaled + 8192) >> 14;
                    if fractional && (scaled - (rounded << 14)).abs() >= 8064 {
                        return ((scaled >> 14) * 4 + 2) - 512;
                    }
                    return rounded * 4 - 512;
                }
                let ht = horizontal[x];
                let sample = |iy| ht.mix(p.get(ht.first, iy), p.get(ht.second, iy)) >> 5;
                ((vtap.mix(sample(vtap.first), sample(vtap.second)) + (1 << 18)) >> 19) - 512
            };
            let (cb, cr) = (chroma(&u), chroma(&v));
            // BT.601 limited-range coefficients in Q14. Packed 8-bit tables
            // truncate intermediate contributions before the final conversion.
            let (l, bias) = if packed {
                (((luma + 2) & !3) - 64, -65536)
            } else {
                (luma - 64, 32768)
            };
            let base = 19077 * l + bias;
            let convert = |c: i32| ((base + c) >> 16).clamp(0, 255) as u8;
            pixel[0] = convert(26149 * cr);
            pixel[1] = convert(-6419 * cb - 13320 * cr);
            pixel[2] = convert(33050 * cb);
            pixel[3] = a
                .as_ref()
                .map_or(255, |p| ((p.get(x, row) * 255 + 511) / 1023) as u8);
        }
    }
    Ok(())
}
