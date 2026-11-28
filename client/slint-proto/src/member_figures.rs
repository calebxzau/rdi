//! 2026-11-27: the room page's members as 3D players with their names above them; 2026-11-28 the
//! same figure on 个人信息. A page (`RoomsUi`, `AccountUi`) fills its shared `Slot` (who is shown
//! and how each looks); the render loop in `main.rs` calls each page's `Drawer::draw` before
//! every frame. A figure stands still in a three-quarter view and only turns while the pointer is
//! on it, so a still figure is drawn once.
use crate::{AppWindow, Rooms};
use anyhow::Result;
use rdi_renderer::{
    avatar::{Pose, Renderer, SETTLE_SECONDS},
    scene::player::Appearance,
};
use slint::{ComponentHandle, Model};
use std::{cell::RefCell, collections::HashMap, rc::Rc, time::Instant};

/// The shared renderer, made by `make` on first use.
pub fn renderer<'a>(renderer: &'a mut Option<Renderer>, make: impl FnOnce() -> Result<Renderer>) -> Result<&'a mut Renderer> {
    if renderer.is_none() {
        *renderer = Some(make()?);
    }
    Ok(renderer.as_mut().expect("avatar renderer"))
}

/// The figure image on a member card, in logical pixels (`ui/rooms.slint`).
pub const FIGURE_WIDTH: f32 = 120.;
pub const FIGURE_HEIGHT: f32 = 180.;

/// What a page shares with the render loop.
#[derive(Default)]
pub struct Slot {
    /// Each player's skin and cape; the number changes with every new appearance.
    pub appearances: HashMap<String, (u64, Appearance)>,
    /// Players whose figures are on screen now; empty while the page is hidden.
    pub shown: Vec<String>,
    /// The renderer failed; the page shows heads.
    pub failed: bool,
    /// More frames are wanted: a new appearance or a moving figure.
    pub busy: bool,
}
pub type Figures = Rc<RefCell<Slot>>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Still,
    Turning { since: Instant, from: f32 },
    Settling { since: Instant, from: Pose },
}

/// One figure's motion: still, turning while hovered, then settling back.
#[derive(Debug)]
struct Motion {
    state: State,
    /// The pose of the last frame.
    pose: Pose,
    /// A still figure must be drawn again (new appearance or size).
    stale: bool,
}

impl Default for Motion {
    fn default() -> Self {
        Self { state: State::Still, pose: Pose::STILL, stale: true }
    }
}

impl Motion {
    /// The pose to draw now, or `None` when the last frame still holds.
    fn advance(&mut self, hovered: bool, now: Instant) -> Option<Pose> {
        let seconds = |since: Instant| now.saturating_duration_since(since).as_secs_f64();
        self.state = match (self.state, hovered) {
            (State::Still | State::Settling { .. }, true) => State::Turning { since: now, from: self.pose.turn },
            (State::Turning { .. }, false) => State::Settling { since: now, from: self.pose },
            (State::Settling { since, .. }, false) if seconds(since) >= SETTLE_SECONDS => State::Still,
            (state, _) => state,
        };
        let pose = match self.state {
            State::Turning { since, from } => Pose::walking(from, seconds(since)),
            State::Settling { since, from } => Pose::settling(from, seconds(since)),
            State::Still if self.stale || self.pose != Pose::STILL => Pose::STILL,
            State::Still => return None,
        };
        self.pose = pose;
        self.stale = false;
        Some(pose)
    }

    fn moving(&self) -> bool {
        self.state != State::Still
    }
}

/// The render loop's side of one page: which appearances are uploaded and how each figure moves.
pub struct Drawer {
    /// Keeps this page's renderer keys apart from other pages' and the skin preview's.
    prefix: &'static str,
    /// The figure image in logical pixels.
    width: f32,
    height: f32,
    uploaded: HashMap<String, u64>,
    motions: HashMap<String, Motion>,
    size: (u32, u32),
}

impl Drawer {
    pub fn new(prefix: &'static str, width: f32, height: f32) -> Self {
        Self { prefix, width, height, uploaded: HashMap::new(), motions: HashMap::new(), size: (0, 0) }
    }

    fn key(&self, id: &str) -> String {
        format!("{}:{id}", self.prefix)
    }

    /// The renderer was dropped: everything is uploaded again.
    pub fn reset(&mut self) {
        self.uploaded.clear();
        self.motions.clear();
    }

    /// Uploads new appearances, drops players no longer shown and returns the figures that
    /// changed, for the caller to put on the page. `hovered` is the id under the pointer, or
    /// empty. `make` creates the shared renderer on first use.
    pub fn draw(
        &mut self,
        slot: &mut Slot,
        scale: f32,
        hovered: &str,
        shared: &mut Option<Renderer>,
        make: impl Fn() -> Result<Renderer>,
    ) -> Result<Vec<(String, slint::Image)>> {
        let gone: Vec<String> = self.uploaded.keys().filter(|id| slot.failed || !slot.shown.contains(id)).cloned().collect();
        for id in gone {
            if let Some(renderer) = shared.as_mut() {
                renderer.remove_figure(&self.key(&id));
            }
            self.uploaded.remove(&id);
            self.motions.remove(&id);
        }
        if slot.failed || slot.shown.is_empty() {
            slot.busy = false;
            return Ok(Vec::new());
        }
        let size = ((self.width * scale).round() as u32, (self.height * scale).round() as u32);
        if size != self.size {
            self.size = size;
            self.motions.values_mut().for_each(|m| m.stale = true);
        }
        let now = Instant::now();
        let mut frames = Vec::new();
        for id in &slot.shown {
            let Some((version, appearance)) = slot.appearances.get(id) else { continue };
            let key = self.key(id);
            let motion = self.motions.entry(id.clone()).or_default();
            if self.uploaded.get(id) != Some(version) {
                renderer(shared, &make)?.set_figure(&key, appearance)?;
                self.uploaded.insert(id.clone(), *version);
                motion.stale = true;
            }
            let Some(pose) = motion.advance(hovered == id, now) else { continue };
            if let Some(texture) = renderer(shared, &make)?.render(&key, pose, size.0, size.1)? {
                let image = slint::Image::try_from(texture).map_err(|e| anyhow::anyhow!("3D形象纹理无法交给Slint：{e}"))?;
                frames.push((id.clone(), image));
            }
        }
        slot.busy = self.motions.values().any(Motion::moving);
        Ok(frames)
    }
}

/// Puts drawn member figures into the room page's rows.
pub fn show_members(ui: &AppWindow, frames: Vec<(String, slint::Image)>) {
    if frames.is_empty() {
        return;
    }
    let rows = ui.global::<Rooms>().get_members();
    for i in 0..rows.row_count() {
        let Some(mut row) = rows.row_data(i) else { continue };
        if let Some((_, image)) = frames.iter().find(|(id, _)| row.id.as_str() == id) {
            row.figure = image.clone();
            row.has_figure = true;
            rows.set_row_data(i, row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_still_member_is_drawn_once() {
        let mut motion = Motion::default();
        let now = Instant::now();
        assert_eq!(motion.advance(false, now), Some(Pose::STILL), "the first frame");
        assert_eq!(motion.advance(false, now + Duration::from_secs(1)), None);
        motion.stale = true;
        assert_eq!(motion.advance(false, now + Duration::from_secs(2)), Some(Pose::STILL), "a new size or skin");
        assert!(!motion.moving());
    }

    #[test]
    fn hovering_turns_and_leaving_settles_back() {
        let mut motion = Motion::default();
        let start = Instant::now();
        motion.advance(false, start);
        assert_eq!(motion.advance(true, start), Some(Pose::STILL), "turning starts from the still pose");
        let turned = motion.advance(true, start + Duration::from_secs(1)).expect("turning");
        assert!(turned.turn > Pose::STILL.turn);
        assert!(motion.moving());
        let left = start + Duration::from_secs(1);
        assert_eq!(motion.advance(false, left), Some(turned), "settling starts where the pointer left");
        let back = left + Duration::from_secs_f64(SETTLE_SECONDS);
        assert_eq!(motion.advance(false, back), Some(Pose::STILL));
        assert!(!motion.moving());
        assert_eq!(motion.advance(false, back + Duration::from_secs(1)), None);
    }

    #[test]
    fn hovering_again_while_settling_turns_on_from_there() {
        let mut motion = Motion::default();
        let start = Instant::now();
        motion.advance(true, start);
        motion.advance(true, start + Duration::from_secs(2));
        let settling = motion.advance(false, start + Duration::from_millis(2100)).expect("settling");
        let again = motion.advance(true, start + Duration::from_millis(2100)).expect("turning");
        assert!((again.turn - settling.turn).abs() < 1e-5, "no jump: {settling:?} → {again:?}");
    }
}
