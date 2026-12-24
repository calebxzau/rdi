//! Deterministic editing of RGBA8 documents. Coordinates start at the top left.
//! Rectangles are [x, y, width, height] and exclude the right and bottom edges.
mod animation;
mod canvas;
mod color;
mod drawing;
mod engine;
mod gui;
mod inspect;
mod model;
mod ops;
mod png;
mod reference;
mod storage;
mod views;

use std::collections::BTreeMap;

pub use animation::{animation_view, export_animation};
pub use color::{Rgba8, color_text, parse_color};
pub use engine::blend_pixel;
pub use inspect::{grid, meta, sample};
pub use model::*;
pub use png::{encode_png, preview};
pub use reference::{
    MAX_REFERENCE_BYTES, archive_image, decode_reference, extract_palette, reference_meta,
};
pub use storage::{decode_project, encode_project};
pub use views::view;

pub type Rect = [u32; 4];
pub type Palette = BTreeMap<String, String>;

#[derive(Debug, Clone)]
pub struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<Rgba8>,
    palette: BTreeMap<String, Rgba8>,
    revision: u64,
}

#[derive(Debug, serde::Serialize)]
pub struct Changes {
    pub revision: u64,
    pub changed_pixels: usize,
    pub changed_bbox: Option<Rect>,
}

impl Canvas {
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn pixels(&self) -> &[Rgba8] {
        &self.pixels
    }
    pub fn palette(&self) -> &BTreeMap<String, Rgba8> {
        &self.palette
    }
    pub fn region(&self, rect: Option<Rect>) -> anyhow::Result<Rect> {
        let [x, y, w, h] = rect.unwrap_or([0, 0, self.width, self.height]);
        anyhow::ensure!(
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
        Ok([x, y, w, h])
    }

    /// Build a pixel view for imported images or rendered layers.
    pub fn from_pixels(width: u32, height: u32, pixels: Vec<Rgba8>) -> anyhow::Result<Self> {
        anyhow::ensure!(
            width > 0
                && height > 0
                && width <= 4096
                && height <= 4096
                && pixels.len() == (width * height) as usize,
            "Invalid pixel buffer size"
        );
        Ok(Self {
            width,
            height,
            pixels,
            palette: Default::default(),
            revision: 0,
        })
    }
}

fn apply_draw(
    canvas: &mut Canvas,
    op: &serde_json::Value,
    sources: &Sources,
) -> anyhow::Result<()> {
    match op["op"].as_str().unwrap_or("") {
        "ellipse" | "outline" | "wrap_shift" | "move_region" | "rotate" | "blit"
        | "replace_color" => drawing::draw(canvas, op, sources),
        "bevel_rect" | "repeat_grid" | "nine_slice" => gui::draw(canvas, op, sources),
        _ => canvas.apply_operation(op),
    }
}
