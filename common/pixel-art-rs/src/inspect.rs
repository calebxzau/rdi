use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{Canvas, Rect, Rgba8, color_text};

const TOP_COLORS: usize = 16;
const MAX_GRID_PIXELS: u32 = 1024;
const MAX_GRID_COLORS: usize = 32;
const GRID_KEYS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_";
const MAX_SAMPLE_POINTS: usize = 64;

/// Summarizes the selected region, including the absolute bounds of its visible pixels.
pub fn meta(canvas: &Canvas, region: Option<Rect>) -> Result<Value> {
    let region @ [x, y, width, height] = canvas.region(region)?;
    let mut counts = HashMap::<Rgba8, usize>::new();
    let mut nontransparent_pixels = 0;
    let (mut left, mut top) = (x + width, y + height);
    let (mut right, mut bottom) = (x, y);

    for (row, pixels) in region_rows(canvas, region).enumerate() {
        for (column, &pixel) in pixels.iter().enumerate() {
            if pixel[3] == 0 {
                continue;
            }
            *counts.entry(pixel).or_default() += 1;
            nontransparent_pixels += 1;
            let px = x + column as u32;
            let py = y + row as u32;
            left = left.min(px);
            top = top.min(py);
            right = right.max(px + 1);
            bottom = bottom.max(py + 1);
        }
    }

    let bbox = (nontransparent_pixels > 0).then(|| [left, top, right - left, bottom - top]);
    let mut colors: Vec<_> = counts.into_iter().collect();
    colors.sort_unstable_by(|(color_a, count_a), (color_b, count_b)| {
        count_b.cmp(count_a).then(color_a.cmp(color_b))
    });
    let top_colors: Vec<_> = colors
        .iter()
        .take(TOP_COLORS)
        .map(|&(color, count)| json!({ "color": color_text(color), "count": count }))
        .collect();
    Ok(json!({
        "x": x,
        "y": y,
        "width": width,
        "height": height,
        "bbox": bbox,
        "nontransparent_pixels": nontransparent_pixels,
        "unique_colors": colors.len(),
        "top_colors": top_colors,
    }))
}

/// Returns editable character rows, preserving single-character aliases where possible.
pub fn grid(canvas: &Canvas, region: Option<Rect>) -> Result<Value> {
    let region @ [x, y, width, height] = canvas.region(region)?;
    ensure!(
        width * height <= MAX_GRID_PIXELS,
        "Grid supports up to {MAX_GRID_PIXELS} pixels. Choose a smaller region or visual mode."
    );

    let mut aliases = HashMap::new();
    let mut reserved_keys = BTreeSet::new();
    for (name, &color) in canvas.palette() {
        if let [byte] = name.as_bytes() {
            let key = char::from(*byte);
            reserved_keys.insert(key);
            aliases.entry(color).or_insert(key);
        }
    }
    let mut available_keys = GRID_KEYS
        .iter()
        .copied()
        .map(char::from)
        .filter(|key| !reserved_keys.contains(key));
    let mut keys = HashMap::new();
    let mut palette = BTreeMap::new();
    let mut rows = Vec::with_capacity(height as usize);
    for pixels in region_rows(canvas, region) {
        let mut row = String::with_capacity(width as usize);
        for &pixel in pixels {
            if pixel[3] == 0 {
                row.push('.');
                continue;
            }
            let key = if let Some(&key) = keys.get(&pixel) {
                key
            } else {
                ensure!(
                    keys.len() < MAX_GRID_COLORS,
                    "Grid supports up to {MAX_GRID_COLORS} nontransparent colors. Choose a smaller region or visual mode."
                );
                let key = aliases
                    .get(&pixel)
                    .copied()
                    .or_else(|| available_keys.next())
                    .context("No unused grid keys remain for a color without a single-character palette alias. Choose a smaller region or visual mode.")?;
                keys.insert(pixel, key);
                palette.insert(key, color_text(pixel));
                key
            };
            row.push(key);
        }
        rows.push(row);
    }
    Ok(json!({ "x": x, "y": y, "palette": palette, "rows": rows }))
}

/// Reads exact colors at the supplied coordinates in input order.
pub fn sample(canvas: &Canvas, points: &[[u32; 2]]) -> Result<Value> {
    ensure!(
        (1..=MAX_SAMPLE_POINTS).contains(&points.len()),
        "Sample requires 1 to {MAX_SAMPLE_POINTS} points."
    );
    let mut samples = Vec::with_capacity(points.len());
    for (index, &[x, y]) in points.iter().enumerate() {
        ensure!(
            x < canvas.width() && y < canvas.height(),
            "points[{index}] [{x},{y}] is outside the {}x{} canvas.",
            canvas.width(),
            canvas.height()
        );
        let offset = (y * canvas.width() + x) as usize;
        samples.push(json!({ "x": x, "y": y, "color": color_text(canvas.pixels()[offset]) }));
    }
    Ok(json!({ "points": samples }))
}

fn region_rows(canvas: &Canvas, [x, y, width, height]: Rect) -> impl Iterator<Item = &[Rgba8]> {
    (y..y + height).map(move |row| {
        let start = (row * canvas.width() + x) as usize;
        &canvas.pixels()[start..start + width as usize]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_reports_absolute_bounds_and_ranks_nontransparent_colors() {
        let mut canvas = Canvas::new(4, 3).unwrap();
        canvas.pixels[0] = [255, 0, 0, 255];
        canvas.pixels[6] = [0, 0, 255, 255];
        canvas.pixels[10] = [0, 0, 255, 255];
        canvas.pixels[11] = [255, 0, 0, 128];

        assert_eq!(
            meta(&canvas, Some([1, 1, 3, 2])).unwrap(),
            json!({
                "x": 1, "y": 1, "width": 3, "height": 2,
                "bbox": [2, 1, 2, 2],
                "nontransparent_pixels": 3,
                "unique_colors": 2,
                "top_colors": [
                    { "color": "#0000FF", "count": 2 },
                    { "color": "#FF0000/80", "count": 1 },
                ]
            })
        );
        assert_eq!(
            meta(&canvas, Some([0, 1, 2, 2])).unwrap(),
            json!({
                "x": 0, "y": 1, "width": 2, "height": 2,
                "bbox": null,
                "nontransparent_pixels": 0,
                "unique_colors": 0,
                "top_colors": [],
            })
        );
        assert!(meta(&canvas, Some([1, 1, u32::MAX, 1])).is_err());
    }

    #[test]
    fn meta_caps_the_color_list_with_deterministic_ties() {
        let mut canvas = Canvas::new(17, 1).unwrap();
        for (i, pixel) in canvas.pixels.iter_mut().rev().enumerate() {
            *pixel = [i as u8, 0, 0, 255];
        }
        let meta = meta(&canvas, None).unwrap();
        assert_eq!(meta["unique_colors"], 17);
        let colors = meta["top_colors"].as_array().unwrap();
        assert_eq!(colors.len(), TOP_COLORS);
        assert_eq!(colors[0], json!({ "color": "#000000", "count": 1 }));
        assert_eq!(colors[15], json!({ "color": "#0F0000", "count": 1 }));
    }

    #[test]
    fn grid_uses_one_key_per_color_and_reserves_dot_for_transparency() {
        let mut canvas = Canvas::new(4, 2).unwrap();
        canvas.pixels[1] = [255, 0, 0, 128];
        canvas.pixels[3] = [0, 0, 0, 255];
        canvas.pixels[5] = [0, 0, 0, 255];
        canvas.pixels[7] = [255, 0, 0, 128];

        assert_eq!(
            grid(&canvas, Some([1, 0, 3, 2])).unwrap(),
            json!({
                "x": 1, "y": 0,
                "palette": { "A": "#FF0000/80", "B": "#000000" },
                "rows": ["A.B", "B.A"],
            })
        );
    }

    #[test]
    fn grid_enforces_area_and_color_limits() {
        let mut canvas = Canvas::new(256, 256).unwrap();
        assert!(grid(&canvas, Some([0, 0, 32, 32])).is_ok());
        assert!(grid(&canvas, Some([0, 0, 4, 256])).is_ok());
        assert!(grid(&canvas, Some([0, 0, 256, 4])).is_ok());
        assert!(
            grid(&canvas, None)
                .unwrap_err()
                .to_string()
                .contains("1024 pixels")
        );
        for (i, pixel) in canvas.pixels[..33].iter_mut().enumerate() {
            *pixel = [i as u8, 0, 0, 255];
        }
        assert!(grid(&canvas, Some([0, 0, 32, 1])).is_ok());
        assert!(
            grid(&canvas, Some([0, 0, 33, 1]))
                .unwrap_err()
                .to_string()
                .contains("32 nontransparent colors")
        );
    }

    #[test]
    fn grid_preserves_existing_aliases_and_reserves_unused_ones_in_a_crop() {
        let mut canvas = Canvas::new(4, 1).unwrap();
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        let blue = [0, 0, 255, 255];
        canvas.pixels.copy_from_slice(&[red, green, blue, red]);
        canvas.palette.insert("A".into(), [255, 0, 255, 255]);
        canvas.palette.insert("z".into(), red);
        canvas.palette.insert("1".into(), green);
        assert_eq!(
            grid(&canvas, None).unwrap(),
            json!({
                "x": 0, "y": 0,
                "palette": { "z": "#FF0000", "1": "#00FF00", "B": "#0000FF" },
                "rows": ["z1Bz"],
            })
        );
        assert_eq!(
            grid(&canvas, Some([1, 0, 3, 1])).unwrap(),
            json!({
                "x": 1, "y": 0,
                "palette": { "z": "#FF0000", "1": "#00FF00", "B": "#0000FF" },
                "rows": ["1Bz"],
            })
        );
    }

    #[test]
    fn grid_reports_key_exhaustion_instead_of_overwriting_an_alias() {
        let mut canvas = Canvas::new(1, 1).unwrap();
        canvas.pixels[0] = [255, 0, 0, 255];
        for &key in GRID_KEYS {
            canvas.palette.insert(char::from(key).to_string(), [0; 4]);
        }
        assert!(
            grid(&canvas, None)
                .unwrap_err()
                .to_string()
                .contains("No unused grid keys")
        );
    }

    #[test]
    fn sample_preserves_order_duplicates_and_alpha() {
        let mut canvas = Canvas::new(2, 1).unwrap();
        canvas.pixels[1] = [12, 34, 56, 128];
        assert_eq!(
            sample(&canvas, &[[1, 0], [0, 0], [1, 0]]).unwrap(),
            json!({
                "points": [
                    { "x": 1, "y": 0, "color": "#0C2238/80" },
                    { "x": 0, "y": 0, "color": "transparent" },
                    { "x": 1, "y": 0, "color": "#0C2238/80" },
                ]
            })
        );
        assert!(sample(&canvas, &[]).is_err());
        assert!(sample(&canvas, &[[0, 0]; 64]).is_ok());
        assert!(sample(&canvas, &[[0, 0]; 65]).is_err());
        assert!(
            sample(&canvas, &[[0, 0], [2, 0]])
                .unwrap_err()
                .to_string()
                .contains("points[1]")
        );
    }
}
