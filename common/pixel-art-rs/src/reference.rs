use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek, SeekFrom};

use anyhow::{Context, Result, ensure};
use image::{ImageFormat, ImageReader, Limits};
use serde_json::{Value, json};
use zip::ZipArchive;

use crate::{Canvas, Rect, Rgba8, color_text};

pub const MAX_REFERENCE_BYTES: usize = 16 << 20;
const MAX_REFERENCE_SIDE: u32 = 4096;
const MAX_REFERENCE_PIXELS: u64 = 16_777_216;
const MAX_ARCHIVE_BYTES: u64 = 256 << 20;
const MAX_ARCHIVE_ENTRIES: u64 = 150_000;
const MAX_DIRECTORY_BYTES: u64 = 32 << 20;
const MAX_EXACT_HISTOGRAM: usize = 1 << 18;

pub fn decode_reference(bytes: &[u8]) -> Result<Canvas> {
    ensure!(
        bytes.len() <= MAX_REFERENCE_BYTES,
        "Reference images must fit within 16 MiB"
    );
    let format =
        image::guess_format(bytes).context("Expected PNG, JPEG or WebP reference bytes")?;
    ensure!(
        matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
        ),
        "Expected a PNG, JPEG or WebP reference"
    );
    let size =
        imagesize::blob_size(bytes).context("Could not read the reference image dimensions")?;
    ensure!(
        (1..=MAX_REFERENCE_SIDE as usize).contains(&size.width)
            && (1..=MAX_REFERENCE_SIDE as usize).contains(&size.height)
            && size.width as u64 * size.height as u64 <= MAX_REFERENCE_PIXELS,
        "Reference dimensions must fit within 4096x4096 and 16777216 pixels"
    );
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_REFERENCE_SIDE);
    limits.max_image_height = Some(MAX_REFERENCE_SIDE);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let image = reader
        .decode()
        .context("Could not decode the reference image")?
        .into_rgba8();
    let (width, height) = image.dimensions();
    let pixels = image
        .pixels()
        .map(|pixel| if pixel.0[3] == 0 { [0; 4] } else { pixel.0 })
        .collect();
    Canvas::from_pixels(width, height, pixels)
}

pub fn archive_image<R: Read + Seek>(mut reader: R, entry: &str) -> Result<Canvas> {
    ensure!(
        entry.len() <= 512
            && !entry.contains(['\\', ':'])
            && !entry.chars().any(char::is_control)
            && entry
                .split('/')
                .all(|segment| !matches!(segment, "" | "." | "..")),
        "Expected a relative archive entry path with '/' separators"
    );
    let (start, count) = archive_directory(&mut reader)?;
    let mut archive = ZipArchive::new(reader).context("Could not open the image archive")?;
    ensure!(
        archive.central_directory_start() == start && archive.len() as u64 == count,
        "Archive has duplicate entries or an inconsistent directory"
    );
    let file = archive
        .by_name(entry)
        .context("Could not open the exact image entry")?;
    ensure!(
        file.is_file() && file.name_raw() == entry.as_bytes(),
        "Archive entry must be a regular file with the exact path"
    );
    let size = file.size();
    ensure!(
        size <= MAX_REFERENCE_BYTES as u64,
        "Archive image entry exceeds 16 MiB"
    );
    ensure!(
        file.data_start() <= start && file.compressed_size() <= start - file.data_start(),
        "Archive entry extends outside the file data"
    );
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(size + 1)
        .read_to_end(&mut bytes)
        .context("Could not read the archive image entry")?;
    ensure!(
        bytes.len() as u64 == size,
        "Archive image entry size does not match the directory"
    );
    decode_reference(&bytes)
}

// Bound the directory before ZipArchive reserves space using its reported count.
pub(crate) fn archive_directory(reader: &mut (impl Read + Seek)) -> Result<(u64, u64)> {
    const END_SIZE: usize = 22;
    let len = reader.seek(SeekFrom::End(0))?;
    ensure!(
        len <= MAX_ARCHIVE_BYTES,
        "Image archives must fit within 256 MiB"
    );
    let tail_len = len.min(u64::from(u16::MAX) + END_SIZE as u64) as usize;
    let tail_start = len - tail_len as u64;
    reader.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0; tail_len];
    reader.read_exact(&mut tail)?;
    let end = tail
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")
        .context("Archive directory footer is missing")?;
    let footer = tail
        .get(end..end + END_SIZE)
        .context("Archive directory footer is truncated")?;
    let end = tail_start + end as u64;
    let small = |offset| u16::from_le_bytes([footer[offset], footer[offset + 1]]);
    let medium = |offset| u32::from_le_bytes(footer[offset..offset + 4].try_into().unwrap());
    ensure!(
        end + END_SIZE as u64 + u64::from(small(20)) == len,
        "Invalid archive comment length"
    );
    ensure!(
        small(4) == 0 && small(6) == 0 && small(8) == small(10),
        "Expected a single-disk archive"
    );

    let (start, size, count, footer_at) =
        if small(10) == u16::MAX || medium(12) == u32::MAX || medium(16) == u32::MAX {
            let locator_at = end
                .checked_sub(20)
                .context("ZIP64 directory locator is missing")?;
            reader.seek(SeekFrom::Start(locator_at))?;
            let mut locator = [0; 20];
            reader.read_exact(&mut locator)?;
            ensure!(
                &locator[..4] == b"PK\x06\x07"
                    && locator[4..8] == [0; 4]
                    && locator[16..20] == [1, 0, 0, 0],
                "Invalid ZIP64 directory locator"
            );
            let footer_at = u64::from_le_bytes(locator[8..16].try_into().unwrap());
            ensure!(
                footer_at <= locator_at && locator_at - footer_at >= 56,
                "Invalid ZIP64 directory footer offset"
            );
            reader.seek(SeekFrom::Start(footer_at))?;
            let mut footer64 = [0; 56];
            reader.read_exact(&mut footer64)?;
            let large =
                |offset| u64::from_le_bytes(footer64[offset..offset + 8].try_into().unwrap());
            ensure!(
                &footer64[..4] == b"PK\x06\x06"
                    && footer64[16..24] == [0; 8]
                    && large(24) == large(32)
                    && large(4) == locator_at - footer_at - 12,
                "Invalid ZIP64 directory footer"
            );
            (large(48), large(40), large(32), footer_at)
        } else {
            (
                u64::from(medium(16)),
                u64::from(medium(12)),
                u64::from(small(10)),
                end,
            )
        };
    ensure!(
        count <= MAX_ARCHIVE_ENTRIES,
        "Image archive contains too many entries"
    );
    ensure!(
        size <= MAX_DIRECTORY_BYTES
            && size >= 46 * count
            && start <= footer_at
            && size == footer_at - start,
        "Archive directory exceeds its size budget or has inconsistent bounds"
    );
    Ok((start, count))
}

type ColorCount = (Rgba8, u32);

pub fn extract_palette(canvas: &Canvas, region: Option<Rect>, limit: usize) -> Result<Value> {
    Ok(collect_colors(canvas, region, limit)?.palette)
}

pub fn reference_meta(canvas: &Canvas, region: Option<Rect>, limit: usize) -> Result<Value> {
    let colors = collect_colors(canvas, region, limit)?;
    let [x, y, width, height] = colors.region;
    let mut result = colors.palette;
    result["x"] = json!(x);
    result["y"] = json!(y);
    result["width"] = json!(width);
    result["height"] = json!(height);
    result["bbox"] = json!(colors.bbox);
    result["nontransparent_pixels"] = json!(colors.nontransparent_pixels);
    result["nontransparent_ratio"] =
        json!(colors.nontransparent_pixels as f64 / f64::from(width * height));
    Ok(result)
}

struct ColorSummary {
    region: Rect,
    bbox: Option<Rect>,
    nontransparent_pixels: usize,
    palette: Value,
}

fn collect_colors(canvas: &Canvas, region: Option<Rect>, limit: usize) -> Result<ColorSummary> {
    ensure!((1..=64).contains(&limit), "Palette size must be 1..=64");
    let region @ [x, y, width, height] = canvas.region(region)?;
    let (mut left, mut top) = (x + width, y + height);
    let (mut right, mut bottom) = (x, y);
    let mut pixels = Vec::new();
    for row in y..y + height {
        let start = (row * canvas.width() + x) as usize;
        for (offset, &pixel) in canvas.pixels()[start..start + width as usize]
            .iter()
            .enumerate()
        {
            if pixel[3] == 0 {
                continue;
            }
            pixels.push(pixel);
            let column = x + offset as u32;
            left = left.min(column);
            top = top.min(row);
            right = right.max(column + 1);
            bottom = bottom.max(row + 1);
        }
    }
    let nontransparent_pixels = pixels.len();
    let bbox = (nontransparent_pixels > 0).then(|| [left, top, right - left, bottom - top]);
    pixels.sort_unstable();
    let runs = || pixels.chunk_by(|a, b| a == b);
    let unique_colors = runs().count();
    let histogram = if unique_colors <= MAX_EXACT_HISTOGRAM {
        runs()
            .map(|colors| (colors[0], colors.len() as u32))
            .collect()
    } else {
        // Keep the full count and weighted centroid of each bin for large photos.
        let mut bins = vec![ColorBin::default(); MAX_EXACT_HISTOGRAM];
        for colors in runs() {
            let color @ [r, g, b, a] = colors[0];
            let bin = (usize::from(r >> 3) << 13)
                | (usize::from(g >> 3) << 8)
                | (usize::from(b >> 3) << 3)
                | usize::from(a >> 5);
            bins[bin].add(color, colors.len() as u32);
        }
        bins.into_iter()
            .filter(|bin| bin.count > 0)
            .map(|bin| (bin.average(), bin.count))
            .collect()
    };
    drop(pixels);
    let quantized = unique_colors > limit;
    let mut colors = if quantized {
        median_cut(histogram, limit)
    } else {
        histogram
    };
    colors.sort_unstable_by(|(a, count_a), (b, count_b)| count_b.cmp(count_a).then(a.cmp(b)));
    let mut palette = BTreeMap::new();
    let mut top_colors = Vec::with_capacity(colors.len());
    for (index, (color, count)) in colors.into_iter().enumerate() {
        let color = color_text(color);
        palette.insert(format!("c{}", index + 1), color.clone());
        top_colors.push(json!({ "color": color, "count": count }));
    }
    Ok(ColorSummary {
        region,
        bbox,
        nontransparent_pixels,
        palette: json!({ "palette": palette, "top_colors": top_colors, "unique_colors": unique_colors, "quantized": quantized }),
    })
}

#[derive(Clone, Copy, Default)]
struct ColorBin {
    sums: [u64; 4],
    count: u32,
}

impl ColorBin {
    fn add(&mut self, color: Rgba8, count: u32) {
        self.count += count;
        for (sum, component) in self.sums.iter_mut().zip(color) {
            *sum += u64::from(component) * u64::from(count);
        }
    }

    fn average(self) -> Rgba8 {
        let count = u64::from(self.count);
        self.sums.map(|sum| ((sum + count / 2) / count) as u8)
    }
}

struct ColorBox<'a> {
    colors: &'a mut [ColorCount],
    count: u32,
    axis: usize,
    span: u8,
}

impl<'a> ColorBox<'a> {
    fn new(colors: &'a mut [ColorCount]) -> Self {
        let mut min = [u8::MAX; 4];
        let mut max = [u8::MIN; 4];
        let mut count = 0;
        for &(color, weight) in colors.iter() {
            count += weight;
            for axis in 0..4 {
                min[axis] = min[axis].min(color[axis]);
                max[axis] = max[axis].max(color[axis]);
            }
        }
        let spans = std::array::from_fn::<_, 4, _>(|axis| max[axis] - min[axis]);
        let (axis, span) = spans
            .into_iter()
            .enumerate()
            .max_by_key(|&(_, span)| span)
            .unwrap();
        Self {
            colors,
            count,
            axis,
            span,
        }
    }

    fn split(self) -> [Self; 2] {
        self.colors
            .sort_unstable_by_key(|&(color, _)| (color[self.axis], color));
        let mut subtotal = 0;
        let index = self
            .colors
            .iter()
            .position(|&(_, count)| {
                subtotal += count;
                subtotal >= self.count.div_ceil(2)
            })
            .unwrap();
        let mid = (index + 1).min(self.colors.len() - 1);
        let (left, right) = self.colors.split_at_mut(mid);
        [Self::new(left), Self::new(right)]
    }
}

fn median_cut(mut histogram: Vec<ColorCount>, limit: usize) -> Vec<ColorCount> {
    let mut boxes = vec![ColorBox::new(&mut histogram)];
    while boxes.len() < limit {
        let Some((index, _)) = boxes
            .iter()
            .enumerate()
            .filter(|(_, area)| area.colors.len() > 1)
            .max_by_key(|(_, area)| (area.span, area.count))
        else {
            break;
        };
        let largest = boxes.swap_remove(index);
        boxes.extend(largest.split());
    }
    let mut counts = BTreeMap::new();
    for area in boxes {
        let mut bucket = ColorBin::default();
        for &(color, count) in area.colors.iter() {
            bucket.add(color, count);
        }
        *counts.entry(bucket.average()).or_default() += bucket.count;
    }
    counts.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use image::{ExtendedColorType, ImageEncoder};
    use zip::CompressionMethod;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn png() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                &[3, 5, 7, 0, 25, 50, 75, 96],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        bytes
    }

    #[test]
    fn decodes_supported_formats_and_preserves_straight_alpha() {
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .write_image(
                &[0, 0, 0, 0, 25, 50, 75, 96],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        for bytes in [png(), webp] {
            let canvas = decode_reference(&bytes).unwrap();
            assert_eq!((canvas.width(), canvas.height()), (2, 1));
            assert_eq!(canvas.pixels(), &[[0; 4], [25, 50, 75, 96]]);
        }

        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[80, 80, 80], 1, 1, ExtendedColorType::Rgb8)
            .unwrap();
        assert_eq!(
            decode_reference(&jpeg).unwrap().pixels(),
            &[[80, 80, 80, 255]]
        );
    }

    #[test]
    fn checks_input_size_and_header_dimensions_before_decoding() {
        assert!(decode_reference(&[]).is_err());
        let mut wide = png();
        wide[16..20].copy_from_slice(&4097u32.to_be_bytes());
        assert!(
            decode_reference(&wide)
                .unwrap_err()
                .to_string()
                .contains("4096x4096")
        );
        assert!(
            decode_reference(&vec![0; MAX_REFERENCE_BYTES + 1])
                .unwrap_err()
                .to_string()
                .contains("16 MiB")
        );
    }

    #[test]
    fn reads_only_the_exact_archive_entry_and_checks_its_integrity() {
        let path = "assets/example/textures/item/example.png";
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file(path, options).unwrap();
        writer.write_all(&png()).unwrap();
        writer.add_symlink("link.png", path, options).unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let archive = || Cursor::new(bytes.as_slice());
        assert_eq!(
            archive_image(archive(), path).unwrap().pixels()[1],
            [25, 50, 75, 96]
        );
        assert!(archive_image(archive(), &path.to_uppercase()).is_err());
        assert!(archive_image(archive(), "link.png").is_err());
        for bad in [
            "",
            "/item.png",
            "a/../item.png",
            "a//item.png",
            "./item.png",
            "C:item.png",
            "a\\item.png",
            "a/it\nem.png",
        ] {
            assert!(
                archive_image(archive(), bad)
                    .unwrap_err()
                    .to_string()
                    .contains("relative archive entry")
            );
        }
        let mut truncated = bytes;
        truncated.truncate(truncated.len() - 3);
        assert!(archive_image(Cursor::new(truncated), path).is_err());
    }

    #[test]
    fn extracts_exact_colors_and_absolute_bounds_from_a_crop() {
        let canvas = Canvas::from_pixels(
            4,
            1,
            vec![
                [255, 0, 0, 255],
                [3, 7, 11, 0],
                [25, 50, 75, 96],
                [25, 50, 75, 96],
            ],
        )
        .unwrap();
        let region = Some([1, 0, 3, 1]);
        let result = reference_meta(&canvas, region, 2).unwrap();
        assert_eq!(result["bbox"], json!([2, 0, 2, 1]));
        assert_eq!(result["nontransparent_pixels"], 2);
        assert_eq!(result["unique_colors"], 1);
        assert_eq!(
            result["top_colors"],
            json!([{ "color": "#19324B/60", "count": 2 }])
        );
        assert_eq!(result["palette"], json!({ "c1": "#19324B/60" }));
        assert_eq!(result["quantized"], false);
        assert_eq!(
            extract_palette(&canvas, Some([1, 0, 1, 1]), 2).unwrap()["palette"],
            json!({})
        );
        assert!(extract_palette(&canvas, None, 0).is_err());
        assert!(extract_palette(&canvas, None, 65).is_err());
        assert!(extract_palette(&canvas, Some([2, 0, 3, 1]), 2).is_err());
    }

    #[test]
    fn quantization_is_weighted_and_independent_of_pixel_order() {
        let mut pixels = vec![
            [0, 0, 0, 255],
            [2, 0, 0, 255],
            [250, 0, 0, 255],
            [254, 0, 0, 255],
        ];
        let mut build = || {
            let canvas = Canvas::from_pixels(4, 1, pixels.clone()).unwrap();
            pixels.reverse();
            extract_palette(&canvas, None, 2).unwrap()
        };
        let palette = build();
        assert_eq!(palette, build());
        assert_eq!(palette["unique_colors"], 4);
        assert_eq!(palette["quantized"], true);
        assert_eq!(
            palette["top_colors"],
            json!([
                { "color": "#010000", "count": 2 },
                { "color": "#FC0000", "count": 2 }
            ])
        );

        let canvas = Canvas::from_pixels(
            4,
            1,
            vec![
                [10, 0, 0, 255],
                [10, 0, 0, 255],
                [10, 0, 0, 255],
                [30, 0, 0, 255],
            ],
        )
        .unwrap();
        assert_eq!(
            extract_palette(&canvas, None, 1).unwrap()["palette"],
            json!({ "c1": "#0F0000" })
        );
    }
}
