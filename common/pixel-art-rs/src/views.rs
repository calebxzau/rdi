use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use image::{Rgba, RgbaImage, imageops::replace};

use crate::png::{
    LABEL_HEIGHT, MAX_PREVIEW_SIDE, draw_number, encode_rgba, label_width, render_preview,
};
use crate::{BlendMode, Canvas, Rect, Rgba8, blend_pixel};

const MAX_REGION_SIDE: u32 = 512;
const MAX_COMPARE_WIDTH: u32 = 1152;
const PANEL_GAP: u32 = 8;
const PANEL_BACKGROUND: Rgba<u8> = Rgba([35, 40, 46, 255]);
const ADDED: Rgba8 = [46, 190, 114, 255];
const REMOVED: Rgba8 = [223, 73, 91, 255];
const CHANGED: Rgba8 = [244, 177, 52, 255];

/// Render a read-only inspection view at an integer pixel scale where applicable.
/// Comparison uses `other` as the before image and `canvas` as the after image.
pub fn view(
    mode: &str,
    canvas: &Canvas,
    other: Option<&Canvas>,
    region: Option<Rect>,
    show_grid: bool,
    regions: &BTreeMap<String, Rect>,
) -> Result<Vec<u8>> {
    let bounds @ [_, _, width, height] = canvas.region(region)?;
    ensure!(
        width.max(height) <= MAX_REGION_SIDE,
        "Choose a region at most {MAX_REGION_SIDE}x{MAX_REGION_SIDE} pixels for {mode}."
    );
    ensure!(
        !show_grid || matches!(mode, "grayscale" | "silhouette" | "compare" | "diff"),
        "show_grid is unavailable for {mode}."
    );
    ensure!(
        other.is_none() || matches!(mode, "compare" | "diff"),
        "other requires compare or diff."
    );

    let image = match mode {
        "grayscale" => render_pixels(bounds, show_grid, |x, y| grayscale(pixel(canvas, x, y)))?,
        "silhouette" => render_pixels(bounds, show_grid, |x, y| [0, 0, 0, pixel(canvas, x, y)[3]])?,
        "compare" | "diff" => {
            let before = other.context("Supply other as the before image.")?;
            if region.is_none() {
                ensure!(
                    (before.width(), before.height()) == (canvas.width(), canvas.height()),
                    "Images have different dimensions. Choose a region that fits both images."
                );
            }
            before
                .region(Some(bounds))
                .context("Choose a region that fits both images.")?;
            if mode == "compare" {
                compare(before, canvas, bounds, show_grid)?
            } else {
                render_pixels(bounds, show_grid, |x, y| {
                    diff_pixel(pixel(before, x, y), pixel(canvas, x, y))
                })?
            }
        }
        "block_iso" => block_iso(canvas, bounds),
        "item_slot" => item_slot(canvas, bounds),
        "atlas_preview" => atlas_preview(canvas, bounds, regions)?,
        _ => bail!("Unknown pixel inspection mode {mode}"),
    };
    encode_rgba(image.as_raw(), image.width(), image.height())
}

fn pixel(canvas: &Canvas, x: u32, y: u32) -> Rgba8 {
    canvas.pixels()[canvas.index(x, y)]
}

fn render_pixels(
    bounds: Rect,
    show_grid: bool,
    sample: impl Fn(u32, u32) -> Rgba8,
) -> Result<RgbaImage> {
    render_preview(
        bounds,
        show_grid,
        1,
        MAX_PREVIEW_SIDE,
        MAX_PREVIEW_SIDE,
        sample,
    )
}

fn grayscale([r, g, b, alpha]: Rgba8) -> Rgba8 {
    let gray =
        ((2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b) + 5000) / 10000) as u8;
    [gray, gray, gray, alpha]
}

fn compare(before: &Canvas, after: &Canvas, bounds: Rect, show_grid: bool) -> Result<RgbaImage> {
    let panel_width = (MAX_COMPARE_WIDTH - PANEL_GAP) / 2;
    let panel = |canvas| {
        render_preview(
            bounds,
            show_grid,
            1,
            panel_width,
            MAX_PREVIEW_SIDE,
            |x, y| pixel(canvas, x, y),
        )
    };
    let before = panel(before)?;
    let after = panel(after)?;
    let mut image = RgbaImage::from_pixel(
        before.width() + PANEL_GAP + after.width(),
        before.height(),
        PANEL_BACKGROUND,
    );
    replace(&mut image, &before, 0, 0);
    replace(&mut image, &after, i64::from(before.width() + PANEL_GAP), 0);
    Ok(image)
}

fn diff_pixel(before: Rgba8, after: Rgba8) -> Rgba8 {
    match (before[3], after[3]) {
        (0, 0) => [0; 4],
        (0, _) => ADDED,
        (_, 0) => REMOVED,
        (_, _) if before == after => {
            let [gray, _, _, alpha] = grayscale(after);
            [gray, gray, gray, alpha / 3]
        }
        _ => CHANGED,
    }
}

fn sample_scaled(
    canvas: &Canvas,
    [x, y, width, height]: Rect,
    [u, v]: [u32; 2],
    [scale_u, scale_v]: [u32; 2],
) -> Rgba8 {
    pixel(canvas, x + u * width / scale_u, y + v * height / scale_v)
}

fn block_iso(canvas: &Canvas, bounds @ [_, _, width, height]: Rect) -> RgbaImage {
    let half_width = (width.max(height) * 8).clamp(64, MAX_PREVIEW_SIDE / 2);
    let side = 2 * half_width;
    let half_width = half_width as i32;
    let depth = 4 * half_width;

    RgbaImage::from_fn(side, side, |x, y| {
        // Invert the projected faces at pixel centers with integer coordinates.
        // The top spans (edge, 0), (2*edge, edge/2), (edge, edge), (0, edge/2).
        let x2 = 2 * x as i32 + 1;
        let y4 = 4 * y as i32 + 2;
        let u = y4 + x2 - 2 * half_width;
        let v = y4 - x2 + 2 * half_width;
        if (0..depth).contains(&u) && (0..depth).contains(&v) {
            return Rgba(sample_scaled(
                canvas,
                bounds,
                [u as u32, v as u32],
                [depth as u32; 2],
            ));
        }

        let (u, v, light) = if x < side / 2 {
            (x2, y4 - (2 * half_width + x2), 80)
        } else {
            (x2 - 2 * half_width, y4 - (6 * half_width - x2), 60)
        };
        if !(0..depth).contains(&v) {
            return Rgba([0; 4]);
        }
        let mut color = sample_scaled(canvas, bounds, [u as u32, v as u32], [side, depth as u32]);
        for channel in &mut color[..3] {
            *channel = ((u16::from(*channel) * light + 50) / 100) as u8;
        }
        Rgba(color)
    })
}

fn item_slot(canvas: &Canvas, bounds @ [_, _, width, height]: Rect) -> RgbaImage {
    const DISPLAY_SCALE: u32 = 8;
    const ICON_SIDE: u32 = 16 * DISPLAY_SCALE;
    const SLOT_SIDE: u32 = ICON_SIDE + 2 * DISPLAY_SCALE;
    const SHADOW: Rgba8 = [55, 55, 55, 255];
    const HIGHLIGHT: Rgba8 = [255; 4];
    const SLOT: Rgba8 = [139, 139, 139, 255];
    let longest = width.max(height);
    let draw_width = (ICON_SIDE * width / longest).max(1);
    let draw_height = (ICON_SIDE * height / longest).max(1);
    let left = (SLOT_SIDE - draw_width) / 2;
    let top = (SLOT_SIDE - draw_height) / 2;

    RgbaImage::from_fn(SLOT_SIDE, SLOT_SIDE, |x, y| {
        Rgba(if x < DISPLAY_SCALE || y < DISPLAY_SCALE {
            SHADOW
        } else if x >= SLOT_SIDE - DISPLAY_SCALE || y >= SLOT_SIDE - DISPLAY_SCALE {
            HIGHLIGHT
        } else if (left..left + draw_width).contains(&x) && (top..top + draw_height).contains(&y) {
            let sample = sample_scaled(
                canvas,
                bounds,
                [x - left, y - top],
                [draw_width, draw_height],
            );
            blend_pixel(SLOT, sample, BlendMode::Normal, 255)
        } else {
            SLOT
        })
    })
}

fn atlas_preview(
    canvas: &Canvas,
    bounds @ [crop_x, crop_y, width, height]: Rect,
    regions: &BTreeMap<String, Rect>,
) -> Result<RgbaImage> {
    const OUTLINES: [Rgba<u8>; 6] = [
        Rgba([31, 255, 242, 255]),
        Rgba([255, 169, 41, 255]),
        Rgba([255, 83, 171, 255]),
        Rgba([140, 255, 72, 255]),
        Rgba([174, 143, 255, 255]),
        Rgba([255, 237, 86, 255]),
    ];
    ensure!(regions.len() <= 256, "Expected at most 256 atlas regions.");
    let mut image = render_pixels(bounds, false, |x, y| pixel(canvas, x, y))?;
    let scale = image.width() / width;

    for (index, (name, &rect)) in regions.iter().enumerate() {
        let [x, y, w, h] = canvas
            .region(Some(rect))
            .with_context(|| format!("Invalid atlas region {name:?}"))?;
        let left = x.max(crop_x);
        let top = y.max(crop_y);
        let right = (x + w).min(crop_x + width);
        let bottom = (y + h).min(crop_y + height);
        if left >= right || top >= bottom {
            continue;
        }
        let left = (left - crop_x) * scale;
        let top = (top - crop_y) * scale;
        let right = (right - crop_x) * scale;
        let bottom = (bottom - crop_y) * scale;
        let outline = OUTLINES[index % OUTLINES.len()];
        for x in left..right {
            image.put_pixel(x, top, outline);
            image.put_pixel(x, bottom - 1, outline);
        }
        for y in top..bottom {
            image.put_pixel(left, y, outline);
            image.put_pixel(right - 1, y, outline);
        }

        let number = index as u32 + 1;
        let label_width = label_width(number) + 4;
        let label_height = LABEL_HEIGHT + 4;
        if right - left > label_width + 1 && bottom - top > label_height + 1 {
            for y in top + 1..top + 1 + label_height {
                for x in left + 1..left + 1 + label_width {
                    image.put_pixel(x, y, PANEL_BACKGROUND);
                }
            }
            draw_number(&mut image, number, left + 3, top + 3);
        }
    }
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> RgbaImage {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8()
    }

    #[test]
    fn tone_views_keep_alpha_and_crop() {
        let canvas = Canvas::from_pixels(
            4,
            1,
            vec![[0, 0, 255, 255], [255, 0, 0, 255], [0, 255, 0, 128], [0; 4]],
        )
        .unwrap();
        let render = |mode| {
            decode(
                &view(
                    mode,
                    &canvas,
                    None,
                    Some([1, 0, 3, 1]),
                    false,
                    &BTreeMap::new(),
                )
                .unwrap(),
            )
        };
        let gray = render("grayscale");
        let silhouette = render("silhouette");
        for (image, first, second) in [(gray, 54, 210), (silhouette, 0, 119)] {
            assert_eq!(image.dimensions(), (96, 32));
            assert_eq!(image.get_pixel(0, 0).0, [first, first, first, 255]);
            assert_eq!(image.get_pixel(32, 0).0, [second, second, second, 255]);
            assert_eq!(image.get_pixel(64, 0).0, [238, 238, 238, 255]);
        }
    }

    #[test]
    fn compare_places_before_left_and_applies_one_crop_to_both_images() {
        let before_color = [255, 0, 0, 255];
        let after_color = [0, 255, 0, 255];
        let before = Canvas::from_pixels(2, 1, vec![[0; 4], before_color]).unwrap();
        let after = Canvas::from_pixels(3, 1, vec![[0; 4], after_color, [0; 4]]).unwrap();
        let empty = BTreeMap::new();
        let render = |region| view("compare", &after, Some(&before), region, false, &empty);
        assert!(
            render(None)
                .unwrap_err()
                .to_string()
                .contains("both images")
        );
        let image = decode(&render(Some([1, 0, 1, 1])).unwrap());
        assert_eq!(image.dimensions(), (64 + PANEL_GAP, 32));
        assert_eq!(image.get_pixel(0, 0).0, before_color);
        assert_eq!(*image.get_pixel(32, 0), PANEL_BACKGROUND);
        assert_eq!(image.get_pixel(32 + PANEL_GAP, 0).0, after_color);
        assert!(render(Some([2, 0, 1, 1])).is_err());
    }

    #[test]
    fn diff_distinguishes_add_remove_and_change_including_alpha_only_edits() {
        let color = [0, 0, 255, 255];
        let translucent = [0, 0, 255, 128];
        let transparent = [0; 4];
        let before =
            Canvas::from_pixels(5, 1, vec![transparent, color, color, color, transparent]).unwrap();
        let after = Canvas::from_pixels(
            5,
            1,
            vec![color, transparent, translucent, color, transparent],
        )
        .unwrap();
        let png = view("diff", &after, Some(&before), None, false, &BTreeMap::new()).unwrap();
        let image = decode(&png);
        for (column, expected) in [
            ADDED,
            REMOVED,
            CHANGED,
            [165, 165, 165, 255],
            [238, 238, 238, 255],
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(image.get_pixel(column as u32 * 32, 0).0, expected);
        }
    }

    #[test]
    fn compare_fits_two_full_width_canvases_with_rulers() {
        let canvas = Canvas::new(512, 1).unwrap();
        let png = view(
            "compare",
            &canvas,
            Some(&canvas),
            None,
            true,
            &BTreeMap::new(),
        )
        .unwrap();
        let image = decode(&png);
        assert!((1024 + PANEL_GAP..=MAX_COMPARE_WIDTH).contains(&image.width()));
        assert!(image.height() > 1);
    }

    #[test]
    fn block_preview_shades_three_faces_without_replacing_alpha() {
        let canvas = Canvas::from_pixels(1, 1, vec![[255, 255, 255, 128]]).unwrap();
        let png = view("block_iso", &canvas, None, None, false, &BTreeMap::new()).unwrap();
        let image = decode(&png);
        assert_eq!(image.dimensions(), (128, 128));
        assert_eq!(image.get_pixel(64, 16).0, [255, 255, 255, 128]);
        assert_eq!(image.get_pixel(32, 64).0, [204, 204, 204, 128]);
        assert_eq!(image.get_pixel(96, 64).0, [153, 153, 153, 128]);
        assert_eq!(image.get_pixel(0, 0).0, [0; 4]);
    }

    #[test]
    fn inventory_slot_keeps_sprite_aspect_and_blends_over_gray() {
        let canvas = Canvas::from_pixels(2, 1, vec![[255, 0, 0, 128], [0; 4]]).unwrap();
        let png = view("item_slot", &canvas, None, None, false, &BTreeMap::new()).unwrap();
        let image = decode(&png);
        assert_eq!(image.dimensions(), (144, 144));
        assert_eq!(image.get_pixel(0, 72).0, [55, 55, 55, 255]);
        assert_eq!(image.get_pixel(143, 72).0, [255; 4]);
        assert_eq!(image.get_pixel(9, 39).0, [139, 139, 139, 255]);
        assert_eq!(image.get_pixel(9, 40).0, [197, 69, 69, 255]);
        assert_eq!(image.get_pixel(72, 72).0, [139, 139, 139, 255]);
    }

    #[test]
    fn atlas_labels_keep_named_region_indices_through_crops() {
        let canvas = Canvas::new(4, 2).unwrap();
        let regions = BTreeMap::from([
            ("alpha".into(), [0, 0, 1, 2]),
            ("zeta".into(), [2, 1, 2, 1]),
        ]);
        let png = view(
            "atlas_preview",
            &canvas,
            None,
            Some([1, 0, 3, 2]),
            false,
            &regions,
        )
        .unwrap();
        let image = decode(&png);
        assert_eq!(image.dimensions(), (96, 64));
        assert_eq!(image.get_pixel(0, 0).0, [238, 238, 238, 255]);
        assert_eq!(image.get_pixel(32, 32).0, [255, 169, 41, 255]);
        assert_eq!(*image.get_pixel(33, 33), PANEL_BACKGROUND);
        assert_ne!(*image.get_pixel(35, 35), PANEL_BACKGROUND); // The top-left pixel of '2'.
    }

    #[test]
    fn reference_views_require_a_crop_when_input_exceeds_the_preview_limit() {
        let canvas = Canvas::from_pixels(513, 1, vec![[0; 4]; 513]).unwrap();
        let empty = BTreeMap::new();
        let error = view("grayscale", &canvas, None, None, false, &empty).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Choose a region at most 512x512")
        );
        assert!(
            view(
                "grayscale",
                &canvas,
                None,
                Some([512, 0, 1, 1]),
                true,
                &empty
            )
            .is_ok()
        );
    }
}
