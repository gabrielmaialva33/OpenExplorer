//! Left navigation sidebar customization: section order, visibility, collapse state, unified
//! `Places` order, independent Local vs. Cloud space bar toggles, floating draggable Customize
//! panel with live sliding preview, and direct click-and-drag reordering in the sidebar.

use std::collections::HashSet;
use std::path::PathBuf;

use openexplorer_i18n::t;
use rune::{Color, Cursor, Drag, El, KeyEvent, Phase, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit, MenuItem};
use serde::{Deserialize, Serialize};

use crate::actions::Act;
use crate::{MainTab, State, icons, layout, ui};

/// Logical sections of the left navigation sidebar, customizable in order and visibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SidebarSection {
    Places,
    Recent,
    Storage,
    Clouds,
    System,
    Tests,
    #[serde(other)]
    Unknown,
}

impl SidebarSection {
    /// Default top-to-bottom section order.
    pub const ALL: [SidebarSection; 6] = [
        SidebarSection::Places,
        SidebarSection::Recent,
        SidebarSection::Storage,
        SidebarSection::Clouds,
        SidebarSection::System,
        SidebarSection::Tests,
    ];

    /// Stable identifier used in element keys.
    pub fn key(self) -> &'static str {
        match self {
            SidebarSection::Places => "places",
            SidebarSection::Recent => "recent",
            SidebarSection::Storage => "storage",
            SidebarSection::Clouds => "clouds",
            SidebarSection::System => "system",
            SidebarSection::Tests => "tests",
            SidebarSection::Unknown => "unknown",
        }
    }

    /// Localized section title shown in headers and the Customize sidebar panel.
    pub fn label(self) -> &'static str {
        match self {
            SidebarSection::Places => t!("sidebar.places"),
            SidebarSection::Recent => t!("sidebar.recent_files"),
            SidebarSection::Storage => t!("sidebar.storage"),
            SidebarSection::Clouds => t!("sidebar.cloud_accounts"),
            SidebarSection::System if cfg!(windows) => t!("sidebar.this_pc_and_network"),
            SidebarSection::System => t!("common.this_pc"),
            SidebarSection::Tests => t!("tree.tests"),
            SidebarSection::Unknown => "",
        }
    }
}

/// Persisted left navigation sidebar configuration inside `settings.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SidebarConfig {
    pub order: Vec<SidebarSection>,
    pub hidden: Vec<SidebarSection>,
    pub collapsed: Vec<SidebarSection>,
    /// Show capacity bars under local/network drives in `Storage`.
    pub local_drive_bars: bool,
    /// Show quota bars under cloud accounts where the provider reports a quota.
    pub cloud_account_bars: bool,
    /// Group cloud & server accounts under a single collapsible `Clouds & Servers` drawer.
    pub group_cloud_accounts: bool,
    /// Custom unified order of `Places` entries (`pin:<id>` and `place:<folded_path>`).
    pub places_order: Vec<String>,
}

impl Default for SidebarConfig {
    fn default() -> Self {
        Self {
            order: SidebarSection::ALL.to_vec(),
            hidden: Vec::new(),
            collapsed: Vec::new(),
            local_drive_bars: true,
            cloud_account_bars: true,
            group_cloud_accounts: true,
            places_order: Vec::new(),
        }
    }
}

impl SidebarConfig {
    /// Returns a clean deduplicated list containing every known section once.
    pub fn normalized_order(&self) -> Vec<SidebarSection> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(SidebarSection::ALL.len());
        for &sec in &self.order {
            if sec != SidebarSection::Unknown && seen.insert(sec) {
                out.push(sec);
            }
        }
        for &sec in &SidebarSection::ALL {
            if seen.insert(sec) {
                out.push(sec);
            }
        }
        out
    }

    pub fn is_visible(&self, sec: SidebarSection) -> bool {
        sec != SidebarSection::Unknown && !self.hidden.contains(&sec)
    }

    pub fn set_visible(&mut self, sec: SidebarSection, visible: bool) {
        if sec == SidebarSection::Unknown {
            return;
        }
        if visible {
            self.hidden.retain(|&s| s != sec);
        } else if !self.hidden.contains(&sec) {
            self.hidden.push(sec);
        }
    }

    pub fn is_collapsed(&self, sec: SidebarSection) -> bool {
        self.collapsed.contains(&sec)
    }

    pub fn set_collapsed(&mut self, sec: SidebarSection, collapsed: bool) {
        if sec == SidebarSection::Unknown {
            return;
        }
        if collapsed {
            if !self.collapsed.contains(&sec) {
                self.collapsed.push(sec);
            }
        } else {
            self.collapsed.retain(|&s| s != sec);
        }
    }

    pub fn toggle_collapsed(&mut self, sec: SidebarSection) {
        let next = !self.is_collapsed(sec);
        self.set_collapsed(sec, next);
    }

    /// Reorders the section at `from` to destination slot `dest` (0..order.len()).
    pub fn move_section_slot(&mut self, from: usize, dest: usize) -> bool {
        let mut order = self.normalized_order();
        if from >= order.len() || dest >= order.len() || from == dest {
            self.order = order;
            return false;
        }
        let sec = order.remove(from);
        order.insert(dest, sec);
        self.order = order;
        true
    }

    /// Moves `sec` to insertion slot `insert_at` (0..=visible.len()) among `visible` sections.
    pub fn move_section_in_visible(
        &mut self,
        sec: SidebarSection,
        visible: &[SidebarSection],
        insert_at: usize,
    ) -> bool {
        let mut order = self.normalized_order();
        let Some(from) = order.iter().position(|&s| s == sec) else {
            return false;
        };
        if let Some(vis_pos) = visible.iter().position(|&s| s == sec)
            && (insert_at == vis_pos || insert_at == vis_pos + 1)
        {
            self.order = order;
            return false;
        }
        let mut dest = if let Some(&before) = visible.get(insert_at) {
            if before == sec {
                self.order = order;
                return false;
            }
            let target_pos = order.iter().position(|&s| s == before).unwrap_or(order.len());
            if from < target_pos { target_pos.saturating_sub(1) } else { target_pos }
        } else if let Some(&last_vis) = visible.last() {
            if last_vis == sec {
                self.order = order;
                return false;
            }
            let last_pos = order.iter().position(|&s| s == last_vis).unwrap_or(order.len().saturating_sub(1));
            if from > last_pos { last_pos + 1 } else { last_pos }
        } else {
            from
        };
        dest = dest.min(order.len().saturating_sub(1));
        if dest == from {
            self.order = order;
            return false;
        }
        order.remove(from);
        order.insert(dest, sec);
        self.order = order;
        true
    }

    /// Applies persisted `places_order` to unified `Places` entries while placing newly pinned
    /// entries at the top and newly discovered OS places at the bottom.
    pub fn order_places<T>(&self, items: Vec<(String, T)>) -> Vec<(String, T)> {
        if self.places_order.is_empty() {
            return items;
        }
        let known: HashSet<&str> = self.places_order.iter().map(String::as_str).collect();
        let mut unlisted_pins = Vec::new();
        let mut unlisted_other = Vec::new();
        let mut by_key = std::collections::HashMap::with_capacity(items.len());
        for (k, v) in items {
            if !known.contains(k.as_str()) {
                if k.starts_with("pin:") {
                    unlisted_pins.push((k, v));
                } else {
                    unlisted_other.push((k, v));
                }
            } else {
                by_key.entry(k).or_insert(v);
            }
        }
        let mut out = Vec::with_capacity(unlisted_pins.len() + by_key.len() + unlisted_other.len());
        out.extend(unlisted_pins);
        for key in &self.places_order {
            if let Some(v) = by_key.remove(key) {
                out.push((key.clone(), v));
            }
        }
        out.extend(unlisted_other);
        out
    }

    /// Moves a `Places` item from `from` to `dest` within `current_keys` and stores `places_order`.
    pub fn move_place_slot(&mut self, current_keys: &[String], from: usize, dest: usize) -> bool {
        if from >= current_keys.len() || dest >= current_keys.len() || from == dest {
            return false;
        }
        let mut next = current_keys.to_vec();
        let moved = next.remove(from);
        next.insert(dest, moved);
        self.places_order = next;
        true
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Stable ordering key (`pin:<id>` or `place:<folded_path>`) for an item in `Places`.
pub(crate) fn place_item_key(id: &crate::tree::NodeId) -> Option<String> {
    match id {
        crate::tree::NodeId::Pinned(pin_id) => Some(format!("pin:{pin_id}")),
        crate::tree::NodeId::Place(path) => {
            let normalized: PathBuf = path.components().collect();
            let s = normalized.to_string_lossy();
            let folded = if crate::ops::IGNORES_CASE { s.to_lowercase() } else { s.into_owned() };
            Some(format!("place:{folded}"))
        }
        _ => None,
    }
}

/// Modeless floating "Customize sidebar" panel state (pane owner, window coordinates, drag start).
#[derive(Clone, Debug, PartialEq)]
pub struct CustomizePanel {
    pub pane: usize,
    pub pos: [f32; 2],
    pub drag_origin: Option<[f32; 2]>,
}

impl CustomizePanel {
    pub fn initial(pane: usize, pos: [f32; 2]) -> Self {
        Self { pane, pos, drag_origin: None }
    }

    /// Clamps panel top-left coordinates to keep the header and controls inside the window.
    pub fn clamped_pos(&self, win: [f32; 2]) -> [f32; 2] {
        let max_x = (win[0] - PANEL_W - 8.0).max(8.0);
        let max_y = (win[1] - 120.0).max(8.0);
        [self.pos[0].clamp(8.0, max_x), self.pos[1].clamp(8.0, max_y)]
    }
}

fn default_panel_pos(s: &State, p: usize) -> [f32; 2] {
    let rect = s.pane_rects[p];
    if rect[2] > 0.0 && rect[3] > 0.0 {
        [rect[0] + s.layout.tree[p] + 10.0, rect[1] + 92.0]
    } else if p == 1 {
        [820.0, 148.0]
    } else {
        [214.0, 148.0]
    }
}

/// Opens the floating "Customize sidebar" panel (preserving its dragged position if already open).
pub(crate) fn open_customize(s: &mut State, p: usize) {
    if let Some(panel) = &mut s.sidebar_customize {
        panel.pane = p;
        panel.drag_origin = None;
    } else {
        s.sidebar_customize = Some(CustomizePanel::initial(p, default_panel_pos(s, p)));
    }
}

/// Toggles the floating "Customize sidebar" panel for pane `p`.
pub(crate) fn toggle_customize(s: &mut State, p: usize) {
    if s.sidebar_customize.as_ref().is_some_and(|panel| panel.pane == p) {
        s.sidebar_customize = None;
        s.section_drag = None;
    } else {
        open_customize(s, p);
    }
}

/// Active click-and-drag reorder state for any item in `Places` (`NodeId::Pinned` or `NodeId::Place`).
#[derive(Clone, Debug)]
pub struct PlaceDrag {
    pub pane: usize,
    pub key: String,
    pub label: String,
    pub icon: Option<crate::sysicons::IconKey>,
    pub fallback: &'static rune::Icon,
    pub is_pinned: bool,
    pub from_index: usize,
    pub dest_index: usize,
    pub moved: bool,
    pub dy: f32,
    pub start_rect: Option<[f32; 4]>,
    pub min_y: f32,
    pub max_y: f32,
}

/// Active click-and-drag reorder state for a section row inside the Customize sidebar panel.
#[derive(Clone, Debug)]
pub struct SectionDrag {
    pub section: SidebarSection,
    pub from_index: usize,
    pub dest_index: usize,
    pub moved: bool,
    pub dy: f32,
}

/// Active click-and-drag reorder state for a section header directly in the sidebar tree.
#[derive(Clone, Debug)]
pub struct SidebarSectionDrag {
    pub pane: usize,
    pub section: SidebarSection,
    pub label: &'static str,
    pub from_vis_idx: usize,
    pub target_vis_idx: usize,
    pub visible_sections: Vec<SidebarSection>,
    pub section_ys: Vec<f32>,
    pub last_section_end_key: Option<String>,
    pub moved: bool,
    pub dy: f32,
    pub start_rect: Option<[f32; 4]>,
}

const PLACE_DRAG_DEADZONE: f32 = 5.0;
const SECTION_DRAG_DEADZONE: f32 = 5.0;
const PANEL_DRAG_DEADZONE: f32 = 3.0;
const PANEL_W: f32 = 380.0;
const POPOVER_PAD: f32 = 11.0;
const SECTION_ROW_H: f32 = 28.0;
const SECTION_GAP: f32 = 3.0;

/// Computes the target slot index `0..count` symmetrically for moving an item vertically.
pub fn compute_drag_slot(from: usize, dy: f32, step_h: f32, count: usize) -> usize {
    if count <= 1 || step_h <= 0.0 {
        return 0;
    }
    let delta = (dy / step_h).round() as isize;
    (from as isize + delta).clamp(0, (count - 1) as isize) as usize
}

/// Vertical displacement (points) applied to sibling index `idx` to preview moving `from` -> `dest`.
pub fn drag_slide(from: usize, dest: usize, idx: usize, step_h: f32) -> f32 {
    if from < idx && idx <= dest {
        -step_h
    } else if dest <= idx && idx < from {
        step_h
    } else {
        0.0
    }
}

/// Updates `s.place_drag` while dragging any `Places` row directly on the sidebar.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_drag_handler(
    s: &mut State,
    p: usize,
    key: String,
    label: String,
    icon: Option<crate::sysicons::IconKey>,
    fallback: &'static rune::Icon,
    is_pinned: bool,
    from_index: usize,
    d: &Drag,
    tx: &mut Tx,
) {
    match d.phase {
        Phase::Down => {
            let ordered = crate::tree::ordered_place_nodes(s);
            let mut min_y = f32::MAX;
            let mut max_y = f32::MIN;
            for (k, _) in &ordered {
                if let Some(r) = s.sidebar_drag_rects.get(&(p, k.clone())) {
                    min_y = min_y.min(r[1]);
                    max_y = max_y.max(r[1]);
                }
            }
            let start_rect = s.sidebar_drag_rects.get(&(p, key.clone())).copied();
            if min_y == f32::MAX {
                min_y = 0.0;
                max_y = 2000.0;
            }
            s.place_drag = Some(PlaceDrag {
                pane: p,
                key,
                label,
                icon,
                fallback,
                is_pinned,
                from_index,
                dest_index: from_index,
                moved: false,
                dy: 0.0,
                start_rect,
                min_y,
                max_y,
            });
        }
        Phase::Move => {
            let count = crate::tree::ordered_place_nodes(s).len();
            let Some(drag) = s.place_drag.as_mut().filter(|pd| pd.pane == p && pd.key == key) else {
                return;
            };
            if !drag.moved && d.dy.abs() < PLACE_DRAG_DEADZONE {
                return;
            }
            drag.moved = true;
            drag.dy = d.dy;
            drag.dest_index = compute_drag_slot(drag.from_index, d.dy, crate::ROW_H, count);
            s.tree.version += 1;
        }
        Phase::Up => {
            let Some(drag) = s.place_drag.take() else { return };
            if !d.cancelled() && drag.moved {
                let keys: Vec<String> = crate::tree::ordered_place_nodes(s).into_iter().map(|(k, _)| k).collect();
                if s.settings.sidebar.move_place_slot(&keys, drag.from_index, drag.dest_index) {
                    let pin_ids: Vec<&str> = s.settings.sidebar.places_order.iter().filter_map(|k| k.strip_prefix("pin:")).collect();
                    if s.bookmarks.reorder_by_ids(&pin_ids) {
                        crate::jump_list::sync(s);
                    }
                    s.settings.save();
                }
            }
            if drag.moved {
                s.tree.version += 1;
                tx.instant();
            }
        }
    }
}

/// Updates `s.section_drag` while dragging a section row inside the Customize sidebar panel.
fn section_drag_handler(s: &mut State, section: SidebarSection, from_index: usize, d: &Drag, tx: &mut Tx) {
    match d.phase {
        Phase::Down => {
            s.section_drag = Some(SectionDrag {
                section,
                from_index,
                dest_index: from_index,
                moved: false,
                dy: 0.0,
            });
        }
        Phase::Move => {
            let count = SidebarSection::ALL.len();
            let Some(drag) = s.section_drag.as_mut().filter(|sd| sd.section == section) else {
                return;
            };
            if !drag.moved && d.dy.abs() < SECTION_DRAG_DEADZONE {
                return;
            }
            drag.moved = true;
            drag.dy = d.dy;
            drag.dest_index = compute_drag_slot(drag.from_index, d.dy, SECTION_ROW_H + SECTION_GAP, count);
        }
        Phase::Up => {
            let Some(drag) = s.section_drag.take() else { return };
            if !d.cancelled() && drag.moved && s.settings.sidebar.move_section_slot(drag.from_index, drag.dest_index) {
                s.settings.save();
                s.tree.version += 1;
                tx.instant();
            }
        }
    }
}

fn starts_another_section(l: &crate::tree::Line) -> bool {
    match l {
        crate::tree::Line::Section { .. } | crate::tree::Line::Divider { .. } => true,
        crate::tree::Line::Node { node, .. } => matches!(
            node.id,
            crate::tree::NodeId::RecentGroup
                | crate::tree::NodeId::CloudsGroup
                | crate::tree::NodeId::Computer
                | crate::tree::NodeId::Network
                | crate::tree::NodeId::Linux
        ),
        crate::tree::Line::Note { .. } => false,
    }
}

/// Updates `s.sidebar_section_drag` when dragging a section header directly in the sidebar tree.
fn sidebar_section_drag_handler(
    s: &mut State,
    p: usize,
    section: SidebarSection,
    label: &'static str,
    d: &Drag,
    tx: &mut Tx,
) {
    match d.phase {
        Phase::Down => {
            let lines = crate::tree::lines(s, p);
            let mut y = 0.0f32;
            let mut visible_meta = Vec::new();
            for (idx, l) in lines.iter().enumerate() {
                if let crate::tree::Line::Section { section: sec, label: sec_label, show_customize, primary_customize, divider, .. } = l {
                    if *primary_customize && *show_customize && *sec_label == t!("sidebar.customize") {
                        y += l.height();
                        continue;
                    }
                    let header_top = y + if *divider { crate::tree::SECTION_DIVIDER_H } else { 0.0 };
                    let header_mid = header_top + crate::tree::HEADING_H * 0.5;
                    visible_meta.push((*sec, idx, header_top, header_mid));
                }
                y += l.height();
            }
            let Some(from_vis_idx) = visible_meta.iter().position(|&(v, _, _, _)| v == section) else {
                return;
            };
            let dragged_header_top = visible_meta[from_vis_idx].2;
            let start_rect = s.sidebar_drag_rects.get(&(p, format!("sec:{}", section.key()))).copied();
            let tree_top = start_rect.map_or(0.0, |r| r[1] - dragged_header_top);
            let visible_sections: Vec<SidebarSection> = visible_meta.iter().map(|&(v, _, _, _)| v).collect();
            let section_ys: Vec<f32> = visible_meta.iter().map(|&(_, _, _, mid)| tree_top + mid).collect();
            let last_section_end_key = visible_meta.last().and_then(|&(_, mut end_idx, _, _)| {
                while end_idx + 1 < lines.len() && !starts_another_section(&lines[end_idx + 1]) {
                    end_idx += 1;
                }
                lines.get(end_idx).map(|l| l.key().to_string())
            });
            s.sidebar_section_drag = Some(SidebarSectionDrag {
                pane: p,
                section,
                label,
                from_vis_idx,
                target_vis_idx: from_vis_idx,
                visible_sections,
                section_ys,
                last_section_end_key,
                moved: false,
                dy: 0.0,
                start_rect,
            });
        }
        Phase::Move => {
            let Some(drag) = s.sidebar_section_drag.as_mut().filter(|sd| sd.pane == p && sd.section == section) else {
                return;
            };
            if !drag.moved && d.dy.abs() < SECTION_DRAG_DEADZONE {
                return;
            }
            drag.moved = true;
            drag.dy = d.dy;
            let start_mid = drag.section_ys.get(drag.from_vis_idx).copied().unwrap_or(0.0);
            let pointer_y = start_mid + d.dy;
            drag.target_vis_idx = drag.section_ys.iter().filter(|&&sy| pointer_y > sy).count();
            s.tree.version += 1;
        }
        Phase::Up => {
            let Some(drag) = s.sidebar_section_drag.take() else { return };
            if !d.cancelled()
                && drag.moved
                && s.settings
                    .sidebar
                    .move_section_in_visible(drag.section, &drag.visible_sections, drag.target_vis_idx)
            {
                s.settings.save();
                s.tree.version += 1;
                tx.instant();
            } else if drag.moved {
                s.tree.version += 1;
            }
        }
    }
}

/// Drags the floating Customize sidebar panel by its header bar.
fn panel_drag_handler(s: &mut State, p: usize, win_size: [f32; 2], d: &Drag) {
    let Some(panel) = s.sidebar_customize.as_mut().filter(|c| c.pane == p) else {
        return;
    };
    match d.phase {
        Phase::Down => {
            panel.pos = panel.clamped_pos(win_size);
            panel.drag_origin = Some(panel.pos);
        }
        Phase::Move => {
            let Some(orig) = panel.drag_origin else { return };
            if d.dx.abs() >= PANEL_DRAG_DEADZONE || d.dy.abs() >= PANEL_DRAG_DEADZONE || panel.pos != orig {
                panel.pos = [orig[0] + d.dx, orig[1] + d.dy];
                panel.pos = panel.clamped_pos(win_size);
            }
        }
        Phase::Up => {
            let origin = panel.drag_origin.take();
            if d.cancelled() && let Some(orig) = origin {
                panel.pos = orig;
            }
        }
    }
}

/// Crisp 2 px accent insertion line with a left indicator dot for sidebar section drops.
pub(crate) fn drop_indicator_line(k: &Kit, left_inset: f32) -> El {
    row()
        .w_full()
        .h(2.0)
        .pl(left_inset)
        .pr(8.0)
        .center_y()
        .child(el().size(6.0, 6.0).radius(3.0).fill(k.c.text_accent))
        .child(el().grow(1.0).h(2.0).radius(1.0).fill(k.c.text_accent))
}

/// Up to 3 distinct provider icons shown beside the collapsed `Clouds & Servers (N)` row.
pub(crate) fn clouds_preview_icons(s: &State) -> Vec<&'static rune::Icon> {
    fn push_unique(out: &mut Vec<&'static rune::Icon>, glyph: &'static rune::Icon) {
        let ptr = glyph as *const rune::Icon;
        if out.len() < 3 && !out.iter().any(|&g| std::ptr::eq(g as *const rune::Icon, ptr)) {
            out.push(glyph);
        }
    }
    let mut out: Vec<&'static rune::Icon> = Vec::new();
    if !s.accounts.is_empty() {
        push_unique(&mut out, &icons::PROVIDER_GDRIVE);
    }
    for sv in s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)) {
        push_unique(&mut out, crate::servers::Provider::of_server(sv).icon());
        if out.len() >= 3 {
            break;
        }
    }
    out
}

/// Compact capsule chip displaying an item count on collapsed sections/drawers.
pub(crate) fn compact_count_badge(k: &Kit, count: usize) -> El {
    row()
        .h(16.0)
        .px(6.0)
        .radius(8.0)
        .center()
        .fill(k.alpha(k.c.text_base, if k.dark { 0.16 } else { 0.10 }))
        .child(text(count.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted))
}

/// Renders a sidebar section header row (optional divider, collapse chevron + title,
/// direct drag-to-reorder handle, count badge when collapsed, and customize sliders button).
#[allow(clippy::too_many_arguments)]
pub(crate) fn section_header_row(
    s: &State,
    k: &Kit,
    p: usize,
    section: SidebarSection,
    label: &'static str,
    count: usize,
    collapsed: bool,
    show_customize: bool,
    primary_customize: bool,
    divider: bool,
) -> El {
    let total_h = crate::tree::HEADING_H + if divider { crate::tree::SECTION_DIVIDER_H } else { 0.0 };
    let is_menu_open = s.sidebar_section_menu.as_ref().is_some_and(|(pane, sec, _)| *pane == p && *sec == section);
    let btn_key = if primary_customize {
        format!("sidebar-customize-btn-{p}")
    } else {
        format!("sidebar-customize-btn-{p}-{}", section.key())
    };
    let is_customizing = s.sidebar_customize.as_ref().is_some_and(|panel| panel.pane == p);
    let is_fallback = primary_customize && show_customize && label == t!("sidebar.customize");
    let active_sec_drag = s.sidebar_section_drag.as_ref().filter(|d| d.pane == p && d.moved);
    let is_dragged_sec = !is_fallback && active_sec_drag.is_some_and(|d| d.section == section);

    let chevron = if s.settings.selection_animated() {
        icon(&icons::CHEVRON, 10.0)
            .color(k.c.icon_faint)
            .origin(0.5, 0.5)
            .rotate(if collapsed { 0.0 } else { std::f32::consts::FRAC_PI_2 })
            .rotate_motion(crate::anim::ui_spring())
    } else {
        icon(if collapsed { &icons::CHEVRON } else { &icons::CHEVRON_DOWN }, 10.0).color(k.c.icon_faint)
    };

    let mut header = row()
        .key(format!("sb-sec-hdr-{p}-{}", section.key()))
        .w_full()
        .h(crate::tree::HEADING_H)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(if is_menu_open { ui::selection_fill(k) } else { Color::TRANSPARENT })
        .hover(if is_menu_open { ui::selection_fill(k) } else { k.alpha(k.c.text_base, 0.04) })
        .cursor(if is_dragged_sec { Cursor::Grabbing } else { Cursor::Pointer });

    header = if is_fallback {
        header.on_press(move |s: &mut State| {
            s.active = p;
            toggle_customize(s, p);
        })
    } else {
        let drag_sec_key = format!("sec:{}", section.key());
        header
            .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
                s.sidebar_drag_rects.insert((p, drag_sec_key.clone()), r);
                tx.live_only();
            })
            .on_press(move |s: &mut State| {
                s.active = p;
                s.settings.sidebar.toggle_collapsed(section);
                s.settings.save();
                s.tree.version += 1;
            })
            .on_secondary_press(move |s: &mut State, at: rune::PointerPress, _: &mut Tx| {
                s.active = p;
                s.tree_menu = None;
                s.sidebar_section_menu = Some((p, section, at));
            })
            .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| sidebar_section_drag_handler(s, p, section, label, d, tx))
            .child(chevron)
    };
    if is_dragged_sec {
        header = header.opacity(if active_sec_drag.and_then(|d| d.start_rect).is_some() { 0.0 } else { 0.35 });
    }
    header = header.child(
        text(label.to_string())
            .font(k.ty.text_xsmall)
            .color(if is_menu_open { k.c.text_base } else { k.c.text_faint })
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    if collapsed && count > 0 {
        header = header.child(compact_count_badge(k, count));
    }

    if show_customize {
        let trigger = row()
            .key(btn_key)
            .role("button")
            .label(t!("sidebar.customize"))
            .help(t!("sidebar.customize"))
            .expanded(is_customizing)
            .size(20.0, 20.0)
            .center()
            .radius(5.0)
            .fill(if is_customizing { k.alpha(k.c.text_accent, 0.14) } else { Color::TRANSPARENT })
            .hover(k.alpha(k.c.text_base, 0.08))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| {
                s.active = p;
                toggle_customize(s, p);
            })
            .child(icon(&icons::M_SLIDERS, 13.0).color(if is_customizing { k.c.text_accent } else { k.c.icon_faint }));
        header = header.child(trigger);
    }

    let shown_w = ui::tree_shown_w(s, p);
    let mut out = col().key(format!("t:sec:{}", section.key())).w(shown_w).sticky_left(0.0).h(total_h);
    if divider {
        out = out.child(
            row()
                .w_full()
                .h(crate::tree::SECTION_DIVIDER_H)
                .px(10.0)
                .center_y()
                .child(el().w_full().h(1.0).fill(k.c.border_weak)),
        );
    }
    out = out.child(header);
    if !is_fallback && let Some(d) = active_sec_drag {
        let my_idx = d.visible_sections.iter().position(|&v| v == section);
        let noop = d.target_vis_idx == d.from_vis_idx || d.target_vis_idx == d.from_vis_idx + 1;
        if !noop && let Some(idx) = my_idx && d.target_vis_idx == idx {
            let top_y = if divider { crate::tree::SECTION_DIVIDER_H } else { 0.0 };
            out = out.child(drop_indicator_line(k, 8.0).absolute(0.0, top_y));
        }
    }
    if s.settings.selection_animated() {
        out = out
            .transition(rune::Transition::opacity())
            .transition_motion(rune::Curve::tween(0.11, rune::Easing::EASE_OUT), rune::Curve::tween(0.08, rune::Easing::EASE_IN));
    }
    out
}

/// Right-click menu for a sidebar section header: Collapse/Expand, Hide section, Customize sidebar…
pub(crate) fn section_context_menu(
    s: &State,
    k: &Kit,
    p: usize,
    section: SidebarSection,
    at: rune::PointerPress,
    layer: &mut Vec<El>,
) -> El {
    let anchor = el().key("tree-menu-anchor").size(0.0, 0.0);
    let collapsed = s.settings.sidebar.is_collapsed(section);
    let toggle_act = if collapsed { Act::Expand } else { Act::Collapse };

    ui::spaced(ui::menu_at("tree-menu", anchor, at, |s, _| s.sidebar_section_menu = None))
        .min_width(210.0)
        .item(MenuItem::new(toggle_act.label()).on_select(move |s: &mut State| {
            s.sidebar_section_menu = None;
            s.settings.sidebar.toggle_collapsed(section);
            s.settings.save();
            s.tree.version += 1;
        }))
        .item(
            MenuItem::new(Act::HideSection.label())
                .icon(&icons::M_EYE_OFF)
                .on_select(move |s: &mut State| {
                    s.sidebar_section_menu = None;
                    s.settings.sidebar.set_visible(section, false);
                    s.settings.save();
                    s.tree.version += 1;
                }),
        )
        .separator()
        .item(
            MenuItem::new(Act::CustomizeSidebar.label())
                .icon(&icons::M_SLIDERS)
                .on_select(move |s: &mut State| {
                    ui::close_menus(s);
                    open_customize(s, p);
                }),
        )
        .build(&ui::menu_kit(k), layer)
}

fn customize_header(s: &State, k: &Kit, p: usize, win_size: [f32; 2]) -> El {
    let dragging = s.sidebar_customize.as_ref().is_some_and(|c| c.pane == p && c.drag_origin.is_some());
    let drag_title = row()
        .key(format!("sidebar-customize-drag-{p}"))
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .cursor(if dragging { Cursor::Grabbing } else { Cursor::Grab })
        .on_drag(move |s: &mut State, d: &mut Drag, _| panel_drag_handler(s, p, win_size, d))
        .child(icon(&icons::M_GRIP, 13.0).color(if dragging { k.c.text_accent } else { k.c.icon_faint }))
        .child(text(t!("sidebar.customize")).font(k.ty.text_small_medium).color(k.c.text_base).truncate().min_w(0.0));
    let close_btn = row()
        .key(format!("sidebar-customize-close-{p}"))
        .role("button")
        .label(t!("common.close"))
        .help(t!("common.close"))
        .size(22.0, 22.0)
        .center()
        .radius(5.0)
        .hover(k.alpha(k.c.text_base, 0.08))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| {
            s.sidebar_customize = None;
            s.section_drag = None;
        })
        .child(icon(k.glyph.close, 11.0).color(k.c.icon_muted));
    row().w_full().center_y().gap(6.0).child(drag_title).child(close_btn)
}

fn customize_section_row(k: &Kit, p: usize, sec: SidebarSection, idx: usize, visible: bool, hidden_slot: bool) -> El {
    let sw = ui::opt_switch(k, format!("sw-sb-sec-{p}-{}", sec.key()), sec.label(), visible, move |s: &mut State| {
        let next = !s.settings.sidebar.is_visible(sec);
        s.settings.sidebar.set_visible(sec, next);
        s.settings.save();
        s.tree.version += 1;
    });
    let drag_handle = row()
        .key(format!("sb-sec-drag-{p}-{}", sec.key()))
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(8.0)
        .center_y()
        .cursor(Cursor::Grab)
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| section_drag_handler(s, sec, idx, d, tx))
        .child(icon(&icons::M_GRIP, 14.0).color(k.c.icon_faint))
        .child(
            text(sec.label().to_string())
                .font(k.ty.text_small)
                .color(if visible { k.c.text_base } else { k.c.text_muted })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    let r = row()
        .key(format!("sb-sec-row-{p}-{}", sec.key()))
        .w_full()
        .h(SECTION_ROW_H)
        .px(6.0)
        .gap(10.0)
        .center_y()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover(k.alpha(k.c.text_base, 0.05))
        .child(drag_handle)
        .child(sw);
    if hidden_slot { r.opacity(0.0) } else { r }
}

fn customize_section_ghost(s: &State, k: &Kit, p: usize, drag: &SectionDrag, count: usize) -> El {
    let step = SECTION_ROW_H + SECTION_GAP;
    let max_y = (count.saturating_sub(1) as f32) * step + 4.0;
    let y = (drag.from_index as f32 * step + drag.dy).clamp(-4.0, max_y);
    let visible = s.settings.sidebar.is_visible(drag.section);
    row()
        .key(format!("sb-sec-ghost-{p}"))
        .absolute(0.0, y)
        .w_full()
        .h(SECTION_ROW_H)
        .px(6.0)
        .gap(10.0)
        .center_y()
        .radius(6.0)
        .fill(k.c.bg_base)
        .border(1.0, k.alpha(k.c.text_accent, 0.55))
        .box_shadow(rune::Shadow { y: 3.0, blur: 8.0, color: k.dark_a(0.32), ..Default::default() })
        .inert()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::M_GRIP, 14.0).color(k.c.text_accent))
                .child(text(drag.section.label().to_string()).font(k.ty.text_small).color(k.c.text_base).truncate().grow(1.0).min_w(0.0)),
        )
        .child(ui::opt_switch(k, format!("sw-sb-sec-ghost-{p}"), drag.section.label(), visible, |_: &mut State| {}))
}

fn customize_sections_col(s: &State, k: &Kit, p: usize) -> El {
    let order = s.settings.sidebar.normalized_order();
    let count = order.len();
    let step = SECTION_ROW_H + SECTION_GAP;
    let drag = s.section_drag.as_ref().filter(|sd| sd.moved);
    let mut sections_col = col().w_full().gap(SECTION_GAP);
    for (idx, &sec) in order.iter().enumerate() {
        let visible = s.settings.sidebar.is_visible(sec);
        let is_dragged = drag.is_some_and(|d| d.section == sec);
        let mut r = customize_section_row(k, p, sec, idx, visible, is_dragged);
        if let Some(d) = drag
            && !is_dragged
        {
            let slide = drag_slide(d.from_index, d.dest_index, idx, step);
            r = r.offset(0.0, slide).animated_changes().motion(crate::anim::ui_spring());
        }
        sections_col = sections_col.child(r);
    }
    if let Some(d) = drag {
        sections_col = sections_col.child(customize_section_ghost(s, k, p, d, count));
    }
    sections_col
}

fn customize_options_col(s: &State, k: &Kit, p: usize) -> El {
    let switch_row = |key: &str, words: &'static str, on: bool, toggle: fn(&mut State)| {
        row()
            .key(format!("sb-opt-{key}-{p}"))
            .w_full()
            .h(26.0)
            .px(4.0)
            .gap(10.0)
            .center_y()
            .radius(6.0)
            .hover(k.alpha(k.c.text_base, 0.05))
            .cursor(Cursor::Pointer)
            .on_press(toggle)
            .child(text(words).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).grow(1.0))
            .child(ui::opt_switch(k, format!("sw-sb-opt-{key}-{p}"), words, on, toggle))
    };
    col()
        .w_full()
        .gap(3.0)
        .child(switch_row("local-bars", t!("sidebar.local_drive_space_bars"), s.settings.sidebar.local_drive_bars, toggle_local_drive_bars))
        .child(switch_row("cloud-bars", t!("sidebar.cloud_account_space_bars"), s.settings.sidebar.cloud_account_bars, toggle_cloud_account_bars))
        .child(switch_row("group-clouds", t!("sidebar.group_cloud_accounts"), s.settings.sidebar.group_cloud_accounts, toggle_group_cloud_accounts))
}

/// Floating, draggable, modeless "Customize sidebar" panel placed at `pos`.
fn customize_panel(s: &State, k: &Kit, panel: &CustomizePanel, win_size: [f32; 2]) -> El {
    let p = panel.pane;
    let [x, y] = panel.clamped_pos(win_size);
    let line = || el().w_full().h(1.0).fill(k.c.border_weak);
    let reset_btn = Button::new(t!("sidebar.reset_to_default"))
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut State| {
            s.settings.sidebar.reset();
            s.settings.save();
            s.tree.version += 1;
        })
        .build(k)
        .key("sidebar-reset");

    let body = col()
        .key(format!("sidebar-customize-popover-{p}"))
        .w(PANEL_W)
        .padding(POPOVER_PAD)
        .gap(10.0)
        .on_press(|_: &mut State| {})
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key != rune::Key::Escape {
                return false;
            }
            s.sidebar_customize = None;
            s.section_drag = None;
            tx.focus(ui::tree_key(p), false);
            true
        })
        .child(customize_header(s, k, p, win_size))
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .child(text(t!("sidebar.sections")).font(k.ty.text_xsmall).color(k.c.text_muted))
                        .child(text(t!("sidebar.drag_to_reorder")).font(k.ty.text_xsmall).color(k.c.text_faint)),
                )
                .child(customize_sections_col(s, k, p)),
        )
        .child(line())
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(text(t!("sidebar.storage_space_bars")).font(k.ty.text_xsmall).color(k.c.text_muted))
                .child(customize_options_col(s, k, p)),
        )
        .child(line())
        .child(
            row()
                .w_full()
                .gap(8.0)
                .justify_between()
                .center_y()
                .child(
                    text(t!("sidebar.esc_to_close"))
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_faint)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(reset_btn),
        );

    ui::popup_surface(k, body).absolute(x, y)
}

fn place_ghost(s: &State, k: &Kit, d: &PlaceDrag) -> Option<El> {
    let r = d.start_rect?;
    let y = (r[1] + d.dy).clamp(d.min_y, d.max_y);
    let mut inner = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(ui::shell_icon(s, d.icon.as_ref(), d.fallback, 16.0))
        .child(text(d.label.clone()).font(k.ty.text_small).color(k.c.text_base).truncate().grow(1.0).min_w(0.0));
    if d.is_pinned {
        inner = inner.child(icon(&icons::M_PIN, 12.0).color(k.c.icon_faint));
    }
    Some(
        row()
            .key("sidebar-place-ghost")
            .absolute(r[0], y)
            .size(r[2], r[3])
            .pl(24.0)
            .pr(6.0)
            .gap(4.0)
            .center_y()
            .radius(k.radius.sm)
            .fill(k.c.bg_base)
            .border(1.0, k.alpha(k.c.text_accent, 0.55))
            .box_shadow(rune::Shadow { y: 3.0, blur: 8.0, color: k.dark_a(0.32), ..Default::default() })
            .inert()
            .child(inner),
    )
}

fn section_header_ghost(k: &Kit, d: &SidebarSectionDrag) -> Option<El> {
    let r = d.start_rect?;
    Some(
        row()
            .key("sidebar-section-ghost")
            .absolute(r[0], r[1] + d.dy)
            .size(r[2], r[3])
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(k.radius.sm)
            .fill(k.c.bg_base)
            .border(1.0, k.alpha(k.c.text_accent, 0.55))
            .box_shadow(rune::Shadow { y: 3.0, blur: 8.0, color: k.dark_a(0.32), ..Default::default() })
            .inert()
            .child(icon(&icons::CHEVRON_DOWN, 10.0).color(k.c.icon_faint))
            .child(text(d.label.to_string()).font(k.ty.text_xsmall).color(k.c.text_base).truncate().grow(1.0).min_w(0.0)),
    )
}

/// Whether a floating sidebar customize panel or sidebar reorder ghost is currently active.
pub(crate) fn has_sidebar_overlay(s: &State) -> bool {
    s.sidebar_customize.is_some()
        || s.place_drag.as_ref().is_some_and(|d| d.moved)
        || s.sidebar_section_drag.as_ref().is_some_and(|d| d.moved)
}

/// Pushes the modeless Customize sidebar panel and active sidebar drag ghosts onto `layer`.
pub(crate) fn floating_layers(s: &State, k: &Kit, picker: bool, win_size: [f32; 2], layer: &mut Vec<El>) {
    if !picker && s.main_tab != MainTab::Explore {
        return;
    }
    if let Some(panel) = s.sidebar_customize.as_ref().filter(|c| (c.pane == layout::PICKER_PANE) == picker) {
        layer.push(customize_panel(s, k, panel, win_size));
    }
    if let Some(d) = s.place_drag.as_ref().filter(|d| d.moved && (d.pane == layout::PICKER_PANE) == picker)
        && let Some(ghost) = place_ghost(s, k, d)
    {
        layer.push(ghost);
    }
    if let Some(d) = s.sidebar_section_drag.as_ref().filter(|d| d.moved && (d.pane == layout::PICKER_PANE) == picker)
        && let Some(ghost) = section_header_ghost(k, d)
    {
        layer.push(ghost);
    }
}

fn toggle_local_drive_bars(s: &mut State) {
    s.settings.sidebar.local_drive_bars = !s.settings.sidebar.local_drive_bars;
    s.settings.save();
    s.tree.version += 1;
}

fn toggle_cloud_account_bars(s: &mut State) {
    s.settings.sidebar.cloud_account_bars = !s.settings.sidebar.cloud_account_bars;
    s.settings.save();
    s.tree.version += 1;
}

fn toggle_group_cloud_accounts(s: &mut State) {
    s.settings.sidebar.group_cloud_accounts = !s.settings.sidebar.group_cloud_accounts;
    s.settings.save();
    s.tree.version += 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_config_defaults_and_resilient_deserialization() {
        let def = SidebarConfig::default();
        assert_eq!(def.order, SidebarSection::ALL);
        assert!(def.hidden.is_empty());
        assert!(def.collapsed.is_empty());
        assert!(def.places_order.is_empty());
        assert!(def.local_drive_bars);
        assert!(def.cloud_account_bars);
        assert!(def.group_cloud_accounts);

        // Unknown section names from newer versions deserialize safely without losing settings.
        let json = r#"{"order":["Storage","FutureThing","Places","Storage"],"hidden":["Tests","FutureThing"],"local_drive_bars":false}"#;
        let parsed: SidebarConfig = serde_json::from_str(json).unwrap();
        assert!(!parsed.local_drive_bars);
        assert!(parsed.cloud_account_bars);
        assert!(parsed.group_cloud_accounts);
        assert!(!parsed.is_visible(SidebarSection::Tests));
        assert!(parsed.is_visible(SidebarSection::Places));
        assert_eq!(
            parsed.normalized_order(),
            vec![
                SidebarSection::Storage,
                SidebarSection::Places,
                SidebarSection::Recent,
                SidebarSection::Clouds,
                SidebarSection::System,
                SidebarSection::Tests,
            ]
        );
    }

    #[test]
    fn sidebar_config_visibility_collapse_move_places_and_reset() {
        let mut cfg = SidebarConfig::default();
        cfg.set_visible(SidebarSection::Tests, false);
        assert!(!cfg.is_visible(SidebarSection::Tests));
        cfg.set_visible(SidebarSection::Tests, true);
        assert!(cfg.is_visible(SidebarSection::Tests));

        cfg.toggle_collapsed(SidebarSection::Storage);
        assert!(cfg.is_collapsed(SidebarSection::Storage));
        cfg.toggle_collapsed(SidebarSection::Storage);
        assert!(!cfg.is_collapsed(SidebarSection::Storage));

        assert!(!cfg.move_section_slot(0, 0));
        assert!(cfg.move_section_slot(2, 0));
        assert_eq!(cfg.order[0], SidebarSection::Storage);
        assert_eq!(cfg.order[1], SidebarSection::Places);

        let initial_places: Vec<(String, &str)> = vec![
            ("pin:a".into(), "A"),
            ("place:desk".into(), "Desktop"),
            ("place:dl".into(), "Downloads"),
        ];
        let keys: Vec<String> = initial_places.iter().map(|(k, _)| k.clone()).collect();
        assert!(cfg.move_place_slot(&keys, 2, 0));
        assert_eq!(cfg.places_order, vec!["place:dl", "pin:a", "place:desk"]);
        let with_new_items = vec![
            ("pin:a".into(), "A"),
            ("pin:new".into(), "NewPin"),
            ("place:desk".into(), "Desktop"),
            ("place:dl".into(), "Downloads"),
            ("place:docs".into(), "Docs"),
        ];
        let ordered_labels: Vec<&str> = cfg.order_places(with_new_items).into_iter().map(|(_, v)| v).collect();
        assert_eq!(ordered_labels, vec!["NewPin", "Downloads", "A", "Desktop", "Docs"]);

        cfg.reset();
        assert_eq!(cfg, SidebarConfig::default());
    }

    #[test]
    fn drag_slot_and_slide_math_are_symmetric() {
        assert_eq!(compute_drag_slot(2, -100.0, 30.0, 5), 0);
        assert_eq!(compute_drag_slot(2, 500.0, 30.0, 5), 4);
        assert_eq!(compute_drag_slot(1, 0.0, 30.0, 5), 1);
        assert_eq!(compute_drag_slot(1, -10.0, 30.0, 5), 1);
        assert_eq!(compute_drag_slot(1, -30.0, 30.0, 5), 0);
        assert_eq!(compute_drag_slot(2, -30.0, 30.0, 5), 1);
        assert_eq!(compute_drag_slot(1, 30.0, 30.0, 5), 2);

        // Sliding row down (0 -> 2): indices 1 and 2 shift up by -step_h.
        assert_eq!(drag_slide(0, 2, 1, 30.0), -30.0);
        assert_eq!(drag_slide(0, 2, 2, 30.0), -30.0);
        assert_eq!(drag_slide(0, 2, 3, 30.0), 0.0);
        // Sliding row up (3 -> 1): indices 1 and 2 shift down by +step_h.
        assert_eq!(drag_slide(3, 1, 0, 30.0), 0.0);
        assert_eq!(drag_slide(3, 1, 1, 30.0), 30.0);
        assert_eq!(drag_slide(3, 1, 2, 30.0), 30.0);

        let panel = CustomizePanel::initial(0, [-50.0, 2000.0]);
        assert_eq!(panel.clamped_pos([900.0, 700.0]), [8.0, 580.0]);
    }

    #[test]
    fn move_section_in_visible_treats_adjacent_noop_slots_as_no_change_past_unheaded() {
        let mut cfg = SidebarConfig::default();
        let visible = [SidebarSection::Places, SidebarSection::Storage, SidebarSection::Tests];
        let initial_order = cfg.order.clone();

        // Slot 0 or 1 for `Places` (index 0) and slot 1 or 2 for `Storage` (index 1) must NOT
        // jump past adjacent unheaded sections (`Recent`, grouped `Clouds`, `System`).
        assert!(!cfg.move_section_in_visible(SidebarSection::Places, &visible, 0));
        assert!(!cfg.move_section_in_visible(SidebarSection::Places, &visible, 1));
        assert!(!cfg.move_section_in_visible(SidebarSection::Storage, &visible, 1));
        assert!(!cfg.move_section_in_visible(SidebarSection::Storage, &visible, 2));
        assert_eq!(cfg.order, initial_order);

        // Moving `Places` to slot 2 jumps past `Storage` into its real target slot.
        assert!(cfg.move_section_in_visible(SidebarSection::Places, &visible, 2));
        assert_eq!(cfg.order[0], SidebarSection::Recent);
        assert!(
            cfg.order.iter().position(|&s| s == SidebarSection::Places).unwrap()
                > cfg.order.iter().position(|&s| s == SidebarSection::Storage).unwrap()
        );
    }
}
