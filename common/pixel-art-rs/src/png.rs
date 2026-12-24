use anyhow::{Context, Result, ensure};
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, Rgba, RgbaImage};

use crate::{Canvas, Rect, Rgba8};

pub(crate) const MAX_PREVIEW_SIDE: u32 = 1024;
const MAX_PREVIEW_SCALE: u32 = 32;
const GLYPH_SCALE: u32 = 2;
const DIGIT_ADVANCE: u32 = 4 * GLYPH_SCALE;
pub(crate) const LABEL_HEIGHT: u32 = 5 * GLYPH_SCALE;
const MAX_LABEL_WIDTH: u32 = 4 * DIGIT_ADVANCE - GLYPH_SCALE;
const RULER_BACKGROUND: Rgba<u8> = Rgba([35, 40, 46, 255]);
const LABEL_COLOR: Rgba<u8> = Rgba([238, 241, 245, 255]);
const TICK_COLOR: Rgba<u8> = Rgba([148, 157, 167, 255]);
const DIGITS: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

/// Encodes the canvas at its original size with straight alpha.
pub fn encode_png(canvas: &Canvas) -> Result<Vec<u8>> {
    encode_rgba(
        canvas.pixels().as_flattened(),
        canvas.width(),
        canvas.height(),
    )
}

/// Enlarges a region on a checkerboard, optionally tiling it and marking source coordinates.
pub fn preview(
    canvas: &Canvas,
    region: Option<Rect>,
    show_grid: bool,
    tile_3x3: bool,
) -> Result<Vec<u8>> {
    let [x, y, width, height] = canvas.region(region)?;
    let repeats = if tile_3x3 { 3 } else { 1 };
    if !show_grid && width.max(height) * repeats > MAX_PREVIEW_SIDE {
        // Shrink one tile before repeating so large references never allocate a 3x3 source.
        let edge = MAX_PREVIEW_SIDE / repeats;
        let longest = width.max(height);
        let (w, h) = (
            (width * edge / longest).max(1),
            (height * edge / longest).max(1),
        );
        let raw = image::ImageBuffer::<Rgba<u8>, _>::from_raw(
            canvas.width(),
            canvas.height(),
            canvas.pixels().as_flattened(),
        )
        .context("Invalid source buffer")?;
        let crop = image::imageops::crop_imm(&raw, x, y, width, height);
        let small = image::imageops::thumbnail(&*crop, w, h);
        let pixels = small.pixels().map(|p| p.0).collect();
        return preview(&Canvas::from_pixels(w, h, pixels)?, None, false, tile_3x3);
    }

    let image = render_preview(
        [x, y, width, height],
        show_grid,
        repeats,
        MAX_PREVIEW_SIDE,
        MAX_PREVIEW_SIDE,
        |source_x, source_y| canvas.pixels()[canvas.index(source_x, source_y)],
    )?;
    encode_rgba(image.as_raw(), image.width(), image.height())
}

pub(crate) fn render_preview(
    [x, y, width, height]: Rect,
    show_grid: bool,
    repeats: u32,
    max_width: u32,
    max_height: u32,
    sample: impl Fn(u32, u32) -> Rgba8,
) -> Result<RgbaImage> {
    let (columns, rows) = (width * repeats, height * repeats);
    let [left, top, right, bottom] = if show_grid {
        [
            MAX_LABEL_WIDTH + 4,
            LABEL_HEIGHT + 6,
            MAX_LABEL_WIDTH / 2,
            LABEL_HEIGHT / 2,
        ]
    } else {
        [0; 4]
    };
    let scale = MAX_PREVIEW_SCALE
        .min(max_width.saturating_sub(left + right) / columns)
        .min(max_height.saturating_sub(top + bottom) / rows);
    ensure!(scale > 0, "Choose a smaller region for this preview.");
    let checker_size = (scale / 2).max(4);
    let x_stride = (label_width(x + width - 1) + 4).div_ceil(scale);
    let y_stride = (LABEL_HEIGHT + 4).div_ceil(scale);
    let mut image = RgbaImage::from_fn(
        left + columns * scale + right,
        top + rows * scale + bottom,
        |out_x, out_y| {
            if out_x < left
                || out_y < top
                || out_x >= left + columns * scale
                || out_y >= top + rows * scale
            {
                return RULER_BACKGROUND;
            }
            let (dx, dy) = (out_x - left, out_y - top);
            let (column, row) = (dx / scale, dy / scale);
            let (source_x, source_y) = (x + column % width, y + row % height);
            let pixel = sample(source_x, source_y);
            let checker = if (dx / checker_size + dy / checker_size).is_multiple_of(2) {
                238
            } else {
                202
            };
            let mut color = over_checker(pixel, checker);
            // Sparse grid lines keep the image visible when a cell is only a few pixels wide.
            if show_grid
                && ((dx % scale == 0 && (scale >= 4 || column % x_stride == 0))
                    || (dy % scale == 0 && (scale >= 4 || row % y_stride == 0)))
            {
                let brightness = u16::from(color[0]) + u16::from(color[1]) + u16::from(color[2]);
                let line = if brightness < 384 { 255 } else { 0 };
                for channel in &mut color[..3] {
                    *channel = ((u16::from(*channel) * 2 + line) / 3) as u8;
                }
            }
            Rgba(color)
        },
    );

    if show_grid {
        for column in (0..columns).step_by(x_stride as usize) {
            let center = left + column * scale + scale / 2;
            let value = x + column % width;
            draw_number(&mut image, value, center - label_width(value) / 2, 1);
            for tick_y in top - 3..top {
                image.put_pixel(center, tick_y, TICK_COLOR);
            }
        }
        for row in (0..rows).step_by(y_stride as usize) {
            let center = top + row * scale + scale / 2;
            let value = y + row % height;
            draw_number(
                &mut image,
                value,
                left - 4 - label_width(value),
                center - LABEL_HEIGHT / 2,
            );
            for tick_x in left - 3..left {
                image.put_pixel(tick_x, center, TICK_COLOR);
            }
        }
    }

    Ok(image)
}

pub(crate) fn encode_rgba(pixels: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    PngEncoder::new_with_quality(&mut bytes, CompressionType::Level(9), FilterType::Adaptive)
        .write_image(pixels, width, height, ExtendedColorType::Rgba8)
        .context("Encode RGBA8 PNG")?;
    Ok(bytes)
}

fn over_checker([r, g, b, alpha]: Rgba8, checker: u16) -> Rgba8 {
    let alpha = u16::from(alpha);
    let blend = |color| ((u16::from(color) * alpha + checker * (255 - alpha) + 127) / 255) as u8;
    [blend(r), blend(g), blend(b), 255]
}

pub(crate) fn label_width(number: u32) -> u32 {
    let digits = number.checked_ilog10().unwrap_or(0) + 1;
    digits * DIGIT_ADVANCE - GLYPH_SCALE
}

pub(crate) fn draw_number(image: &mut RgbaImage, number: u32, mut x: u32, y: u32) {
    for digit in number.to_string().bytes() {
        for (row, &bits) in DIGITS[usize::from(digit - b'0')].iter().enumerate() {
            for column in 0..3 {
                if bits & (0b100 >> column) == 0 {
                    continue;
                }
                for dy in 0..GLYPH_SCALE {
                    for dx in 0..GLYPH_SCALE {
                        image.put_pixel(
                            x + column * GLYPH_SCALE + dx,
                            y + row as u32 * GLYPH_SCALE + dy,
                            LABEL_COLOR,
                        );
                    }
                }
            }
        }
        x += DIGIT_ADVANCE;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, load_from_memory_with_format};

    fn decode(bytes: &[u8]) -> RgbaImage {
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(bytes[24], 8);
        assert_eq!(bytes[25], 6);
        assert_eq!(bytes[28], 0);
        load_from_memory_with_format(bytes, ImageFormat::Png)
            .unwrap()
            .into_rgba8()
    }

    #[test]
    fn export_preserves_unscaled_rgba_pixels() {
        let mut canvas = Canvas::new(3, 1).unwrap();
        canvas.pixels[1] = [12, 34, 56, 128];
        canvas.pixels[2] = [220, 100, 11, 255];
        let png = decode(&encode_png(&canvas).unwrap());
        assert_eq!(png.dimensions(), (3, 1));
        assert_eq!(png.as_raw(), canvas.pixels().as_flattened());
    }

    #[test]
    fn preview_crops_and_repeats_pixels_in_both_directions() {
        let mut canvas = Canvas::new(3, 1).unwrap();
        canvas.pixels[0] = [0, 0, 255, 255];
        canvas.pixels[1] = [255, 0, 0, 255];
        canvas.pixels[2] = [0, 255, 0, 255];
        let png = decode(&preview(&canvas, Some([1, 0, 2, 1]), false, true).unwrap());
        let scale = png.width() / 6;
        assert!(scale > 1);
        assert_eq!(png.height(), 3 * scale);
        for y in 0..3 {
            for x in 0..3 {
                let first = x * 2 * scale;
                assert_eq!(png.get_pixel(first, y * scale).0, [255, 0, 0, 255]);
                assert_eq!(
                    png.get_pixel(first + 2 * scale - 1, (y + 1) * scale - 1).0,
                    [0, 255, 0, 255]
                );
            }
        }
    }

    #[test]
    fn preview_blends_straight_alpha_over_the_checkerboard() {
        let mut canvas = Canvas::new(2, 1).unwrap();
        canvas.pixels[1] = [255, 0, 0, 128];
        let png = decode(&preview(&canvas, None, false, false).unwrap());
        let scale = png.width() / 2;
        assert_eq!(png.get_pixel(0, 0).0, [238, 238, 238, 255]);
        assert_eq!(png.get_pixel(scale / 2, 0).0, [202, 202, 202, 255]);
        assert_eq!(png.get_pixel(scale, 0).0, [247, 119, 119, 255]);
    }

    #[test]
    fn grid_preview_labels_crops_with_the_original_coordinates() {
        let canvas = Canvas::new(11, 11).unwrap();
        let at_origin = decode(&preview(&canvas, Some([0, 0, 1, 1]), true, false).unwrap());
        let crop = decode(&preview(&canvas, Some([10, 10, 1, 1]), true, false).unwrap());
        assert_eq!(crop.dimensions(), at_origin.dimensions());
        let x_center = MAX_LABEL_WIDTH + 4 + MAX_PREVIEW_SCALE / 2;
        let y_center = LABEL_HEIGHT + 6 + MAX_PREVIEW_SCALE / 2;
        // The extra digit in 10 reaches farther left and upward than the single digit 0.
        assert_eq!(*crop.get_pixel(x_center - 5, 1), LABEL_COLOR);
        assert_eq!(*at_origin.get_pixel(x_center - 5, 1), RULER_BACKGROUND);
        assert_eq!(
            *crop.get_pixel(MAX_LABEL_WIDTH - 12, y_center - 5),
            LABEL_COLOR
        );
        assert_eq!(
            *at_origin.get_pixel(MAX_LABEL_WIDTH - 12, y_center - 5),
            RULER_BACKGROUND
        );
        assert_eq!(
            crop.get_pixel(x_center, y_center),
            at_origin.get_pixel(x_center, y_center)
        );
    }

    #[test]
    fn grid_preview_labels_four_digit_coordinates_in_a_reference_crop() {
        let canvas = Canvas::from_pixels(1025, 1025, vec![[0; 4]; 1025 * 1025]).unwrap();
        let image = decode(&preview(&canvas, Some([1024, 1024, 1, 1]), true, false).unwrap());
        let x_center = MAX_LABEL_WIDTH + 4 + MAX_PREVIEW_SCALE / 2;
        let y_center = LABEL_HEIGHT + 6 + MAX_PREVIEW_SCALE / 2;
        // The leading '1' starts in the second column of its glyph.
        assert_eq!(
            *image.get_pixel(x_center - label_width(1024) / 2 + GLYPH_SCALE, 1),
            LABEL_COLOR
        );
        assert_eq!(
            *image.get_pixel(GLYPH_SCALE, y_center - LABEL_HEIGHT / 2),
            LABEL_COLOR
        );
    }

    #[test]
    fn preview_bounds_include_rulers_on_the_largest_tile() {
        let canvas = Canvas::new(256, 256).unwrap();
        let png = decode(&preview(&canvas, None, true, true).unwrap());
        assert!((768..=1024).contains(&png.width()));
        assert!((768..=1024).contains(&png.height()));
        assert!(preview(&canvas, Some([255, 255, 2, 1]), false, false).is_err());
    }
}
