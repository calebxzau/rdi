use anyhow::{Context, Result, anyhow, ensure};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::canvas::TRANSPARENT;
use crate::{Canvas, Rect, Rgba8};

const MAX_GRID_SIDE: usize = 64;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Grid {
        x: u32,
        y: u32,
        rows: Vec<String>,
        #[serde(default)]
        mirror_x: bool,
        #[serde(default)]
        mirror_y: bool,
        #[serde(default)]
        skip_transparent: bool,
    },
    Set {
        points: Vec<(u32, u32, String)>,
    },
    Line {
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        color: String,
    },
    Rect {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        #[serde(default, deserialize_with = "deserialize_optional")]
        fill: Option<String>,
        #[serde(default, deserialize_with = "deserialize_optional")]
        stroke: Option<String>,
    },
    Fill {
        x: u32,
        y: u32,
        color: String,
        #[serde(default, deserialize_with = "deserialize_optional")]
        contiguous: Option<bool>,
    },
    ReplaceColor {
        from: String,
        to: String,
    },
    Clear {
        #[serde(default, deserialize_with = "deserialize_optional")]
        region: Option<Rect>,
    },
    Flip {
        axis: Axis,
        #[serde(default, deserialize_with = "deserialize_optional")]
        region: Option<Rect>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Axis {
    X,
    Y,
}

// Missing fields use the defaults, while a supplied value must have the declared type.
fn deserialize_optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl Canvas {
    pub(super) fn apply_operation(&mut self, value: &Value) -> Result<()> {
        match Operation::deserialize(value)? {
            Operation::Grid {
                x,
                y,
                rows,
                mirror_x,
                mirror_y,
                skip_transparent,
            } => self.draw_grid([x, y], &rows, mirror_x, mirror_y, skip_transparent)?,
            Operation::Set { points } => {
                ensure!(!points.is_empty(), "Expected at least one point");
                for (i, (x, y, color)) in points.into_iter().enumerate() {
                    let index = self.checked_index(x, y)?;
                    self.pixels[index] = self
                        .resolve_color(&color)
                        .with_context(|| format!("points[{i}] at [{x},{y}]"))?;
                }
            }
            Operation::Line {
                x0,
                y0,
                x1,
                y1,
                color,
            } => {
                self.checked_index(x0, y0)?;
                self.checked_index(x1, y1)?;
                let color = self.resolve_color(&color)?;
                self.draw_line([x0, y0], [x1, y1], color);
            }
            Operation::Rect {
                x,
                y,
                w,
                h,
                fill,
                stroke,
            } => {
                let region = self.region(Some([x, y, w, h]))?;
                ensure!(
                    fill.is_some() || stroke.is_some(),
                    "Expected fill, stroke or both"
                );
                let fill = fill.map(|color| self.resolve_color(&color)).transpose()?;
                let stroke = stroke.map(|color| self.resolve_color(&color)).transpose()?;
                self.draw_rect(region, fill, stroke);
            }
            Operation::Fill {
                x,
                y,
                color,
                contiguous,
            } => {
                let index = self.checked_index(x, y)?;
                let color = self.resolve_color(&color)?;
                if contiguous.unwrap_or(true) {
                    self.flood_fill(index, color);
                } else {
                    self.replace_color(self.pixels[index], color);
                }
            }
            Operation::ReplaceColor { from, to } => {
                let from = self.resolve_color(&from)?;
                let to = self.resolve_color(&to)?;
                self.replace_color(from, to);
            }
            Operation::Clear { region } => {
                let [x, y, w, h] = self.region(region)?;
                for row in y..y + h {
                    let start = self.index(x, row);
                    self.pixels[start..start + w as usize].fill(TRANSPARENT);
                }
            }
            Operation::Flip { axis, region } => {
                let region = self.region(region)?;
                self.flip(region, axis);
            }
        }
        Ok(())
    }

    fn draw_grid(
        &mut self,
        [x, y]: [u32; 2],
        rows: &[String],
        mirror_x: bool,
        mirror_y: bool,
        skip_transparent: bool,
    ) -> Result<()> {
        let columns = rows.first().map_or(0, String::len);
        ensure!(
            (1..=MAX_GRID_SIDE).contains(&columns) && (1..=MAX_GRID_SIDE).contains(&rows.len()),
            "Grid width and height must each be 1..={MAX_GRID_SIDE}"
        );
        for (i, row) in rows.iter().enumerate() {
            ensure!(row.is_ascii(), "rows[{i}] must use ASCII palette keys");
            ensure!(
                row.len() == columns,
                "rows[{i}] has {} cells, expected {columns} to match rows[0]",
                row.len()
            );
        }
        let (w, h) = (columns as u32, rows.len() as u32);
        self.region(Some([x, y, w, h]))?;
        for (row, symbols) in rows.iter().enumerate() {
            let row = row as u32;
            let dest_y = y + if mirror_y { h - 1 - row } else { row };
            for (column, symbol) in symbols.bytes().enumerate() {
                if symbol == b'.' && skip_transparent {
                    continue;
                }
                let color = if symbol == b'.' {
                    TRANSPARENT
                } else {
                    let key = &symbols[column..column + 1];
                    self.palette.get(key).copied().ok_or_else(|| {
                        anyhow!("Unknown palette key {key:?} at rows[{row}][{column}]")
                    })?
                };
                let column = column as u32;
                let dest_x = x + if mirror_x { w - 1 - column } else { column };
                let index = self.index(dest_x, dest_y);
                self.pixels[index] = color;
            }
        }
        Ok(())
    }

    fn draw_line(&mut self, [x0, y0]: [u32; 2], [x1, y1]: [u32; 2], color: Rgba8) {
        let (mut x, mut y) = (x0 as i32, y0 as i32);
        let (end_x, end_y) = (x1 as i32, y1 as i32);
        let dx = (end_x - x).abs();
        let dy = -(end_y - y).abs();
        let x_step = (end_x - x).signum();
        let y_step = (end_y - y).signum();
        let mut error = dx + dy;
        loop {
            let index = self.index(x as u32, y as u32);
            self.pixels[index] = color;
            if x == end_x && y == end_y {
                break;
            }
            let doubled = 2 * error;
            if doubled >= dy {
                error += dy;
                x += x_step;
            }
            if doubled <= dx {
                error += dx;
                y += y_step;
            }
        }
    }

    fn draw_rect(&mut self, [x, y, w, h]: Rect, fill: Option<Rgba8>, stroke: Option<Rgba8>) {
        let right = x + w - 1;
        let bottom = y + h - 1;
        for row in y..=bottom {
            for column in x..=right {
                let border = row == y || row == bottom || column == x || column == right;
                let color = if border { stroke.or(fill) } else { fill };
                if let Some(color) = color {
                    let index = self.index(column, row);
                    self.pixels[index] = color;
                }
            }
        }
    }

    fn flood_fill(&mut self, origin: usize, color: Rgba8) {
        let original = self.pixels[origin];
        if original == color {
            return;
        }
        let width = self.width as usize;
        let len = self.pixels.len();
        let mut pending = vec![origin];
        self.pixels[origin] = color;
        while let Some(index) = pending.pop() {
            let column = index % width;
            let neighbors = [
                (column > 0).then(|| index - 1),
                (column + 1 < width).then(|| index + 1),
                (index >= width).then(|| index - width),
                (index + width < len).then(|| index + width),
            ];
            for neighbor in neighbors.into_iter().flatten() {
                if self.pixels[neighbor] == original {
                    self.pixels[neighbor] = color;
                    pending.push(neighbor);
                }
            }
        }
    }

    fn replace_color(&mut self, from: Rgba8, to: Rgba8) {
        for pixel in &mut self.pixels {
            if *pixel == from {
                *pixel = to;
            }
        }
    }

    fn flip(&mut self, [x, y, w, h]: Rect, axis: Axis) {
        match axis {
            Axis::X => {
                for row in y..y + h {
                    let start = self.index(x, row);
                    self.pixels[start..start + w as usize].reverse();
                }
            }
            Axis::Y => {
                for offset in 0..h / 2 {
                    let top = self.index(x, y + offset);
                    let bottom = self.index(x, y + h - 1 - offset);
                    let (before_bottom, from_bottom) = self.pixels.split_at_mut(bottom);
                    before_bottom[top..top + w as usize]
                        .swap_with_slice(&mut from_bottom[..w as usize]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Palette, parse_color};
    use serde_json::json;

    fn apply(canvas: &mut Canvas, ops: &[Value]) {
        canvas
            .edit(canvas.revision(), &Palette::new(), ops)
            .unwrap();
    }

    #[test]
    fn mirrored_grid_uses_palette_and_skips_only_dots() {
        let mut canvas = Canvas::new(4, 3).unwrap();
        let green = parse_color("#00FF00").unwrap();
        let red = parse_color("#FF0000").unwrap();
        let blue = parse_color("#0000FF").unwrap();
        let palette = Palette::from([
            ("a".into(), "#FF0000".into()),
            ("b".into(), "#0000FF".into()),
            ("_".into(), "transparent".into()),
        ]);
        canvas.edit(0, &palette, &[
            json!({"op":"fill","x":0,"y":0,"color":"#00FF00"}),
            json!({"op":"grid","x":1,"y":0,"rows":["a.","b_"],"mirror_x":true,"mirror_y":true,"skip_transparent":true}),
        ]).unwrap();
        assert_eq!(&canvas.pixels()[..4], &[green, TRANSPARENT, blue, green]);
        assert_eq!(&canvas.pixels()[4..8], &[green, green, red, green]);
        apply(
            &mut canvas,
            &[json!({"op":"grid","x":0,"y":0,"rows":["."]})],
        );
        assert_eq!(canvas.pixels()[0], TRANSPARENT);
    }

    #[test]
    fn flood_fill_is_four_connected_and_matches_full_rgba() {
        let mut canvas = Canvas::new(3, 3).unwrap();
        let red = parse_color("#FF0000").unwrap();
        let half_red = parse_color("#FF0000/80").unwrap();
        let green = parse_color("#00FF00").unwrap();
        apply(
            &mut canvas,
            &[
                json!({"op":"set","points":[[0,0,"#FF0000"],[1,0,"#FF0000"],[2,0,"#FF0000/80"],[2,1,"#FF0000"],[0,2,"#00FF00"]]}),
                json!({"op":"fill","x":0,"y":0,"color":"#00FF00"}),
            ],
        );
        assert_eq!(
            &canvas.pixels()[..6],
            &[green, green, half_red, TRANSPARENT, TRANSPARENT, red]
        );
        apply(
            &mut canvas,
            &[json!({"op":"fill","x":0,"y":0,"color":"#FF0000","contiguous":false})],
        );
        apply(
            &mut canvas,
            &[json!({"op":"replace_color","from":"#FF0000","to":"transparent"})],
        );
        assert_eq!(
            canvas.pixels(),
            &[
                TRANSPARENT,
                TRANSPARENT,
                half_red,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT
            ]
        );
    }

    #[test]
    fn line_includes_both_ends_and_rect_stroke_is_inside() {
        let mut canvas = Canvas::new(5, 4).unwrap();
        let red = parse_color("#FF0000").unwrap();
        let blue = parse_color("#0000FF").unwrap();
        apply(
            &mut canvas,
            &[
                json!({"op":"line","x0":2,"y0":0,"x1":0,"y1":3,"color":"#FF0000"}),
                json!({"op":"rect","x":2,"y":1,"w":3,"h":3,"fill":"#FF0000","stroke":"#0000FF"}),
            ],
        );
        assert_eq!(
            canvas.pixels(),
            &[
                TRANSPARENT,
                TRANSPARENT,
                red,
                TRANSPARENT,
                TRANSPARENT,
                TRANSPARENT,
                red,
                blue,
                blue,
                blue,
                TRANSPARENT,
                red,
                blue,
                red,
                blue,
                red,
                TRANSPARENT,
                blue,
                blue,
                blue,
            ]
        );
    }

    #[test]
    fn flips_only_the_requested_region() {
        let mut canvas = Canvas::new(4, 3).unwrap();
        let red = parse_color("#FF0000").unwrap();
        let blue = parse_color("#0000FF").unwrap();
        apply(
            &mut canvas,
            &[
                json!({"op":"set","points":[[0,0,"#FF0000"],[1,0,"#0000FF"]]}),
                json!({"op":"flip","axis":"x","region":[1,0,3,2]}),
                json!({"op":"flip","axis":"y","region":[1,0,3,3]}),
            ],
        );
        assert_eq!(canvas.pixels()[0], red);
        assert_eq!(canvas.pixels()[1], TRANSPARENT);
        assert_eq!(canvas.pixels()[3], TRANSPARENT);
        assert_eq!(canvas.pixels()[11], blue);
    }

    #[test]
    fn set_rejects_grid_dots_with_an_exact_location_and_fix() {
        let mut canvas = Canvas::new(2, 1).unwrap();
        let op = json!({"op":"set","points":[[0,0,"#FFFFFF"],[1,0,"."]]});
        let err = canvas.edit(0, &Palette::new(), &[op]).unwrap_err();
        assert!(
            err.to_string()
                .contains("points[1] at [1,0]: Use transparent")
        );
        assert_eq!(canvas.pixels(), &[TRANSPARENT; 2]);
    }

    #[test]
    fn invalid_grid_identifies_the_row_to_fix() {
        let mut canvas = Canvas::new(4, 4).unwrap();
        let bad = json!({"op":"grid","x":0,"y":0,"rows":["...",".."]});
        let err = canvas.edit(0, &Palette::new(), &[bad]).unwrap_err();
        assert!(err.to_string().contains("rows[1] has 2 cells, expected 3"));
    }

    #[test]
    fn rejects_malformed_operations_and_out_of_bounds_regions() {
        let mut canvas = Canvas::new(4, 4).unwrap();
        let invalid = [
            json!({"op":"grid","x":0,"y":0,"rows":["...",".."]}),
            json!({"op":"grid","x":0,"y":0,"rows":["é"]}),
            json!({"op":"grid","x":0,"y":0,"rows":["a"]}),
            json!({"op":"grid","x":0,"y":0,"rows":[".".repeat(65)]}),
            json!({"op":"grid","x":0,"y":0,"rows":vec![".";65]}),
            json!({"op":"set","points":[]}),
            json!({"op":"set","points":[[-1,0,"transparent"]]}),
            json!({"op":"set","points":[[0,0,"transparent",9]]}),
            json!({"op":"line","x0":0,"y0":0,"x1":4,"y1":2,"color":"transparent"}),
            json!({"op":"rect","x":0,"y":0,"w":4,"h":4}),
            json!({"op":"rect","x":0,"y":0,"w":4,"h":4,"fill":null,"stroke":"transparent"}),
            json!({"op":"replace_color","from":"transparent","to":"#112233","all_layers":false}),
            json!({"op":"clear","region":[1,1,4294967295u32,2]}),
            json!({"op":"clear","region":null}),
            json!({"op":"flip","axis":"X"}),
        ];
        for op in invalid {
            let error = canvas
                .edit(0, &Palette::new(), std::slice::from_ref(&op))
                .unwrap_err();
            assert!(error.to_string().starts_with("ops[0]: "), "{op}: {error}");
        }
        assert_eq!(canvas.revision(), 0);
    }
}
