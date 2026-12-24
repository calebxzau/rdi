use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::canvas::{
    MAX_OPS, MAX_PALETTE_KEYS, MAX_SIDE, TRANSPARENT, merge_palette, operation_error,
    valid_palette_key,
};
use crate::{AssetKind, BlendMode, Canvas, Changes, Document, Frame, LayerRole, Palette, Rgba8};
use crate::{Sources, State};

#[path = "layers.rs"]
mod layers;

pub(crate) const MAX_FRAMES: usize = 256;
pub(crate) const MAX_FRAME_PIXELS: u64 = 262_144;
const MAX_HISTORY: usize = 50;
const MAX_HISTORY_PIXEL_BYTES: usize = 64 * 1024 * 1024;

impl Document {
    pub fn new(kind: AssetKind, width: u32, height: u32) -> Result<Self> {
        validate_dimensions(width, height)?;
        let mut state = State {
            width,
            height,
            kind,
            layers: Vec::new(),
            frames: vec![Frame { duration_ticks: 1 }],
            regions: BTreeMap::new(),
            palette: BTreeMap::new(),
            next_layer_id: 0,
            cels: BTreeMap::new(),
        };
        state.add_layer("base", LayerRole::Normal, 255, BlendMode::Normal, 0)?;
        Self::restore(state, 0)
    }

    /// Restore a persisted revision with fresh in-memory history.
    pub fn restore(state: State, revision: u64) -> Result<Self> {
        validate_dimensions(state.width, state.height)?;
        state.validate_frames()?;
        state.validate_layers_and_regions()?;
        ensure!(
            state.palette.len() <= MAX_PALETTE_KEYS
                && state.palette.keys().all(|key| valid_palette_key(key))
                && state.palette.values().all(canonical_alpha),
            "Invalid project palette"
        );
        for (&(layer, frame), pixels) in &state.cels {
            ensure!(
                state.layers.iter().any(|entry| entry.id == layer),
                "Cel refers to unknown layer {layer}"
            );
            state.check_frame(frame)?;
            ensure!(
                pixels.len() == state.area(),
                "Cel ({layer}, {frame}) does not match the project dimensions"
            );
            ensure!(
                pixels.iter().all(canonical_alpha),
                "Cel ({layer}, {frame}) has nonzero RGB at zero alpha"
            );
        }
        Ok(Self {
            state,
            revision,
            export_path: None,
            undo: Vec::new(),
            redo: Vec::new(),
        })
    }

    /// Apply a batch to one frame. Report changes to the chosen layer or its composite.
    pub fn edit(
        &mut self,
        revision: u64,
        layer: Option<&str>,
        frame: u32,
        palette: &Palette,
        ops: &[Value],
        sources: &Sources,
    ) -> Result<Changes> {
        let revision = self.next_revision(revision)?;
        ensure!(
            (1..=MAX_OPS).contains(&ops.len()),
            "Expected 1..={MAX_OPS} ops"
        );

        let mut next = self.state.clone();
        let mut target = layer.and_then(|name| next.layer_id(name));
        let mut frame_found = (frame as usize) < next.frames.len();
        merge_palette(&mut next.palette, palette)?;
        for (index, op) in ops.iter().enumerate() {
            next.apply_edit(layer, target, frame, op, sources)
                .map_err(|error| operation_error(index, error))?;
            target = target.or_else(|| layer.and_then(|name| next.layer_id(name)));
            frame_found |= (frame as usize) < next.frames.len();
        }
        if let Some(name) = layer {
            ensure!(target.is_some(), "Unknown layer {name:?}");
        }
        ensure!(frame_found, "Frame {frame} is out of range");

        let before = self.state.render_frame(frame, target, false);
        let after = next.render_frame(frame, target, false);
        let (changed_pixels, changed_bbox) = before.pixel_changes(&after);
        self.commit(next, revision);
        Ok(Changes {
            revision,
            changed_pixels,
            changed_bbox,
        })
    }

    pub fn import_layer(
        &mut self,
        revision: u64,
        name: &str,
        role: LayerRole,
        frame: u32,
        canvas: &Canvas,
    ) -> Result<()> {
        let revision = self.next_revision(revision)?;
        self.state.check_frame(frame)?;
        ensure!(
            canvas.width == self.state.width && canvas.height == self.state.height,
            "Imported layer must match the {}x{} project dimensions",
            self.state.width,
            self.state.height
        );
        let mut next = self.state.clone();
        let reference = role == LayerRole::Reference;
        let index = if reference { 0 } else { next.layers.len() };
        let id = next.add_layer(name, role, 255, BlendMode::Normal, index)?;
        next.layers[index].locked = reference;
        next.store_cel((id, frame), canvas.pixels.clone(), None);
        self.commit(next, revision);
        Ok(())
    }

    pub fn undo(&mut self, revision: u64, steps: usize) -> Result<()> {
        self.travel(revision, steps, false)
    }

    pub fn redo(&mut self, revision: u64, steps: usize) -> Result<()> {
        self.travel(revision, steps, true)
    }

    fn travel(&mut self, revision: u64, steps: usize, redo: bool) -> Result<()> {
        let revision = self.next_revision(revision)?;
        ensure!(
            (1..=MAX_HISTORY).contains(&steps),
            "Expected 1..={MAX_HISTORY} history steps"
        );
        let (from, to, action) = if redo {
            (&mut self.redo, &mut self.undo, "redo")
        } else {
            (&mut self.undo, &mut self.redo, "undo")
        };
        ensure!(
            steps <= from.len(),
            "Cannot {action} {steps} steps. Only {} available",
            from.len()
        );
        for _ in 0..steps {
            let state = from.pop().expect("history length was checked");
            to.push(std::mem::replace(&mut self.state, state));
        }
        self.revision = revision;
        Ok(())
    }

    fn next_revision(&self, revision: u64) -> Result<u64> {
        ensure!(
            revision == self.revision,
            "Stale revision {revision}. Current revision is {}",
            self.revision
        );
        revision
            .checked_add(1)
            .ok_or_else(|| anyhow!("Canvas revision limit reached"))
    }

    fn commit(&mut self, state: State, revision: u64) {
        self.undo.push(std::mem::replace(&mut self.state, state));
        self.redo.clear();
        self.revision = revision;
        self.trim_history();
    }

    fn trim_history(&mut self) {
        // Keep the most recent contiguous snapshots, counting shared buffers once.
        let mut seen: HashSet<_> = self.state.cels.values().map(Arc::as_ptr).collect();
        let mut buffers = seen.len();
        let bytes_per_cel = self.state.area() * std::mem::size_of::<Rgba8>();
        let mut retained = 0;
        for state in self.undo.iter().rev().take(MAX_HISTORY) {
            for pixels in state.cels.values() {
                if seen.insert(Arc::as_ptr(pixels)) {
                    buffers += 1;
                }
            }
            if buffers > MAX_HISTORY_PIXEL_BYTES / bytes_per_cel {
                break;
            }
            retained += 1;
        }
        self.undo.drain(..self.undo.len() - retained);
    }
}

impl State {
    /// A named layer is rendered in isolation with its raw colors and alpha.
    /// Composite rendering ignores hidden layers and optionally includes references.
    pub fn render(
        &self,
        frame: u32,
        layer: Option<&str>,
        include_reference: bool,
    ) -> Result<Canvas> {
        self.check_frame(frame)?;
        let layer = layer
            .map(|name| {
                self.layer_id(name)
                    .ok_or_else(|| anyhow!("Unknown layer {name:?}"))
            })
            .transpose()?;
        Ok(self.render_frame(frame, layer, include_reference))
    }

    fn render_frame(&self, frame: u32, layer: Option<u32>, include_reference: bool) -> Canvas {
        let pixels = match layer {
            Some(id) => self.cels.get(&(id, frame)).map_or_else(
                || vec![TRANSPARENT; self.area()],
                |pixels| pixels.as_ref().clone(),
            ),
            None => self.composite(frame, self.layers.len(), include_reference),
        };
        Canvas {
            width: self.width,
            height: self.height,
            pixels,
            palette: self.palette.clone(),
            revision: 0,
        }
    }

    fn apply_edit(
        &mut self,
        layer: Option<&str>,
        target_id: Option<u32>,
        frame: u32,
        op: &Value,
        sources: &Sources,
    ) -> Result<()> {
        let name = op
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Expected an op name"))?;
        if name.starts_with("frame_") {
            crate::animation::apply_frame(self, op)?;
            return self.validate_frames();
        }
        if name.starts_with("layer_") || name == "define_region" {
            return self.edit_layers(op);
        }

        self.check_frame(frame)?;
        if let Some(name) = layer {
            let target = self
                .layers
                .iter()
                .find(|layer| Some(layer.id) == target_id)
                .ok_or_else(|| anyhow!("Unknown layer {name:?}"))?;
            ensure!(!target.locked, "Layer {:?} is locked", target.name);
        }

        if name == "replace_color" && op.get("all_layers") == Some(&Value::Bool(true)) {
            let targets: Vec<_> = self
                .layers
                .iter()
                .filter(|layer| !layer.locked)
                .map(|layer| layer.id)
                .collect();
            ensure!(!targets.is_empty(), "No writable layers");
            for id in targets {
                self.draw_cel(id, frame, op, sources)?;
            }
        } else {
            let id = target_id
                .or_else(|| {
                    self.layers
                        .iter()
                        .find(|layer| layer.role == LayerRole::Normal && !layer.locked)
                        .map(|layer| layer.id)
                })
                .ok_or_else(|| anyhow!("No writable normal layer"))?;
            self.draw_cel(id, frame, op, sources)?;
        }
        Ok(())
    }

    fn draw_cel(&mut self, layer: u32, frame: u32, op: &Value, sources: &Sources) -> Result<()> {
        let key = (layer, frame);
        let (pixels, original) = match self.cels.remove(&key).map(Arc::try_unwrap) {
            Some(Ok(pixels)) => (pixels, None),
            Some(Err(shared)) => (shared.as_ref().clone(), Some(shared)),
            None => (vec![TRANSPARENT; self.area()], None),
        };
        let mut canvas = Canvas {
            width: self.width,
            height: self.height,
            pixels,
            palette: self.palette.clone(),
            revision: 0,
        };
        crate::apply_draw(&mut canvas, op, sources)?;
        self.store_cel(key, canvas.pixels, original);
        Ok(())
    }

    fn store_cel(
        &mut self,
        key: (u32, u32),
        mut pixels: Vec<Rgba8>,
        original: Option<Arc<Vec<Rgba8>>>,
    ) {
        let mut nontransparent = false;
        for pixel in &mut pixels {
            if pixel[3] == 0 {
                *pixel = TRANSPARENT;
            } else {
                nontransparent = true;
            }
        }
        if nontransparent {
            let shared = original
                .filter(|original| original.as_ref() == &pixels)
                .unwrap_or_else(|| Arc::new(pixels));
            self.cels.insert(key, shared);
        }
    }

    fn area(&self) -> usize {
        (self.width * self.height) as usize
    }

    fn check_frame(&self, frame: u32) -> Result<()> {
        ensure!(
            (frame as usize) < self.frames.len(),
            "Frame {frame} is out of range for {} frames",
            self.frames.len()
        );
        Ok(())
    }

    fn validate_frames(&self) -> Result<()> {
        ensure!(
            (1..=MAX_FRAMES).contains(&self.frames.len()),
            "Expected 1..={MAX_FRAMES} frames"
        );
        ensure!(
            u64::from(self.width) * u64::from(self.height) * self.frames.len() as u64
                <= MAX_FRAME_PIXELS,
            "Width × height × frames must be at most {MAX_FRAME_PIXELS} pixels"
        );
        ensure!(
            self.frames
                .iter()
                .all(|frame| (1..=i32::MAX as u32).contains(&frame.duration_ticks)),
            "Frame duration must be a positive Minecraft integer"
        );
        Ok(())
    }
}

fn validate_dimensions(width: u32, height: u32) -> Result<()> {
    ensure!(
        (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height),
        "Canvas width and height must each be 1..={MAX_SIDE}"
    );
    Ok(())
}

fn canonical_alpha(pixel: &Rgba8) -> bool {
    pixel[3] != 0 || *pixel == TRANSPARENT
}

// Missing fields use defaults. An explicitly supplied value must have its declared type.
fn optional<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// Porter-Duff source-over compositing with straight alpha and a layer blend mode.
pub fn blend_pixel(dst: Rgba8, src: Rgba8, mode: BlendMode, opacity: u8) -> Rgba8 {
    // All terms are exact rationals with denominators that are powers of 255.
    // Round only when returning RGBA8 to preserve low-alpha colors.
    const MAX: u64 = 255;
    const SQUARED: u64 = MAX * MAX;
    let src_alpha = u64::from(src[3]) * u64::from(opacity);
    if src_alpha == 0 {
        return if dst[3] == 0 { TRANSPARENT } else { dst };
    }
    if dst[3] == 0 || (src_alpha == SQUARED && mode == BlendMode::Normal) {
        let alpha = round_div(src_alpha, MAX) as u8;
        return if alpha == 0 {
            TRANSPARENT
        } else {
            [src[0], src[1], src[2], alpha]
        };
    }

    let dst_alpha = u64::from(dst[3]);
    let remaining = SQUARED - src_alpha;
    let out_alpha = src_alpha * MAX + dst_alpha * remaining;
    let mut result = TRANSPARENT;
    result[3] = round_div(out_alpha, SQUARED) as u8;
    for channel in 0..3 {
        let src_value = u64::from(src[channel]);
        let dst_value = u64::from(dst[channel]);
        let mixed = match mode {
            BlendMode::Normal => src_value * MAX,
            BlendMode::Multiply => src_value * dst_value,
            BlendMode::Screen => SQUARED - (MAX - src_value) * (MAX - dst_value),
            BlendMode::Add => (src_value + dst_value).min(MAX) * MAX,
        };
        let src_value = (MAX - dst_alpha) * src_value * MAX + dst_alpha * mixed;
        let color = src_value * src_alpha + dst_value * dst_alpha * remaining * MAX;
        result[channel] = round_div(color, out_alpha * MAX) as u8;
    }
    result
}

fn round_div(numerator: u64, denominator: u64) -> u64 {
    (numerator + denominator / 2) / denominator
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
