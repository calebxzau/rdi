use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::canvas::TRANSPARENT;
use crate::{BlendMode, Canvas, Rect, Rgba8, Sources, blend_pixel};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Ellipse {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        #[serde(default, deserialize_with = "present")]
        fill: Option<String>,
        #[serde(default, deserialize_with = "present")]
        stroke: Option<String>,
    },
    Outline {
        color: String,
        #[serde(default)]
        mode: Neighbors,
        #[serde(default)]
        inside: bool,
    },
    WrapShift {
        dx: i32,
        dy: i32,
    },
    MoveRegion {
        region: Rect,
        dst_x: u32,
        dst_y: u32,
    },
    Rotate {
        #[serde(default, deserialize_with = "present")]
        region: Option<Rect>,
        degrees: u32,
    },
    Blit {
        #[serde(default, deserialize_with = "present")]
        src_source: Option<String>,
        #[serde(default, deserialize_with = "present")]
        src_region: Option<Rect>,
        dst_x: u32,
        dst_y: u32,
        #[serde(default)]
        blend: bool,
    },
    ReplaceColor {
        from: String,
        to: String,
        #[serde(default, deserialize_with = "present")]
        region: Option<Rect>,
        #[serde(default, rename = "all_layers")]
        _all_layers: bool,
    },
}

#[derive(Clone, Copy, Default, Deserialize)]
enum Neighbors {
    #[default]
    #[serde(rename = "4way")]
    Cardinal,
    #[serde(rename = "8way")]
    All,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

pub(crate) fn draw(canvas: &mut Canvas, op: &Value, sources: &Sources) -> Result<()> {
    match Operation::deserialize(op)? {
        Operation::Ellipse {
            x,
            y,
            w,
            h,
            fill,
            stroke,
        } => {
            let region = canvas.region(Some([x, y, w, h]))?;
            ensure!(
                fill.is_some() || stroke.is_some(),
                "Expected fill, stroke or both"
            );
            let fill = fill.map(|color| canvas.resolve_color(&color)).transpose()?;
            let stroke = stroke
                .map(|color| canvas.resolve_color(&color))
                .transpose()?;
            ellipse(canvas, region, fill, stroke);
        }
        Operation::Outline {
            color,
            mode,
            inside,
        } => {
            let color = canvas.resolve_color(&color)?;
            outline(canvas, color, mode, inside);
        }
        Operation::WrapShift { dx, dy } => wrap_shift(canvas, dx, dy),
        Operation::MoveRegion {
            region,
            dst_x,
            dst_y,
        } => {
            let [_, _, w, h] = canvas.region(Some(region))?;
            canvas.region(Some([dst_x, dst_y, w, h]))?;
            let source = copy_region(canvas, region);
            clear_region(canvas, region);
            write_region(canvas, [dst_x, dst_y, w, h], &source, false);
        }
        Operation::Rotate { region, degrees } => rotate(canvas, region, degrees)?,
        Operation::Blit {
            src_source,
            src_region,
            dst_x,
            dst_y,
            blend,
        } => {
            let source = match src_source {
                Some(key) => sources
                    .get(&key)
                    .ok_or_else(|| anyhow!("Unknown source {key:?}"))?,
                None => &*canvas,
            };
            let region @ [_, _, w, h] = source.region(src_region)?;
            let destination = canvas.region(Some([dst_x, dst_y, w, h]))?;
            let pixels = copy_region(source, region);
            write_region(canvas, destination, &pixels, blend);
        }
        Operation::ReplaceColor {
            from, to, region, ..
        } => {
            let [x, y, w, h] = canvas.region(region)?;
            let from = canvas.resolve_color(&from)?;
            let to = canvas.resolve_color(&to)?;
            for row in y..y + h {
                let start = canvas.index(x, row);
                for pixel in &mut canvas.pixels[start..start + w as usize] {
                    if *pixel == from {
                        *pixel = to;
                    }
                }
            }
        }
    }
    Ok(())
}

const CARDINAL: [(i64, i64); 4] = [(0, -1), (-1, 0), (1, 0), (0, 1)];
const ALL_NEIGHBORS: [(i64, i64); 8] = [
    (-1, -1),
    (0, -1),
    (1, -1),
    (-1, 0),
    (1, 0),
    (-1, 1),
    (0, 1),
    (1, 1),
];

fn ellipse(canvas: &mut Canvas, [x, y, w, h]: Rect, fill: Option<Rgba8>, stroke: Option<Rgba8>) {
    let (width, height) = (i64::from(w), i64::from(h));
    // Test the pixel center against the ellipse without fractional coordinates.
    let contains = |column: i64, row: i64| {
        let dx = (2 * column + 1 - width) * height;
        let dy = (2 * row + 1 - height) * width;
        dx * dx + dy * dy <= (width * height).pow(2)
    };
    for row in 0..height {
        for column in 0..width {
            if !contains(column, row) {
                continue;
            }
            let border = stroke.is_some()
                && CARDINAL
                    .iter()
                    .any(|(dx, dy)| !contains(column + dx, row + dy));
            let color = if border { stroke } else { fill };
            if let Some(color) = color {
                let index = canvas.index(x + column as u32, y + row as u32);
                canvas.pixels[index] = color;
            }
        }
    }
}

fn outline(canvas: &mut Canvas, color: Rgba8, mode: Neighbors, inside: bool) {
    let offsets: &[_] = match mode {
        Neighbors::Cardinal => &CARDINAL,
        Neighbors::All => &ALL_NEIGHBORS,
    };
    let original = canvas.pixels.clone();
    let (width, height) = (i64::from(canvas.width), i64::from(canvas.height));
    let occupied = |x: i64, y: i64| {
        (0..width).contains(&x)
            && (0..height).contains(&y)
            && original[(y * width + x) as usize][3] != 0
    };
    for y in 0..height {
        for x in 0..width {
            if occupied(x, y) == inside
                && offsets
                    .iter()
                    .any(|(dx, dy)| occupied(x + dx, y + dy) != inside)
            {
                let index = canvas.index(x as u32, y as u32);
                canvas.pixels[index] = color;
            }
        }
    }
}

fn wrap_shift(canvas: &mut Canvas, dx: i32, dy: i32) {
    let (width, height) = (i64::from(canvas.width), i64::from(canvas.height));
    let dx = i64::from(dx).rem_euclid(width) as u32;
    let dy = i64::from(dy).rem_euclid(height) as u32;
    if dy != 0 {
        canvas
            .pixels
            .rotate_right(canvas.width as usize * dy as usize);
    }
    if dx != 0 {
        for row in canvas.pixels.chunks_exact_mut(canvas.width as usize) {
            row.rotate_right(dx as usize);
        }
    }
}

fn rotate(canvas: &mut Canvas, region: Option<Rect>, degrees: u32) -> Result<()> {
    let region @ [x, y, w, h] = canvas.region(region)?;
    let (out_w, out_h) = match degrees {
        90 | 270 => (h, w),
        180 => (w, h),
        _ => return Err(anyhow!("Expected degrees to be 90, 180 or 270 clockwise")),
    };
    canvas.region(Some([x, y, out_w, out_h]))?;
    let source = copy_region(canvas, region);
    clear_region(canvas, region);
    for row in 0..h {
        for column in 0..w {
            let (dst_x, dst_y) = match degrees {
                90 => (h - 1 - row, column),
                180 => (w - 1 - column, h - 1 - row),
                _ => (row, w - 1 - column), // 270
            };
            let index = canvas.index(x + dst_x, y + dst_y);
            canvas.pixels[index] = source[(row * w + column) as usize];
        }
    }
    Ok(())
}

fn copy_region(canvas: &Canvas, [x, y, w, h]: Rect) -> Vec<Rgba8> {
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for row in y..y + h {
        let start = canvas.index(x, row);
        pixels.extend_from_slice(&canvas.pixels[start..start + w as usize]);
    }
    pixels
}

fn clear_region(canvas: &mut Canvas, [x, y, w, h]: Rect) {
    for row in y..y + h {
        let start = canvas.index(x, row);
        canvas.pixels[start..start + w as usize].fill(TRANSPARENT);
    }
}

impl Canvas {
    /// Place a reference at its native scale, padding the rest of the layer with transparency.
    pub fn placed(self, width: u32, height: u32, x: u32, y: u32) -> Result<Self> {
        if (width, height, x, y) == (self.width, self.height, 0, 0) {
            return Ok(self);
        }
        let mut layer = Canvas::new(width, height)?;
        let rect = layer
            .region(Some([x, y, self.width, self.height]))
            .context("Imported image must fit the layer at [x,y]")?;
        write_region(&mut layer, rect, &self.pixels, false);
        Ok(layer)
    }
}

fn write_region(canvas: &mut Canvas, [x, y, w, h]: Rect, source: &[Rgba8], blend: bool) {
    let width = w as usize;
    for (row, source_row) in (y..y + h).zip(source.chunks_exact(width)) {
        let start = canvas.index(x, row);
        let destination = &mut canvas.pixels[start..start + width];
        if blend {
            for (dst, src) in destination.iter_mut().zip(source_row) {
                *dst = blend_pixel(*dst, *src, BlendMode::Normal, 255);
            }
        } else {
            destination.copy_from_slice(source_row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const RED: Rgba8 = [255, 0, 0, 255];
    const GREEN: Rgba8 = [0, 255, 0, 255];
    const BLUE: Rgba8 = [0, 0, 255, 255];

    fn apply(canvas: &mut Canvas, op: Value) {
        draw(canvas, &op, &Sources::new()).unwrap();
    }

    #[test]
    fn smaller_reference_is_placed_without_scaling_or_clipping() {
        let src = Canvas::from_pixels(2, 1, vec![[1, 2, 3, 255], [43, 2, 99, 128]]).unwrap();
        assert!(src.clone().placed(3, 3, u32::MAX, 0).is_err());
        assert!(src.clone().placed(3, 3, 2, 0).is_err());
        let target = src.clone().placed(3, 3, 1, 2).unwrap();
        assert_eq!(&target.pixels()[7..], src.pixels());
        assert_eq!(&target.pixels()[..7], &[[0; 4]; 7]);
    }

    #[test]
    fn ellipse_uses_a_symmetric_mask_and_an_inside_stroke() {
        let mut canvas = Canvas::new(5, 5).unwrap();
        apply(
            &mut canvas,
            json!({"op":"ellipse","x":0,"y":0,"w":5,"h":5,"fill":"#00FF00","stroke":"#FF0000"}),
        );
        let empty = TRANSPARENT;
        assert_eq!(
            canvas.pixels(),
            [
                empty, RED, RED, RED, empty, RED, GREEN, GREEN, GREEN, RED, RED, GREEN, GREEN,
                GREEN, RED, RED, GREEN, GREEN, GREEN, RED, empty, RED, RED, RED, empty,
            ]
        );
        apply(
            &mut canvas,
            json!({"op":"ellipse","x":2,"y":0,"w":1,"h":5,"stroke":"#0000FF"}),
        );
        assert!(
            canvas
                .pixels()
                .iter()
                .skip(2)
                .step_by(5)
                .all(|p| *p == BLUE)
        );
    }

    #[test]
    fn outline_uses_the_initial_alpha_mask_and_the_selected_neighbors() {
        let mut canvas = Canvas::new(5, 5).unwrap();
        canvas.pixels[12] = [255, 0, 0, 128];
        let mut diagonal = canvas.clone();
        apply(&mut canvas, json!({"op":"outline","color":"#0000FF"}));
        assert_eq!(canvas.pixels().iter().filter(|&&p| p == BLUE).count(), 4);
        assert_eq!(canvas.pixels[12], [255, 0, 0, 128]);
        apply(
            &mut diagonal,
            json!({"op":"outline","color":"#0000FF","mode":"8way"}),
        );
        assert_eq!(diagonal.pixels().iter().filter(|&&p| p == BLUE).count(), 8);

        canvas.pixels.fill(RED);
        apply(
            &mut canvas,
            json!({"op":"outline","color":"#00FF00","inside":true}),
        );
        assert_eq!(canvas.pixels().iter().filter(|&&p| p == GREEN).count(), 16);
        assert_eq!(canvas.pixels[12], RED);
    }

    #[test]
    fn shifts_wrap_at_each_axis_even_for_extreme_signed_offsets() {
        let mut canvas = Canvas::new(3, 2).unwrap();
        canvas.pixels[0] = RED;
        canvas.pixels[4] = GREEN;
        apply(
            &mut canvas,
            json!({"op":"wrap_shift","dx":-1,"dy":2147483647}),
        );
        assert_eq!(
            canvas.pixels(),
            [
                GREEN,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT,
                RED
            ]
        );
        apply(
            &mut canvas,
            json!({"op":"wrap_shift","dx":-2147483648i64,"dy":0}),
        );
        assert_eq!(canvas.pixels[1], GREEN);
        assert_eq!(canvas.pixels[3], RED);
    }

    #[test]
    fn moving_an_overlapping_region_preserves_transparency_and_pixel_order() {
        let mut canvas = Canvas::new(5, 1).unwrap();
        canvas
            .pixels
            .copy_from_slice(&[RED, TRANSPARENT, GREEN, BLUE, BLUE]);
        apply(
            &mut canvas,
            json!({"op":"move_region","region":[0,0,3,1],"dst_x":1,"dst_y":0}),
        );
        assert_eq!(
            canvas.pixels(),
            [TRANSPARENT, RED, TRANSPARENT, GREEN, BLUE]
        );
    }

    #[test]
    fn rotates_rectangle_clockwise_and_clears_the_vacated_pixels() {
        let mut canvas = Canvas::new(3, 3).unwrap();
        canvas
            .pixels
            .copy_from_slice(&[RED, GREEN, BLUE, BLUE, RED, GREEN, GREEN, BLUE, RED]);
        let original = canvas.clone();
        apply(
            &mut canvas,
            json!({"op":"rotate","region":[0,0,3,2],"degrees":90}),
        );
        assert_eq!(
            canvas.pixels(),
            [
                BLUE,
                RED,
                TRANSPARENT,
                RED,
                GREEN,
                TRANSPARENT,
                GREEN,
                BLUE,
                RED,
            ]
        );
        let mut rotated = original.clone();
        apply(&mut rotated, json!({"op":"rotate","degrees":180}));
        apply(&mut rotated, json!({"op":"rotate","degrees":180}));
        assert_eq!(rotated.pixels(), original.pixels());
        apply(&mut rotated, json!({"op":"rotate","degrees":90}));
        apply(&mut rotated, json!({"op":"rotate","degrees":270}));
        assert_eq!(rotated.pixels(), original.pixels());
    }

    #[test]
    fn blit_can_snapshot_the_current_canvas_or_composite_an_external_source() {
        let mut canvas = Canvas::new(4, 1).unwrap();
        canvas
            .pixels
            .copy_from_slice(&[RED, GREEN, TRANSPARENT, BLUE]);
        apply(
            &mut canvas,
            json!({"op":"blit","src_region":[0,0,3,1],"dst_x":1,"dst_y":0}),
        );
        assert_eq!(canvas.pixels(), [RED, RED, GREEN, TRANSPARENT]);

        let mut source = Canvas::new(2, 1).unwrap();
        source
            .pixels
            .copy_from_slice(&[[0, 0, 255, 128], TRANSPARENT]);
        let sources = Sources::from([("file:source.png".into(), source)]);
        draw(
            &mut canvas,
            &json!({"op":"blit","src_source":"file:source.png","dst_x":1,"dst_y":0,"blend":true}),
            &sources,
        )
        .unwrap();
        assert_eq!(
            canvas.pixels(),
            [RED, [127, 0, 128, 255], GREEN, TRANSPARENT]
        );
    }

    #[test]
    fn replace_color_is_limited_to_the_region_and_matches_exactly() {
        let mut canvas = Canvas::new(4, 1).unwrap();
        canvas
            .pixels
            .copy_from_slice(&[RED, RED, [255, 0, 0, 128], RED]);
        apply(
            &mut canvas,
            json!({"op":"replace_color","from":"#FF0000","to":"transparent","region":[1,0,2,1]}),
        );
        assert_eq!(canvas.pixels(), [RED, TRANSPARENT, [255, 0, 0, 128], RED]);
    }

    #[test]
    fn rejects_invalid_operations_before_writing_pixels() {
        let mut canvas = Canvas::new(3, 2).unwrap();
        canvas.pixels.fill(RED);
        let sources = Sources::new();
        for op in [
            json!({"op":"ellipse","x":0,"y":0,"w":3,"h":2,"fill":"#FFFFFF","stroke":null}),
            json!({"op":"ellipse","x":0,"y":0,"w":4294967295u32,"h":2,"fill":"#FFFFFF"}),
            json!({"op":"ellipse","x":0,"y":0,"w":3,"h":2}),
            json!({"op":"outline","color":"#FFFFFF","mode":"diagonal"}),
            json!({"op":"wrap_shift","dx":0.5,"dy":0}),
            json!({"op":"wrap_shift","dx":0,"dy":0,"unknown":true}),
            json!({"op":"move_region","region":[0,0,3,1],"dst_x":1,"dst_y":0}),
            json!({"op":"rotate","degrees":90}),
            json!({"op":"rotate","degrees":45}),
            json!({"op":"blit","src_source":"missing","dst_x":0,"dst_y":0}),
            json!({"op":"blit","dst_x":4294967295u32,"dst_y":0}),
            json!({"op":"replace_color","from":"#FF0000","to":"#FFFFFF","all_layers":1}),
        ] {
            assert!(draw(&mut canvas, &op, &sources).is_err(), "{op}");
            assert_eq!(canvas.pixels(), [RED; 6]);
        }
    }
}
