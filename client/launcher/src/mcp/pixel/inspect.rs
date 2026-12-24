use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::borrow::Cow;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Inspect {
    source: String,
    mode: Option<String>,
    region: Option<Rect>,
    points: Option<Vec<[u32; 2]>>,
    show_grid: Option<bool>,
    max_palette: Option<usize>,
    layer: Option<String>,
    #[serde(default)]
    frame: u32,
    #[serde(default)]
    include_reference: bool,
    other: Option<String>,
    layout: Option<Layout>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    width: u32,
    height: u32,
    parts: Vec<(String, u32, u32)>,
}

impl Layout {
    fn preview(self, canvas: Canvas, regions: &BTreeMap<String, Rect>) -> Result<Vec<u8>> {
        ensure!(
            (1..=128).contains(&self.parts.len()),
            "Expected 1..=128 layout parts"
        );
        let mut output = Document::new(AssetKind::UiAtlas, self.width, self.height)?;
        let mut ops = Vec::new();
        for (name, x, y) in self.parts {
            let rect = regions
                .get(&name)
                .with_context(|| format!("Unknown region {name}"))?;
            ops.push(json!({"op":"blit","src_source":"atlas","src_region":rect,"dst_x":x,"dst_y":y,"blend":true}));
        }
        let sources = Sources::from([("atlas".to_owned(), canvas)]);
        output.edit(0, None, 0, &Palette::new(), &ops, &sources)?;
        pixel::preview(&output.state().render(0, None, false)?, None, false, false)
    }
}

impl Workspace<'_> {
    pub(super) fn source_document(&self, source: &str) -> Result<Option<Cow<'_, Document>>> {
        if let Some(raw) = source.strip_prefix("canvas:") {
            return Ok(Some(Cow::Borrowed(&self.get(Uuid::parse_str(raw)?)?.doc)));
        }
        if let Some(name) = source
            .strip_prefix("file:")
            .filter(|s| s.ends_with(".rdipx"))
        {
            return Ok(Some(Cow::Owned(self.load(name)?.1)));
        }
        Ok(None)
    }

    pub(super) fn snapshot(&self, source: &str) -> Result<Canvas> {
        match self.source_document(source)? {
            Some(doc) => doc.state().render(0, None, false),
            None => self.reference(source),
        }
    }

    pub(super) fn inspect(&self, request: Inspect) -> Result<Value> {
        let Inspect {
            source,
            mode,
            region,
            points,
            show_grid,
            max_palette,
            layer,
            frame,
            include_reference,
            other,
            layout,
        } = request;
        let mode = mode.as_deref().unwrap_or("meta");
        ensure!(
            layout.is_none() || (mode == "atlas_preview" && region.is_none()),
            "layout requires atlas_preview without a crop"
        );
        ensure!(
            points.is_none() || mode == "sample",
            "points requires sample mode"
        );
        ensure!(
            mode != "sample" || region.is_none(),
            "sample uses points, not a region"
        );
        ensure!(
            max_palette.is_none() || matches!(mode, "meta" | "palette"),
            "max_palette requires meta or palette"
        );
        ensure!(
            show_grid.is_none()
                || matches!(
                    mode,
                    "visual" | "tile_3x3" | "grayscale" | "silhouette" | "compare" | "diff"
                ),
            "show_grid requires an image or comparison view"
        );
        ensure!(
            other.is_none() || matches!(mode, "compare" | "diff"),
            "other requires compare or diff"
        );
        let doc = self.source_document(&source)?;
        let header = match (source.strip_prefix("canvas:"), &doc) {
            (Some(id), Some(d)) => identity(Uuid::parse_str(id)?, d),
            _ => format!("source={}", json!(source)),
        };
        let canvas = match &doc {
            Some(d) => d
                .state()
                .render(frame, layer.as_deref(), include_reference)?,
            None => {
                ensure!(
                    layer.is_none() && frame == 0 && !include_reference,
                    "Flat images have no selectable layers or frames"
                );
                self.reference(&source)?
            }
        };
        let max_palette = max_palette.unwrap_or(16);
        let grid = show_grid.unwrap_or(false);
        let data = match mode {
            "meta" => {
                let mut meta = pixel::reference_meta(&canvas, region, max_palette)?;
                if let Some(doc) = &doc {
                    let state = doc.state();
                    meta["kind"] = json!(state.kind);
                    meta["export_path"] = json!(doc.export_path());
                    meta["layers"] = json!(state.layers);
                    meta["frames"] = json!(state.frames);
                    meta["regions"] = json!(state.regions);
                    let (undo, redo) = doc.history_depth();
                    meta["history"] = json!({"undo":undo,"redo":redo});
                    meta["saved_palette"] = Value::Object(
                        state
                            .palette
                            .iter()
                            .map(|(k, &v)| (k.clone(), Value::String(pixel::color_text(v))))
                            .collect(),
                    );
                    if state.kind == AssetKind::Block && region.is_none() {
                        meta["edges"] = edge_difference(&canvas);
                    }
                }
                meta
            }
            "palette" => pixel::extract_palette(&canvas, region, max_palette)?,
            "grid" => {
                let mut data = pixel::grid(&canvas, region)?;
                let keys: Vec<_> = data["palette"]
                    .as_object()
                    .context("Missing grid palette")?
                    .keys()
                    .filter(|key| !canvas.palette().contains_key(*key))
                    .cloned()
                    .collect();
                if !keys.is_empty() {
                    data["hint"] = json!(format!(
                        "Temporary keys {}. Include their palette entries in the edit or use hex colors for set.",
                        keys.join(",")
                    ));
                }
                data
            }
            "sample" => pixel::sample(
                &canvas,
                points.as_deref().context("sample mode requires points")?,
            )?,
            _ => {
                let bounds = canvas.region(region)?;
                let mut info = format!("{header} mode={mode} region={}", json!(bounds));
                if mode == "compare" {
                    info.push_str(" left=baseline right=source");
                }
                if mode == "diff" {
                    info.push_str(" green=added red=removed amber=changed");
                }
                let png = match mode {
                    "native" => {
                        let [x, y, width, height] = bounds;
                        ensure!(
                            width <= 1024 && height <= 1024,
                            "Choose a crop up to 1024x1024 for native pixels"
                        );
                        if region.is_none() {
                            pixel::encode_png(&canvas)?
                        } else {
                            let mut pixels = Vec::with_capacity((width * height) as usize);
                            for row in y..y + height {
                                let start = (row * canvas.width() + x) as usize;
                                pixels.extend_from_slice(
                                    &canvas.pixels()[start..start + width as usize],
                                );
                            }
                            pixel::encode_png(&Canvas::from_pixels(width, height, pixels)?)?
                        }
                    }
                    "visual" | "tile_3x3" => {
                        pixel::preview(&canvas, region, grid, mode == "tile_3x3")?
                    }
                    "onion_skin" | "anim_strip" => {
                        ensure!(
                            region.is_none() && layer.is_none() && !include_reference,
                            "Animation views use complete export frames"
                        );
                        let d = doc
                            .as_ref()
                            .context("Animation views need a canvas or project")?;
                        info.push_str(&format!(
                            " ticks={}",
                            json!(
                                d.state()
                                    .frames
                                    .iter()
                                    .map(|f| f.duration_ticks)
                                    .collect::<Vec<_>>()
                            )
                        ));
                        pixel::animation_view(mode, d.state(), frame)?
                    }
                    "grayscale" | "silhouette" | "compare" | "diff" | "block_iso" | "item_slot"
                    | "atlas_preview" => {
                        let other = if matches!(mode, "compare" | "diff") {
                            Some(match other {
                                Some(src) => self.snapshot(&src)?,
                                None => doc.as_ref()
                                    .and_then(|d| d.previous())
                                    .context("No previous revision. Supply other as a second image source")?
                                    .render(frame, layer.as_deref(), include_reference)?,
                            })
                        } else {
                            None
                        };
                        let empty = BTreeMap::new();
                        let regions = doc.as_ref().map(|d| &d.state().regions).unwrap_or(&empty);
                        if let Some(layout) = layout {
                            info.push_str(&format!(" layout={}x{}", layout.width, layout.height));
                            layout.preview(canvas, regions)?
                        } else {
                            if mode == "atlas_preview" {
                                let ids: BTreeMap<_, _> = regions
                                    .keys()
                                    .enumerate()
                                    .map(|(i, name)| (i + 1, name))
                                    .collect();
                                info.push_str(&format!(" atlas_regions={}", json!(ids)));
                            }
                            pixel::view(mode, &canvas, other.as_ref(), region, grid, regions)?
                        }
                    }
                    _ => bail!("Unknown pixel inspection mode {mode}"),
                };
                return Ok(json!({"text":info,"png":STANDARD.encode(png)}));
            }
        };
        Ok(text(format!("{header}\n{data}")))
    }
}

/// Mean absolute RGBA-channel difference between opposite edges, 0..255.
pub(super) fn edge_difference(canvas: &Canvas) -> Value {
    let (w, h) = (canvas.width() as usize, canvas.height() as usize);
    let delta = |a: usize, b: usize| {
        canvas.pixels()[a]
            .iter()
            .zip(canvas.pixels()[b])
            .map(|(x, y)| u64::from(x.abs_diff(y)))
            .sum::<u64>()
    };
    let x = (0..h)
        .map(|row| delta(row * w, row * w + w - 1))
        .sum::<u64>() as f64
        / (4 * h) as f64;
    let y = (0..w).map(|col| delta(col, col + (h - 1) * w)).sum::<u64>() as f64 / (4 * w) as f64;
    json!({"left_right_mean_delta":x,"top_bottom_mean_delta":y})
}
