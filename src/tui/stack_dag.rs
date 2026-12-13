//! Full Stack & Dependency DAG overlay (`S`): unifies worktree `--from`/`--after`
//! stacks and merge-queue `--after` dependencies into one navigable tree modal.

use std::collections::{HashMap, HashSet};

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::core::state::ItemState;
use crate::engine::wt::LeaseState;

use super::theme::*;
use super::{AppState, SelectableRow};

#[derive(Debug, Clone)]
pub(super) struct StackDagRow {
    pub key: String,
    pub item_id: Option<String>,
    pub lease_name: Option<String>,
    pub prefix: String,
    pub glyph: &'static str,
    pub color: Color,
    pub name: String,
    pub status: String,
    pub meta: String,
}

#[derive(Debug, Clone)]
struct DagEntry {
    key: String,
    item_id: Option<String>,
    lease_name: Option<String>,
    parents: Vec<String>,
    glyph: &'static str,
    color: Color,
    name: String,
    status: String,
    meta: String,
}

/// Builds a unified, topologically ordered tree of active worktrees and queue
/// submissions connected by `--from` and `--after` edges.
pub(super) fn build_rows(app: &AppState) -> Vec<StackDagRow> {
    let mut entries: Vec<DagEntry> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut alias_to_key: HashMap<String, String> = HashMap::new();

    // 1. Add active/failed/recent queue items first so submitted leases merge cleanly.
    for it in app.queue.items.iter().filter(|i| {
        !i.state.is_terminal()
            || i.state.is_active_failure()
            || (i.state == ItemState::Landed
                && app.queue.items.iter().any(|child| {
                    !child.state.is_terminal()
                        && child.after.iter().any(|d| d == &i.id || d == &i.slug)
                }))
    }) {
        let key = format!("item:{}", it.id);
        let (glyph, color, status) = match &it.state {
            ItemState::Testing => (live_spinner(), BLUE, "verifying".to_string()),
            ItemState::Queued => {
                if !it.after.is_empty() {
                    ("○", YELLOW, format!("waiting on {}", it.after.join(", ")))
                } else {
                    ("○", YELLOW, "queued".to_string())
                }
            }
            ItemState::Quarantined(_) => ("✗", RED, "failed".to_string()),
            ItemState::Landed => ("✓", GREEN, "landed".to_string()),
        };
        let mut meta_parts = Vec::new();
        if let Some(ref o) = it.submitted_by {
            meta_parts.push(o.clone());
        }
        if let Some(ref l) = it.lease_id {
            if let Some(dirty) = app.lease_dirty.get(l).copied().filter(|&d| d > 0) {
                meta_parts.push(format!("{dirty} dirty"));
            }
        }
        let idx = entries.len();
        by_key.insert(key.clone(), idx);
        alias_to_key.insert(it.id.clone(), key.clone());
        alias_to_key.insert(it.slug.clone(), key.clone());
        if let Some(ref l) = it.lease_id {
            alias_to_key.insert(l.clone(), key.clone());
        }
        entries.push(DagEntry {
            key,
            item_id: Some(it.id.clone()),
            lease_name: it.lease_id.clone(),
            parents: it.after.clone(),
            glyph,
            color,
            name: it.branch.clone(),
            status,
            meta: meta_parts.join(" · "),
        });
    }

    // 2. Merge or add live leased worktrees.
    for node in app
        .dag
        .nodes
        .iter()
        .filter(|n| n.state != LeaseState::Reaped && !n.landed)
    {
        if let Some(existing_key) = node
            .submitted_item_id
            .as_ref()
            .and_then(|id| alias_to_key.get(id))
            .or_else(|| alias_to_key.get(&node.name))
            .cloned()
        {
            if let Some(&idx) = by_key.get(&existing_key) {
                let e = &mut entries[idx];
                if e.lease_name.is_none() {
                    e.lease_name = Some(node.name.clone());
                }
                for p in node.from.iter().chain(node.deps.iter()) {
                    if !e.parents.contains(p) {
                        e.parents.push(p.clone());
                    }
                }
                if let Some(ref slot) = node.slot {
                    if !e.meta.contains(slot) {
                        if !e.meta.is_empty() {
                            e.meta.push_str(" · ");
                        }
                        e.meta.push_str(slot);
                    }
                }
            }
            continue;
        }
        let key = format!("wt:{}", node.name);
        let (glyph, color, status) = if node.state == LeaseState::Claimable || node.expired {
            ("!", YELLOW, "claimable".to_string())
        } else if !node.from.is_empty() {
            ("○", CYAN, format!("from {}", node.from.join(", ")))
        } else {
            ("○", CYAN, "worktree".to_string())
        };
        let mut meta_parts = Vec::new();
        if let Some(ref slot) = node.slot {
            meta_parts.push(slot.clone());
        }
        if let Some(dirty) = app.lease_dirty.get(&node.name).copied().filter(|&d| d > 0) {
            meta_parts.push(format!("{dirty} dirty"));
        }
        if let Some(ref o) = node.owner {
            meta_parts.push(o.clone());
        }
        let mut parents = node.from.clone();
        for d in &node.deps {
            if !parents.contains(d) {
                parents.push(d.clone());
            }
        }
        let idx = entries.len();
        by_key.insert(key.clone(), idx);
        alias_to_key.insert(node.name.clone(), key.clone());
        entries.push(DagEntry {
            key,
            item_id: None,
            lease_name: Some(node.name.clone()),
            parents,
            glyph,
            color,
            name: node
                .meta
                .goal
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&node.name)
                .to_string(),
            status,
            meta: meta_parts.join(" · "),
        });
    }

    // 3. Build parent -> children adjacency list (resolved through alias_to_key).
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut has_parent: HashSet<String> = HashSet::new();
    for e in &entries {
        if let Some(parent_key) = e
            .parents
            .iter()
            .find_map(|p| alias_to_key.get(p))
            .filter(|pk| *pk != &e.key)
            .cloned()
        {
            children.entry(parent_key).or_default().push(e.key.clone());
            has_parent.insert(e.key.clone());
        }
    }

    // 4. DFS from roots (and any cycle remainders) to emit tree lines.
    let mut out = Vec::new();
    let mut visited = HashSet::new();
    let roots: Vec<String> = entries
        .iter()
        .filter(|e| !has_parent.contains(&e.key))
        .map(|e| e.key.clone())
        .collect();
    for r in roots {
        emit_tree(&r, "", true, 0, &entries, &by_key, &children, &mut visited, &mut out);
    }
    // Emit any remaining nodes that were part of a cycle.
    for e in &entries {
        if !visited.contains(&e.key) {
            emit_tree(
                &e.key,
                "",
                true,
                0,
                &entries,
                &by_key,
                &children,
                &mut visited,
                &mut out,
            );
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn emit_tree(
    key: &str,
    indent: &str,
    is_last: bool,
    depth: usize,
    entries: &[DagEntry],
    by_key: &HashMap<String, usize>,
    children: &HashMap<String, Vec<String>>,
    visited: &mut HashSet<String>,
    out: &mut Vec<StackDagRow>,
) {
    if !visited.insert(key.to_string()) {
        return;
    }
    let Some(&idx) = by_key.get(key) else {
        return;
    };
    let e = &entries[idx];
    let prefix = if depth == 0 {
        String::new()
    } else if is_last {
        format!("{indent}└─ ")
    } else {
        format!("{indent}├─ ")
    };
    out.push(StackDagRow {
        key: e.key.clone(),
        item_id: e.item_id.clone(),
        lease_name: e.lease_name.clone(),
        prefix,
        glyph: e.glyph,
        color: e.color,
        name: e.name.clone(),
        status: e.status.clone(),
        meta: e.meta.clone(),
    });
    if let Some(kids) = children.get(key) {
        let next_indent = if depth == 0 {
            String::new()
        } else if is_last {
            format!("{indent}   ")
        } else {
            format!("{indent}│  ")
        };
        for (i, kid) in kids.iter().enumerate() {
            emit_tree(
                kid,
                &next_indent,
                i + 1 == kids.len(),
                depth + 1,
                entries,
                by_key,
                children,
                visited,
                out,
            );
        }
    }
}

pub(super) fn render(f: &mut Frame<'_>, area: Rect, app: &AppState) {
    let rows = build_rows(app);
    app.click_map.set_modal(area);
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(PURPLE))
        .style(Style::default().bg(SURFACE_0).fg(WHITE))
        .title(Span::styled(
            format!(
                " Stack & Dependency DAG ({}) [↑↓ nav · Enter jump · S / Esc close] ",
                rows.len()
            ),
            Style::default().fg(PURPLE).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);

    if rows.is_empty() {
        f.render_widget(
            Paragraph::new("  No active worktrees or queued submissions.")
                .style(Style::default().fg(GRAY))
                .block(block),
            area,
        );
        return;
    }

    let sel = app.stack_dag_selected.min(rows.len() - 1);
    let height = inner.height as usize;
    let start = if sel < height {
        0
    } else {
        (sel - height / 2).min(rows.len().saturating_sub(height))
    };

    let mut lines = Vec::new();
    for (vis_idx, (idx, row)) in rows.iter().enumerate().skip(start).take(height).enumerate() {
        let is_sel = idx == sel;
        let y = inner.y.saturating_add(vis_idx as u16);
        if y < inner.bottom() && inner.width > 0 {
            app.click_map.push(
                Rect::new(inner.x, y, inner.width, 1),
                super::polish::ClickTarget::StackDagRow(idx),
            );
        }
        let marker = if is_sel { "▸ " } else { "  " };
        let mut spans = vec![
            Span::styled(marker, Style::default().fg(CYAN).add_modifier(Modifier::BOLD)),
            Span::styled(row.prefix.clone(), Style::default().fg(GRAY)),
            Span::styled(format!("{} ", row.glyph), Style::default().fg(row.color)),
            Span::styled(
                format!("{:<22} ", row.name),
                Style::default()
                    .fg(if is_sel { WHITE } else { OFF_WHITE })
                    .add_modifier(if is_sel { Modifier::BOLD } else { Modifier::empty() }),
            ),
            Span::styled(format!("{:<24} ", row.status), Style::default().fg(row.color)),
            Span::styled(row.meta.clone(), Style::default().fg(GRAY)),
        ];
        let mut line = Line::from(std::mem::take(&mut spans));
        if is_sel {
            line = line.style(Style::default().bg(SELECTION_BG));
        }
        lines.push(line);
    }

    let _ = app.overlay_scroll.record(area, height, rows.len());
    f.render_widget(Paragraph::new(lines).block(block), area);
}

pub(super) fn select_current_in_dag(app: &mut AppState) {
    let rows = build_rows(app);
    let cur_key = match app.current_row() {
        Some(SelectableRow::Item(it)) => Some(format!("item:{}", it.id)),
        Some(SelectableRow::Stack(n)) => Some(format!("wt:{}", n.name)),
        None => None,
    };
    if let Some(k) = cur_key {
        if let Some(pos) = rows
            .iter()
            .position(|r| r.key == k || r.lease_name.as_deref().map(|n| format!("wt:{n}")) == Some(k.clone()))
        {
            app.stack_dag_selected = pos;
            return;
        }
    }
    app.stack_dag_selected = 0;
}
