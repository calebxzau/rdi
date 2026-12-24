use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use serde_json::Value;

use super::{TRANSPARENT, blend_pixel, optional};
use crate::{BlendMode, Layer, LayerRole, Rect, Rgba8, State};

const MAX_LAYERS: usize = 32;
const MAX_REGIONS: usize = 256;
const MAX_NAME_BYTES: usize = 64;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum LayerEdit {
    LayerCreate {
        name: String,
        #[serde(default, deserialize_with = "optional")]
        role: Option<LayerRole>,
        #[serde(default, deserialize_with = "optional")]
        opacity: Option<u8>,
        #[serde(default, deserialize_with = "optional")]
        blend_mode: Option<BlendMode>,
        #[serde(default, deserialize_with = "optional")]
        index: Option<usize>,
    },
    LayerUpdate {
        name: String,
        #[serde(default, deserialize_with = "optional")]
        visible: Option<bool>,
        #[serde(default, deserialize_with = "optional")]
        locked: Option<bool>,
        #[serde(default, deserialize_with = "optional")]
        opacity: Option<u8>,
        #[serde(default, deserialize_with = "optional")]
        blend_mode: Option<BlendMode>,
        #[serde(default, deserialize_with = "optional")]
        rename: Option<String>,
        #[serde(default, deserialize_with = "optional")]
        move_to: Option<usize>,
    },
    LayerMergeDown {
        name: String,
    },
    LayerDelete {
        name: String,
    },
    DefineRegion {
        name: String,
        rect: Rect,
    },
}

impl State {
    pub(super) fn layer_id(&self, name: &str) -> Option<u32> {
        self.layers
            .iter()
            .find(|layer| layer.name == name)
            .map(|layer| layer.id)
    }

    fn layer_index(&self, name: &str) -> Result<usize> {
        self.layers
            .iter()
            .position(|layer| layer.name == name)
            .ok_or_else(|| anyhow!("Unknown layer {name:?}"))
    }

    pub(super) fn add_layer(
        &mut self,
        name: &str,
        role: LayerRole,
        opacity: u8,
        blend: BlendMode,
        index: usize,
    ) -> Result<u32> {
        ensure!(
            self.layers.len() < MAX_LAYERS,
            "Expected at most {MAX_LAYERS} layers"
        );
        ensure!(
            index <= self.layers.len(),
            "Layer index {index} is out of range"
        );
        self.validate_layer_name(name, None)?;
        let id = self.next_layer_id;
        self.next_layer_id = id
            .checked_add(1)
            .ok_or_else(|| anyhow!("Layer id limit reached"))?;
        self.layers.insert(
            index,
            Layer {
                id,
                name: name.into(),
                role,
                visible: true,
                locked: false,
                opacity,
                blend,
            },
        );
        Ok(id)
    }

    pub(super) fn edit_layers(&mut self, op: &Value) -> Result<()> {
        match LayerEdit::deserialize(op)? {
            LayerEdit::LayerCreate {
                name,
                role,
                opacity,
                blend_mode,
                index,
            } => {
                self.add_layer(
                    &name,
                    role.unwrap_or(LayerRole::Normal),
                    opacity.unwrap_or(255),
                    blend_mode.unwrap_or(BlendMode::Normal),
                    index.unwrap_or(self.layers.len()),
                )?;
            }
            LayerEdit::LayerUpdate {
                name,
                visible,
                locked,
                opacity,
                blend_mode,
                rename,
                move_to,
            } => {
                let index = self.layer_index(&name)?;
                if let Some(name) = &rename {
                    self.validate_layer_name(name, Some(index))?;
                }
                let destination = move_to.unwrap_or(index);
                ensure!(
                    destination < self.layers.len(),
                    "Layer index {destination} is out of range"
                );
                let mut layer = self.layers.remove(index);
                layer.name = rename.unwrap_or(layer.name);
                layer.visible = visible.unwrap_or(layer.visible);
                layer.locked = locked.unwrap_or(layer.locked);
                layer.opacity = opacity.unwrap_or(layer.opacity);
                layer.blend = blend_mode.unwrap_or(layer.blend);
                self.layers.insert(destination, layer);
            }
            LayerEdit::LayerMergeDown { name } => {
                let index = self.layer_index(&name)?;
                self.merge_down(index)?;
            }
            LayerEdit::LayerDelete { name } => {
                let index = self.layer_index(&name)?;
                let layer = &self.layers[index];
                ensure!(!layer.locked, "Layer {:?} is locked", layer.name);
                ensure!(self.layers.len() > 1, "Cannot delete the last layer");
                let id = self.layers.remove(index).id;
                self.cels.retain(|(layer, _), _| *layer != id);
            }
            LayerEdit::DefineRegion { name, rect } => {
                validate_name(&name, "Region")?;
                self.validate_region(rect)?;
                ensure!(
                    self.regions.len() < MAX_REGIONS || self.regions.contains_key(&name),
                    "Expected at most {MAX_REGIONS} regions"
                );
                self.regions.insert(name, rect);
            }
        }
        Ok(())
    }

    fn validate_layer_name(&self, name: &str, except: Option<usize>) -> Result<()> {
        validate_name(name, "Layer")?;
        ensure!(
            self.layers
                .iter()
                .enumerate()
                .all(|(index, layer)| layer.name != name || Some(index) == except),
            "Layer {name:?} already exists"
        );
        Ok(())
    }

    fn validate_region(&self, [x, y, w, h]: Rect) -> Result<()> {
        ensure!(
            x < self.width
                && y < self.height
                && w > 0
                && h > 0
                && w <= self.width - x
                && h <= self.height - y,
            "Expected [x,y,width,height] inside {}x{} with positive size",
            self.width,
            self.height
        );
        Ok(())
    }

    pub(super) fn validate_layers_and_regions(&self) -> Result<()> {
        ensure!(
            (1..=MAX_LAYERS).contains(&self.layers.len()),
            "Expected 1..={MAX_LAYERS} layers"
        );
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for layer in &self.layers {
            validate_name(&layer.name, "Layer")?;
            ensure!(ids.insert(layer.id), "Duplicate layer id {}", layer.id);
            ensure!(
                names.insert(&layer.name),
                "Duplicate layer {:?}",
                layer.name
            );
            ensure!(
                layer.id < self.next_layer_id,
                "Next layer id must exceed every layer id"
            );
        }
        ensure!(
            self.regions.len() <= MAX_REGIONS,
            "Expected at most {MAX_REGIONS} regions"
        );
        for (name, &rect) in &self.regions {
            validate_name(name, "Region")?;
            self.validate_region(rect)?;
        }
        Ok(())
    }

    pub(super) fn composite(
        &self,
        frame: u32,
        layer_count: usize,
        include_reference: bool,
    ) -> Vec<Rgba8> {
        let mut output = vec![TRANSPARENT; self.area()];
        for layer in &self.layers[..layer_count] {
            if !layer.visible
                || layer.opacity == 0
                || (!include_reference && layer.role == LayerRole::Reference)
            {
                continue;
            }
            if let Some(pixels) = self.cels.get(&(layer.id, frame)) {
                for (destination, source) in output.iter_mut().zip(pixels.iter()) {
                    *destination = blend_pixel(*destination, *source, layer.blend, layer.opacity);
                }
            }
        }
        output
    }

    fn merge_down(&mut self, index: usize) -> Result<()> {
        ensure!(index > 0, "The bottom layer has no layer below it");
        let lower_index = index - 1;
        let upper = &self.layers[index];
        let lower = &self.layers[lower_index];
        ensure!(
            !upper.locked && !lower.locked,
            "Unlock both layers before merging"
        );
        ensure!(
            upper.visible && lower.visible,
            "Both layers must be visible to merge"
        );
        ensure!(
            upper.role == lower.role,
            "Both layers must have the same role to merge"
        );

        let mut merged = BTreeMap::new();
        for frame in 0..self.frames.len() as u32 {
            let below = self.cels.get(&(lower.id, frame));
            let above = self.cels.get(&(upper.id, frame));
            if below.is_none() && above.is_none() {
                continue;
            }

            // Preserve the export and the reference-inclusive preview. A backdrop-dependent
            // blend cannot always be baked into a single normal layer.
            let combined = |backdrop, offset| {
                let low = below.map_or(TRANSPARENT, |pixels| pixels[offset]);
                let high = above.map_or(TRANSPARENT, |pixels| pixels[offset]);
                let blended = blend_pixel(backdrop, low, lower.blend, lower.opacity);
                blend_pixel(blended, high, upper.blend, upper.opacity)
            };
            let pixels: Vec<_> = (0..self.area())
                .map(|offset| combined(TRANSPARENT, offset))
                .collect();
            for include_reference in [false, true] {
                if !include_reference && lower.role == LayerRole::Reference {
                    continue;
                }
                if !self.layers[..lower_index].iter().any(|layer| {
                    layer.visible
                        && layer.opacity > 0
                        && (include_reference || layer.role == LayerRole::Normal)
                        && self.cels.contains_key(&(layer.id, frame))
                }) {
                    continue;
                }

                let backdrop = self.composite(frame, lower_index, include_reference);
                for (offset, (&background, &foreground)) in backdrop.iter().zip(&pixels).enumerate()
                {
                    ensure!(
                        background == TRANSPARENT
                            || blend_pixel(background, foreground, BlendMode::Normal, 255)
                                == combined(background, offset),
                        "Merging layers would change their composite over lower layers in frame {frame}"
                    );
                }
            }
            if pixels.iter().any(|pixel| pixel[3] != 0) {
                merged.insert((lower.id, frame), Arc::new(pixels));
            }
        }

        let (upper, lower) = (upper.id, lower.id);
        self.cels
            .retain(|(layer, _), _| *layer != upper && *layer != lower);
        self.cels.extend(merged);
        self.layers.remove(index);
        self.layers[lower_index].opacity = 255;
        self.layers[lower_index].blend = BlendMode::Normal;
        Ok(())
    }
}

fn validate_name(name: &str, kind: &str) -> Result<()> {
    ensure!(
        (1..=MAX_NAME_BYTES).contains(&name.len())
            && name.trim() == name
            && !name.chars().any(char::is_control),
        "{kind} name must be 1..={MAX_NAME_BYTES} bytes without control characters or surrounding whitespace"
    );
    Ok(())
}
