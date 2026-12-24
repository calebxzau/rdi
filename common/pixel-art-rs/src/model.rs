use crate::{Canvas, Rect, Rgba8};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

/// Immutable per-batch snapshots for cross-canvas operations.
pub type Sources = BTreeMap<String, Canvas>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Item,
    Block,
    Generic,
    UiAtlas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerRole {
    Normal,
    Reference,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendMode {
    Normal,
    Multiply,
    Screen,
    Add,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub id: u32,
    pub name: String,
    pub role: LayerRole,
    pub visible: bool,
    pub locked: bool,
    pub opacity: u8,
    pub blend: BlendMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub duration_ticks: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    pub width: u32,
    pub height: u32,
    pub kind: AssetKind,
    pub layers: Vec<Layer>,
    pub frames: Vec<Frame>,
    pub regions: BTreeMap<String, Rect>,
    pub palette: BTreeMap<String, Rgba8>,
    pub next_layer_id: u32,
    /// (stable layer id, frame index). Missing cels are transparent.
    pub cels: BTreeMap<(u32, u32), Arc<Vec<Rgba8>>>,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub(crate) state: State,
    pub(crate) revision: u64,
    pub(crate) export_path: Option<String>,
    pub(crate) undo: Vec<State>,
    pub(crate) redo: Vec<State>,
}

impl Document {
    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn previous(&self) -> Option<&State> {
        self.undo.last()
    }
    pub fn history_depth(&self) -> (usize, usize) {
        (self.undo.len(), self.redo.len())
    }
    /// The caller chooses the workspace. A project may only suggest a PNG name.
    pub fn export_path(&self) -> Option<&str> {
        self.export_path.as_deref()
    }
    pub fn with_export_path(mut self, name: Option<String>) -> Result<Self> {
        if let Some(raw) = &name {
            ensure!(
                relative_name(raw)?.ends_with(".png"),
                "Expected a relative PNG export_path"
            );
        }
        self.export_path = name;
        Ok(self)
    }

    /// Count shared pixel storage only once. Also budget for history tables and their strings.
    pub fn retained_bytes(&self) -> usize {
        let mut buffers = std::collections::HashSet::new();
        let mut bytes = 0;
        for state in std::iter::once(&self.state)
            .chain(&self.undo)
            .chain(&self.redo)
        {
            bytes += std::mem::size_of::<State>()
                + state.frames.capacity() * std::mem::size_of::<Frame>()
                + state.layers.capacity() * std::mem::size_of::<Layer>()
                + state.cels.len() * 64
                + state
                    .layers
                    .iter()
                    .map(|l| l.name.capacity())
                    .sum::<usize>()
                + state
                    .palette
                    .keys()
                    .chain(state.regions.keys())
                    .map(|s| s.capacity() + 96)
                    .sum::<usize>();
            for pixels in state.cels.values() {
                if buffers.insert(Arc::as_ptr(pixels)) {
                    bytes += pixels.capacity() * std::mem::size_of::<Rgba8>() + 48;
                }
            }
        }
        bytes
    }
}

/// Portable, unambiguous relative paths. The caller must also reject filesystem redirects.
pub fn relative_name(raw: &str) -> Result<&str> {
    ensure!(
        raw.len() <= 240
            && !raw.contains(['\\', ':', '!', '*', '?', '"', '<', '>', '|'])
            && !raw.chars().any(char::is_control),
        "Use a short relative path with / separators"
    );
    for component in raw.split('/') {
        let stem = component
            .split('.')
            .next()
            .unwrap()
            .trim_end()
            .to_ascii_uppercase();
        ensure!(
            !component.is_empty()
                && !component.ends_with(['.', ' '])
                && !matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !["COM", "LPT"].iter().any(|prefix| stem
                    .strip_prefix(prefix)
                    .is_some_and(|s| s.chars().count() == 1 && s.chars().all(char::is_numeric))),
            "Invalid path component"
        );
    }
    Ok(raw)
}
