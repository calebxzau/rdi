use anyhow::{Context, Result, bail, ensure};
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

use crate::canvas::{MAX_SIDE, TRANSPARENT};
use crate::engine::{MAX_FRAME_PIXELS, MAX_FRAMES};
use crate::png::{draw_number, encode_rgba, label_width};
use crate::{BlendMode, Canvas, Frame, State, blend_pixel, preview};

const MAX_MC_INT: u32 = i32::MAX as u32;

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum FrameOp {
    #[serde(rename = "frame_add")]
    Add {
        #[serde(default, deserialize_with = "optional")]
        duration_ticks: Option<u32>,
        #[serde(default, deserialize_with = "optional")]
        duplicate_from: Option<u32>,
    },
    #[serde(rename = "frame_delete")]
    Delete { frame: u32 },
    #[serde(rename = "frame_update")]
    Update { frame: u32, duration_ticks: u32 },
    #[serde(rename = "frame_reorder")]
    Reorder { frame: u32, move_to: u32 },
}

pub(crate) fn apply_frame(state: &mut State, op: &Value) -> Result<()> {
    match FrameOp::deserialize(op)? {
        FrameOp::Add {
            duration_ticks,
            duplicate_from,
        } => {
            let new_index = state.frames.len() as u32;
            check_frame_count(state, state.frames.len() + 1)?;
            let source = duplicate_from
                .map(|frame| frame_index(state, frame))
                .transpose()?;
            let duration_ticks = duration_ticks
                .unwrap_or_else(|| source.map_or(1, |frame| state.frames[frame].duration_ticks));
            positive_mc_int(duration_ticks, "duration_ticks")?;
            if let Some(source) = duplicate_from {
                let cels: Vec<_> = state
                    .cels
                    .iter()
                    .filter(|&(&(_, frame), _)| frame == source)
                    .map(|(&(layer, _), pixels)| ((layer, new_index), Arc::clone(pixels)))
                    .collect();
                state.cels.extend(cels);
            }
            state.frames.push(Frame { duration_ticks });
        }
        FrameOp::Delete { frame } => {
            let index = frame_index(state, frame)?;
            ensure!(state.frames.len() > 1, "Cannot delete the only frame");
            state.frames.remove(index);
            state.cels = std::mem::take(&mut state.cels)
                .into_iter()
                .filter(|&((_, index), _)| index != frame)
                .map(|((layer, index), pixels)| ((layer, index - u32::from(index > frame)), pixels))
                .collect();
        }
        FrameOp::Update {
            frame,
            duration_ticks,
        } => {
            let index = frame_index(state, frame)?;
            positive_mc_int(duration_ticks, "duration_ticks")?;
            state.frames[index].duration_ticks = duration_ticks;
        }
        FrameOp::Reorder { frame, move_to } => {
            let index = frame_index(state, frame)?;
            let destination = frame_index(state, move_to)?;
            if index != destination {
                let entry = state.frames.remove(index);
                state.frames.insert(destination, entry);
                state.cels = std::mem::take(&mut state.cels)
                    .into_iter()
                    .map(|((layer, index), pixels)| {
                        let index = if index == frame {
                            move_to
                        } else if frame < index && index <= move_to {
                            index - 1
                        } else if move_to <= index && index < frame {
                            index + 1
                        } else {
                            index
                        };
                        ((layer, index), pixels)
                    })
                    .collect();
            }
        }
    }
    Ok(())
}

fn frame_index(state: &State, frame: u32) -> Result<usize> {
    let index = frame as usize;
    ensure!(
        index < state.frames.len(),
        "Frame {frame} is out of range for {} frames",
        state.frames.len()
    );
    Ok(index)
}

fn check_frame_count(state: &State, count: usize) -> Result<()> {
    ensure!(
        (1..=MAX_FRAMES).contains(&count),
        "Expected 1..={MAX_FRAMES} frames"
    );
    ensure!(
        (1..=MAX_SIDE).contains(&state.width) && (1..=MAX_SIDE).contains(&state.height),
        "Frame width and height must each be 1..={MAX_SIDE}"
    );
    ensure!(
        u64::from(state.width) * u64::from(state.height) * count as u64 <= MAX_FRAME_PIXELS,
        "Width × height × frames must be at most {MAX_FRAME_PIXELS} pixels"
    );
    Ok(())
}

fn optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

fn positive_mc_int(value: u32, field: &str) -> Result<()> {
    ensure!(
        (1..=MAX_MC_INT).contains(&value),
        "{field} must be 1..={MAX_MC_INT}"
    );
    Ok(())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct McmetaOptions {
    #[serde(default, deserialize_with = "optional")]
    frametime: Option<u32>,
    #[serde(default, deserialize_with = "optional")]
    interpolate: Option<bool>,
    #[serde(default, deserialize_with = "optional")]
    gui_scaling: Option<GuiScaling>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum GuiScaling {
    Stretch {},
    Tile {
        width: u32,
        height: u32,
    },
    NineSlice {
        width: u32,
        height: u32,
        border: GuiBorder,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum GuiBorder {
    Uniform(u32),
    Sides(GuiSides),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct GuiSides {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl GuiScaling {
    fn validate(&self) -> Result<()> {
        let (width, height) = match *self {
            Self::Stretch {} => return Ok(()),
            Self::Tile { width, height } | Self::NineSlice { width, height, .. } => (width, height),
        };
        positive_mc_int(width, "gui_scaling.width")?;
        positive_mc_int(height, "gui_scaling.height")?;
        if let Self::NineSlice { border, .. } = self {
            let (left, top, right, bottom) = match border {
                GuiBorder::Uniform(size) => {
                    positive_mc_int(*size, "gui_scaling.border")?;
                    (*size, *size, *size, *size)
                }
                GuiBorder::Sides(GuiSides {
                    left,
                    top,
                    right,
                    bottom,
                }) => (*left, *top, *right, *bottom),
            };
            ensure!(
                u64::from(left) + u64::from(right) < u64::from(width)
                    && u64::from(top) + u64::from(bottom) < u64::from(height),
                "gui_scaling.border must leave a positive center slice"
            );
        }
        Ok(())
    }
}

/// Encode a static texture or a Minecraft vertical strip and its metadata.
pub fn export_animation(state: &State, mcmeta: Option<&Value>) -> Result<(Vec<u8>, Option<Value>)> {
    check_frame_count(state, state.frames.len())?;
    let options = mcmeta
        .map(McmetaOptions::deserialize)
        .transpose()
        .context("Invalid mcmeta")?
        .unwrap_or_default();
    let default_time = options.frametime.unwrap_or(1);
    positive_mc_int(default_time, "mcmeta.frametime")?;
    for frame in &state.frames {
        positive_mc_int(frame.duration_ticks, "duration_ticks")?;
    }

    let mut meta = serde_json::Map::new();
    if state.frames.len() > 1 || options.frametime.is_some() || options.interpolate.is_some() {
        let frames: Vec<_> = state
            .frames
            .iter()
            .enumerate()
            .map(|(index, frame)| {
                if frame.duration_ticks == default_time {
                    json!(index)
                } else {
                    json!({"index": index, "time": frame.duration_ticks})
                }
            })
            .collect();
        meta.insert(
            "animation".into(),
            json!({
                "width": state.width,
                "height": state.height,
                "frametime": default_time,
                "interpolate": options.interpolate.unwrap_or(false),
                "frames": frames,
            }),
        );
    }
    if let Some(scaling) = options.gui_scaling {
        scaling.validate()?;
        meta.insert("gui".into(), json!({"scaling": scaling}));
    }
    let height = state.height * state.frames.len() as u32;
    let mut pixels = Vec::with_capacity((state.width * height) as usize);
    for frame in 0..state.frames.len() as u32 {
        pixels.extend(state.render(frame, None, false)?.pixels);
    }
    let png = encode_rgba(pixels.as_flattened(), state.width, height)?;
    Ok((png, (!meta.is_empty()).then_some(Value::Object(meta))))
}

/// Render a labeled horizontal strip or a frame over its immediate timeline neighbors.
pub fn animation_view(mode: &str, state: &State, frame: u32) -> Result<Vec<u8>> {
    check_frame_count(state, state.frames.len())?;
    frame_index(state, frame)?;
    match mode {
        "anim_strip" => render_strip(state, frame),
        "onion_skin" => render_onion_skin(state, frame),
        _ => bail!("Unknown animation view {mode:?}"),
    }
}

fn render_onion_skin(state: &State, frame: u32) -> Result<Vec<u8>> {
    let current = state.render(frame, None, false)?;
    let mut pixels = vec![TRANSPARENT; current.pixels().len()];
    let neighbors = [
        (frame.checked_sub(1), [255, 64, 96]),
        (
            (frame + 1 < state.frames.len() as u32).then_some(frame + 1),
            [64, 176, 255],
        ),
    ];
    for (neighbor, [r, g, b]) in neighbors {
        if let Some(neighbor) = neighbor {
            let source = state.render(neighbor, None, false)?;
            for (dst, src) in pixels.iter_mut().zip(source.pixels()) {
                *dst = blend_pixel(*dst, [r, g, b, src[3]], BlendMode::Normal, 96);
            }
        }
    }
    for (dst, &src) in pixels.iter_mut().zip(current.pixels()) {
        *dst = blend_pixel(*dst, src, BlendMode::Normal, 255);
    }
    let view = Canvas::from_pixels(state.width, state.height, pixels)?;
    preview(&view, None, false, false)
}

fn render_strip(state: &State, selected: u32) -> Result<Vec<u8>> {
    const PADDING: u32 = 3;
    const LABELS: u32 = 26;
    const PREVIEW_BUDGET: u32 = 1024 * 1024;
    const BACKGROUND: Rgba<u8> = Rgba([35, 40, 46, 255]);
    const SELECTED: Rgba<u8> = Rgba([45, 80, 107, 255]);

    let count = state.frames.len() as u32;
    let label = state
        .frames
        .iter()
        .map(|frame| label_width(frame.duration_ticks))
        .chain([label_width(count - 1)])
        .max()
        .unwrap_or_default();
    // Keep every label readable, even when a long timeline exceeds 1024 pixels wide.
    let max_width = (1024 / count).max(label + 2 * PADDING);
    let max_height = (PREVIEW_BUDGET / (max_width * count) - LABELS - 2 * PADDING).min(192);
    let available_width = max_width - 2 * PADDING;
    let scale = (available_width / state.width)
        .min(max_height / state.height)
        .min(16);
    let (width, height) = if scale > 0 {
        (state.width * scale, state.height * scale)
    } else if available_width * state.height <= max_height * state.width {
        (
            available_width,
            (available_width * state.height / state.width).max(1),
        )
    } else {
        ((max_height * state.width / state.height).max(1), max_height)
    };
    let cell = width.max(label) + 2 * PADDING;
    let mut image = RgbaImage::from_pixel(cell * count, height + LABELS + 2 * PADDING, BACKGROUND);
    for (frame, info) in state.frames.iter().enumerate() {
        let frame = frame as u32;
        let source = state.render(frame, None, false)?;
        let left = frame * cell;
        if frame == selected {
            for x in left..left + cell {
                for y in 0..image.height() {
                    image.put_pixel(x, y, SELECTED);
                }
            }
        }
        for y in 0..height {
            for x in 0..width {
                let tile_x = (2 * x + 1) * state.width / (2 * width);
                let tile_y = (2 * y + 1) * state.height / (2 * height);
                let pixel = source.pixels()[(tile_y * state.width + tile_x) as usize];
                let checker = if (x / 4 + y / 4).is_multiple_of(2) {
                    238
                } else {
                    202
                };
                let color = blend_pixel(
                    [checker, checker, checker, 255],
                    pixel,
                    BlendMode::Normal,
                    255,
                );
                image.put_pixel(left + (cell - width) / 2 + x, PADDING + y, Rgba(color));
            }
        }
        draw_number(
            &mut image,
            frame,
            left + (cell - label_width(frame)) / 2,
            height + 5,
        );
        draw_number(
            &mut image,
            info.duration_ticks,
            left + (cell - label_width(info.duration_ticks)) / 2,
            height + 17,
        );
    }
    encode_rgba(image.as_raw(), image.width(), image.height())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AssetKind, Document, LayerRole, Palette, Sources};
    use image::{ImageFormat, load_from_memory_with_format};

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    fn edit(document: &mut Document, frame: u32, ops: &[Value]) -> Result<()> {
        document.edit(
            document.revision(),
            None,
            frame,
            &Palette::new(),
            ops,
            &Sources::new(),
        )?;
        Ok(())
    }

    fn decode(png: &[u8]) -> RgbaImage {
        load_from_memory_with_format(png, ImageFormat::Png)
            .unwrap()
            .into_rgba8()
    }

    #[test]
    fn edits_move_all_cels_and_preserve_copy_on_write_and_undo() {
        let mut document = Document::new(AssetKind::Item, 2, 1).unwrap();
        edit(
            &mut document,
            0,
            &[
                json!({"op":"frame_update","frame":0,"duration_ticks":7}),
                json!({"op":"set","points":[[0,0,"#FF0000"]]}),
            ],
        )
        .unwrap();
        let reference = Canvas::from_pixels(2, 1, vec![BLUE; 2]).unwrap();
        document
            .import_layer(1, "reference", LayerRole::Reference, 0, &reference)
            .unwrap();
        let original = document.state().clone();
        edit(
            &mut document,
            1,
            &[
                json!({"op":"frame_add","duplicate_from":0}),
                json!({"op":"frame_add","duration_ticks":2}),
                json!({"op":"set","points":[[0,0,"#00FF00"]]}),
            ],
        )
        .unwrap();
        let state = document.state();
        let durations: Vec<_> = state
            .frames
            .iter()
            .map(|frame| frame.duration_ticks)
            .collect();
        assert_eq!(durations, [7, 7, 2]);
        let base = state
            .layers
            .iter()
            .find(|layer| layer.name == "base")
            .unwrap()
            .id;
        let reference = state
            .layers
            .iter()
            .find(|layer| layer.name == "reference")
            .unwrap()
            .id;
        assert_eq!(&*state.cels[&(base, 0)], &[RED, TRANSPARENT]);
        assert_eq!(&*state.cels[&(base, 1)], &[GREEN, TRANSPARENT]);
        assert!(!state.cels.contains_key(&(base, 2)));
        assert!(Arc::ptr_eq(
            &state.cels[&(reference, 0)],
            &state.cels[&(reference, 1)]
        ));
        let duplicated = document.state().clone();

        edit(
            &mut document,
            0,
            &[
                json!({"op":"frame_reorder","frame":0,"move_to":2}),
                json!({"op":"frame_reorder","frame":1,"move_to":0}),
                json!({"op":"frame_delete","frame":0}),
                json!({"op":"frame_update","frame":0,"duration_ticks":3}),
            ],
        )
        .unwrap();
        let state = document.state();
        assert_eq!(
            state.frames,
            [Frame { duration_ticks: 3 }, Frame { duration_ticks: 7 }]
        );
        assert_eq!(&*state.cels[&(base, 0)], &[GREEN, TRANSPARENT]);
        assert_eq!(&*state.cels[&(base, 1)], &[RED, TRANSPARENT]);
        assert!(Arc::ptr_eq(
            &state.cels[&(reference, 0)],
            &state.cels[&(reference, 1)]
        ));

        let reordered = document.state().clone();
        document.undo(document.revision(), 1).unwrap();
        assert_eq!(document.state(), &duplicated);
        document.undo(document.revision(), 1).unwrap();
        assert_eq!(document.state(), &original);
        document.redo(document.revision(), 2).unwrap();
        assert_eq!(document.state(), &reordered);
    }

    #[test]
    fn invalid_frame_operations_do_not_commit_partial_edits() {
        let mut document = Document::new(AssetKind::Block, 2, 2).unwrap();
        for op in [
            json!({"op":"frame_delete","frame":0}),
            json!({"op":"frame_delete","frame":1}),
            json!({"op":"frame_add","duration_ticks":0}),
            json!({"op":"frame_add","duplicate_from":null}),
            json!({"op":"frame_add","duplicate_from":1}),
            json!({"op":"frame_update","frame":0,"duration_ticks":u32::MAX}),
            json!({"op":"frame_update","frame":0}),
            json!({"op":"frame_reorder","frame":0,"move_to":-1}),
            json!({"op":"frame_reorder","frame":0,"move_to":1}),
            json!({"op":"frame_reorder","frame":0,"move_to":0,"index":0}),
        ] {
            let error = edit(
                &mut document,
                0,
                &[json!({"op":"set","points":[[0,0,"#FF0000"]]}), op],
            )
            .unwrap_err();
            assert!(error.to_string().starts_with("ops[1]:"), "{error}");
            assert_eq!(document.revision(), 0);
            assert!(document.state().cels.is_empty());
            assert_eq!(document.state().frames.len(), 1);
        }

        let mut full = Document::new(AssetKind::UiAtlas, 512, 512).unwrap();
        let op = json!({"op":"frame_add"});
        assert!(edit(&mut full, 0, std::slice::from_ref(&op)).is_err());
        assert_eq!(full.state().frames.len(), 1);
        let mut tiny = Document::new(AssetKind::UiAtlas, 1, 1).unwrap();
        for _ in 1..MAX_FRAMES {
            edit(&mut tiny, 0, std::slice::from_ref(&op)).unwrap();
        }
        assert!(edit(&mut tiny, 0, &[op]).is_err());
        assert_eq!(tiny.state().frames.len(), MAX_FRAMES);
    }

    #[test]
    fn minecraft_export_is_vertical_retains_transparency_and_uses_project_durations() {
        let mut document = Document::new(AssetKind::Block, 2, 1).unwrap();
        let reference = Canvas::from_pixels(2, 1, vec![BLUE; 2]).unwrap();
        document
            .import_layer(0, "reference", LayerRole::Reference, 0, &reference)
            .unwrap();
        document
            .import_layer(1, "hidden", LayerRole::Normal, 0, &reference)
            .unwrap();
        edit(
            &mut document,
            0,
            &[
                json!({"op":"layer_update","name":"hidden","visible":false}),
                json!({"op":"set","points":[[1,0,"#123456/80"]]}),
                json!({"op":"frame_add","duration_ticks":5}),
            ],
        )
        .unwrap();
        edit(
            &mut document,
            2,
            &[
                json!({"op":"frame_add","duration_ticks":2}),
                json!({"op":"set","points":[[0,0,"#00FF00"]]}),
            ],
        )
        .unwrap();

        let options = json!({"frametime":5,"interpolate":true});
        let (png, meta) = export_animation(document.state(), Some(&options)).unwrap();
        let image = decode(&png);
        assert_eq!(image.dimensions(), (2, 3));
        assert_eq!(
            image.pixels().map(|pixel| pixel.0).collect::<Vec<_>>(),
            [
                TRANSPARENT,
                [0x12, 0x34, 0x56, 128],
                TRANSPARENT,
                TRANSPARENT,
                GREEN,
                TRANSPARENT,
            ]
        );
        assert_eq!(
            meta.unwrap(),
            json!({"animation":{
                "width":2,"height":1,"frametime":5,"interpolate":true,
                "frames":[{"index":0,"time":1},1,{"index":2,"time":2}],
            }})
        );
    }

    #[test]
    fn static_gui_metadata_uses_minecraft_scaling_and_checks_bounds() {
        let document = Document::new(AssetKind::UiAtlas, 2, 3).unwrap();
        let state = document.state();
        let (png, meta) = export_animation(state, None).unwrap();
        assert_eq!(decode(&png).dimensions(), (2, 3));
        assert_eq!(meta, None);
        for scaling in [
            json!({"type":"stretch"}),
            json!({"type":"tile","width":2,"height":3}),
            json!({"type":"nine_slice","width":3,"height":4,"border":1}),
            json!({"type":"nine_slice","width":3,"height":4,"border":{"left":0,"right":1,"top":2,"bottom":1}}),
        ] {
            let options = json!({"gui_scaling":scaling});
            let (png, meta) = export_animation(state, Some(&options)).unwrap();
            assert_eq!(decode(&png).dimensions(), (2, 3));
            assert_eq!(meta, Some(json!({"gui":{"scaling":scaling}})));
        }
        for invalid in [
            json!(null),
            json!({"frametime":0}),
            json!({"interpolate":null}),
            json!({"frames":[0]}),
            json!({"gui_scaling":{"type":"stretch","width":2}}),
            json!({"gui_scaling":{"type":"tile","width":0,"height":3}}),
            json!({"gui_scaling":{"type":"tile","width":u32::MAX,"height":3}}),
            json!({"gui_scaling":{"type":"nine_slice","width":2,"height":4,"border":1}}),
            json!({"gui_scaling":{"type":"nine_slice","width":2,"height":4,"border":{"left":0,"right":1,"top":2,"bottom":2}}}),
        ] {
            assert!(
                export_animation(state, Some(&invalid)).is_err(),
                "Accepted {invalid}"
            );
        }
    }

    #[test]
    fn vertical_export_supports_thin_strips_beyond_the_reference_dimension_limit() {
        let mut document = Document::new(AssetKind::Generic, 1, 512).unwrap();
        let ops = vec![json!({"op":"frame_add"}); 8];
        edit(&mut document, 0, &ops).unwrap();
        let (png, meta) = export_animation(document.state(), None).unwrap();
        assert_eq!(decode(&png).dimensions(), (1, 9 * 512));
        assert_eq!(
            meta.unwrap()["animation"]["frames"],
            json!([0, 1, 2, 3, 4, 5, 6, 7, 8])
        );
    }

    #[test]
    fn animated_views_render_adjacent_tints_and_labeled_frames() {
        let mut document = Document::new(AssetKind::Block, 3, 1).unwrap();
        for (frame, color) in ["#FF0000", "#00FF00", "#0000FF"].into_iter().enumerate() {
            let mut ops = Vec::new();
            if frame > 0 {
                ops.push(json!({"op":"frame_add","duration_ticks":frame + 1}));
            }
            ops.push(json!({"op":"set","points":[[frame,0,color]]}));
            edit(&mut document, frame as u32, &ops).unwrap();
        }
        let state = document.state();
        assert!(animation_view("anim_strip", state, 3).is_err());
        assert!(animation_view("unsupported", state, 0).is_err());
        let onion = decode(&animation_view("onion_skin", state, 1).unwrap());
        let previous = onion.get_pixel(0, 0).0;
        let next = onion.get_pixel(onion.width() - 1, 0).0;
        assert!(previous[0] > previous[1] && previous[0] > previous[2]);
        assert!(next[2] > next[0] && next[2] > next[1]);
        assert_eq!(onion.get_pixel(onion.width() / 2, 0).0, GREEN);
        let first = decode(&animation_view("onion_skin", state, 0).unwrap());
        let last_pixel = first.get_pixel(first.width() - 1, 0).0;
        assert_eq!(last_pixel[0], last_pixel[1]);
        assert_eq!(last_pixel[1], last_pixel[2]);

        let strip = decode(&animation_view("anim_strip", state, 1).unwrap());
        let cell = strip.width() / 3;
        let y = 5;
        assert_eq!(strip.get_pixel(5, y).0, RED);
        assert_eq!(strip.get_pixel(cell + cell / 2, y).0, GREEN);
        assert_eq!(strip.get_pixel(strip.width() - 5, y).0, BLUE);
        assert!(
            strip
                .rows()
                .rev()
                .take(26)
                .flatten()
                .any(|pixel| pixel.0 == [238, 241, 245, 255])
        );
    }

    #[test]
    fn maximum_frame_count_and_duration_stay_within_preview_budget() {
        let mut state = Document::new(AssetKind::Generic, 1, 512)
            .unwrap()
            .state
            .clone();
        state.frames = vec![
            Frame {
                duration_ticks: MAX_MC_INT,
            };
            MAX_FRAMES
        ];
        let strip = decode(&animation_view("anim_strip", &state, MAX_FRAMES as u32 - 1).unwrap());
        assert!(strip.width() * strip.height() <= 1024 * 1024);
        assert!(strip.width() / MAX_FRAMES as u32 >= label_width(MAX_MC_INT));
    }
}
