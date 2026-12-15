pub use crate::media_library::decode;

/// The `ftyp` box names an AVIF brand, as Kotlin's `AvifCodec.isAvif` checks.
pub fn is_avif(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && matches!(&bytes[8..12], b"avif" | b"avis")
}

pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(image: &Rgba, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * image.width + x) * 4) as usize;
        image.pixels[i..i + 4].try_into().unwrap()
    }

    fn near(actual: [u8; 4], expected: [u8; 4], tolerance: u8) {
        for (a, e) in actual.iter().zip(expected) {
            assert!(a.abs_diff(e) <= tolerance, "{actual:?} vs {expected:?}");
        }
    }

    /// 10-bit, limited range, unspecified matrix; expected values from FFmpeg's 8-bit
    /// BT.601 conversion of the same frame (its direct 10-bit swscale path differs by up to 48).
    #[test]
    fn decodes_ten_bit_limited_range() {
        let bytes = include_bytes!("../assets/sponsor.avif");
        assert!(is_avif(bytes));
        let image = decode(bytes, 8192).unwrap();
        assert_eq!((image.width, image.height, image.pixels.len()), (256, 256, 256 * 256 * 4));
        near(pixel(&image, 128, 128), [122, 248, 158, 255], 4);
    }

    /// 8-bit, full range, BT.709, encoded by FFmpeg/libaom from a known gradient.
    #[test]
    fn decodes_eight_bit_full_range_bt709() {
        let image = decode(include_bytes!("../protocol/fixtures/avif/synthetic-709-full.avif"), 8192).unwrap();
        assert_eq!((image.width, image.height), (64, 48));
        near(pixel(&image, 63, 47), [255, 252, 0, 255], 4);
        near(pixel(&image, 40, 30), [237, 160, 18, 255], 10);
        near(pixel(&image, 20, 10), [59, 80, 196, 255], 10);
    }

    #[test]
    fn rejects_oversized_and_broken_input() {
        let bytes = include_bytes!("../assets/sponsor.avif");
        assert!(decode(bytes, 255).err().unwrap().to_string().contains("尺寸过大"));
        assert!(decode(&bytes[..bytes.len() / 2], 8192).is_err());
        let mut flipped = bytes.to_vec();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0x55;
        let _ = decode(&flipped, 8192);
        assert!(!is_avif(b"\x89PNG\r\n\x1a\n0000"));
        assert!(decode(b"0000ftypavif", 8192).is_err());
    }
}
