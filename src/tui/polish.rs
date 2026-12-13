//! TUI polish primitives: transient toasts, inline destructive confirmation,
//! scrollable text overlays, view-aware key help, adaptive poll cadence,
//! stable selection keys, and predictable Esc cascade.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;

use super::swimlanes::{LaneEntry, UiView};
use super::theme::{BLUE, GREEN, RED, YELLOW};

pub(super) const TOAST_TTL: Duration = Duration::from_secs(4);
pub(super) const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(120);
pub(super) const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub(super) const INSPECTOR_DEBOUNCE: Duration = Duration::from_millis(60);
const MAX_MEMO_ENTRIES: usize = 256;

/// Memoizes expensive `git show` lookups (commit title/body and diff summary) by
/// ref/sha so arrow-key navigation never blocks the UI thread on repeated subprocesses.
#[derive(Default)]
pub(super) struct InspectorMemo {
    commits: HashMap<String, (Option<String>, String)>,
    diffs: HashMap<String, String>,
}

impl InspectorMemo {
    pub fn get_commit(&self, rev: &str) -> Option<&(Option<String>, String)> {
        self.commits.get(rev)
    }

    pub fn insert_commit(&mut self, rev: String, val: (Option<String>, String)) {
        if self.commits.len() >= MAX_MEMO_ENTRIES {
            self.commits.clear();
        }
        self.commits.insert(rev, val);
    }

    pub fn get_diff(&self, rev: &str) -> Option<&String> {
        self.diffs.get(rev)
    }

    pub fn insert_diff(&mut self, rev: String, diff: String) {
        if self.diffs.len() >= MAX_MEMO_ENTRIES {
            self.diffs.clear();
        }
        self.diffs.insert(rev, diff);
    }
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    Inspect,
    LiveBep,
    Timeline,
    LiveLog,
    FailureCard,
    CopyCommand,
    CopyFolder,
    OpenRex,
    OpenWorktreeShell,
    OpenCommitInRex,
    OpenTrace,
    Retry,
    BumpPriority,
    Cancel,
    DrainOnce,
    TogglePause,
    SwitchView,
    StackDag,
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub label: &'static str,
    pub shortcut: &'static str,
    pub action: ContextAction,
    pub danger: bool,
}

#[derive(Debug, Clone)]
pub struct ContextMenu {
    pub anchor_x: u16,
    pub anchor_y: u16,
    pub title: String,
    pub items: Vec<ContextMenuItem>,
    pub selected: usize,
}

impl ContextMenu {
    pub fn step(&mut self, delta: isize) {
        if !self.items.is_empty() {
            self.selected = self
                .selected
                .saturating_add_signed(delta)
                .min(self.items.len() - 1);
        }
    }

    pub fn selected_action(&self) -> Option<ContextAction> {
        self.items.get(self.selected).map(|item| item.action)
    }

    /// Computes a popup `Rect` anchored near `(anchor_x, anchor_y)`, clamped
    /// inside `bounds` so it never clips off the right or bottom edge.
    pub fn popup_rect(&self, bounds: Rect) -> Rect {
        let max_row = self
            .items
            .iter()
            .map(|i| i.label.len() + i.shortcut.len() + 6)
            .max()
            .unwrap_or(20);
        let desired_w = max_row.max(self.title.len() + 4).clamp(22, 42) as u16;
        let w = desired_w.min(bounds.width);
        let h = (self.items.len() as u16).saturating_add(2).min(bounds.height);
        let max_x = bounds.right().saturating_sub(w);
        let max_y = bounds.bottom().saturating_sub(h);
        let x = self.anchor_x.max(bounds.x).min(max_x);
        let y = self.anchor_y.max(bounds.y).min(max_y);
        Rect::new(x, y, w, h)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickTarget {
    OverviewTab(usize),
    OverviewRow(usize),
    Swimlane { lane: usize, row: Option<usize> },
    ClassicRow(usize),
    MenuItem(usize),
    StackDagRow(usize),
}

pub(super) const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(super) struct ClickMap {
    regions: RefCell<Vec<(Rect, ClickTarget)>>,
    modal: Cell<Rect>,
    last_click: Cell<Option<(Instant, ClickTarget)>>,
}

impl ClickMap {
    pub fn begin_frame(&self) {
        self.regions.borrow_mut().clear();
        self.modal.set(Rect::default());
    }

    pub fn push(&self, rect: Rect, target: ClickTarget) {
        if !rect.is_empty() {
            self.regions.borrow_mut().push((rect, target));
        }
    }

    pub fn set_modal(&self, rect: Rect) {
        self.modal.set(rect);
    }

    pub fn hit(&self, col: u16, row: u16) -> Option<ClickTarget> {
        let pos = Position::new(col, row);
        self.regions
            .borrow()
            .iter()
            .rev()
            .find(|(r, _)| r.contains(pos))
            .map(|(_, t)| *t)
    }

    pub fn is_outside_modal(&self, col: u16, row: u16) -> bool {
        let modal = self.modal.get();
        !modal.is_empty() && !modal.contains(Position::new(col, row))
    }

    pub fn record_click(&self, target: ClickTarget, now: Instant) -> bool {
        let is_double = self
            .last_click
            .get()
            .is_some_and(|(prev_at, prev_target)| {
                prev_target == target
                    && now.saturating_duration_since(prev_at) <= DOUBLE_CLICK_WINDOW
            });
        if is_double {
            self.last_click.set(None);
        } else {
            self.last_click.set(Some((now, target)));
        }
        is_double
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
        ("L  b  S", "Log, bisect, or stack DAG"),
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
    fn context_menu_clamps_to_bounds_and_steps_selection() {
        let mut menu = ContextMenu {
            anchor_x: 75,
            anchor_y: 22,
            title: " api-1 ".into(),
            items: vec![
                ContextMenuItem {
                    label: "Inspect",
                    shortcut: "Enter",
                    action: ContextAction::Inspect,
                    danger: false,
                },
                ContextMenuItem {
                    label: "Retry",
                    shortcut: "r",
                    action: ContextAction::Retry,
                    danger: false,
                },
                ContextMenuItem {
                    label: "Cancel…",
                    shortcut: "x",
                    action: ContextAction::Cancel,
                    danger: true,
                },
            ],
            selected: 0,
        };
        let bounds = Rect::new(0, 0, 80, 24);
        let r = menu.popup_rect(bounds);
        assert!(r.width >= 22 && r.height == 5, "{r:?}");
        assert!(r.right() <= bounds.right(), "{r:?}");
        assert!(r.bottom() <= bounds.bottom(), "{r:?}");

        assert_eq!(menu.selected_action(), Some(ContextAction::Inspect));
        menu.step(1);
        assert_eq!(menu.selected_action(), Some(ContextAction::Retry));
        menu.step(10);
        assert_eq!(menu.selected_action(), Some(ContextAction::Cancel));
        menu.step(-1);
        assert_eq!(menu.selected_action(), Some(ContextAction::Retry));
    }

    #[test]
    fn click_map_hits_regions_detects_double_click_and_modal_backdrop() {
        let map = ClickMap::default();
        map.push(Rect::new(0, 1, 12, 1), ClickTarget::OverviewTab(0));
        map.push(Rect::new(12, 1, 10, 1), ClickTarget::OverviewTab(1));
        map.push(Rect::new(2, 5, 40, 2), ClickTarget::OverviewRow(3));

        assert_eq!(map.hit(5, 1), Some(ClickTarget::OverviewTab(0)));
        assert_eq!(map.hit(15, 1), Some(ClickTarget::OverviewTab(1)));
        assert_eq!(map.hit(10, 6), Some(ClickTarget::OverviewRow(3)));
        assert_eq!(map.hit(50, 6), None);

        let t0 = Instant::now();
        assert!(!map.record_click(ClickTarget::OverviewRow(3), t0));
        assert!(map.record_click(
            ClickTarget::OverviewRow(3),
            t0 + Duration::from_millis(200)
        ));
        // Clicking again after window or on different target is not a double click.
        assert!(!map.record_click(
            ClickTarget::OverviewRow(3),
            t0 + Duration::from_secs(2)
        ));

        // Modal backdrop detection.
        assert!(!map.is_outside_modal(0, 0));
        map.set_modal(Rect::new(10, 5, 40, 12));
        assert!(!map.is_outside_modal(15, 8));
        assert!(map.is_outside_modal(2, 2));
    }

    #[test]
    fn inspector_memo_caches_commits_and_diffs() {
        let mut memo = InspectorMemo::default();
        assert!(memo.get_commit("abc123").is_none());
        assert!(memo.get_diff("abc123").is_none());

        memo.insert_commit("abc123".into(), (Some("feat: fast".into()), "body".into()));
        memo.insert_diff("abc123".into(), "+1 -0".into());

        assert_eq!(
            memo.get_commit("abc123"),
            Some(&(Some("feat: fast".into()), "body".into()))
        );
        assert_eq!(memo.get_diff("abc123").map(String::as_str), Some("+1 -0"));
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
