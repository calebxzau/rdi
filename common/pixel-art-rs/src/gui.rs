use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::{Canvas, Rect, Rgba8, Sources};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation<'a> {
    BevelRect {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        fill: &'a str,
        light: &'a str,
        dark: &'a str,
        #[serde(default, deserialize_with = "present", borrow)]
        corner: Option<&'a str>,
        #[serde(default)]
        inset: bool,
    },
    RepeatGrid {
        src_region: Rect,
        dst_x: u32,
        dst_y: u32,
        cols: u32,
        rows: u32,
        #[serde(default)]
        gap_x: u32,
        #[serde(default)]
        gap_y: u32,
    },
    NineSlice {
        #[serde(default, deserialize_with = "present", borrow)]
        src_source: Option<&'a str>,
        #[serde(default, deserialize_with = "present")]
        src_region: Option<Rect>,
        border: [u32; 4],
        dst: Rect,
    },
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
        Operation::BevelRect {
            x,
            y,
            w,
            h,
            fill,
            light,
            dark,
            corner,
            inset,
        } => {
            let region = canvas.region(Some([x, y, w, h]))?;
            let fill = canvas.resolve_color(fill)?;
            let light = canvas.resolve_color(light)?;
            let dark = canvas.resolve_color(dark)?;
            let corner = corner
                .map(|color| canvas.resolve_color(color))
                .transpose()?;
            let (top_left, bottom_right) = if inset { (dark, light) } else { (light, dark) };
            bevel_rect(canvas, region, fill, top_left, bottom_right, corner);
        }
        Operation::RepeatGrid {
            src_region,
            dst_x,
            dst_y,
            cols,
            rows,
            gap_x,
            gap_y,
        } => repeat_grid(
            canvas,
            src_region,
            [dst_x, dst_y],
            [cols, rows],
            [gap_x, gap_y],
        )?,
        Operation::NineSlice {
            src_source,
            src_region,
            border,
            dst,
        } => {
            let dst = canvas
                .region(Some(dst))
                .context("Invalid nine_slice destination")?;
            let source = match src_source {
                Some(key) => sources
                    .get(key)
                    .ok_or_else(|| anyhow!("Unknown source {key:?}"))?,
                None => &*canvas,
            };
            let region = source
                .region(src_region)
                .context("Invalid nine_slice source region")?;
            let pixels = nine_slice(source, region, border, dst)?;
            write_region(canvas, dst, &pixels);
        }
    }
    Ok(())
}

fn bevel_rect(
    canvas: &mut Canvas,
    [x, y, w, h]: Rect,
    fill: Rgba8,
    top_left: Rgba8,
    bottom_right: Rgba8,
    corner: Option<Rgba8>,
) {
    for row in 0..h {
        let top = row == 0;
        let bottom = row == h - 1;
        let start = canvas.index(x, y + row);
        for column in 0..w {
            let left = column == 0;
            let right = column == w - 1;
            let color = match (top || left, bottom || right) {
                (true, true) => fill,
                (true, false) => top_left,
                (false, true) => bottom_right,
                (false, false) => fill,
            };
            canvas.pixels[start + column as usize] = if (top || bottom) && (left || right) {
                corner.unwrap_or(color)
            } else {
                color
            };
        }
    }
}

fn repeat_grid(
    canvas: &mut Canvas,
    src_region: Rect,
    [dst_x, dst_y]: [u32; 2],
    [cols, rows]: [u32; 2],
    [gap_x, gap_y]: [u32; 2],
) -> Result<()> {
    let [x, y, w, h] = canvas
        .region(Some(src_region))
        .context("Invalid repeat_grid source region")?;
    let (width, pitch_x) = grid_span(w, cols, gap_x).context("Invalid repeat_grid columns")?;
    let (height, pitch_y) = grid_span(h, rows, gap_y).context("Invalid repeat_grid rows")?;
    canvas
        .region(Some([dst_x, dst_y, width, height]))
        .context("Invalid repeat_grid destination")?;

    // The full grid fits the canvas before allocating or walking any of its cells.
    let mut tile = Vec::with_capacity((w * h) as usize);
    for row in y..y + h {
        let start = canvas.index(x, row);
        tile.extend_from_slice(&canvas.pixels[start..start + w as usize]);
    }
    for row in 0..rows {
        for col in 0..cols {
            write_region(
                canvas,
                [dst_x + col * pitch_x, dst_y + row * pitch_y, w, h],
                &tile,
            );
        }
    }
    Ok(())
}

fn grid_span(size: u32, count: u32, gap: u32) -> Result<(u32, u32)> {
    ensure!(count > 0, "Expected at least one tile");
    if count == 1 {
        return Ok((size, size));
    }
    let pitch = size
        .checked_add(gap)
        .ok_or_else(|| anyhow!("Tile and gap exceed coordinate range"))?;
    let span = (count - 1)
        .checked_mul(pitch)
        .and_then(|offset| offset.checked_add(size))
        .ok_or_else(|| anyhow!("Tile grid exceeds coordinate range"))?;
    Ok((span, pitch))
}

fn nine_slice(
    source: &Canvas,
    [x, y, w, h]: Rect,
    [left, top, right, bottom]: [u32; 4],
    [_, _, dst_w, dst_h]: Rect,
) -> Result<Vec<Rgba8>> {
    let columns =
        slice_axis(x, w, dst_w, left, right).context("Invalid nine_slice horizontal border")?;
    let rows =
        slice_axis(y, h, dst_h, top, bottom).context("Invalid nine_slice vertical border")?;
    let mut pixels = Vec::with_capacity((dst_w * dst_h) as usize);
    for row in rows {
        let start = source.index(0, row);
        for &column in &columns {
            pixels.push(source.pixels[start + column as usize]);
        }
    }
    Ok(pixels)
}

fn slice_axis(
    origin: u32,
    src_size: u32,
    dst_size: u32,
    leading: u32,
    trailing: u32,
) -> Result<Vec<u32>> {
    let source_center = src_size
        .checked_sub(leading)
        .and_then(|size| size.checked_sub(trailing))
        .ok_or_else(|| anyhow!("Borders exceed the source size"))?;
    let dest_center = dst_size
        .checked_sub(leading)
        .and_then(|size| size.checked_sub(trailing))
        .ok_or_else(|| anyhow!("Borders exceed the destination size"))?;
    ensure!(
        source_center > 0 || dest_center == 0,
        "An empty source center cannot be stretched"
    );

    let leading_pixels = origin..origin + leading;
    let center_pixels =
        (0..dest_center).map(|pos| origin + leading + pos * source_center / dest_center);
    let trailing_pixels = origin + src_size - trailing..origin + src_size;
    Ok(leading_pixels
        .chain(center_pixels)
        .chain(trailing_pixels)
        .collect())
}

fn write_region(canvas: &mut Canvas, [x, y, w, h]: Rect, pixels: &[Rgba8]) {
    let width = w as usize;
    for (row, source_row) in (y..y + h).zip(pixels.chunks_exact(width)) {
        let start = canvas.index(x, row);
        canvas.pixels[start..start + width].copy_from_slice(source_row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Palette;
    use serde_json::json;

    fn apply(canvas: &mut Canvas, op: Value) {
        draw(canvas, &op, &Sources::new()).unwrap();
    }

    #[test]
    fn bevel_rect_colors_edges_and_allows_inset_and_custom_corners() {
        let mut canvas = Canvas::new(4, 4).unwrap();
        let light = [0xaa, 0xaa, 0xaa, 255];
        let dark = [0x22, 0x22, 0x22, 255];
        let fill = [0x60, 0x60, 0x60, 128];
        let mut op = json!({
            "op":"bevel_rect","x":0,"y":0,"w":4,"h":4,
            "fill":"#606060/80","light":"#AAAAAA","dark":"#222222"
        });
        apply(&mut canvas, op.clone());
        assert_eq!(
            canvas.pixels(),
            [
                light, light, light, fill, light, fill, fill, dark, light, fill, fill, dark, fill,
                dark, dark, dark,
            ]
        );
        op["inset"] = json!(true);
        op["corner"] = json!("transparent");
        apply(&mut canvas, op);
        let clear = [0; 4];
        assert_eq!(
            canvas.pixels(),
            [
                clear, dark, dark, clear, dark, fill, fill, light, dark, fill, fill, light, clear,
                light, light, clear,
            ]
        );
    }

    #[test]
    fn repeat_grid_matches_the_p0_inventory_rectangles_pixel_for_pixel() {
        let mut baseline = Canvas::new(256, 256).unwrap();
        baseline.pixels.fill([0x29, 0x36, 0x40, 255]);
        let mut repeated = baseline.clone();
        let slot_ops = |x, y| {
            [
                json!({"op":"rect","x":x,"y":y,"w":24,"h":24,"fill":"#63747B"}),
                json!({"op":"rect","x":x,"y":y,"w":23,"h":23,"fill":"#202E38","stroke":"#10191F"}),
            ]
        };
        let mut all_slots = Vec::new();
        for row in 0..3 {
            for col in 0..9 {
                all_slots.extend(slot_ops(19 + col * 24, 149 + row * 28));
            }
        }
        baseline.edit(0, &Palette::new(), &all_slots).unwrap();
        repeated
            .edit(0, &Palette::new(), &slot_ops(19, 149))
            .unwrap();
        apply(
            &mut repeated,
            json!({
                "op":"repeat_grid","src_region":[19,149,24,24],"dst_x":19,"dst_y":149,
                "cols":9,"rows":3,"gap_y":4
            }),
        );
        assert_eq!(all_slots.len(), 54);
        assert_eq!(repeated.pixels(), baseline.pixels());
    }

    #[test]
    fn repeat_grid_captures_the_source_once_even_when_the_first_tile_overwrites_it() {
        let red = [255, 0, 0, 255];
        let clear = [0; 4];
        let blue = [0, 0, 255, 128];
        let mut canvas =
            Canvas::from_pixels(7, 1, vec![clear, red, clear, blue, blue, blue, blue]).unwrap();
        apply(
            &mut canvas,
            json!({
                "op":"repeat_grid","src_region":[1,0,2,1],"dst_x":0,"dst_y":0,
                "cols":3,"rows":1,"gap_y":u32::MAX
            }),
        );
        assert_eq!(canvas.pixels(), [red, clear, red, clear, red, clear, blue]);
    }

    #[test]
    fn nine_slice_stretches_an_external_crop_without_changing_corners() {
        let purple = [255, 0, 255, 255];
        let colors: [Rgba8; 9] = std::array::from_fn(|i| [i as u8, 0, 0, 255]);
        let mut source = Canvas::new(4, 4).unwrap();
        for (row, pixels) in colors.chunks_exact(3).enumerate() {
            let start = source.index(1, row as u32 + 1);
            source.pixels[start..start + 3].copy_from_slice(pixels);
        }
        let mut canvas = Canvas::from_pixels(6, 5, vec![purple; 30]).unwrap();
        draw(
            &mut canvas,
            &json!({
                "op":"nine_slice","src_source":"file:gui.png","src_region":[1,1,3,3],
                "border":[1,1,1,1],"dst":[1,0,5,4]
            }),
            &Sources::from([("file:gui.png".into(), source)]),
        )
        .unwrap();
        let [a, b, c, d, e, f, g, h, i] = colors;
        assert_eq!(
            canvas.pixels(),
            [
                purple, a, b, b, b, c, purple, d, e, e, e, f, purple, d, e, e, e, f, purple, g, h,
                h, h, i, purple, purple, purple, purple, purple, purple,
            ]
        );
    }

    #[test]
    fn nine_slice_preserves_asymmetric_edges_and_snapshots_overlapping_pixels() {
        let colors: Vec<_> = (0..8).map(|i| [i, 0, 0, 255]).collect();
        let mut canvas = Canvas::from_pixels(8, 1, colors.clone()).unwrap();
        apply(
            &mut canvas,
            json!({
                "op":"nine_slice","src_region":[0,0,5,1],"border":[1,1,2,0],"dst":[1,0,7,1]
            }),
        );
        let [a, b, c, d, e, ..] = colors[..] else {
            unreachable!()
        };
        assert_eq!(canvas.pixels(), [a, a, b, b, c, c, d, e]);
    }

    #[test]
    fn invalid_gui_operations_leave_the_canvas_intact() {
        let red = [255, 0, 0, 255];
        let mut canvas = Canvas::from_pixels(4, 4, vec![red; 16]).unwrap();
        let sources = Sources::new();
        for op in [
            json!({"op":"bevel_rect","x":0,"y":0,"w":4,"h":0,"fill":"transparent","light":"#FFFFFF","dark":"#000000"}),
            json!({"op":"bevel_rect","x":0,"y":0,"w":4,"h":4,"fill":"transparent","light":"#FFFFFF","dark":"#000000","corner":null}),
            json!({"op":"repeat_grid","src_region":[0,0,1,1],"dst_x":0,"dst_y":0,"cols":0,"rows":2}),
            json!({"op":"repeat_grid","src_region":[0,0,1,1],"dst_x":0,"dst_y":0,"cols":u32::MAX,"rows":2}),
            json!({"op":"repeat_grid","src_region":[0,0,1,1],"dst_x":0,"dst_y":0,"cols":2,"rows":2,"gap_x":u32::MAX}),
            json!({"op":"repeat_grid","src_region":[0,0,2,2],"dst_x":1,"dst_y":0,"cols":2,"rows":2}),
            json!({"op":"repeat_grid","src_region":[0,0,1,1],"dst_x":0,"dst_y":0,"cols":2,"rows":2,"gap_y":-1}),
            json!({"op":"nine_slice","src_region":[0,0,3,3],"border":[u32::MAX,0,1,0],"dst":[0,0,4,4]}),
            json!({"op":"nine_slice","src_region":[0,0,3,3],"border":[2,0,2,0],"dst":[0,0,4,4]}),
            json!({"op":"nine_slice","src_region":[0,0,3,3],"border":[1,1,2,1],"dst":[0,0,4,4]}),
            json!({"op":"nine_slice","border":[1,1,1,1],"dst":[0,0,1,4]}),
            json!({"op":"nine_slice","border":[1,1,1,1],"dst":[1,1,4,4]}),
            json!({"op":"nine_slice","src_source":"missing","border":[1,1,1,1],"dst":[0,0,4,4]}),
            json!({"op":"nine_slice","src_source":null,"border":[1,1,1,1],"dst":[0,0,4,4]}),
            json!({"op":"nine_slice","border":[1,1,1,1],"dst":[0,0,4,4],"blend":true}),
        ] {
            assert!(draw(&mut canvas, &op, &sources).is_err(), "{op}");
            assert_eq!(canvas.pixels(), [red; 16]);
        }
    }
}
