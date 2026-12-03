use crate::api::model::HostBrief;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
/// The tile grid's inner padding (16px in tile_grid.slint).
pub const PADDING: f32 = 16.0;
/// How often the home 多人房间 tab asks `/host/my` again while it stays on screen (owner, 2026-11-28).
pub const MINE_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Coming back to the tab sooner than this after the last request does not ask again.
pub const MINE_REFRESH_GAP: Duration = Duration::from_secs(5);
#[derive(Default)]
pub struct Hosts {
    pub items: BTreeMap<String, HostBrief>,
    pub next_page: usize,
    pub ended: bool,
}
impl Hosts {
    pub fn merge(&mut self, values: Vec<HostBrief>) {
        for h in values {
            self.items.insert(h.id.clone(), h);
        }
    }
    /// A later `/host/my`: it replaces the playable rooms and keeps the pages of other rooms, so
    /// a room that started, stopped, gained players or was deleted by someone else shows up.
    /// Returns whether anything changed.
    pub fn replace_mine(&mut self, mine: Vec<HostBrief>) -> bool {
        let mut items: BTreeMap<_, _> = self
            .items
            .iter()
            .filter(|(_, host)| !host.playable)
            .map(|(id, host)| (id.clone(), host.clone()))
            .collect();
        for host in mine {
            items.insert(host.id.clone(), host);
        }
        if items == self.items {
            return false;
        }
        self.items = items;
        true
    }
    pub fn page(&mut self, values: Vec<HostBrief>) {
        self.ended = values.is_empty();
        self.next_page += 1;
        // The legacy paginated endpoint returns the rooms outside /host/my.
        for mut host in values {
            host.playable = false;
            self.items.entry(host.id.clone()).or_insert(host);
        }
    }
    pub fn shown(&self, include_other_rooms: bool) -> Vec<&HostBrief> {
        let mut v: Vec<_> = self
            .items
            .values()
            .rev()
            .filter(|h| include_other_rooms || h.playable)
            .collect();
        v.sort_by_key(|h| !h.playable);
        v
    }
}
/// When the home 多人房间 tab asks `/host/my` again: when it comes back on screen (a tab switch, a
/// page closed, the window active again) and every [MINE_POLL_INTERVAL] while it stays there.
#[derive(Default)]
pub struct MineRefresh {
    shown: bool,
    last: Option<Instant>,
}
impl MineRefresh {
    /// Whether to send a request now. `shown` is the tab on screen in an active window; `busy` is
    /// a request still running, whose reply is as fresh as a new one.
    pub fn due(&mut self, shown: bool, busy: bool, now: Instant) -> bool {
        let appeared = shown && !self.shown;
        self.shown = shown;
        if !shown || busy {
            return false;
        }
        self.last.is_none_or(|last| {
            let age = now.saturating_duration_since(last);
            age >= MINE_POLL_INTERVAL || appeared && age >= MINE_REFRESH_GAP
        })
    }
    /// Any `/host/my` request, also the one at sign-in or after creating a room.
    pub fn sent(&mut self, now: Instant) {
        self.last = Some(now);
    }
}
pub fn visible_rows(
    scroll: f32,
    height: f32,
    pitch: f32,
    count: usize,
) -> std::ops::Range<usize> {
    let max_offset = (count as f32 * pitch + 2.0 * PADDING - height).max(0.0);
    let top = (-scroll).clamp(0.0, max_offset) - PADDING;
    let first = (top / pitch).floor().max(0.0) as usize;
    let end = ((top + height) / pitch).ceil().max(0.0) as usize;
    first.min(count)..end.min(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Theme.pitch in theme.slint.
    const PITCH: f32 = 138.0;
    fn host(id: &str, p: bool) -> HostBrief {
        serde_json::from_value(
            serde_json::json!({"_id":id,"name":id,"modpackName":"m","playable":p}),
        )
        .unwrap()
    }
    #[test]
    fn merging_order_filter_and_end() {
        let mut h = Hosts::default();
        h.merge(vec![host("01", true), host("03", false), host("02", true)]);
        h.page(vec![host("02", false), host("04", true)]);
        let ids = |v: Vec<&HostBrief>| v.into_iter().map(|h| h.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(h.shown(true)), ["02", "01", "04", "03"]);
        assert_eq!(ids(h.shown(false)), ["02", "01"]);
        assert_eq!(h.next_page, 1);
        assert!(!h.ended);
        h.page(vec![]);
        assert!(h.ended);
    }
    fn running(id: &str, players: &[&str]) -> HostBrief {
        serde_json::from_value(serde_json::json!({"_id":id,"name":id,"modpackName":"m",
            "status":"STARTED","onlinePlayerIds":players}))
        .unwrap()
    }
    #[test]
    fn replacing_mine_keeps_other_pages_and_drops_gone_rooms() {
        let mut h = Hosts::default();
        h.merge(vec![host("01", true), host("02", true)]);
        h.page(vec![host("09", false)]);
        assert!(!h.replace_mine(vec![host("01", true), host("02", true)]));
        assert!(h.replace_mine(vec![running("02", &["p1"]), host("03", true)]));
        let ids = |v: Vec<&HostBrief>| v.into_iter().map(|h| h.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(h.shown(true)), ["03", "02", "09"]);
        assert_eq!(h.items["02"].status, crate::api::model::HostStatus::Started);
        assert_eq!(h.items["02"].online_player_ids, ["p1"]);
        assert_eq!((h.next_page, h.ended), (1, false));
        // An invite turns an other room into a playable one.
        assert!(h.replace_mine(vec![running("02", &["p1"]), host("03", true), host("09", true)]));
        assert_eq!(ids(h.shown(false)), ["09", "03", "02"]);
    }
    #[test]
    fn mine_refresh_polls_while_shown_and_on_coming_back() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut r = MineRefresh::default();
        r.sent(t0);
        assert!(!r.due(true, false, at(1)));
        assert!(!r.due(true, false, at(29)));
        assert!(!r.due(true, true, at(30)));
        assert!(r.due(true, false, at(30)));
        r.sent(at(30));
        assert!(!r.due(false, false, at(31)));
        // Back within the gap: the last reply is fresh enough.
        assert!(!r.due(true, false, at(33)));
        assert!(!r.due(false, false, at(34)));
        assert!(r.due(true, false, at(36)));
        r.sent(at(36));
        // Hidden: no requests, however long; due again once shown.
        assert!(!r.due(false, false, at(100)));
        assert!(r.due(true, false, at(101)));
        r.sent(at(101));
        // Coming back while a request runs waits for that reply.
        assert!(!r.due(false, false, at(110)));
        assert!(!r.due(true, true, at(110)));
        assert!(!r.due(true, false, at(111)));
        assert!(r.due(true, false, at(131)));
        // Before the first request (still signing in) nothing is due until it is shown.
        let mut fresh = MineRefresh::default();
        assert!(!fresh.due(false, false, t0));
        assert!(fresh.due(true, false, t0));
    }
    #[test]
    fn visible_rows_follow_vertical_scroll_and_clamp_after_resize() {
        assert_eq!(visible_rows(0.0, 434.0, PITCH, 10), 0..4);
        assert_eq!(visible_rows(-154.0, 292.0, PITCH, 10), 1..4);
        assert_eq!(visible_rows(-1380.0, 292.0, PITCH, 3), 1..3);
        assert_eq!(visible_rows(0.0, 434.0, PITCH, 0), 0..0);
    }
}
