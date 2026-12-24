use std::collections::BTreeMap;

use anyhow::{Error, Result, anyhow, ensure};
use serde_json::Value;

use crate::{Canvas, Changes, Palette, Rect, Rgba8, parse_color};

pub(super) const TRANSPARENT: Rgba8 = [0; 4];
pub(super) const MAX_SIDE: u32 = 512;
pub(super) const MAX_PALETTE_KEYS: usize = 64;
pub(super) const MAX_OPS: usize = 128;

impl Canvas {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        ensure!(
            (1..=MAX_SIDE).contains(&width) && (1..=MAX_SIDE).contains(&height),
            "Canvas width and height must each be 1..={MAX_SIDE}"
        );
        Ok(Self {
            width,
            height,
            pixels: vec![TRANSPARENT; (width * height) as usize],
            palette: Default::default(),
            revision: 0,
        })
    }

    /// Apply a palette update and drawing operations as a single revision.
    pub fn edit(&mut self, revision: u64, palette: &Palette, ops: &[Value]) -> Result<Changes> {
        ensure!(
            revision == self.revision,
            "Stale revision {revision}. Current revision is {}",
            self.revision
        );
        ensure!(
            (1..=MAX_OPS).contains(&ops.len()),
            "Expected 1..={MAX_OPS} ops"
        );
        let revision = revision
            .checked_add(1)
            .ok_or_else(|| anyhow!("Canvas revision limit reached"))?;
        let mut next = self.clone();
        merge_palette(&mut next.palette, palette)?;
        for (index, op) in ops.iter().enumerate() {
            next.apply_operation(op)
                .map_err(|error| operation_error(index, error))?;
        }

        let (changed_pixels, changed_bbox) = self.pixel_changes(&next);
        next.revision = revision;
        *self = next;
        Ok(Changes {
            revision,
            changed_pixels,
            changed_bbox,
        })
    }

    pub(super) fn resolve_color(&self, value: &str) -> Result<Rgba8> {
        if valid_palette_key(value) {
            self.palette
                .get(value)
                .copied()
                .ok_or_else(|| anyhow!("Unknown palette key '{value}'"))
        } else {
            parse_color(value)
        }
    }

    pub(super) fn index(&self, x: u32, y: u32) -> usize {
        (y * self.width + x) as usize
    }

    pub(super) fn checked_index(&self, x: u32, y: u32) -> Result<usize> {
        ensure!(
            x < self.width && y < self.height,
            "Point [{x},{y}] is outside the {}x{} canvas",
            self.width,
            self.height
        );
        Ok(self.index(x, y))
    }

    pub(super) fn pixel_changes(&self, next: &Self) -> (usize, Option<Rect>) {
        let mut changed = 0;
        let (mut left, mut top) = (self.width, self.height);
        let (mut right, mut bottom) = (0, 0);
        for (index, (before, after)) in self.pixels.iter().zip(&next.pixels).enumerate() {
            if before != after {
                changed += 1;
                let x = index as u32 % self.width;
                let y = index as u32 / self.width;
                left = left.min(x);
                top = top.min(y);
                right = right.max(x);
                bottom = bottom.max(y);
            }
        }
        let bbox = (changed != 0).then(|| [left, top, right - left + 1, bottom - top + 1]);
        (changed, bbox)
    }
}

pub(super) fn merge_palette(
    current: &mut BTreeMap<String, Rgba8>,
    palette: &Palette,
) -> Result<()> {
    ensure!(
        palette.len() <= MAX_PALETTE_KEYS,
        "Palette may contain up to {MAX_PALETTE_KEYS} keys"
    );
    for (key, value) in palette {
        ensure!(
            valid_palette_key(key),
            "Palette keys must be 1..=16 ASCII letters, digits or underscores. 'transparent' is reserved"
        );
        let color = parse_color(value).map_err(|error| anyhow!("Palette key {key}: {error}"))?;
        current.insert(key.clone(), color);
    }
    ensure!(
        current.len() <= MAX_PALETTE_KEYS,
        "Palette may contain up to {MAX_PALETTE_KEYS} keys after merging"
    );
    Ok(())
}

pub(super) fn valid_palette_key(key: &str) -> bool {
    (1..=16).contains(&key.len())
        && key != "transparent"
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(super) fn operation_error(index: usize, error: Error) -> Error {
    let mut message = format!("{error:#}");
    if let Some((end, _)) = message.char_indices().nth(240) {
        message.truncate(end);
        message.push('…');
    }
    anyhow!("ops[{index}]: {message}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn canvas_dimensions_are_bounded_and_pixels_start_transparent() {
        let canvas = Canvas::new(1, 256).unwrap();
        assert_eq!(canvas.revision(), 0);
        assert_eq!(canvas.pixels(), &[TRANSPARENT; 256]);
        for (width, height) in [(0, 1), (1, 0), (1, 513), (u32::MAX, 1)] {
            assert!(Canvas::new(width, height).is_err());
        }
    }

    #[test]
    fn batch_rolls_back_palette_and_pixels_at_first_error() {
        let mut canvas = Canvas::new(2, 2).unwrap();
        let palette = Palette::from([("shade".into(), "#AABBCC/80".into())]);
        let error = canvas
            .edit(
                0,
                &palette,
                &[
                    json!({"op":"set","points":[[0,0,"shade"]]}),
                    json!({"op":"set","points":[[1,1,"shade"],[2,1,"shade"]]}),
                    json!({"op":"unknown"}),
                ],
            )
            .unwrap_err();
        assert!(error.to_string().starts_with("ops[1]: Point [2,1]"));
        assert_eq!(canvas.pixels(), &[TRANSPARENT; 4]);
        assert!(canvas.palette().is_empty());
        assert_eq!(canvas.revision(), 0);
    }

    #[test]
    fn reports_net_pixel_changes_and_rejects_stale_revisions() {
        let mut canvas = Canvas::new(4, 3).unwrap();
        let palette = Palette::from([("accent_1".into(), "#AABBCC/80".into())]);
        let changes = canvas.edit(0, &palette, &[
            json!({"op":"set","points":[[0,0,"accent_1"],[1,1,"accent_1"],[3,2,"accent_1"]]}),
            json!({"op":"clear","region":[0,0,1,1]}),
        ]).unwrap();
        assert_eq!(changes.revision, 1);
        assert_eq!(changes.changed_pixels, 2);
        assert_eq!(changes.changed_bbox, Some([1, 1, 3, 2]));
        assert_eq!(canvas.pixels()[0], TRANSPARENT);
        assert_eq!(canvas.pixels()[5], [0xAA, 0xBB, 0xCC, 0x80]);

        let noop = [json!({"op":"set","points":[[3,2,"accent_1"]]})];
        assert!(canvas.edit(0, &Palette::new(), &noop).is_err());
        let changes = canvas.edit(1, &Palette::new(), &noop).unwrap();
        assert_eq!(changes.revision, 2);
        assert_eq!(changes.changed_pixels, 0);
        assert_eq!(changes.changed_bbox, None);
    }

    #[test]
    fn validates_palette_and_batch_limits_before_committing() {
        let mut canvas = Canvas::new(1, 1).unwrap();
        let clear = json!({"op":"clear"});
        let ops = [clear.clone()];
        let palette = (0..64)
            .map(|i| (format!("c{i}"), "#001122".into()))
            .collect();
        canvas.edit(0, &palette, &vec![clear.clone(); 128]).unwrap();
        for (key, value) in [
            ("extra", "#001122"),
            ("transparent", "#001122"),
            ("é", "#001122"),
            ("c0", "c1"),
            ("c0", "#001122/0.5"),
        ] {
            let update = Palette::from([(key.into(), value.into())]);
            assert!(canvas.edit(1, &update, &ops).is_err());
        }
        assert!(canvas.edit(1, &Palette::new(), &[]).is_err());
        assert!(canvas.edit(1, &Palette::new(), &vec![clear; 129]).is_err());
        assert_eq!(canvas.palette().len(), 64);
        assert_eq!(canvas.revision(), 1);
    }
}
