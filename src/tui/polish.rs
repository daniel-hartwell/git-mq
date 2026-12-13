//! TUI polish primitives: transient toasts, inline destructive confirmation,
//! scrollable text overlays, view-aware key help, adaptive poll cadence,
//! stable selection keys, and predictable Esc cascade.

use std::cell::Cell;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;

use super::swimlanes::{LaneEntry, UiView};
use super::theme::{BLUE, GREEN, RED, YELLOW};

pub(super) const TOAST_TTL: Duration = Duration::from_secs(4);
pub(super) const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(120);
pub(super) const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Ok,
    Warn,
    Err,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub kind: ToastKind,
    pub msg: String,
    pub created_at: Instant,
}

impl Toast {
    pub fn new(kind: ToastKind, msg: impl Into<String>) -> Self {
        Self {
            kind,
            msg: msg.into(),
            created_at: Instant::now(),
        }
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.created_at) >= TOAST_TTL
    }

    pub fn badge(&self) -> &'static str {
        match self.kind {
            ToastKind::Info => " INFO ",
            ToastKind::Ok => " OK ",
            ToastKind::Warn => " WARN ",
            ToastKind::Err => " ERR ",
        }
    }

    pub fn color(&self) -> Color {
        match self.kind {
            ToastKind::Info => BLUE,
            ToastKind::Ok => GREEN,
            ToastKind::Warn => YELLOW,
            ToastKind::Err => RED,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingConfirm {
    pub item_id: String,
    pub stacked_dependents: usize,
}

impl PendingConfirm {
    pub fn prompt(&self) -> String {
        if self.stacked_dependents > 0 {
            format!(
                "Cancel {} (+{} stacked)? [y/N]",
                self.item_id, self.stacked_dependents
            )
        } else {
            format!("Cancel {}? [y/N]", self.item_id)
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct OverlayViewport {
    pub panel: Rect,
    pub height: usize,
    pub total: usize,
    pub offset: usize,
}

#[derive(Default)]
pub(super) struct OverlayScroll {
    pub view: Cell<OverlayViewport>,
}

impl OverlayScroll {
    pub fn begin_frame(&self) {
        let cur = self.view.get();
        self.view.set(OverlayViewport {
            panel: Rect {
                height: 0,
                ..cur.panel
            },
            ..cur
        });
    }

    pub fn reset(&self) {
        self.view.set(OverlayViewport::default());
    }

    pub fn record(&self, panel: Rect, height: usize, total: usize) -> usize {
        let cur = self.view.get();
        let max_off = total.saturating_sub(height);
        let offset = cur.offset.min(max_off);
        self.view.set(OverlayViewport {
            panel,
            height,
            total,
            offset,
        });
        offset
    }

    pub fn handle_key(&self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        let mut cur = self.view.get();
        if cur.panel.is_empty() {
            return false;
        }
        let max_off = cur.total.saturating_sub(cur.height);
        let half = (cur.height / 2).max(1);
        cur.offset = match (code, modifiers.contains(KeyModifiers::CONTROL)) {
            (KeyCode::Up | KeyCode::Char('k'), false) => cur.offset.saturating_sub(1),
            (KeyCode::Down | KeyCode::Char('j'), false) => (cur.offset + 1).min(max_off),
            (KeyCode::PageUp, _) => cur.offset.saturating_sub(cur.height.max(1)),
            (KeyCode::PageDown, _) => (cur.offset + cur.height.max(1)).min(max_off),
            (KeyCode::Char('u'), true) => cur.offset.saturating_sub(half),
            (KeyCode::Char('d'), true) => (cur.offset + half).min(max_off),
            (KeyCode::Home | KeyCode::Char('g'), false) => 0,
            (KeyCode::End | KeyCode::Char('G'), false) => max_off,
            _ => return false,
        };
        self.view.set(cur);
        true
    }

    pub fn handle_wheel(&self, mouse: MouseEvent) -> bool {
        let mut cur = self.view.get();
        if cur.panel.is_empty() || !cur.panel.contains(Position::new(mouse.column, mouse.row)) {
            return false;
        }
        let max_off = cur.total.saturating_sub(cur.height);
        let step = cur.height.clamp(1, 3);
        cur.offset = match mouse.kind {
            MouseEventKind::ScrollUp => cur.offset.saturating_sub(step),
            MouseEventKind::ScrollDown => (cur.offset + step).min(max_off),
            _ => return false,
        };
        self.view.set(cur);
        true
    }

    pub fn position_label(&self) -> Option<String> {
        let cur = self.view.get();
        if cur.total <= cur.height || cur.height == 0 {
            return None;
        }
        if cur.height == 1 {
            Some(format!("{} / {}", cur.offset + 1, cur.total))
        } else {
            let end = (cur.offset + cur.height).min(cur.total);
            Some(format!("{}–{} / {}", cur.offset + 1, end, cur.total))
        }
    }
}

pub(super) fn lane_entry_key(entry: &LaneEntry) -> String {
    match entry {
        LaneEntry::Item(i) => format!("item:{}", i.id),
        LaneEntry::Worktree(n, _) => format!("wt:{}", n.name),
        LaneEntry::Extra(e) => format!("extra:{}", e.path),
        LaneEntry::Card(c) => format!("card:{}", c.id),
    }
}

pub(super) fn key_help_entries(view: UiView, read_only: bool) -> Vec<(&'static str, &'static str)> {
    let mut entries = Vec::new();
    match view {
        UiView::Overview => {
            entries.extend([
                ("1–5", "Choose section"),
                ("← →  h l", "Jump between stages"),
                ("g", "Live or latest submission"),
                ("i", "Expand details"),
            ]);
        }
        UiView::Swimlanes => {
            entries.extend([
                ("← →  h l", "Switch swimlane"),
                ("↑ ↓  j k", "Move across non-empty lanes"),
            ]);
        }
        UiView::Classic => {
            entries.push(("↑ ↓  j k", "Move selection"));
        }
    }
    if view == UiView::Overview {
        entries.push(("↑ ↓  j k", "Move selection"));
        entries.push(("Home End", "First or last"));
    }
    entries.extend([
        ("/  Esc", "Filter or unwind layer"),
        ("Enter", "Inspect selection"),
        ("Tab", "Cycle open inspector"),
        ("B  t", "Batch BEP or timeline"),
        ("PgUp PgDn", "Scroll BEP / overlay (g/G, ^u/^d)"),
        ("L  b", "Log or bisect tree"),
        ("f  D", "Failure or decisions"),
        ("y  Y", "Copy command or folder"),
        ("o  O", "Rex or trace viewer"),
        ("v", "Switch layout (Overview/Lanes/Classic)"),
        ("?", "Toggle this help"),
        ("q", "Quit"),
    ]);
    if !read_only {
        entries.extend([
            ("p  d", "Pause/resume or drain batch"),
            ("r  P", "Retry or bump priority"),
            ("x", "Cancel submission (with confirm)"),
        ]);
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::swimlanes::UiView;

    #[test]
    fn toast_expires_after_ttl() {
        let mut toast = Toast::new(ToastKind::Ok, "Re-enqueued feat-1");
        let t0 = toast.created_at;
        assert!(!toast.is_expired(t0 + Duration::from_secs(3)));
        assert!(toast.is_expired(t0 + TOAST_TTL + Duration::from_millis(1)));
        toast.created_at = t0;
        assert_eq!(toast.badge(), " OK ");
    }

    #[test]
    fn pending_confirm_prompt_includes_stacked_count() {
        let single = PendingConfirm {
            item_id: "feat-a".into(),
            stacked_dependents: 0,
        };
        assert!(single.prompt().contains("feat-a"));
        assert!(single.prompt().contains("[y/N]"));
        assert!(!single.prompt().contains("stacked"));

        let stacked = PendingConfirm {
            item_id: "feat-a".into(),
            stacked_dependents: 2,
        };
        assert!(stacked.prompt().contains("feat-a"));
        assert!(stacked.prompt().contains("+2 stacked"));
        assert!(stacked.prompt().contains("[y/N]"));
    }

    #[test]
    fn overlay_scroll_supports_keys_half_page_bounds_and_wheel() {
        let scroll = OverlayScroll::default();
        let panel = Rect::new(4, 2, 70, 12);
        assert_eq!(scroll.record(panel, 10, 50), 0);
        assert_eq!(scroll.position_label().as_deref(), Some("1–10 / 50"));

        assert!(scroll.handle_key(KeyCode::Char('j'), KeyModifiers::NONE));
        assert_eq!(scroll.record(panel, 10, 50), 1);

        assert!(scroll.handle_key(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(scroll.record(panel, 10, 50), 6);

        assert!(scroll.handle_key(KeyCode::Char('G'), KeyModifiers::SHIFT));
        assert_eq!(scroll.record(panel, 10, 50), 40);
        assert_eq!(scroll.position_label().as_deref(), Some("41–50 / 50"));

        assert!(scroll.handle_key(KeyCode::Char('g'), KeyModifiers::NONE));
        assert_eq!(scroll.record(panel, 10, 50), 0);

        let wheel_down = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        assert!(scroll.handle_wheel(wheel_down));
        assert_eq!(scroll.record(panel, 10, 50), 3);

        // Wheel outside panel is ignored.
        let outside = MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert!(!scroll.handle_wheel(outside));
    }

    #[test]
    fn lane_entry_key_is_stable_and_distinct() {
        use crate::tui::{ExtraKind, ExtraWorktree};
        let extra = ExtraWorktree {
            name: "wt-slot-1".into(),
            path: "/tmp/wt-slot-1".into(),
            branch: None,
            head: "deadbeef".into(),
            kind: ExtraKind::Parked,
            dirty: 0,
        };
        assert_eq!(lane_entry_key(&LaneEntry::Extra(extra)), "extra:/tmp/wt-slot-1");
    }

    #[test]
    fn key_help_entries_cover_all_views_and_respect_read_only() {
        for view in [UiView::Overview, UiView::Swimlanes, UiView::Classic] {
            let rw = key_help_entries(view, false);
            let ro = key_help_entries(view, true);
            assert!(rw.iter().any(|(k, _)| k.contains('?')));
            assert!(rw.iter().any(|(k, _)| k.contains('v')));
            assert!(rw.iter().any(|(k, _)| k.contains('x')));
            assert!(!ro.iter().any(|(k, _)| k.contains('x')));
        }
    }
}
