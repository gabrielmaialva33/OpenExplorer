//! Orthogonal Miller columns (cascading side-by-side resizable panels) openable from any view mode.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use openexplorer_gdrive::DriveFile;
use openexplorer_i18n::{t, tr};
use rune::Tx;

use crate::anim::{MILLER_TRANSITION_SECS, ScrollTween};
use crate::layout::{MILLER_COL_MAX, MILLER_COL_MIN, MILLER_COL_W, clamp_miller_col};
use crate::model::{Entry, Location, Pane, SortCol, Space};
use crate::{
    AccountRef, Msg, Part, State, actions, background, cache, catch_panic, encrypted, folder_in,
    model, mounts, network, pane, pane_key, servers,
};

/// Width of the draggable divider between adjacent Miller columns (points).
pub const DIVIDER_W: f32 = 5.0;
/// Keyboard debounce before opening a remote/cloud folder in the next column (seconds).
pub const REMOTE_DEBOUNCE_SECS: f64 = 0.13;
/// Delay before showing the folder chevron spinner on a slow listing (seconds).
pub const SPINNER_DELAY_SECS: f64 = 0.26;
/// Minimum time a visible spinner stays on screen to avoid flicker (seconds).
pub const SPINNER_MIN_SECS: f64 = 0.30;

/// Maximum cached folder listings retained per pane for instant sibling switching.
const CACHE_CAP: usize = 32;
/// SharedAxis travel distance (points, matching Windhawk Explorer GPU mod).
pub const SHARED_AXIS_TRAVEL: f32 = 30.0;

/// Native-refresh non-spring horizontal scroll tween state for Miller columns.
/// Column width/enter/exit/sibling animations run directly on Rune's 240 Hz GPU compositor.
#[derive(Clone, Debug, Default)]
pub struct MillerAnim {
    pub scroll_tween: Option<ScrollTween>,
}

impl MillerAnim {
    pub fn clear(&mut self) {
        self.scroll_tween = None;
    }
}

/// Debounced remote/cloud folder open scheduled by keyboard navigation.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingOpen {
    pub col_idx: usize,
    pub entry_id: String,
    pub target: Location,
    pub due_at: f64,
    pub anim_dir: i8,
}

/// State of a single vertical column in a pane's Miller columns strip.
#[derive(Clone, Debug)]
pub struct MillerCol {
    pub loc: Location,
    pub entries: Vec<Entry>,
    pub selected: HashSet<String>,
    pub anchor: Option<String>,
    pub cursor: Option<String>,
    pub opened_child: Option<String>,
    pub loading: bool,
    pub loading_since: Option<f64>,
    pub spinner_shown_at: Option<f64>,
    pub error: Option<String>,
    pub version: u64,
    pub width_override: Option<f32>,
    pub folder_time: Option<SystemTime>,
    pub request_id: u64,
    pub scroll_y: Rc<Cell<f32>>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub redo: bool,
    /// `0` = none, `1` = horizontal slide (new deeper column), `2` = sibling below (slide up),
    /// `-2` = sibling above (slide down).
    pub anim_dir: i8,
}

impl MillerCol {
    pub(crate) fn new(loc: Location) -> Self {
        Self {
            loc,
            entries: Vec::new(),
            selected: HashSet::new(),
            anchor: None,
            cursor: None,
            opened_child: None,
            loading: false,
            loading_since: None,
            spinner_shown_at: None,
            error: None,
            version: 0,
            width_override: None,
            folder_time: None,
            request_id: 0,
            scroll_y: Rc::new(Cell::new(0.0)),
            cancel: None,
            redo: false,
            anim_dir: 0,
        }
    }

    pub(crate) fn from_pane(p: &Pane) -> Self {
        let folder_time = p.folder_time.as_ref().and_then(|(dir, t)| match &p.loc {
            Location::Local(cur) if cur == dir => *t,
            _ => None,
        });
        Self {
            loc: p.loc.clone(),
            entries: p.entries.clone(),
            selected: p.selected.clone(),
            anchor: p.anchor.clone(),
            cursor: p.cursor.clone(),
            opened_child: None,
            loading: false,
            loading_since: None,
            spinner_shown_at: None,
            error: p.error.clone(),
            version: p.version,
            width_override: None,
            folder_time,
            request_id: 0,
            scroll_y: Rc::new(Cell::new(0.0)),
            cancel: None,
            redo: false,
            anim_dir: 0,
        }
    }

    fn cancel_in_flight(&mut self) {
        if let Some(flag) = self.cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn index_of(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.id == id)
    }

    pub(crate) fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    fn prune_selection(&mut self) {
        let ids: HashSet<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
        self.selected.retain(|id| ids.contains(id.as_str()));
        if self.anchor.as_deref().is_some_and(|a| !ids.contains(a)) {
            self.anchor = None;
        }
        if self.cursor.as_deref().is_some_and(|c| !ids.contains(c)) {
            self.cursor = self.selected.iter().next().cloned();
        }
    }
}

/// Per-pane Miller columns state.
#[derive(Clone, Debug, Default)]
pub struct MillerState {
    pub cols: Vec<MillerCol>,
    pub active_col: usize,
    pub pending_open: Option<PendingOpen>,
    pub enter_on_load: Option<usize>,
    pub cache: Vec<(Location, Vec<Entry>, Option<SystemTime>)>,
    pub scroll_target_x: Option<f32>,
    pub dragging_divider: Option<usize>,
    /// Live viewport width of this pane's Miller strip (points), used by `FitMillerColumns` so
    /// the rightmost column fills remaining space with zero dead void.
    pub viewport_w: f32,
    /// Minimum strip width held while a slow remote child column is loading (Windhawk `heldEnd`
    /// anti-jitter, prevents horizontal scroll bounce).
    pub held_end: f32,
    /// Native-refresh non-spring horizontal scroll tween state (zero `view()` rebuilds).
    pub anim: MillerAnim,
}

/// Rune key for the horizontal scroll strip of pane `p`.
pub(crate) fn strip_key(p: usize) -> String {
    format!("miller-strip-{p}")
}

/// Rune key for column `col_idx`'s vertical scroll viewport in pane `p`.
pub(crate) fn col_key(p: usize, col_idx: usize) -> String {
    format!("mcol-{p}-{col_idx}")
}

/// Rune key for entry `id` inside column `col_idx`.
pub(crate) fn col_row_key(col_idx: usize, id: &str) -> String {
    format!("mr:{col_idx}:{id}")
}

/// Stable folder identity key for keying column bodies across sibling folder swaps (including
/// same-named folders on Google Drive, which differ by folder id).
pub(crate) fn col_loc_identity(loc: &Location) -> String {
    match loc {
        Location::Drive { email, space, path } => {
            let tail = path.last().map_or("root", |(id, _)| id.as_str());
            format!("drv:{email}:{space:?}:{tail}")
        }
        _ => crate::address::text(loc),
    }
}

impl MillerState {
    /// Whether side-by-side Miller columns are active (`cols.len() >= 2`).
    pub fn is_split(&self) -> bool {
        self.cols.len() >= 2
    }

    pub fn clear(&mut self) {
        for c in &mut self.cols {
            c.cancel_in_flight();
        }
        self.cols.clear();
        self.active_col = 0;
        self.pending_open = None;
        self.enter_on_load = None;
        self.cache.clear();
        self.scroll_target_x = None;
        self.dragging_divider = None;
        self.held_end = 0.0;
        self.anim.clear();
    }

    /// Clears active split columns while preserving `viewport_w` and the per-pane LRU cache.
    fn clear_split_keep_cache(&mut self) {
        for c in &mut self.cols {
            c.cancel_in_flight();
        }
        self.cols.clear();
        self.active_col = 0;
        self.pending_open = None;
        self.enter_on_load = None;
        self.scroll_target_x = None;
        self.dragging_divider = None;
        self.held_end = 0.0;
        self.anim.clear();
    }

    pub(crate) fn truncate_cols(&mut self, new_len: usize) {
        if new_len < self.cols.len() {
            for c in &mut self.cols[new_len..] {
                c.cancel_in_flight();
            }
            self.cols.truncate(new_len);
        }
    }

    pub(crate) fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Whether any open local Miller column is not currently covered by `watch`.
    pub(crate) fn has_uncovered_local(&self, watch: &crate::local_watch::LocalWatch) -> bool {
        self.cols.iter().any(|c| {
            c.folder_time.is_some()
                && matches!(&c.loc, Location::Local(dir) if !watch.covers_dir(dir))
        })
    }

    /// Replaces the entire column chain with a single root column matching `pane`.
    pub(crate) fn reset_from_pane(&mut self, pane: &Pane) {
        self.clear_split_keep_cache();
        self.cols.push(MillerCol::from_pane(pane));
    }

    /// Deepest opened column's location, for the pane breadcrumb bar.
    pub(crate) fn breadcrumb_loc(&self, fallback: &Location) -> Location {
        self.cols.last().map_or_else(|| fallback.clone(), |c| c.loc.clone())
    }

    /// Effective width of column `col_idx`, clamped to `MILLER_COL_MIN..=MILLER_COL_MAX`.
    pub(crate) fn col_width(&self, col_idx: usize, default_w: f32) -> f32 {
        let raw = self.cols.get(col_idx).and_then(|c| c.width_override).unwrap_or(default_w);
        clamp_miller_col(raw)
    }

    /// Auto-fits column `col_idx` to its longest visible filename (clamped to
    /// `MILLER_COL_MIN..=MILLER_COL_MAX`), toggling back to `MILLER_COL_W` when already fitted.
    pub(crate) fn auto_fit_col(&mut self, col_idx: usize, default_w: f32) -> f32 {
        let Some(col) = self.cols.get(col_idx) else {
            return clamp_miller_col(default_w);
        };
        let max_chars = col.entries.iter().map(|e| e.name.chars().count()).max().unwrap_or(0);
        // 16pt icon + 6pt gap + 12pt chevron + 20pt padding/insets + ~10pt slim scrollbar margin.
        let estimated = 64.0 + (max_chars as f32) * 7.0;
        let fitted = clamp_miller_col(estimated);
        let cur = self.col_width(col_idx, default_w);
        let next = if (cur - fitted).abs() < 2.0 {
            if (default_w - MILLER_COL_W).abs() < 0.5 {
                self.cols[col_idx].width_override = None;
            } else {
                self.cols[col_idx].width_override = Some(MILLER_COL_W);
            }
            MILLER_COL_W
        } else {
            self.cols[col_idx].width_override = Some(fitted);
            fitted
        };
        next.clamp(MILLER_COL_MIN, MILLER_COL_MAX)
    }

    /// Windhawk `FitMillerColumns` width layout: ancestor columns `0..n-1` take `col_width(i)`,
    /// and the rightmost column fills `col_width(n-1).max(viewport_w - left_sum)` so there is
    /// zero empty void and selecting files never resizes any column.
    pub(crate) fn layout_widths(&self, default_w: f32, viewport_w: f32) -> Vec<f32> {
        let n = self.cols.len();
        if n == 0 {
            return Vec::new();
        }
        let default_w = clamp_miller_col(default_w);
        let vp = if viewport_w > 0.0 { viewport_w } else { self.viewport_w.max(0.0) };
        let mut widths = Vec::with_capacity(n);
        let mut left_sum = 0.0_f32;
        for i in 0..n - 1 {
            let w = self.col_width(i, default_w);
            widths.push(w);
            left_sum += w + DIVIDER_W;
        }
        let own_last = self.col_width(n - 1, default_w);
        let last_w = if vp > 0.0 { own_last.max(vp - left_sum) } else { own_last };
        widths.push(last_w);
        widths
    }

    /// Total rendered strip width including dividers and any active `held_end` anti-jitter floor
    /// while a slow remote column loads.
    pub(crate) fn strip_total_width(&self, default_w: f32, viewport_w: f32) -> f32 {
        let floor = if self.cols.iter().any(|c| c.loading) { self.held_end.max(0.0) } else { 0.0 };
        let widths = self.layout_widths(default_w, viewport_w);
        if widths.is_empty() {
            return floor;
        }
        let cols_w: f32 = widths.iter().sum();
        let dividers_w = widths.len().saturating_sub(1) as f32 * DIVIDER_W;
        (cols_w + dividers_w).max(floor)
    }

    /// Clears `held_end` once no column in this pane is actively loading.
    pub(crate) fn clear_held_end_if_idle(&mut self) {
        if self.held_end > 0.0 && !self.cols.iter().any(|c| c.loading) {
            self.held_end = 0.0;
        }
    }

    /// Computes the horizontal scroll offset needed to keep column `col_idx` visible inside a
    /// viewport of width `viewport_w`.
    pub(crate) fn reveal_scroll_x(&self, col_idx: usize, default_w: f32, viewport_w: f32, cur_scroll_x: f32) -> f32 {
        if viewport_w <= 0.0 || col_idx >= self.cols.len() {
            return cur_scroll_x.max(0.0);
        }
        let widths = self.layout_widths(default_w, viewport_w);
        let col_left: f32 = widths[..col_idx].iter().map(|&w| w + DIVIDER_W).sum();
        let col_right = col_left + widths[col_idx];
        let mut next = cur_scroll_x.max(0.0);
        if col_right > next + viewport_w {
            next = (col_right - viewport_w).min(col_left);
        }
        if col_left < next {
            next = col_left;
        }
        next.max(0.0)
    }

    /// Re-sorts every column using `sort`.
    pub(crate) fn resort_all(&mut self, sort: (SortCol, bool)) {
        for col in &mut self.cols {
            model::sort_entries(&col.loc, sort, &mut col.entries);
            col.version += 1;
        }
    }

    /// Whether column `col_idx` should display its delayed spinner on the parent folder's chevron.
    pub(crate) fn is_col_spinning(&self, col_idx: usize, now: f64) -> bool {
        let Some(col) = self.cols.get(col_idx) else {
            return false;
        };
        if col.spinner_shown_at.is_some() {
            return true;
        }
        col.loading && col.loading_since.is_some_and(|t| now - t >= SPINNER_DELAY_SECS)
    }

    /// Exports the current ready column chain for `Columns -> Details` view-switch parity.
    /// Stops before any child column (`i > 0`) that is still loading or errored so incomplete
    /// columns are never imported as empty ready folders.
    #[cfg(test)]
    pub(crate) fn export_chain(&self) -> Vec<(Location, Option<String>, Vec<Entry>)> {
        self.export_chain_with_loading(false)
    }

    /// [`Self::export_chain`] accounting for an active pane-level `Msg::Listed` (`pane_loading`)
    /// on `self.active_col`.
    #[cfg(test)]
    pub(crate) fn export_chain_with_loading(&self, pane_loading: bool) -> Vec<(Location, Option<String>, Vec<Entry>)> {
        let mut ready_len = 0usize;
        for (i, c) in self.cols.iter().enumerate() {
            let loading = c.loading || (i == self.active_col && pane_loading);
            if i > 0 && (loading || c.error.is_some()) {
                break;
            }
            ready_len = i + 1;
        }
        let last_idx = ready_len.saturating_sub(1);
        self.cols[..ready_len]
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let sel = if i < last_idx {
                    c.opened_child.clone()
                } else if ready_len < self.cols.len() {
                    None
                } else {
                    c.opened_child.clone().or_else(|| {
                        c.cursor
                            .clone()
                            .filter(|id| c.selected.contains(id))
                            .or_else(|| (c.selected.len() == 1).then(|| c.selected.iter().next().cloned()).flatten())
                    })
                };
                (c.loc.clone(), sel, c.entries.clone())
            })
            .collect()
    }

    /// Imports an expanded folder chain for `Details -> Columns` view-switch parity.
    pub(crate) fn import_chain(&mut self, root_pane: &Pane, chain: Vec<(Location, Option<String>, Vec<Entry>)>) {
        self.pending_open = None;
        self.enter_on_load = None;
        self.dragging_divider = None;
        self.scroll_target_x = None;
        if chain.is_empty() {
            self.reset_from_pane(root_pane);
            return;
        }
        for c in &mut self.cols {
            c.cancel_in_flight();
        }
        self.cols.clear();
        let last_idx = chain.len() - 1;
        for (i, (loc, opened_child, mut entries)) in chain.into_iter().enumerate() {
            model::sort_entries(&loc, root_pane.sort, &mut entries);
            let folder_time = match &loc {
                Location::Local(dir) if mounts::on_local_disk(dir) => model::folder_time(dir),
                _ => None,
            };
            self.put_cache(loc.clone(), entries.clone(), folder_time);
            let mut col = MillerCol::new(loc);
            col.entries = entries;
            col.folder_time = folder_time;
            if i < last_idx {
                col.opened_child = opened_child;
            } else if let Some(sel_id) = opened_child {
                col.selected.insert(sel_id.clone());
                col.anchor = Some(sel_id.clone());
                col.cursor = Some(sel_id);
                col.prune_selection();
            }
            col.version = 1;
            self.cols.push(col);
        }
        self.active_col = last_idx;
        if last_idx == 0 && !root_pane.selected.is_empty() {
            let root = &mut self.cols[0];
            root.selected = root_pane.selected.clone();
            root.anchor = root_pane.anchor.clone();
            root.cursor = root_pane.cursor.clone();
            root.prune_selection();
        }
    }

    /// Stores a folder listing in the per-pane LRU cache (capped at `CACHE_CAP`).
    pub(crate) fn put_cache(&mut self, loc: Location, entries: Vec<Entry>, folder_time: Option<SystemTime>) {
        if let Some(pos) = self.cache.iter().position(|(l, _, _)| l == &loc) {
            self.cache.remove(pos);
        }
        self.cache.push((loc, entries, folder_time));
        if self.cache.len() > CACHE_CAP {
            self.cache.remove(0);
        }
    }

    /// Looks up `loc` in the per-pane LRU cache, touching it on hit.
    pub(crate) fn get_cache(&mut self, loc: &Location) -> Option<(Vec<Entry>, Option<SystemTime>)> {
        let pos = self.cache.iter().position(|(l, _, _)| l == loc)?;
        let item = self.cache.remove(pos);
        let out = (item.1.clone(), item.2);
        self.cache.push(item);
        Some(out)
    }

    pub(crate) fn evict_cache(&mut self, loc: &Location) {
        self.cache.retain(|(l, _, _)| l != loc);
    }
}

/// Ensures `pane.miller` has at least its root column 0 populated from `pane`.
pub(crate) fn ensure_root_pane(pane: &mut Pane) {
    if !pane.miller.cols.is_empty() {
        return;
    }
    let root = MillerCol::from_pane(pane);
    pane.miller.cols.push(root);
    pane.miller.active_col = 0;
}

/// Resets `pane.miller` to a single root column populated from `pane`.
pub(crate) fn reset_pane(pane: &mut Pane) {
    let root = MillerCol::from_pane(pane);
    pane.miller.clear_split_keep_cache();
    pane.miller.cols.push(root);
}

/// Closes side-by-side Miller columns on a standalone/stashed [`Pane`], restoring root `cols[0]`.
/// Returns `(loc_changed, reload_root, restore_y)`.
pub(crate) fn close_split_pane(pane: &mut Pane) -> (bool, bool, f32) {
    if pane.miller.cols.is_empty() {
        return (false, false, 0.0);
    }
    let prev_active = pane.miller.active_col;
    let prev_loading = pane.loading;
    let prev_loc = pane.loc.clone();
    let restore_y = pane.miller.cols[0].scroll_y.get().max(0.0);
    let root_col = pane.miller.cols.first().cloned();
    pane.miller.clear_split_keep_cache();
    let mut reload_root = false;
    if let Some(mut root_col) = root_col {
        reload_root = root_col.loading || (prev_active == 0 && prev_loading);
        if root_col.selected.is_empty()
            && let Some(opened) = root_col.opened_child.as_deref()
            && root_col.entry(opened).is_some()
        {
            root_col.selected.insert(opened.to_string());
            root_col.cursor = Some(opened.to_string());
            root_col.anchor = Some(opened.to_string());
        }
        pane.folder_time = match &root_col.loc {
            Location::Local(dir) if root_col.folder_time.is_some() => Some((dir.clone(), root_col.folder_time)),
            _ => None,
        };
        pane.loc = root_col.loc;
        pane.entries = root_col.entries;
        pane.loading = false;
        pane.error = root_col.error;
        pane.selected = root_col.selected;
        pane.cursor = root_col.cursor;
        pane.anchor = root_col.anchor;
        pane.prune_selection();
        pane.version += 1;
    }
    (pane.loc != prev_loc, reload_root, restore_y)
}

/// Closes side-by-side Miller columns on pane `p`, cleanly restoring full-width rendering in the
/// pane's original `view_mode` (`Details`, `List`, `Cards`, `Grid`) at root `cols[0]` and
/// preserving the exact vertical scroll position.
pub(crate) fn close_split(s: &mut State, p: usize, tx: Option<&mut Tx>) {
    if p >= s.panes.len() || s.panes[p].miller.cols.is_empty() {
        return;
    }
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
        actions::cancel_rename(s);
    }
    let (loc_changed, reload_root, restore_y) = close_split_pane(&mut s.panes[p]);
    s.views[p].scroll.set(crate::lasso::Scroll { x: 0.0, y: restore_y, ..Default::default() });
    if let Some(tx) = tx {
        tx.scroll_to_instant(crate::ui::list_key(p), 0.0, restore_y);
    }
    if loc_changed {
        s.live[p].fetch_add(1, Ordering::Relaxed);
    }
    if s.panes[p].shown_mode() == model::ViewMode::Details && s.settings.expandable_folders {
        crate::expand::rebuild_pane(s, p);
    }
    if reload_root {
        crate::pane::load(s, p);
    }
    crate::drop_stale_rename(s, p);
    crate::ui::fit_view(s, p);
}

/// Opens folder `row_id` from an unsplit pane (any view mode: `Details`, `List`, `Cards`, `Grid`)
/// into a side-by-side Miller column to the right. Returns `true` if a side column was opened.
pub(crate) fn open_side_column_from_unsplit(s: &mut State, tx: &mut Tx, p: usize, row_id: &str) -> bool {
    if !s.settings.side_columns || p >= s.panes.len() || p == crate::layout::PICKER_PANE {
        return false;
    }
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return false;
        }
    }
    s.active = p;
    s.kbd_sel[p].stop();
    if s.views[p].rect[2] > 0.0 {
        s.panes[p].miller.viewport_w = s.views[p].rect[2];
    }
    if s.panes[p].is_miller_split() {
        let col_idx = s.panes[p].miller.active_col.min(s.panes[p].miller.cols.len() - 1);
        let entry = s.panes[p].miller.cols[col_idx].entry(row_id).cloned();
        if let Some(entry) = entry.filter(|e| e.is_dir) {
            click_row(s, tx, p, col_idx, &entry.id, false, false);
            return true;
        }
        return false;
    }
    if s.panes[p].loc == Location::Computer {
        return false;
    }
    let src_y = s.views[p].scroll.get().y.max(0.0);

    // Nested folder row inside inline-expanded Details view: import the expanded ancestor chain
    // into Miller columns, then open the clicked nested folder into the next column.
    if s.panes[p].shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && s.panes[p].expand.has_expanded()
        && crate::expand::is_nested_key(row_id)
    {
        let found = s.panes[p].expand.row_by_key(row_id).and_then(|row| match row {
            crate::expand::VisibleRow::Item { parent_loc, entry, .. }
                if crate::expand::is_expandable(parent_loc, entry) =>
            {
                Some((parent_loc.clone(), entry.clone()))
            }
            _ => None,
        });
        let Some((parent_loc, entry)) = found else {
            return false;
        };
        // Check locked encrypted folder BEFORE clearing `expand` or importing into `miller` so
        // an unlock prompt leaves the Details tree intact.
        let raw_target = folder_in(&parent_loc, &entry);
        let target = encrypted::opened(s, raw_target);
        if (encrypted::of_entry(s, &parent_loc, &entry).is_some()
            || matches!(&target, Location::Server { server, .. } if server.protocol == openexplorer_remote::Protocol::Crypt))
            && encrypted::asks(s, p, &target)
        {
            return false;
        }

        s.panes[p].selected = [row_id.to_string()].into();
        s.panes[p].cursor = Some(row_id.to_string());
        s.panes[p].anchor = Some(row_id.to_string());
        let chain = crate::expand::export_chain_for_miller(&s.panes[p]);
        s.panes[p].expand.clear();
        import_chain_into_live(s, p, chain);
        let parent_idx = s.panes[p]
            .miller
            .cols
            .iter()
            .position(|c| c.loc == parent_loc)
            .unwrap_or_else(|| s.panes[p].miller.cols.len().saturating_sub(1));
        {
            let miller = &mut s.panes[p].miller;
            miller.active_col = parent_idx;
            clear_other_selections(miller, parent_idx);
            if let Some(col) = miller.cols.get_mut(parent_idx) {
                col.selected = [entry.id.clone()].into();
                col.cursor = Some(entry.id.clone());
                col.anchor = Some(entry.id.clone());
            }
        }
        let already_open = s.panes[p].miller.cols[parent_idx].opened_child.as_deref() == Some(entry.id.as_str())
            && s.panes[p]
                .miller
                .cols
                .get(parent_idx + 1)
                .is_some_and(|c| c.error.is_none());
        if already_open {
            let miller = &mut s.panes[p].miller;
            miller.truncate_cols(parent_idx + 2);
            if let Some(next) = miller.cols.get_mut(parent_idx + 1) {
                next.opened_child = None;
                next.selected.clear();
            }
            miller.clear_held_end_if_idle();
        } else {
            open_folder_at(s, tx, p, parent_idx, &entry, false);
            if !s.panes[p].is_miller_split() {
                close_split(s, p, Some(tx));
                return false;
            }
        }
        finish_first_split(s, tx, p, src_y, parent_idx + 1);
        return true;
    }

    let entry = s.panes[p]
        .entry(row_id)
        .filter(|e| crate::expand::is_expandable(&s.panes[p].loc, e))
        .cloned();
    let Some(entry) = entry else {
        return false;
    };
    s.panes[p].expand.clear();
    s.panes[p].selected = [entry.id.clone()].into();
    s.panes[p].cursor = Some(entry.id.clone());
    s.panes[p].anchor = Some(entry.id.clone());
    reset_pane(&mut s.panes[p]);
    open_folder_at(s, tx, p, 0, &entry, false);
    if !s.panes[p].is_miller_split() {
        // E.g. locked encrypted folder prompted for password: stay cleanly unsplit.
        s.panes[p].miller.clear_split_keep_cache();
        if s.panes[p].shown_mode() == model::ViewMode::Details && s.settings.expandable_folders {
            crate::expand::rebuild_pane(s, p);
        }
        return false;
    }
    finish_first_split(s, tx, p, src_y, 1);
    true
}

fn finish_first_split(s: &mut State, tx: &mut Tx, p: usize, src_y: f32, reveal_col: usize) {
    if let Some(root) = s.panes[p].miller.cols.first() {
        root.scroll_y.set(src_y);
    }
    s.views[p].scroll.set(Default::default());
    tx.scroll_to_instant(col_key(p, 0), 0.0, src_y);
    sync_to_pane_live(s, p);
    schedule_reveal(s, tx, p, reveal_col);
    crate::ui::fit_view(s, p);
}

/// Opens the single selected or focused folder in pane `p` in a side column (`Alt+Right` and
/// context-menu `Act::OpenInSideColumn`). Returns `true` when a folder was opened.
pub(crate) fn open_focused_in_side_column(s: &mut State, tx: &mut Tx, p: usize) -> bool {
    if !s.settings.side_columns || p >= s.panes.len() || p == crate::layout::PICKER_PANE {
        return false;
    }
    if s.panes[p].is_miller_split() {
        let col_idx = s.panes[p].miller.active_col.min(s.panes[p].miller.cols.len() - 1);
        let dir = {
            let col = &s.panes[p].miller.cols[col_idx];
            let id = if col.selected.len() == 1 {
                col.selected.iter().next().cloned()
            } else if col.selected.is_empty() {
                col.cursor.clone()
            } else {
                None
            };
            id.and_then(|id| col.entry(&id).filter(|e| crate::expand::is_expandable(&col.loc, e)).cloned())
        };
        if let Some(dir) = dir {
            if is_already_open(&s.panes[p].miller, col_idx, &dir.id) {
                s.panes[p].miller.pending_open = None;
                schedule_reveal(s, tx, p, col_idx + 1);
            } else {
                open_folder_at(s, tx, p, col_idx, &dir, false);
            }
            sync_to_pane_live(s, p);
            return true;
        }
        return false;
    }
    let pane = &s.panes[p];
    let target_key = if pane.selected.len() == 1 {
        pane.selected.iter().next().cloned()
    } else if pane.selected.is_empty() {
        pane.cursor.clone()
    } else {
        None
    };
    let Some(key) = target_key else {
        return false;
    };
    open_side_column_from_unsplit(s, tx, p, &key)
}

/// Opens the single selected or focused folder in pane `p` in a side column and immediately
/// enters the newly opened column (or queues `enter_on_load` while an async listing loads).
pub(crate) fn open_focused_and_enter_side_column(s: &mut State, tx: &mut Tx, p: usize) -> bool {
    if !open_focused_in_side_column(s, tx, p) {
        return false;
    }
    let next_idx = s.panes[p].miller.active_col + 1;
    if let Some(next_col) = s.panes[p].miller.cols.get(next_idx) {
        if !next_col.entries.is_empty() {
            enter_column(s, tx, p, next_idx);
        } else if next_col.loading {
            s.panes[p].miller.enter_on_load = Some(next_idx);
        }
    }
    sync_to_pane_live(s, p);
    true
}

/// Imports a `Details -> Columns` chain into `pane` and syncs the active column back to `pane`.
/// Returns `true` when `pane.loc` changed.
pub(crate) fn import_chain_into(pane: &mut Pane, chain: Vec<(Location, Option<String>, Vec<Entry>)>) -> bool {
    let mut miller = std::mem::take(&mut pane.miller);
    miller.import_chain(pane, chain);
    pane.miller = miller;
    sync_to_pane(pane)
}

/// [`import_chain_into`] for an active pane in `State`, bumping `s.live[p]` whenever `pane.loc`
/// changes so any in-flight `Msg::Listed` for the previous root folder is safely discarded.
pub(crate) fn import_chain_into_live(
    s: &mut State,
    p: usize,
    chain: Vec<(Location, Option<String>, Vec<Entry>)>,
) {
    if import_chain_into(&mut s.panes[p], chain) {
        s.live[p].fetch_add(1, Ordering::Relaxed);
    }
}

/// Mirrors `cols[active_col]` into `pane.{loc, entries, selected, cursor, anchor, loading, error}`
/// so breadcrumbs, toolbar, status bar, search, copy-across gutter, paste, new folder, and context
/// menus all target the active Miller column seamlessly. Returns `true` when `pane.loc` changed.
pub(crate) fn sync_to_pane(pane: &mut Pane) -> bool {
    if pane.miller.cols.is_empty() {
        return false;
    }
    let active = pane.miller.active_col.min(pane.miller.cols.len() - 1);
    pane.miller.active_col = active;
    let col = &pane.miller.cols[active];
    let loc_changed = pane.loc != col.loc;
    pane.loc = col.loc.clone();
    pane.entries = col.entries.clone();
    pane.selected = col.selected.clone();
    pane.cursor = col.cursor.clone();
    pane.anchor = col.anchor.clone();
    if loc_changed || col.request_id != 0 {
        pane.loading = col.loading;
    } else {
        pane.loading = col.loading || pane.loading;
    }
    pane.error = col.error.clone();
    pane.version += 1;
    loc_changed
}

/// [`sync_to_pane`] for an active pane in `State`, bumping `s.live[p]` whenever `pane.loc` changes
/// so any in-flight `Msg::Listed` / `Msg::Unchanged` for the previous folder is safely discarded.
pub(crate) fn sync_to_pane_live(s: &mut State, p: usize) {
    if sync_to_pane(&mut s.panes[p]) {
        s.live[p].fetch_add(1, Ordering::Relaxed);
    }
}

/// Cancels any in-flight `Msg::MillerListed` on `cols[active_col]` when `pane::list` takes over
/// reloading the active column via `Msg::Listed`.
pub(crate) fn cancel_active_col_load(pane: &mut Pane) {
    let active = pane.miller.active_col;
    if let Some(col) = pane.miller.cols.get_mut(active) {
        col.cancel_in_flight();
        col.request_id = 0;
        col.loading = false;
        col.loading_since = None;
        col.redo = false;
    }
}

/// Updates `pane.miller` when the pane's own `Msg::Listed` finishes (for root col 0 or any active
/// column whose location matched `pane.loc`). Returns `true` when a mid-load mutation set
/// `col.redo = true` and the pane-level listing has now finished (`!pane.loading`), telling the
/// caller to evict cache and trigger a fresh `pane::load`.
pub(crate) fn sync_root_listed(pane: &mut Pane) -> bool {
    let folder_time = pane.folder_time.as_ref().and_then(|(dir, t)| match &pane.loc {
        Location::Local(cur) if cur == dir => *t,
        _ => None,
    });
    if pane.miller.cols.is_empty() {
        reset_pane(pane);
        return false;
    }
    let Some(idx) = pane.miller.cols.iter().position(|c| c.loc == pane.loc) else {
        reset_pane(pane);
        return false;
    };
    let entries = pane.entries.clone();
    let loading = pane.loading;
    let error = pane.error.clone();
    let loc = pane.loc.clone();
    let is_active = pane.miller.active_col == idx;
    let col = &mut pane.miller.cols[idx];
    col.cancel_in_flight();
    col.request_id = 0;
    col.loading = false;
    col.loading_since = None;
    let redo = if loading { false } else { std::mem::take(&mut col.redo) };
    col.entries = entries.clone();
    col.error = error;
    col.folder_time = folder_time;
    col.version += 1;
    if is_active {
        col.selected = pane.selected.clone();
        col.anchor = pane.anchor.clone();
        col.cursor = pane.cursor.clone();
    }
    col.prune_selection();
    let opened_gone = !loading && col.opened_child.as_deref().is_some_and(|id| col.entry(id).is_none());
    if opened_gone {
        col.opened_child = None;
        pane.miller.truncate_cols(idx + 1);
        pane.miller.active_col = pane.miller.active_col.min(idx);
    }
    if !loading && !redo && pane.error.is_none() {
        pane.miller.put_cache(loc, entries, folder_time);
    }
    if pane.miller.active_col == idx {
        let _ = sync_to_pane(pane);
    }
    if !loading {
        pane.miller.clear_held_end_if_idle();
    }
    if !pane.miller.is_split() {
        pane.miller.clear_split_keep_cache();
    }
    redo
}

/// Focuses an existing column matching `target` without reloading (closing columns past `target`).
/// Focusing column 0 (the root breadcrumb) closes the side-by-side split and restores the pane's
/// original full-width view mode. Returns `false` if `target` is outside the current column chain.
pub(crate) fn focus_breadcrumb(s: &mut State, tx: &mut Tx, p: usize, target: &Location) -> bool {
    if !s.panes[p].is_miller_split() {
        return false;
    }
    let Some(idx) = s.panes[p].miller.cols.iter().position(|c| c.loc == *target) else {
        return false;
    };
    s.active = p;
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
        actions::cancel_rename(s);
    }
    if idx == 0 {
        let prev_opened = s.panes[p].miller.cols[0].opened_child.take();
        if let Some(id) = prev_opened.filter(|id| s.panes[p].miller.cols[0].entry(id).is_some()) {
            s.panes[p].miller.cols[0].selected = [id.clone()].into();
            s.panes[p].miller.cols[0].cursor = Some(id.clone());
            s.panes[p].miller.cols[0].anchor = Some(id);
        }
        close_split(s, p, Some(tx));
        return true;
    }
    let miller = &mut s.panes[p].miller;
    miller.pending_open = None;
    miller.enter_on_load = None;
    miller.held_end = 0.0;
    let prev_opened = miller.cols[idx].opened_child.take();
    miller.truncate_cols(idx + 1);
    miller.active_col = idx;
    for (i, c) in miller.cols.iter_mut().enumerate() {
        if i != idx {
            c.selected.clear();
        }
    }
    if let Some(id) = prev_opened.filter(|id| miller.cols[idx].entry(id).is_some()) {
        miller.cols[idx].selected = [id.clone()].into();
        miller.cols[idx].cursor = Some(id.clone());
        miller.cols[idx].anchor = Some(id);
    }
    sync_to_pane_live(s, p);
    schedule_reveal(s, tx, p, idx);
    true
}

/// Single-click on row `id` in column `col_idx` of pane `p`.
pub(crate) fn click_row(s: &mut State, tx: &mut Tx, p: usize, col_idx: usize, id: &str, ctrl: bool, shift: bool) {
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return;
        }
    }
    s.active = p;
    s.kbd_sel[p].stop();
    ensure_root_pane(&mut s.panes[p]);
    if col_idx >= s.panes[p].miller.cols.len() {
        return;
    }
    let entry = {
        let miller = &mut s.panes[p].miller;
        let Some(entry) = miller.cols[col_idx].entry(id).cloned() else {
            return;
        };
        miller.active_col = col_idx;
        miller.enter_on_load = None;
        clear_other_selections(miller, col_idx);
        apply_col_click(&mut miller.cols[col_idx], id, ctrl, shift);
        entry
    };

    if !ctrl && !shift && entry.is_dir {
        if is_already_open(&s.panes[p].miller, col_idx, id) {
            // Focuses `col_idx` and selects the already-open folder WITHOUT truncating deeper
            // columns or resizing any column (matches Windhawk).
            s.panes[p].miller.pending_open = None;
            sync_to_pane_live(s, p);
            schedule_reveal(s, tx, p, col_idx);
        } else {
            open_folder_at(s, tx, p, col_idx, &entry, false);
            sync_to_pane_live(s, p);
        }
    } else {
        // Sibling file or multi-select: keep deeper columns open and preserve `opened_child`.
        s.panes[p].miller.pending_open = None;
        sync_to_pane_live(s, p);
        schedule_reveal(s, tx, p, col_idx);
    }
}

/// Click on the trailing `>` chevron of folder `id` in column `col_idx`:
/// - If `id` is already opened into `col_idx + 1`:
///   - `col_idx == 0` closes the entire side-column split back to the original view mode.
///   - `col_idx > 0` closes `cols[col_idx + 1..]` and focuses `col_idx` on `id`.
/// - Otherwise opens `id` into `col_idx + 1` as usual.
pub(crate) fn toggle_chevron_at(s: &mut State, tx: &mut Tx, p: usize, col_idx: usize, id: &str) {
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return;
        }
    }
    s.active = p;
    s.kbd_sel[p].stop();
    ensure_root_pane(&mut s.panes[p]);
    if col_idx >= s.panes[p].miller.cols.len() {
        return;
    }
    let is_opened = s.panes[p].miller.cols[col_idx].opened_child.as_deref() == Some(id);
    if is_opened {
        if col_idx == 0 {
            let root = &mut s.panes[p].miller.cols[0];
            root.opened_child = None;
            if root.entry(id).is_some() {
                root.selected = [id.to_string()].into();
                root.cursor = Some(id.to_string());
                root.anchor = Some(id.to_string());
            }
            close_split(s, p, Some(tx));
        } else {
            let miller = &mut s.panes[p].miller;
            miller.pending_open = None;
            miller.enter_on_load = None;
            miller.held_end = 0.0;
            miller.cols[col_idx].opened_child = None;
            miller.truncate_cols(col_idx + 1);
            miller.active_col = col_idx;
            clear_other_selections(miller, col_idx);
            let col = &mut miller.cols[col_idx];
            if col.entry(id).is_some() {
                col.selected = [id.to_string()].into();
                col.cursor = Some(id.to_string());
                col.anchor = Some(id.to_string());
            }
            sync_to_pane_live(s, p);
            schedule_reveal(s, tx, p, col_idx);
        }
    } else {
        click_row(s, tx, p, col_idx, id, false, false);
    }
}

/// Double-click (or Enter) on row `id` in column `col_idx`: folders navigate column 0 root into
/// that folder; files open normally.
pub(crate) fn double_click_row(s: &mut State, _tx: &mut Tx, p: usize, col_idx: usize, id: &str) {
    s.active = p;
    ensure_root_pane(&mut s.panes[p]);
    let (col_loc, entry, root_loc) = {
        let miller = &s.panes[p].miller;
        let Some(col) = miller.cols.get(col_idx) else {
            return;
        };
        let Some(entry) = col.entry(id).cloned() else {
            return;
        };
        let root_loc = miller.cols[0].loc.clone();
        (col.loc.clone(), entry, root_loc)
    };
    actions::remember_search(s, p);
    if !entry.is_dir {
        s.panes[p].miller.active_col = col_idx;
        sync_to_pane_live(s, p);
        actions::record_recent_entry(s, &col_loc, &entry);
        actions::open_file(s, p, &entry);
        return;
    }
    if actions::found_folder(&col_loc, &entry).is_some() {
        s.panes[p].miller.active_col = col_idx;
        sync_to_pane_live(s, p);
        actions::open_found_folder(s, p, &entry);
        return;
    }
    let target = folder_in(&col_loc, &entry);
    // Restore column 0's root on `pane.loc` so Back returns to the previous root folder.
    if root_loc != target {
        s.panes[p].loc = root_loc;
    }
    crate::navigate(s, p, target);
}

/// Click on empty space inside column `col_idx`: activates that column and clears its selection
/// while keeping deeper columns open.
pub(crate) fn click_empty(s: &mut State, p: usize, col_idx: usize) {
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return;
        }
    }
    s.active = p;
    s.kbd_sel[p].stop();
    ensure_root_pane(&mut s.panes[p]);
    let miller = &mut s.panes[p].miller;
    if col_idx >= miller.cols.len() {
        return;
    }
    miller.active_col = col_idx;
    miller.pending_open = None;
    miller.enter_on_load = None;
    for c in &mut miller.cols {
        c.selected.clear();
    }
    sync_to_pane_live(s, p);
}

fn select_for_action(s: &mut State, p: usize, col_idx: usize, id: &str) -> bool {
    if s.renaming.is_some() {
        actions::cancel_rename(s);
    }
    s.active = p;
    ensure_root_pane(&mut s.panes[p]);
    let miller = &mut s.panes[p].miller;
    if col_idx >= miller.cols.len() {
        return false;
    }
    miller.active_col = col_idx;
    clear_other_selections(miller, col_idx);
    let col = &mut miller.cols[col_idx];
    if !col.selected.contains(id) {
        col.selected = [id.to_string()].into();
        col.anchor = Some(id.to_string());
    }
    col.cursor = Some(id.to_string());
    sync_to_pane_live(s, p);
    true
}

/// Right-click on row `id` in column `col_idx`: selects it if unselected, syncs to pane, and opens
/// the standard context menu targeting that column's location.
pub(crate) fn right_click_row(s: &mut State, p: usize, col_idx: usize, id: &str, at: rune::PointerPress, tx: &mut Tx) {
    if select_for_action(s, p, col_idx, id) {
        tx.focus(pane_key(p), false);
        actions::open_context_menu(s, p, at);
    }
}

/// Right-click on empty space inside column `col_idx`: clears selection, syncs that column's
/// location to `Pane`, and opens the folder context menu (New / Paste / Sort / Refresh).
pub(crate) fn right_click_empty(s: &mut State, p: usize, col_idx: usize, at: rune::PointerPress, tx: &mut Tx) {
    click_empty(s, p, col_idx);
    tx.focus(pane_key(p), false);
    actions::open_context_menu(s, p, at);
}

/// Activates column `col_idx` and ensures `id` is selected before starting a drag operation.
pub(crate) fn activate_for_drag(s: &mut State, p: usize, col_idx: usize, id: &str) {
    select_for_action(s, p, col_idx, id);
}

/// Opens folder `entry` from column `col_idx` into column `col_idx + 1`.
/// Uses the per-pane LRU cache when valid, checks encrypted folder locks, and debounces remote
/// folders by `REMOTE_DEBOUNCE_SECS` when `debounce_if_remote` is true.
pub(crate) fn open_folder_at(
    s: &mut State,
    tx: &mut Tx,
    p: usize,
    col_idx: usize,
    entry: &Entry,
    debounce_if_remote: bool,
) {
    if !entry.is_dir {
        return;
    }
    ensure_root_pane(&mut s.panes[p]);
    if col_idx >= s.panes[p].miller.cols.len() {
        return;
    }
    let parent_loc = s.panes[p].miller.cols[col_idx].loc.clone();
    let raw_target = folder_in(&parent_loc, entry);
    let target = encrypted::opened(s, raw_target);

    // Locked encrypted folder: prompt for password rather than opening a broken column.
    if (encrypted::of_entry(s, &parent_loc, entry).is_some()
        || matches!(&target, Location::Server { server, .. } if server.protocol == openexplorer_remote::Protocol::Crypt))
        && encrypted::asks(s, p, &target)
    {
        return;
    }

    let anim_dir = compute_anim_dir(&s.panes[p].miller, col_idx, &entry.id);

    // Instant hit from the per-pane LRU cache ONLY for local disks (verified against folder_time)
    // and simulated Mock folders; remote/cloud/UNC folders always revalidate in the background
    // (showing cached entries as an immediate placeholder inside `execute_open_folder`).
    let is_sync_target = matches!(&target, Location::Mock(_))
        || matches!(&target, Location::Local(dir) if mounts::on_local_disk(dir));
    if is_sync_target && let Some((mut cached_entries, cached_time)) = s.panes[p].miller.get_cache(&target) {
        let fresh = match &target {
            Location::Local(dir) => cached_time.is_some() && model::folder_time(dir) == cached_time,
            Location::Mock(_) => true,
            _ => false,
        };
        if fresh {
            let sort = s.panes[p].sort;
            model::sort_entries(&target, sort, &mut cached_entries);
            let animate = s.settings.animations;
            let next_col = col_idx + 1;
            let miller = &mut s.panes[p].miller;
            miller.pending_open = None;
            miller.held_end = 0.0;
            let prev_w = miller.cols.get(next_col).and_then(|c| c.width_override);
            miller.cols[col_idx].opened_child = Some(entry.id.clone());
            miller.truncate_cols(next_col);
            let mut col = MillerCol::new(target);
            col.entries = cached_entries;
            col.folder_time = cached_time;
            col.width_override = prev_w;
            col.version = 1;
            if animate && anim_dir != 0 {
                col.anim_dir = anim_dir;
            }
            miller.cols.push(col);
            tx.scroll_to_instant(col_key(p, next_col), 0.0, 0.0);
            schedule_reveal(s, tx, p, next_col);
            return;
        }
        s.panes[p].miller.evict_cache(&target);
    }

    if debounce_if_remote && is_remote_location(s, &target) {
        let due_at = s.now + REMOTE_DEBOUNCE_SECS;
        s.panes[p].miller.pending_open = Some(PendingOpen {
            col_idx,
            entry_id: entry.id.clone(),
            target,
            due_at,
            anim_dir,
        });
        tx.wake_at(due_at);
        return;
    }

    execute_open_folder(s, tx, p, col_idx, &entry.id, target, anim_dir);
}

/// Retries loading a failed column `col_idx` (click-to-retry).
pub(crate) fn retry_col(s: &mut State, tx: &mut Tx, p: usize, col_idx: usize) {
    ensure_root_pane(&mut s.panes[p]);
    if col_idx >= s.panes[p].miller.cols.len() {
        return;
    }
    let loc = s.panes[p].miller.cols[col_idx].loc.clone();
    s.panes[p].miller.evict_cache(&loc);
    start_load_col(s, tx, p, col_idx);
    if s.panes[p].miller.active_col == col_idx {
        sync_to_pane_live(s, p);
    }
}

/// Moves selection up/down (or by page/home/end delta) inside the active column.
pub(crate) fn key_up_down(s: &mut State, tx: &mut Tx, p: usize, delta: isize, extend: bool) {
    s.active = p;
    ensure_root_pane(&mut s.panes[p]);
    let col_idx = s.panes[p].miller.active_col.min(s.panes[p].miller.cols.len().saturating_sub(1));
    let len = s.panes[p].miller.cols[col_idx].entries.len();
    if len == 0 {
        return;
    }
    let at = s.panes[p].miller.cols[col_idx]
        .cursor
        .as_deref()
        .and_then(|c| s.panes[p].miller.cols[col_idx].index_of(c));
    let next_i = match at {
        None => if delta >= 0 { 0 } else { len - 1 },
        Some(i) => (i as isize + delta).clamp(0, len as isize - 1) as usize,
    };
    let entry = s.panes[p].miller.cols[col_idx].entries[next_i].clone();
    {
        let miller = &mut s.panes[p].miller;
        miller.active_col = col_idx;
        miller.enter_on_load = None;
        clear_other_selections(miller, col_idx);
        let col = &mut miller.cols[col_idx];
        if extend {
            let anchor_id = col.anchor.clone().or_else(|| col.cursor.clone()).unwrap_or_else(|| entry.id.clone());
            col.anchor = Some(anchor_id.clone());
            let a = col.index_of(&anchor_id).unwrap_or(next_i);
            let (lo, hi) = if a <= next_i { (a, next_i) } else { (next_i, a) };
            col.selected = col.entries[lo..=hi].iter().map(|e| e.id.clone()).collect();
        } else {
            col.selected = [entry.id.clone()].into();
            col.anchor = Some(entry.id.clone());
        }
        col.cursor = Some(entry.id.clone());
    }
    if !extend && entry.is_dir {
        if is_already_open(&s.panes[p].miller, col_idx, &entry.id) {
            s.panes[p].miller.pending_open = None;
        } else {
            open_folder_at(s, tx, p, col_idx, &entry, true);
        }
    } else {
        s.panes[p].miller.pending_open = None;
    }
    sync_to_pane_live(s, p);
    tx.scroll_into_view_in(col_key(p, col_idx), col_row_key(col_idx, &entry.id));
    schedule_reveal(s, tx, p, col_idx);
}

/// Right arrow: opens the focused folder (if needed) and enters the next column, or queues
/// `enter_on_load` while a remote column is still loading.
pub(crate) fn key_right(s: &mut State, tx: &mut Tx, p: usize) {
    s.active = p;
    ensure_root_pane(&mut s.panes[p]);
    let col_idx = s.panes[p].miller.active_col.min(s.panes[p].miller.cols.len().saturating_sub(1));

    // Flush any debounced open for this column right away.
    if let Some(pending) = s.panes[p].miller.pending_open.take()
        && pending.col_idx == col_idx
    {
        execute_open_folder(s, tx, p, pending.col_idx, &pending.entry_id, pending.target, pending.anim_dir);
    }

    let focused_dir = {
        let col = &s.panes[p].miller.cols[col_idx];
        col.cursor
            .as_deref()
            .or_else(|| col.selected.iter().next().map(String::as_str))
            .and_then(|id| col.entry(id))
            .filter(|e| e.is_dir)
            .cloned()
    };

    if let Some(dir) = focused_dir {
        let already_open = s.panes[p].miller.cols[col_idx].opened_child.as_deref() == Some(dir.id.as_str())
            && s.panes[p].miller.cols.len() > col_idx + 1;
        if !already_open {
            open_folder_at(s, tx, p, col_idx, &dir, false);
        }
    }

    let next_idx = col_idx + 1;
    if let Some(next_col) = s.panes[p].miller.cols.get(next_idx) {
        if !next_col.entries.is_empty() {
            enter_column(s, tx, p, next_idx);
        } else if next_col.loading {
            s.panes[p].miller.enter_on_load = Some(next_idx);
        }
    }
    sync_to_pane_live(s, p);
}

/// Left arrow: moves focus to the parent column on its opened folder; in column 0 closes deeper
/// columns without navigating above root.
pub(crate) fn key_left(s: &mut State, tx: &mut Tx, p: usize) {
    s.active = p;
    ensure_root_pane(&mut s.panes[p]);
    let miller = &mut s.panes[p].miller;
    miller.pending_open = None;
    miller.enter_on_load = None;
    if miller.active_col > 0 {
        let parent_idx = miller.active_col - 1;
        miller.active_col = parent_idx;
        clear_other_selections(miller, parent_idx);
        let parent = &mut miller.cols[parent_idx];
        let pick = parent
            .opened_child
            .clone()
            .filter(|id| parent.entry(id).is_some())
            .or_else(|| parent.cursor.clone().filter(|id| parent.entry(id).is_some()))
            .or_else(|| parent.entries.first().map(|e| e.id.clone()));
        if let Some(id) = pick {
            parent.selected = [id.clone()].into();
            parent.cursor = Some(id.clone());
            parent.anchor = Some(id.clone());
            sync_to_pane_live(s, p);
            tx.scroll_into_view_in(col_key(p, parent_idx), col_row_key(parent_idx, &id));
        } else {
            sync_to_pane_live(s, p);
        }
        schedule_reveal(s, tx, p, parent_idx);
    } else if miller.cols.len() > 1 {
        let _ = miller;
        close_split(s, p, Some(tx));
    }
}

/// Enter key: opens the selected folder as column 0 root, or opens the selected file.
pub(crate) fn key_enter(s: &mut State, tx: &mut Tx, p: usize) {
    ensure_root_pane(&mut s.panes[p]);
    let col_idx = s.panes[p].miller.active_col.min(s.panes[p].miller.cols.len().saturating_sub(1));
    let target_id = {
        let col = &s.panes[p].miller.cols[col_idx];
        if col.selected.len() == 1 {
            col.selected.iter().next().cloned()
        } else if col.selected.is_empty() {
            col.cursor.clone()
        } else {
            s.status = t!("actions.select_just_one_item_to").into();
            None
        }
    };
    if let Some(id) = target_id {
        double_click_row(s, tx, p, col_idx, &id);
    }
}

/// Ctrl+A: selects every item in the active column.
pub(crate) fn select_all_active(s: &mut State, p: usize) {
    s.active = p;
    ensure_root_pane(&mut s.panes[p]);
    let miller = &mut s.panes[p].miller;
    let col_idx = miller.active_col.min(miller.cols.len().saturating_sub(1));
    clear_other_selections(miller, col_idx);
    let col = &mut miller.cols[col_idx];
    col.selected = col.entries.iter().map(|e| e.id.clone()).collect();
    sync_to_pane_live(s, p);
}

/// Locates the pane (active `s.panes[p]` or stashed `s.tabs[tp].items[ti].pane`) that owns
/// in-flight Miller `request` at column `col`.
enum MillerTarget {
    Active(usize, usize),
    Stashed(usize, usize, usize),
}

fn find_loading_col(s: &State, hint_pane: usize, hint_col: usize, request: u64) -> Option<MillerTarget> {
    let find_in = |pane: &Pane| -> Option<usize> {
        if pane.miller.cols.get(hint_col).is_some_and(|c| c.request_id == request) {
            return Some(hint_col);
        }
        pane.miller.cols.iter().position(|c| c.request_id == request)
    };
    if hint_pane < s.panes.len()
        && let Some(ci) = find_in(&s.panes[hint_pane])
    {
        return Some(MillerTarget::Active(hint_pane, ci));
    }
    for (p, pane) in s.panes.iter().enumerate() {
        if p != hint_pane
            && let Some(ci) = find_in(pane)
        {
            return Some(MillerTarget::Active(p, ci));
        }
    }
    for (tp, strip) in s.tabs.iter().enumerate() {
        for (ti, item) in strip.items.iter().enumerate() {
            if let Some(pane) = item.pane.as_ref()
                && let Some(ci) = find_in(pane)
            {
                return Some(MillerTarget::Stashed(tp, ti, ci));
            }
        }
    }
    None
}

/// Receives a background listing page for column `col` of pane `pane`, routing by unique
/// `request` id across both active panes and stashed tabs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_listed(
    s: &mut State,
    tx: &mut Tx,
    pane: usize,
    _moves: u64,
    col: usize,
    request: u64,
    part: Part,
    result: Result<Vec<Entry>, String>,
) {
    let Some(target) = find_loading_col(s, pane, col, request) else {
        return;
    };
    let col_loc = match target {
        MillerTarget::Active(p, ci) => {
            if !s.panes[p].is_miller_split() {
                return;
            }
            s.panes[p].miller.cols[ci].loc.clone()
        }
        MillerTarget::Stashed(tp, ti, ci) => {
            s.tabs[tp].items[ti].pane.as_ref().expect("matched stashed pane").miller.cols[ci].loc.clone()
        }
    };
    if !crate::expand::location_still_registered(s, &col_loc) {
        match target {
            MillerTarget::Active(p, _) => {
                let _ = purge_matching_locations_live(s, p, |l| l == &col_loc);
            }
            MillerTarget::Stashed(tp, ti, _) => {
                if let Some(stashed) = s.tabs[tp].items[ti].pane.as_mut() {
                    let _ = purge_matching_locations(stashed, |l| l == &col_loc);
                }
            }
        }
        return;
    }

    match target {
        MillerTarget::Active(p, ci) => apply_active_col_listed(s, tx, p, ci, part, result),
        MillerTarget::Stashed(tp, ti, ci) => apply_stashed_col_listed(s, tp, ti, ci, part, result),
    }
}

struct ColPageOut {
    cache_put: Option<(Location, Vec<Entry>, Option<SystemTime>)>,
    drive_cache_put: Option<(cache::Key, Vec<Entry>)>,
    fail_msg: Option<String>,
    crypt_err: Option<(Location, String)>,
    redo: bool,
}

fn apply_col_page(
    col: &mut MillerCol,
    sort: (SortCol, bool),
    part: Part,
    result: Result<Vec<Entry>, String>,
) -> ColPageOut {
    let is_cached = part == Part::Cached;
    let (first, more) = match part {
        Part::Cached => (true, true),
        Part::Page { first, more } => (first, more),
    };
    let mut out = ColPageOut {
        cache_put: None,
        drive_cache_put: None,
        fail_msg: None,
        crypt_err: None,
        redo: false,
    };
    match result {
        Ok(mut entries) => {
            if first {
                model::sort_entries(&col.loc, sort, &mut entries);
                col.entries = entries;
                col.error = None;
            } else {
                col.entries.extend(entries);
                model::sort_entries(&col.loc, sort, &mut col.entries);
            }
            col.loading = more;
            if !more {
                col.loading_since = None;
                col.cancel = None;
                out.redo = std::mem::take(&mut col.redo);
                col.prune_selection();
                if !is_cached && !out.redo {
                    out.cache_put = Some((col.loc.clone(), col.entries.clone(), col.folder_time));
                    if let Some(k) = cache::key(&col.loc) {
                        out.drive_cache_put = Some((k, col.entries.clone()));
                    }
                }
            }
            col.version += 1;
        }
        Err(err) => {
            if first {
                col.error = Some(err.clone());
                col.entries.clear();
                out.crypt_err = Some((col.loc.clone(), err));
            } else {
                out.fail_msg = Some(tr!("main.couldnt_finish_the_listing_showing", error = err));
            }
            col.loading = false;
            col.loading_since = None;
            col.cancel = None;
            out.redo = std::mem::take(&mut col.redo);
            col.version += 1;
        }
    }
    out
}

fn apply_active_col_listed(
    s: &mut State,
    tx: &mut Tx,
    pane: usize,
    col: usize,
    part: Part,
    result: Result<Vec<Entry>, String>,
) {
    let sort = s.panes[pane].sort;
    let out = apply_col_page(&mut s.panes[pane].miller.cols[col], sort, part, result);

    if let Some((loc, entries, ft)) = out.cache_put {
        s.panes[pane].miller.put_cache(loc, entries, ft);
    }
    if let Some((k, entries)) = out.drive_cache_put {
        s.cache.put(k, Arc::new(entries), None);
    }
    if let Some(msg) = out.fail_msg {
        crate::fail(s, msg);
    }
    if let Some((loc, err)) = out.crypt_err {
        let locked = err == t!("remote.crypt_password_needed") || err == t!("remote.crypt_wrong_password");
        if locked && s.dialog.is_none() {
            let _ = encrypted::asks(s, pane, &loc);
        }
    }

    // Complete pending `Right`-arrow entry once the column finishes loading.
    if s.panes[pane].miller.enter_on_load == Some(col) {
        let ready = s.panes[pane].miller.cols.get(col).is_some_and(|c| !c.loading);
        if ready {
            s.panes[pane].miller.enter_on_load = None;
            let has_items = s.panes[pane].miller.cols.get(col).is_some_and(|c| !c.entries.is_empty());
            if has_items {
                let miller = &mut s.panes[pane].miller;
                miller.active_col = col;
                clear_other_selections(miller, col);
                if let Some(first_id) = miller.cols[col].entries.first().map(|e| e.id.clone()) {
                    miller.cols[col].selected = [first_id.clone()].into();
                    miller.cols[col].cursor = Some(first_id.clone());
                    miller.cols[col].anchor = Some(first_id);
                }
            }
        }
    }

    if s.panes[pane].miller.active_col == col {
        sync_to_pane_live(s, pane);
    }
    if !s.panes[pane].miller.cols.iter().any(|c| c.loading) && s.panes[pane].miller.held_end > 0.0 {
        s.panes[pane].miller.held_end = 0.0;
        let active = s.panes[pane].miller.active_col;
        schedule_reveal(s, tx, pane, active);
    }
    if s.settings.animations {
        tx.animated();
    }
    crate::drop_stale_rename(s, pane);

    if out.redo && col < s.panes[pane].miller.cols.len() {
        let loc = s.panes[pane].miller.cols[col].loc.clone();
        s.panes[pane].miller.evict_cache(&loc);
        start_load_col(s, tx, pane, col);
        if s.panes[pane].miller.active_col == col {
            sync_to_pane_live(s, pane);
        }
    }
}

fn apply_stashed_col_listed(
    s: &mut State,
    tp: usize,
    ti: usize,
    col: usize,
    part: Part,
    result: Result<Vec<Entry>, String>,
) {
    let mut drive_cache_put = None;
    if let Some(pane) = s.tabs[tp].items[ti].pane.as_mut()
        && col < pane.miller.cols.len()
    {
        let sort = pane.sort;
        let out = apply_col_page(&mut pane.miller.cols[col], sort, part, result);
        if out.redo {
            pane.miller.cols[col].redo = true;
        }
        if let Some((loc, entries, ft)) = out.cache_put {
            pane.miller.put_cache(loc, entries, ft);
        }
        drive_cache_put = out.drive_cache_put;
        pane.miller.clear_held_end_if_idle();
        if pane.miller.active_col == col {
            let _ = sync_to_pane(pane);
        }
    }
    if let Some((k, entries)) = drive_cache_put {
        s.cache.put(k, Arc::new(entries), None);
    }
}

/// Reloads any Miller columns marked dirty (`redo == true`) while this tab was stashed
/// (called from `tabs::bring_in`).
pub(crate) fn reload_dirty_cols(s: &mut State, tx: &mut Tx, p: usize) -> bool {
    if p >= s.panes.len() || !s.panes[p].is_miller_split() {
        return false;
    }
    let dirty: Vec<usize> = s.panes[p]
        .miller
        .cols
        .iter()
        .enumerate()
        .filter(|(_, c)| c.redo && !c.loading)
        .map(|(i, _)| i)
        .collect();
    if dirty.is_empty() {
        return false;
    }
    for idx in dirty {
        let loc = s.panes[p].miller.cols[idx].loc.clone();
        s.panes[p].miller.evict_cache(&loc);
        s.panes[p].miller.cols[idx].redo = false;
        start_load_col(s, tx, p, idx);
        if s.panes[p].miller.active_col == idx {
            sync_to_pane_live(s, p);
        }
    }
    true
}

/// Advances Miller column timers: remote keyboard debounce, delayed chevron spinner (`260ms` delay,
/// `300ms` min display), and native-refresh zero-rebuild horizontal scroll tween.
pub(crate) fn tick_timers(s: &mut State, tx: &mut Tx, now: f64) -> bool {
    let mut changed = false;
    let mut anim_wake = false;
    let count = s.settings.pane_layout.count().min(s.panes.len());
    let animate = s.settings.animations;

    for p in 0..count {
        if !s.panes[p].is_miller_split() {
            continue;
        }
        // 1. Remote keyboard debounce.
        let due_open = match &s.panes[p].miller.pending_open {
            Some(po) if now >= po.due_at => s.panes[p].miller.pending_open.take(),
            Some(po) => {
                tx.wake_at(po.due_at);
                None
            }
            None => None,
        };
        if let Some(po) = due_open {
            let still_focused = s.panes[p]
                .miller
                .cols
                .get(po.col_idx)
                .is_some_and(|c| c.cursor.as_deref() == Some(po.entry_id.as_str()));
            if still_focused {
                if animate {
                    tx.animated();
                }
                execute_open_folder(s, tx, p, po.col_idx, &po.entry_id, po.target, po.anim_dir);
                changed = true;
            }
        }

        // 2. Spinner delay / minimum display hold.
        for col in &mut s.panes[p].miller.cols {
            if col.loading {
                if let Some(since) = col.loading_since {
                    if col.spinner_shown_at.is_none() {
                        if now - since >= SPINNER_DELAY_SECS {
                            col.spinner_shown_at = Some(now);
                            tx.wake_at(now + 1.0 / 30.0);
                            changed = true;
                        } else {
                            tx.wake_at(since + SPINNER_DELAY_SECS);
                        }
                    } else {
                        tx.wake_at(now + 1.0 / 30.0);
                        changed = true;
                    }
                }
            } else if let Some(shown_at) = col.spinner_shown_at {
                if now - shown_at >= SPINNER_MIN_SECS {
                    col.spinner_shown_at = None;
                    changed = true;
                } else {
                    tx.wake_at(shown_at + SPINNER_MIN_SECS);
                    changed = true;
                }
            }
        }

        // 3. Deferred horizontal scroll reveal (pre-layout fallback, no view rebuild needed).
        if let Some(target_x) = s.panes[p].miller.scroll_target_x.take() {
            start_scroll_tween(s, tx, p, target_x, animate);
        }

        // 4. Native-refresh zero-rebuild horizontal scroll tween (cancelled on manual scroll).
        if let Some(mut st) = s.panes[p].miller.anim.scroll_tween {
            let scroll = s.views[p].scroll.get();
            if st.last_applied_x.is_some_and(|prev| (scroll.x - prev.min(scroll.max_x)).abs() > 2.0) {
                s.panes[p].miller.anim.scroll_tween = None;
            } else {
                let x = st.tween.value(now);
                st.last_applied_x = Some(x);
                tx.scroll_to_instant(strip_key(p), x, 0.0);
                if st.tween.done(now) {
                    s.panes[p].miller.anim.scroll_tween = None;
                } else {
                    s.panes[p].miller.anim.scroll_tween = Some(st);
                    anim_wake = true;
                }
            }
        }
    }
    if anim_wake {
        tx.wake_after(std::time::Duration::ZERO);
    }
    changed
}

/// Checks every open tracked local Miller column in pane `p` (optionally skipping those covered by
/// `local_watch`) for filesystem modification-time changes and refreshes modified columns.
pub(crate) fn refresh_local_if_changed(s: &mut State, p: usize, skip_covered: bool) -> bool {
    let indices: Vec<usize> = s.panes[p]
        .miller
        .cols
        .iter()
        .enumerate()
        .filter_map(|(idx, col)| match (&col.loc, col.folder_time) {
            (Location::Local(d), Some(ft))
                if !col.loading && (!skip_covered || !s.local_watch.covers_dir(d)) && model::folder_time(d) != Some(ft) =>
            {
                Some(idx)
            }
            _ => None,
        })
        .collect();
    refresh_local_col_indices(s, p, &indices)
}

/// Refreshes any open local Miller column in pane `p` matching `dir` (called by `local_watch`).
pub(crate) fn refresh_local_dir(s: &mut State, p: usize, dir: &std::path::Path) -> bool {
    refresh_local_dir_if_stale(s, p, dir, None)
}

/// Refreshes any open local Miller column in pane `p` matching `dir` whose recorded `folder_time`
/// differs from `only_if_time_ne` (or unconditionally when `None`).
pub(crate) fn refresh_local_dir_if_stale(
    s: &mut State,
    p: usize,
    dir: &std::path::Path,
    only_if_time_ne: Option<Option<std::time::SystemTime>>,
) -> bool {
    let indices: Vec<usize> = s.panes[p]
        .miller
        .cols
        .iter()
        .enumerate()
        .filter_map(|(idx, col)| match &col.loc {
            Location::Local(col_dir)
                if !col.loading
                    && crate::local_watch::same_dir(col_dir, dir)
                    && only_if_time_ne.is_none_or(|cur| col.folder_time != cur) =>
            {
                Some(idx)
            }
            _ => None,
        })
        .collect();
    refresh_local_col_indices(s, p, &indices)
}

/// Updates modified metadata for known entries inside any open local Miller column matching `dir`.
/// Returns `None` when a full column reload is needed.
pub(crate) fn update_local_modified_files(
    s: &mut State,
    p: usize,
    dir: &std::path::Path,
    files: &std::collections::HashSet<std::path::PathBuf>,
) -> Option<bool> {
    let indices: Vec<usize> = s.panes[p]
        .miller
        .cols
        .iter()
        .enumerate()
        .filter_map(|(idx, col)| match &col.loc {
            Location::Local(col_dir)
                if !col.loading && crate::local_watch::same_dir(col_dir, dir) =>
            {
                Some(idx)
            }
            _ => None,
        })
        .collect();
    if indices.is_empty() {
        return Some(false);
    }
    let show_hidden = s.settings.show_hidden;
    let sort = s.panes[p].sort;
    let mut changed = false;
    for idx in indices {
        let (col_dir, recorded_ft) = match &s.panes[p].miller.cols[idx].loc {
            Location::Local(d) => (d.clone(), s.panes[p].miller.cols[idx].folder_time),
            _ => continue,
        };
        if s.panes[p].miller.cols[idx].error.is_some() || model::folder_time(&col_dir) != recorded_ft {
            return None;
        }
        let col = &mut s.panes[p].miller.cols[idx];
        let (col_changed, reordered) =
            crate::local_watch::apply_modified_in_place(&mut col.entries, sort, show_hidden, files)?;
        if !col_changed {
            continue;
        }
        changed = true;
        if reordered {
            model::sort_entries(&Location::Local(col_dir.clone()), sort, &mut col.entries);
        }
        col.version += 1;
        let updated = col.entries.clone();
        s.panes[p].miller.put_cache(Location::Local(col_dir), updated, recorded_ft);
    }
    if changed {
        sync_to_pane_live(s, p);
    }
    Some(changed)
}

fn refresh_local_col_indices(s: &mut State, p: usize, indices: &[usize]) -> bool {
    if indices.is_empty() {
        return false;
    }
    let show_hidden = s.settings.show_hidden;
    let sort = s.panes[p].sort;
    let mut changed = false;
    let mut truncate_after: Option<usize> = None;

    for &idx in indices {
        let dir = match s.panes[p].miller.cols.get(idx).map(|c| &c.loc) {
            Some(Location::Local(d)) => d.clone(),
            _ => continue,
        };
        let cur_time = model::folder_time(&dir);
        let res = model::read_local(&dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display()));
        let loc = Location::Local(dir);
        let col = &mut s.panes[p].miller.cols[idx];
        col.folder_time = cur_time;
        match res {
            Ok(mut entries) => {
                model::sort_entries(&loc, sort, &mut entries);
                if col.error.is_none() && col.entries == entries {
                    continue;
                }
                changed = true;
                col.entries = entries.clone();
                col.error = None;
                col.prune_selection();
                col.version += 1;
                if col.opened_child.as_deref().is_some_and(|id| col.entry(id).is_none()) {
                    col.opened_child = None;
                    truncate_after.get_or_insert(idx);
                }
                s.panes[p].miller.put_cache(loc, entries, cur_time);
            }
            Err(e) => {
                if col.error.is_some() && col.entries.is_empty() {
                    continue;
                }
                changed = true;
                col.error = Some(e);
                col.entries.clear();
                col.opened_child = None;
                col.version += 1;
                truncate_after.get_or_insert(idx);
                s.panes[p].miller.evict_cache(&loc);
            }
        }
    }

    if let Some(idx) = truncate_after {
        if idx == 0 {
            close_split(s, p, None);
            return true;
        }
        s.panes[p].miller.truncate_cols(idx + 1);
        s.panes[p].miller.active_col = s.panes[p].miller.active_col.min(idx);
        s.panes[p].miller.clear_held_end_if_idle();
    }
    if changed {
        if !s.panes[p].miller.is_split() {
            close_split(s, p, None);
        } else {
            sync_to_pane_live(s, p);
            crate::drop_stale_rename(s, p);
        }
    }
    changed
}

/// Applies an incremental `Msg::Placed` update in place to matching Miller columns and
/// `miller.cache` entries without triggering redundant remote reloads; marks matching loading
/// columns with `redo = true`.
pub(crate) fn apply_placed(
    s: &mut State,
    p: usize,
    left: Option<(&Location, &str)>,
    arrived: Option<(&Location, &Entry)>,
) -> bool {
    if p >= s.panes.len() {
        return false;
    }
    let sort = s.panes[p].sort;
    let pane_loading = s.panes[p].loading;
    let matches_loc = |candidate: &Location, target: &Location| {
        let drive = actions::drive_folder(target);
        candidate == target || (drive.is_some() && actions::drive_folder(candidate) == drive)
    };
    let mut changed_active = false;
    let mut any_changed = false;
    let mut truncate_after: Option<usize> = None;
    let mut held_col: Vec<(usize, bool, bool)> = Vec::new();

    if let Some((from_loc, id)) = left {
        for (loc, entries, _) in &mut s.panes[p].miller.cache {
            if matches_loc(loc, from_loc) {
                entries.retain(|e| e.id != id);
            }
        }
        let active_col = s.panes[p].miller.active_col;
        for (idx, col) in s.panes[p].miller.cols.iter_mut().enumerate() {
            if !matches_loc(&col.loc, from_loc) {
                continue;
            }
            if col.loading || (idx == active_col && pane_loading) {
                col.redo = true;
                continue;
            }
            let was_selected = col.selected.contains(id);
            let was_cursor = col.cursor.as_deref() == Some(id);
            let before = col.entries.len();
            col.entries.retain(|e| e.id != id);
            if col.entries.len() != before {
                if was_selected || was_cursor {
                    held_col.push((idx, was_selected, was_cursor));
                }
                col.prune_selection();
                col.version += 1;
                any_changed = true;
                if idx == active_col {
                    changed_active = true;
                }
                if col.opened_child.as_deref() == Some(id) {
                    col.opened_child = None;
                    truncate_after.get_or_insert(idx);
                }
            }
        }
    }

    if let Some((to_loc, entry)) = arrived {
        let upsert = |loc: &Location, entries: &mut Vec<Entry>| {
            if let Some(slot) = entries.iter_mut().find(|e| e.id == entry.id) {
                *slot = entry.clone();
            } else {
                entries.push(entry.clone());
            }
            model::sort_entries(loc, sort, entries);
        };
        for (loc, entries, _) in &mut s.panes[p].miller.cache {
            if matches_loc(loc, to_loc) {
                upsert(loc, entries);
            }
        }
        let active_col = s.panes[p].miller.active_col;
        for (idx, col) in s.panes[p].miller.cols.iter_mut().enumerate() {
            if !matches_loc(&col.loc, to_loc) {
                continue;
            }
            if col.loading || (idx == active_col && pane_loading) {
                col.redo = true;
                continue;
            }
            upsert(&col.loc, &mut col.entries);
            if let Some(&(_, selected, cursor)) = held_col.iter().find(|h| h.0 == idx) {
                if selected {
                    col.selected.insert(entry.id.clone());
                }
                if cursor {
                    col.cursor = Some(entry.id.clone());
                }
            }
            col.version += 1;
            any_changed = true;
            if idx == active_col {
                changed_active = true;
            }
        }
    }

    if let Some(idx) = truncate_after {
        if idx == 0 {
            close_split(s, p, None);
            return true;
        }
        s.panes[p].miller.truncate_cols(idx + 1);
        s.panes[p].miller.active_col = s.panes[p].miller.active_col.min(idx);
        s.panes[p].miller.clear_held_end_if_idle();
        changed_active = true;
    }
    if changed_active {
        sync_to_pane_live(s, p);
    }
    if any_changed {
        crate::drop_stale_rename(s, p);
    }
    any_changed
}

/// Clears per-pane Miller cache and reloads all open columns in pane `p`, optionally skipping
/// `active_col` when `pane::load(s, p)` already reloads it.
pub(crate) fn reload_all_cols(s: &mut State, tx: &mut Tx, p: usize, skip_active: bool) {
    if p >= s.panes.len() {
        return;
    }
    s.panes[p].miller.clear_cache();
    let count = s.panes[p].miller.cols.len();
    let active = s.panes[p].miller.active_col;
    for idx in 0..count {
        if skip_active && idx == active {
            continue;
        }
        start_load_col(s, tx, p, idx);
        if s.panes[p].miller.active_col == idx {
            sync_to_pane_live(s, p);
        }
    }
}

/// Refreshes open Miller Drive columns (and evicts `miller.cache`) for `email`.
/// When `changed_locs` is `None` (`resync`), reloads all Drive columns for `email`.
pub(crate) fn reload_drive_changes(
    s: &mut State,
    tx: &mut Tx,
    p: usize,
    email: &str,
    changed_locs: Option<&[Location]>,
    skip_active: bool,
) {
    if p >= s.panes.len() {
        return;
    }
    let matches_drive = |candidate: &Location| -> bool {
        let Location::Drive { email: e, .. } = candidate else {
            return false;
        };
        if e != email {
            return false;
        }
        match changed_locs {
            None => true,
            Some(locs) => locs.iter().any(|target| {
                let d = actions::drive_folder(target);
                candidate == target || (d.is_some() && actions::drive_folder(candidate) == d)
            }),
        }
    };
    s.panes[p].miller.cache.retain(|(l, _, _)| !matches_drive(l));
    let active = s.panes[p].miller.active_col;
    let pane_loading = s.panes[p].loading;
    let mut to_reload = Vec::new();
    for (idx, col) in s.panes[p].miller.cols.iter_mut().enumerate() {
        if skip_active && idx == active {
            continue;
        }
        if !matches_drive(&col.loc) {
            continue;
        }
        if col.loading || (idx == active && pane_loading) {
            col.redo = true;
        } else {
            to_reload.push(idx);
        }
    }
    for idx in to_reload {
        start_load_col(s, tx, p, idx);
        if s.panes[p].miller.active_col == idx {
            sync_to_pane_live(s, p);
        }
    }
}

fn purge_matching_locations_inner(
    pane: &mut Pane,
    pred: impl Fn(&Location) -> bool,
    is_active: bool,
) -> (bool, bool, bool) {
    pane.miller.cache.retain(|(l, _, _)| !pred(l));
    let Some(first_match) = pane.miller.cols.iter().position(|c| pred(&c.loc)) else {
        return (false, false, false);
    };
    if first_match == 0 {
        pane.miller.clear();
        return (true, false, false);
    }
    let prev_active = pane.miller.active_col;
    let prev_pane_loading = pane.loading;
    let root_was_loading = first_match == 1
        && (pane.miller.cols[0].loading || (prev_active == 0 && prev_pane_loading));
    pane.miller.truncate_cols(first_match);
    pane.miller.cols[first_match - 1].opened_child = None;
    pane.miller.pending_open = None;
    pane.miller.enter_on_load = None;
    pane.miller.held_end = 0.0;
    if pane.miller.active_col >= first_match {
        pane.miller.active_col = first_match - 1;
    }
    let loc_changed = sync_to_pane(pane);
    let mut reload_root = false;
    if !pane.miller.is_split() {
        pane.miller.clear_split_keep_cache();
        if is_active {
            pane.loading = false;
            reload_root = root_was_loading;
        } else {
            pane.loading = root_was_loading;
        }
    }
    (false, loc_changed, reload_root)
}

/// Cancels and removes Miller columns and cached entries matching `pred`.
/// Truncates from the first matching column onward; returns `true` if `cols[0]` matched
/// (telling the caller to switch the pane to a fallback location).
pub(crate) fn purge_matching_locations(pane: &mut Pane, pred: impl Fn(&Location) -> bool) -> bool {
    purge_matching_locations_inner(pane, pred, false).0
}

/// [`purge_matching_locations`] for an active pane in `State`: bumps `s.live[p]` if `pane.loc`
/// changed, reloads root if its in-flight Miller load was cancelled on split exit, and drops any
/// stale rename on pane `p`.
pub(crate) fn purge_matching_locations_live(s: &mut State, p: usize, pred: impl Fn(&Location) -> bool) -> bool {
    let (root_gone, loc_changed, reload_root) = purge_matching_locations_inner(&mut s.panes[p], pred, true);
    if loc_changed {
        s.live[p].fetch_add(1, Ordering::Relaxed);
    }
    if !root_gone && !s.panes[p].is_miller_split() && s.panes[p].shown_mode() == model::ViewMode::Details && s.settings.expandable_folders {
        crate::expand::rebuild_pane(s, p);
    }
    if reload_root {
        crate::pane::load(s, p);
    }
    crate::drop_stale_rename(s, p);
    root_gone
}

/// Reloads any column in pane `p` whose location matches `loc` (after a mutation / transfer).
pub(crate) fn reload_matching_location(s: &mut State, tx: &mut Tx, p: usize, loc: &Location) {
    reload_matching_location_inner(s, tx, p, loc, false);
}

/// Reloads any column in pane `p` whose location matches `loc`, optionally skipping `active_col`
/// when `pane::load(s, p)` already reloads it.
pub(crate) fn reload_matching_location_inner(s: &mut State, tx: &mut Tx, p: usize, loc: &Location, skip_active: bool) {
    s.panes[p].miller.evict_cache(loc);
    let drive_id = actions::drive_folder(loc);
    let active = s.panes[p].miller.active_col;
    let pane_loading = s.panes[p].loading;
    let mut matches = Vec::new();
    for (idx, col) in s.panes[p].miller.cols.iter_mut().enumerate() {
        if skip_active && idx == active {
            continue;
        }
        if col.loc == *loc || (drive_id.is_some() && actions::drive_folder(&col.loc) == drive_id) {
            if col.loading || (idx == active && pane_loading) {
                col.redo = true;
            } else {
                matches.push(idx);
            }
        }
    }
    for idx in matches {
        start_load_col(s, tx, p, idx);
        if s.panes[p].miller.active_col == idx {
            sync_to_pane_live(s, p);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Internal helpers

fn is_already_open(miller: &MillerState, col_idx: usize, id: &str) -> bool {
    miller.cols.get(col_idx).and_then(|c| c.opened_child.as_deref()) == Some(id)
        && miller.cols.get(col_idx + 1).is_some_and(|c| c.error.is_none())
}

fn clear_other_selections(miller: &mut MillerState, keep: usize) {
    for (i, c) in miller.cols.iter_mut().enumerate() {
        if i != keep {
            c.selected.clear();
        }
    }
}

fn apply_col_click(col: &mut MillerCol, id: &str, ctrl: bool, shift: bool) {
    if ctrl {
        if !col.selected.remove(id) {
            col.selected.insert(id.to_string());
        }
        col.anchor = Some(id.to_string());
    } else if shift && col.anchor.is_some() {
        let a = col.anchor.as_deref().and_then(|a| col.index_of(a));
        let b = col.index_of(id);
        if let (Some(a), Some(b)) = (a, b) {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            col.selected = col.entries[lo..=hi].iter().map(|e| e.id.clone()).collect();
        }
    } else {
        col.selected = [id.to_string()].into();
        col.anchor = Some(id.to_string());
    }
    col.cursor = Some(id.to_string());
}

fn compute_anim_dir(miller: &MillerState, col_idx: usize, new_entry_id: &str) -> i8 {
    let Some(parent) = miller.cols.get(col_idx) else {
        return 0;
    };
    if miller.cols.len() <= col_idx + 1 {
        return 1;
    }
    let Some(old_id) = parent.opened_child.as_deref() else {
        return 1;
    };
    if old_id == new_entry_id {
        return 0;
    }
    match (parent.index_of(old_id), parent.index_of(new_entry_id)) {
        (Some(old_i), Some(new_i)) if new_i > old_i => 2,
        (Some(old_i), Some(new_i)) if new_i < old_i => -2,
        _ => 1,
    }
}

pub(crate) fn is_remote_location(s: &State, loc: &Location) -> bool {
    !pane::is_sync_listing(s, loc)
}

pub(crate) fn start_scroll_tween(s: &mut State, tx: &mut Tx, p: usize, target_x: f32, animate: bool) {
    let cur_x = s.views[p].scroll.get().x;
    if animate && (target_x - cur_x).abs() > 0.5 {
        s.panes[p].miller.anim.scroll_tween =
            Some(ScrollTween::new(cur_x, target_x, s.now, MILLER_TRANSITION_SECS as f64));
        tx.wake_after(std::time::Duration::ZERO);
    } else {
        s.panes[p].miller.anim.scroll_tween = None;
        tx.scroll_to_instant(strip_key(p), target_x, 0.0);
    }
}

fn enter_column(s: &mut State, tx: &mut Tx, p: usize, target_col: usize) {
    let pick = {
        let miller = &mut s.panes[p].miller;
        if target_col >= miller.cols.len() {
            return;
        }
        miller.active_col = target_col;
        miller.enter_on_load = None;
        clear_other_selections(miller, target_col);
        let col = &mut miller.cols[target_col];
        let pick = col
            .opened_child
            .clone()
            .filter(|id| col.entry(id).is_some())
            .or_else(|| col.cursor.clone().filter(|id| col.entry(id).is_some()))
            .or_else(|| col.entries.first().map(|e| e.id.clone()));
        if let Some(id) = &pick {
            col.selected = [id.clone()].into();
            col.cursor = Some(id.clone());
            col.anchor = Some(id.clone());
        }
        pick
    };
    if let Some(id) = pick {
        tx.scroll_into_view_in(col_key(p, target_col), col_row_key(target_col, &id));
    }
    schedule_reveal(s, tx, p, target_col);
}

fn schedule_reveal(s: &mut State, tx: &mut Tx, p: usize, col_idx: usize) {
    let vp_w = if s.views[p].rect[2] > 0.0 {
        s.views[p].rect[2]
    } else {
        s.panes[p].miller.viewport_w
    };
    let cur_x = s.views[p].scroll.get().x;
    let default_w = s.layout.miller_col_w;
    let target_x = s.panes[p].miller.reveal_scroll_x(col_idx, default_w, vp_w, cur_x);
    if vp_w > 0.0 {
        s.panes[p].miller.scroll_target_x = None;
        start_scroll_tween(s, tx, p, target_x, s.settings.animations);
    } else {
        s.panes[p].miller.scroll_target_x = Some(target_x);
    }
}

fn execute_open_folder(
    s: &mut State,
    tx: &mut Tx,
    p: usize,
    col_idx: usize,
    entry_id: &str,
    target: Location,
    anim_dir: i8,
) {
    let next_col = col_idx + 1;
    let vp_w = if s.views[p].rect[2] > 0.0 {
        s.views[p].rect[2]
    } else {
        s.panes[p].miller.viewport_w
    };
    let animate = s.settings.animations;
    let sort = s.panes[p].sort;
    let default_w = s.layout.miller_col_w;
    let is_remote = is_remote_location(s, &target);
    {
        let miller = &mut s.panes[p].miller;
        if col_idx >= miller.cols.len() {
            return;
        }
        // Windhawk `heldEnd` anti-jitter: when replacing a wider chain with a slow remote folder,
        // hold the previous strip end width until loading completes so the scroll strip doesn't
        // bounce left and then snap back right.
        if is_remote && miller.cols.len() > next_col {
            let prev_end = miller.strip_total_width(default_w, vp_w);
            miller.held_end = miller.held_end.max(prev_end);
        } else if !is_remote {
            miller.held_end = 0.0;
        }
        let placeholder = miller.get_cache(&target).map(|(entries, _)| entries);
        miller.pending_open = None;
        let prev_w = miller.cols.get(next_col).and_then(|c| c.width_override);
        miller.cols[col_idx].opened_child = Some(entry_id.to_string());
        miller.truncate_cols(next_col);
        let mut col = MillerCol::new(target.clone());
        if let Some(mut entries) = placeholder {
            model::sort_entries(&target, sort, &mut entries);
            col.entries = entries;
            col.version = 1;
        }
        col.width_override = prev_w;
        if animate && anim_dir != 0 {
            col.anim_dir = anim_dir;
        }
        miller.cols.push(col);
    }
    tx.scroll_to_instant(col_key(p, next_col), 0.0, 0.0);
    start_load_col(s, tx, p, next_col);
    schedule_reveal(s, tx, p, next_col);
}

fn start_load_col(s: &mut State, tx: &mut Tx, p: usize, col_idx: usize) {
    let Some(loc) = s.panes[p].miller.cols.get(col_idx).map(|c| c.loc.clone()) else {
        return;
    };
    if col_idx == s.panes[p].miller.active_col {
        s.live[p].fetch_add(1, Ordering::Relaxed);
    }
    let show_hidden = s.settings.show_hidden;
    let sort = s.panes[p].sort;
    let moves = s.panes[p].moves;

    // Fast synchronous paths: Mock, Computer, and local disks.
    match &loc {
        Location::Mock(segs) => {
            let mut entries = s.mock.list(segs);
            model::sort_entries(&loc, sort, &mut entries);
            let col = &mut s.panes[p].miller.cols[col_idx];
            col.entries = entries.clone();
            col.loading = false;
            col.loading_since = None;
            col.error = None;
            col.version += 1;
            s.panes[p].miller.put_cache(loc, entries, None);
            return;
        }
        Location::Computer => {
            let mut entries = pane::computer_entries(s);
            model::sort_entries(&loc, sort, &mut entries);
            let col = &mut s.panes[p].miller.cols[col_idx];
            col.entries = entries;
            col.loading = false;
            col.loading_since = None;
            col.error = None;
            col.version += 1;
            return;
        }
        Location::Local(dir) if !network::is_remote(dir) => {
            let ft = if mounts::on_local_disk(dir) { model::folder_time(dir) } else { None };
            let res = model::read_local(dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display()));
            let col = &mut s.panes[p].miller.cols[col_idx];
            col.folder_time = ft;
            col.loading = false;
            col.loading_since = None;
            match res {
                Ok(mut entries) => {
                    model::sort_entries(&loc, sort, &mut entries);
                    col.entries = entries.clone();
                    col.error = None;
                    col.prune_selection();
                    col.version += 1;
                    s.panes[p].miller.put_cache(loc, entries, ft);
                }
                Err(e) => {
                    col.entries.clear();
                    col.error = Some(e);
                    col.version += 1;
                }
            }
            return;
        }
        _ => {}
    }

    // Async background listing (UNC/WSL, Google Drive, Servers, Cloud accounts, Crypt).
    let request = s.miller_req.fetch_add(1, Ordering::Relaxed) + 1;
    let now = s.now;
    let cancel = Arc::new(AtomicBool::new(false));
    let has_placeholder = {
        let col = &mut s.panes[p].miller.cols[col_idx];
        col.cancel_in_flight();
        col.request_id = request;
        col.loading = true;
        col.loading_since = Some(now);
        col.error = None;
        col.redo = false;
        col.cancel = Some(cancel.clone());
        !col.entries.is_empty()
    };
    tx.wake_at(now + SPINNER_DELAY_SECS);

    match loc {
        Location::Local(dir) => {
            background(s, move |emit| {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let result = catch_panic(t!("common.list"), || {
                    model::read_local(&dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display()))
                });
                if !cancel.load(Ordering::Relaxed) {
                    emit(Msg::MillerListed { pane: p, moves, col: col_idx, request, part: Part::WHOLE, result });
                }
            });
        }
        Location::Drive { email, space, path } => {
            start_drive_col(s, p, moves, col_idx, request, email, space, path, has_placeholder, cancel);
        }
        Location::Server { server, path, find: None } => {
            start_server_col(s, p, moves, col_idx, request, *server, path, show_hidden, has_placeholder, cancel);
        }
        _ => {
            let col = &mut s.panes[p].miller.cols[col_idx];
            col.loading = false;
            col.loading_since = None;
            col.cancel = None;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn start_drive_col(
    s: &mut State,
    p: usize,
    moves: u64,
    col_idx: usize,
    request: u64,
    email: String,
    space: Space,
    path: Vec<(String, String)>,
    has_placeholder: bool,
    cancel: Arc<AtomicBool>,
) {
    let loc = Location::Drive { email: email.clone(), space: space.clone(), path: path.clone() };
    let key = cache::key(&loc);
    let in_memory = key.as_ref().and_then(|k| s.cache.get(k)).cloned();
    let mut quiet = has_placeholder || in_memory.is_some();
    if let Some(listing) = &in_memory {
        let mut entries = listing.entries.to_vec();
        model::sort_entries(&loc, s.panes[p].sort, &mut entries);
        let col = &mut s.panes[p].miller.cols[col_idx];
        col.entries = entries;
        col.version += 1;
    }
    let account = AccountRef::of(s, &email);
    let folder = path.last().map(|(id, _)| id.clone());
    background(s, move |emit| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let listed = |part, result| Msg::MillerListed { pane: p, moves, col: col_idx, request, part, result };
        if !quiet && let Some(listing) = key.as_ref().and_then(cache::load_disk) {
            emit(listed(Part::Cached, Ok(listing.entries.to_vec())));
            quiet = true;
        }
        let drive = match account.open(emit) {
            Ok(d) => d,
            Err(e) => {
                if !cancel.load(Ordering::Relaxed) {
                    emit(listed(Part::Page { first: !quiet, more: false }, Err(e)));
                }
                return;
            }
        };
        let mut first = true;
        let mut gathered = Vec::new();
        let cancel_page = cancel.clone();
        let mut page = |files: Vec<DriveFile>, more: bool| {
            if cancel_page.load(Ordering::Relaxed) {
                return false;
            }
            let entries = files.into_iter().map(pane::entry_of);
            if quiet {
                gathered.extend(entries);
                if !more {
                    emit(listed(Part::WHOLE, Ok(std::mem::take(&mut gathered))));
                }
            } else {
                emit(listed(Part::Page { first, more }, Ok(entries.collect())));
                first = false;
            }
            !cancel_page.load(Ordering::Relaxed)
        };
        let result = catch_panic(t!("common.list"), || match (&space, folder.as_deref()) {
            (Space::MyDrive, f) => drive.list(f.unwrap_or("root"), None, &mut page),
            (Space::Shared { id, .. }, f) => drive.list(f.unwrap_or(id), Some(id), &mut page),
            (Space::Trash, Some(f)) => drive.list_trashed(f, &mut page),
            (Space::SharedWithMe | Space::Starred | Space::Recent | Space::Search(_), Some(f)) => {
                drive.list(f, None, &mut page)
            }
            (Space::SharedWithMe | Space::Starred | Space::Recent | Space::Trash, None) => match space.view() {
                Some(v) => drive.view(v, &mut page),
                None => Ok(()),
            },
            (Space::SharedDrives, _) => drive.shared_drives().map(|list| {
                let entries = list
                    .into_iter()
                    .map(|d| Entry {
                        name: if d.hidden { tr!("main.name_hidden", name = d.name) } else { d.name },
                        id: d.id,
                        is_dir: true,
                        size: None,
                        modified: None,
                        target: None,
                        mime: None,
                        md5: None,
                        starred: false,
                        drive_origin: None,
                    })
                    .collect();
                if !cancel.load(Ordering::Relaxed) {
                    emit(listed(Part::WHOLE, Ok(entries)));
                }
            }),
            (Space::Search(q), None) => drive.search(&q.text, &q.within, &mut page),
        });
        if let Err(e) = result
            && !cancel.load(Ordering::Relaxed)
        {
            emit(listed(Part::Page { first: first && !quiet, more: false }, Err(e)));
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn start_server_col(
    s: &State,
    p: usize,
    moves: u64,
    col_idx: usize,
    request: u64,
    server: openexplorer_remote::Server,
    path: Vec<String>,
    show_hidden: bool,
    has_placeholder: bool,
    cancel: Arc<AtomicBool>,
) {
    let pool = s.servers.pool.clone();
    background(s, move |emit| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let listed = |part, result| Msg::MillerListed { pane: p, moves, col: col_idx, request, part, result };
        let dir = server.path(&path);
        let mut first = true;
        let mut gathered = Vec::new();
        let cancel_page = cancel.clone();
        let result = if crate::box_cloud::bin_node(&server, &path) {
            catch_panic(t!("common.list"), || {
                let trashed = openexplorer_box::reach(&server.user)?.list_trash()?;
                let entries: Vec<Entry> = trashed
                    .into_iter()
                    .filter(|ti| show_hidden || !ti.shown_name.starts_with('.'))
                    .map(crate::box_cloud::trash_entry)
                    .collect();
                if !cancel.load(Ordering::Relaxed) {
                    emit(listed(Part::WHOLE, Ok(entries)));
                }
                Ok(())
            })
        } else {
            catch_panic(t!("common.list"), || {
                servers::with(&pool, &server, |c| {
                    c.list_pages(&dir, &mut |items, more| {
                        if cancel_page.load(Ordering::Relaxed) {
                            return false;
                        }
                        let entries: Vec<Entry> = items
                            .into_iter()
                            .filter(|i| show_hidden || !i.name.starts_with('.'))
                            .map(servers::entry)
                            .collect();
                        if has_placeholder {
                            gathered.extend(entries);
                            if !more {
                                emit(listed(Part::WHOLE, Ok(std::mem::take(&mut gathered))));
                            }
                        } else {
                            emit(listed(Part::Page { first, more }, Ok(entries)));
                            first = false;
                        }
                        !cancel_page.load(Ordering::Relaxed)
                    })
                })
            })
        };
        if let Err(e) = result
            && !cancel.load(Ordering::Relaxed)
        {
            emit(listed(Part::Page { first: first && !has_placeholder, more: false }, Err(e)));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MockDrive, ViewMode};

    fn make_entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            id: name.to_string(),
            name: name.to_string(),
            is_dir,
            size: (!is_dir).then_some(1024),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn mock_runtime() -> rune::Runtime<State> {
        let mut s = crate::init();
        s.settings.pane_layout = crate::settings::PaneLayout::One;
        s.mock = MockDrive::new();
        // Add nested folder under Documentos -> Relatorios for multi-level tests.
        s.mock.add(&["Documentos".into()], make_entry("Relatorios", true));
        s.mock.add(&["Documentos".into(), "Relatorios".into()], make_entry("Q1.pdf", false));
        crate::switch(&mut s, 0, Location::Mock(Vec::new()));
        s.panes[0].view_mode = ViewMode::Details;
        ensure_root_pane(&mut s.panes[0]);
        rune::Runtime::new(
            s,
            |s, cx| {
                let k = crate::ui::window_kit(s, cx, rune::Anim::INSTANT);
                rune::col().w_full().h_full().min_h(0.0).child(crate::ui::miller::columns_view(s, &k, 0))
            },
            (1280.0, 800.0),
            rune::Env::new(false, 1.0),
        )
    }

    #[test]
    fn column_open_and_truncation_on_sibling_switch() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            // Open Documentos -> col 1, then Relatorios -> col 2.
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            assert_eq!(s.panes[0].miller.cols[0].opened_child.as_deref(), Some("Documentos"));
            assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Documentos".into()]));

            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 3);
            assert_eq!(s.panes[0].miller.cols[2].loc, Location::Mock(vec!["Documentos".into(), "Relatorios".into()]));

            // Switching to sibling folder Fotos in col 0 truncates col 2 and replaces col 1.
            click_row(s, tx, 0, 0, "Fotos", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            assert_eq!(s.panes[0].miller.cols[0].opened_child.as_deref(), Some("Fotos"));
            assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Fotos".into()]));
            assert_eq!(s.panes[0].miller.active_col, 0);
        });
    }

    #[test]
    fn sibling_file_selection_keeps_deeper_columns_and_opened_child() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);

            // Selecting sibling file Leia-me.txt in col 0 keeps col 1 open and preserves opened_child.
            click_row(s, tx, 0, 0, "Leia-me.txt", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            assert_eq!(s.panes[0].miller.active_col, 0);
            assert_eq!(s.panes[0].miller.cols[0].opened_child.as_deref(), Some("Documentos"));
            assert!(s.panes[0].miller.cols[0].selected.contains("Leia-me.txt"));
            assert!(!s.panes[0].miller.cols[0].selected.contains("Documentos"));
        });
    }

    #[test]
    fn clicking_already_open_folder_keeps_deeper_cols_and_chevron_toggles_close() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 3);
            let widths_before = s.panes[0].miller.layout_widths(MILLER_COL_W, 1000.0);

            // Clicking already-open folder `Documentos` in col 0 focuses col 0 WITHOUT truncating
            // col 2 or resizing any column.
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.active_col, 0);
            assert_eq!(s.panes[0].miller.cols.len(), 3, "clicking already-open folder must keep deeper columns");
            assert_eq!(s.panes[0].miller.cols[0].opened_child.as_deref(), Some("Documentos"));
            assert_eq!(s.panes[0].miller.layout_widths(MILLER_COL_W, 1000.0), widths_before);

            // Selecting a file in the rightmost column keeps column widths 100% stable (zero resize).
            click_row(s, tx, 0, 2, "Q1.pdf", false, false);
            assert_eq!(s.panes[0].miller.layout_widths(MILLER_COL_W, 1000.0), widths_before);

            // Clicking `>` chevron on already-open `Relatorios` in col 1 closes col 2 (`cols[2..]`).
            toggle_chevron_at(s, tx, 0, 1, "Relatorios");
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            assert_eq!(s.panes[0].miller.active_col, 1);
            assert!(s.panes[0].miller.cols[1].opened_child.is_none());
            assert!(s.panes[0].miller.cols[1].selected.contains("Relatorios"));

            // Clicking `>` chevron on already-open `Documentos` in col 0 closes the entire split.
            toggle_chevron_at(s, tx, 0, 0, "Documentos");
            assert!(!s.panes[0].is_miller_split(), "chevron on opened col 0 folder closes entire split");
            assert!(s.panes[0].miller.cols.is_empty());
            assert!(s.panes[0].selected.contains("Documentos"));
        });
    }

    #[test]
    fn key_up_down_and_open_focused_keep_deeper_cols_on_already_open_folder() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 3);
            s.panes[0].miller.cols[1].scroll_y.set(88.0);
            let widths_before = s.panes[0].miller.layout_widths(MILLER_COL_W, 1000.0);

            // Return focus to col 0 on `Documentos` (index 0).
            key_left(s, tx, 0);
            assert_eq!(s.panes[0].miller.active_col, 0);
            assert_eq!(s.panes[0].miller.cols[0].cursor.as_deref(), Some("Documentos"));

            // Clamped `Up` on already-open `Documentos` must NOT truncate col 2 or reset col 1 scroll.
            key_up_down(s, tx, 0, -1, false);
            assert_eq!(s.panes[0].miller.cols.len(), 3, "clamped Up must keep deeper cols");
            assert_eq!(s.panes[0].miller.cols[1].scroll_y.get(), 88.0);
            assert_eq!(s.panes[0].miller.layout_widths(MILLER_COL_W, 1000.0), widths_before);

            // Stepping down to a sibling file and back up onto already-open `Documentos` keeps col 2 intact.
            let file_idx = s.panes[0].miller.cols[0]
                .index_of("Leia-me.txt")
                .expect("Leia-me.txt in mock root") as isize;
            key_up_down(s, tx, 0, file_idx, false);
            assert_eq!(s.panes[0].miller.cols.len(), 3);
            key_up_down(s, tx, 0, -file_idx, false);
            assert_eq!(s.panes[0].miller.cols[0].cursor.as_deref(), Some("Documentos"));
            assert_eq!(s.panes[0].miller.cols.len(), 3, "returning via Up onto opened folder must keep deeper cols");
            assert_eq!(s.panes[0].miller.cols[1].scroll_y.get(), 88.0);

            // `Alt+Right` (`open_focused_in_side_column`) on already-open folder also keeps deeper cols intact.
            assert!(open_focused_in_side_column(s, tx, 0));
            assert_eq!(s.panes[0].miller.cols.len(), 3, "Alt+Right on already-open folder must not truncate deeper cols");
            assert_eq!(s.panes[0].miller.cols[1].scroll_y.get(), 88.0);
        });
    }

    #[test]
    fn scroll_position_preserved_across_details_and_miller_split() {
        let mut s = crate::init();
        s.mock = MockDrive::new();
        crate::switch(&mut s, 0, Location::Mock(Vec::new()));
        s.panes[0].view_mode = ViewMode::Details;
        s.views[0].rect = [0.0, 0.0, 960.0, 600.0];
        s.views[0].scroll.set(crate::lasso::Scroll { x: 0.0, y: 264.0, ..Default::default() });

        let mut tx = Tx::default();
        assert!(open_side_column_from_unsplit(&mut s, &mut tx, 0, "Documentos"));
        assert!(s.panes[0].is_miller_split());
        assert_eq!(
            s.panes[0].miller.cols[0].scroll_y.get(),
            264.0,
            "Details -> Miller must carry exact vertical scroll offset into col 0"
        );

        // Scroll col 0 further, then close split and verify Details lands at exact col 0 offset.
        s.panes[0].miller.cols[0].scroll_y.set(352.0);
        close_split(&mut s, 0, Some(&mut tx));
        assert!(!s.panes[0].is_miller_split());
        assert_eq!(
            s.views[0].scroll.get().y,
            352.0,
            "Miller -> Details must restore exact col 0 vertical scroll offset"
        );
    }

    #[test]
    fn active_column_syncs_to_pane() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()));
            assert!(s.panes[0].selected.contains("Documentos"));

            click_row(s, tx, 0, 1, "Notas.md", false, false);
            assert_eq!(s.panes[0].miller.active_col, 1);
            assert_eq!(s.panes[0].loc, Location::Mock(vec!["Documentos".into()]));
            assert!(s.panes[0].selected.contains("Notas.md"));
            assert!(s.panes[0].entries.iter().any(|e| e.id == "Notas.md"));
        });
    }

    #[test]
    fn auto_fit_col_clamps_and_toggles_and_reveal_scroll_x_math() {
        let mut m = MillerState::default();
        let mut c0 = MillerCol::new(Location::Mock(Vec::new()));
        c0.entries = vec![make_entry("short.txt", false)];
        let mut c1 = MillerCol::new(Location::Mock(vec!["sub".into()]));
        c1.entries = vec![make_entry("a_reasonably_long_filename_for_autofit_check.txt", false)];
        let mut c2 = MillerCol::new(Location::Mock(vec!["sub".into(), "deep".into()]));
        c2.entries = vec![make_entry(&"x".repeat(200), false)];
        m.cols = vec![c0, c1, c2];

        // Short name clamps to MILLER_COL_MIN, then second call toggles back to MILLER_COL_W.
        let w0 = m.auto_fit_col(0, MILLER_COL_W);
        assert_eq!(w0, MILLER_COL_MIN);
        let w0_reset = m.auto_fit_col(0, MILLER_COL_W);
        assert_eq!(w0_reset, MILLER_COL_W);

        // Very long name clamps to MILLER_COL_MAX, then toggles back to MILLER_COL_W.
        let w2 = m.auto_fit_col(2, MILLER_COL_W);
        assert_eq!(w2, MILLER_COL_MAX);
        let w2_reset = m.auto_fit_col(2, MILLER_COL_W);
        assert_eq!(w2_reset, MILLER_COL_W);

        // Reveal scroll math with 3 default 220pt columns + 5pt dividers in a 500pt viewport.
        // col 0: [0..220], col 1: [225..445], col 2: [450..670].
        assert_eq!(m.reveal_scroll_x(1, MILLER_COL_W, 500.0, 0.0), 0.0);
        assert_eq!(m.reveal_scroll_x(2, MILLER_COL_W, 500.0, 0.0), 170.0);
        assert_eq!(m.reveal_scroll_x(0, MILLER_COL_W, 500.0, 170.0), 0.0);
    }

    #[test]
    fn export_and_import_chain_roundtrip() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            let exported = s.panes[0].miller.export_chain();
            assert_eq!(exported.len(), 3);
            assert_eq!(exported[0].1.as_deref(), Some("Documentos"));
            assert_eq!(exported[1].1.as_deref(), Some("Relatorios"));

            let mut fresh = MillerState::default();
            fresh.import_chain(&s.panes[0], exported);
            assert_eq!(fresh.cols.len(), 3);
            assert_eq!(fresh.active_col, 2);
            assert_eq!(fresh.cols[0].opened_child.as_deref(), Some("Documentos"));
            assert_eq!(fresh.cols[1].opened_child.as_deref(), Some("Relatorios"));
            assert_eq!(fresh.cols[2].loc, Location::Mock(vec!["Documentos".into(), "Relatorios".into()]));
            assert!(fresh.cols[2].entries.iter().any(|e| e.name == "Q1.pdf"));
        });
    }

    #[test]
    fn remote_debounce_schedules_and_cancels_on_rapid_sibling_changes() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            s.now = 10.0;
            let drive_root = Location::drive("ana@gmail.com", Space::MyDrive);
            let mut root = MillerCol::new(drive_root);
            root.entries = vec![make_entry("Alpha", true), make_entry("Beta", true), make_entry("Notes.txt", false)];
            s.panes[0].miller.cols = vec![root];
            s.panes[0].miller.active_col = 0;
            s.panes[0].loc = Location::drive("ana@gmail.com", Space::MyDrive);

            // Arrow down to Alpha: schedules debounce instead of immediately opening col 1.
            key_up_down(s, tx, 0, 1, false);
            assert_eq!(s.panes[0].miller.cols.len(), 1);
            let po1 = s.panes[0].miller.pending_open.as_ref().expect("pending_open for Alpha");
            assert_eq!(po1.entry_id, "Alpha");
            assert!((po1.due_at - (10.0 + REMOTE_DEBOUNCE_SECS)).abs() < 1e-6);

            // Rapidly arrow down to Beta before debounce fires: replaces pending_open.
            s.now = 10.05;
            key_up_down(s, tx, 0, 1, false);
            assert_eq!(s.panes[0].miller.cols.len(), 1);
            let po2 = s.panes[0].miller.pending_open.as_ref().expect("pending_open replaced with Beta");
            assert_eq!(po2.entry_id, "Beta");
            assert!((po2.due_at - (10.05 + REMOTE_DEBOUNCE_SECS)).abs() < 1e-6);

            // Arrow down to file Notes.txt: cancels pending_open cleanly.
            s.now = 10.08;
            key_up_down(s, tx, 0, 1, false);
            assert!(s.panes[0].miller.pending_open.is_none());
            assert_eq!(s.panes[0].miller.cols.len(), 1);
        });
    }

    #[test]
    fn keyboard_navigation_breadcrumb_focus_and_ui_render() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            // Arrow down selects first entry ("Documentos", a folder) and opens col 1.
            key_up_down(s, tx, 0, 1, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            // Right arrow enters col 1.
            key_right(s, tx, 0);
            assert_eq!(s.panes[0].miller.active_col, 1);
            // Select leaf file Contrato.pdf -> no preview card mounts, columns stay stable.
            click_row(s, tx, 0, 1, "Contrato.pdf", false, false);
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.presented("miller-preview-card").is_none(), "no auto-resizing preview card");

        // Left arrow returns to col 0 on Documentos; selecting sibling file shows open-folder badge.
        rt.update(|s, tx| {
            key_left(s, tx, 0);
            assert_eq!(s.panes[0].miller.active_col, 0);
            click_row(s, tx, 0, 0, "Leia-me.txt", false, false);
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.presented("mcol-open-badge").is_some(), "sibling file selection must show chevron badge on opened folder");

        // focus_breadcrumb to root closes the side-column split and restores unsplit root.
        rt.update(|s, tx| {
            assert!(focus_breadcrumb(s, tx, 0, &Location::Mock(Vec::new())));
            assert!(!s.panes[0].is_miller_split());
            assert!(s.panes[0].miller.cols.is_empty());
            assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()));
            assert!(!focus_breadcrumb(s, tx, 0, &Location::Mock(vec!["Missing".into()])));
        });
    }

    #[test]
    fn fit_miller_columns_zero_void_stable_widths_and_held_end() {
        let mut m = MillerState::default();
        let mut c0 = MillerCol::new(Location::Mock(Vec::new()));
        c0.entries = vec![make_entry("Docs", true)];
        let mut c1 = MillerCol::new(Location::Mock(vec!["Docs".into()]));
        c1.entries = vec![make_entry("Sub", true), make_entry("report.pdf", false)];
        let mut c2 = MillerCol::new(Location::Mock(vec!["Docs".into(), "Sub".into()]));
        c2.entries = vec![make_entry("leaf.txt", false)];

        // 1 column: fills 100% viewport width (zero void).
        m.cols = vec![c0.clone()];
        assert_eq!(m.layout_widths(MILLER_COL_W, 1000.0), vec![1000.0]);
        assert_eq!(m.strip_total_width(MILLER_COL_W, 1000.0), 1000.0);

        // 2 columns in 1000pt viewport: col 0 = 220, div = 5, col 1 = 775 (total = 1000, zero void).
        m.cols = vec![c0.clone(), c1.clone()];
        assert_eq!(m.layout_widths(MILLER_COL_W, 1000.0), vec![220.0, 775.0]);
        assert_eq!(m.strip_total_width(MILLER_COL_W, 1000.0), 1000.0);
        assert_eq!(m.reveal_scroll_x(1, MILLER_COL_W, 1000.0, 0.0), 0.0);

        // Selecting a leaf file in col 1 keeps widths 100% unchanged (zero resize!).
        m.active_col = 1;
        m.cols[1].selected.insert("report.pdf".into());
        assert_eq!(m.layout_widths(MILLER_COL_W, 1000.0), vec![220.0, 775.0]);
        assert_eq!(m.strip_total_width(MILLER_COL_W, 1000.0), 1000.0);

        // Narrow 500pt viewport with 3 columns: total overflows -> horizontal scrolling begins.
        m.cols = vec![c0, c1, c2];
        m.active_col = 2;
        assert_eq!(m.layout_widths(MILLER_COL_W, 500.0), vec![220.0, 220.0, 220.0]);
        assert_eq!(m.strip_total_width(MILLER_COL_W, 500.0), 670.0);

        // held_end is gated on an active column load (L6): ignored when idle, applied while loading.
        m.held_end = 900.0;
        assert_eq!(m.strip_total_width(MILLER_COL_W, 500.0), 670.0, "idle held_end must not inflate strip width");
        m.cols[2].loading = true;
        assert_eq!(m.strip_total_width(MILLER_COL_W, 500.0), 900.0, "active loading column honors held_end");
        m.cols[2].loading = false;
        m.clear_held_end_if_idle();
        assert_eq!(m.held_end, 0.0);
    }

    #[test]
    fn splitting_already_expanded_nested_details_folder_does_not_duplicate_path_and_bumps_live() {
        let mut s = crate::init();
        s.settings.expandable_folders = true;
        s.mock = MockDrive::empty();
        s.mock.add(&[], make_entry("Projects", true));
        s.mock.add(&["Projects".into()], make_entry("2026", true));
        s.mock.add(&["Projects".into(), "2026".into()], make_entry("spec.md", false));
        crate::switch(&mut s, 0, Location::Mock(Vec::new()));
        s.panes[0].view_mode = ViewMode::Details;
        crate::expand::rebuild_pane(&mut s, 0);

        let mut tx = Tx::default();
        let sub_key = crate::expand::child_key("Projects", "2026");
        // Expand BOTH `Projects` AND `Projects/2026` inline before clicking `>` on `2026`.
        crate::expand::expand_node(&mut s, &mut tx, 0, "Projects");
        crate::expand::expand_node(&mut s, &mut tx, 0, &sub_key);

        let live_before = s.live[0].load(Ordering::Relaxed);
        assert!(open_side_column_from_unsplit(&mut s, &mut tx, 0, &sub_key));
        let live_after = s.live[0].load(Ordering::Relaxed);

        assert!(s.panes[0].is_miller_split());
        assert_eq!(s.panes[0].miller.cols.len(), 3, "must keep [Root, Projects, Projects/2026], never Projects/2026/2026");
        assert_eq!(s.panes[0].miller.cols[0].loc, Location::Mock(Vec::new()));
        assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Projects".into()]));
        assert_eq!(s.panes[0].miller.cols[2].loc, Location::Mock(vec!["Projects".into(), "2026".into()]));
        assert!(s.panes[0].miller.cols[2].entries.iter().any(|e| e.name == "spec.md"));
        assert_eq!(s.panes[0].miller.active_col, 1);
        assert_eq!(s.panes[0].loc, Location::Mock(vec!["Projects".into()]));
        assert!(live_after > live_before, "changing pane.loc via nested split must bump s.live[0]");
    }

    #[test]
    fn orthogonal_open_side_column_from_all_view_modes_and_close_restores_mode() {
        for mode in [
            ViewMode::Details,
            ViewMode::List,
            ViewMode::Cards(ViewMode::GRID_DEFAULT),
            ViewMode::Grid(ViewMode::GRID_DEFAULT),
        ] {
            let mut s = crate::init();
            s.mock = MockDrive::new();
            crate::switch(&mut s, 0, Location::Mock(Vec::new()));
            s.panes[0].view_mode = mode;
            s.views[0].rect = [0.0, 0.0, 960.0, 600.0];
            assert!(!s.panes[0].is_miller_split(), "{mode:?} starts unsplit");

            let mut tx = Tx::default();
            assert!(open_side_column_from_unsplit(&mut s, &mut tx, 0, "Documentos"), "split from {mode:?}");
            assert!(s.panes[0].is_miller_split());
            assert_eq!(s.panes[0].view_mode, mode, "underlying view_mode stays {mode:?}");
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Documentos".into()]));

            // Closing side columns restores full-width rendering in original view_mode with root folder selected.
            close_split(&mut s, 0, Some(&mut tx));
            assert!(!s.panes[0].is_miller_split());
            assert!(s.panes[0].miller.cols.is_empty());
            assert_eq!(s.panes[0].view_mode, mode);
            assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()));
            assert!(s.panes[0].selected.contains("Documentos"));
        }
    }

    #[test]
    fn on_listed_drops_stale_requests_and_spinner_honors_delay_and_min_display() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            s.accounts.push(openexplorer_gdrive::store::StoredAccount {
                email: "ana@gmail.com".into(),
                name: String::new(),
                client_id: String::new(),
            });
            let moves = s.panes[0].moves;
            let mut c1 = MillerCol::new(Location::drive("ana@gmail.com", Space::MyDrive));
            c1.loading = true;
            c1.loading_since = Some(1.0);
            c1.request_id = 42;
            s.panes[0].miller.cols.push(c1);
            s.panes[0].miller.enter_on_load = Some(1);

            // Before SPINNER_DELAY_SECS (0.26s), spinner must not show.
            tick_timers(s, tx, 1.20);
            assert!(!s.panes[0].miller.is_col_spinning(1, 1.20));
            assert!(s.panes[0].miller.cols[1].spinner_shown_at.is_none());

            // At 1.30s (>= 0.26s), spinner appears.
            tick_timers(s, tx, 1.30);
            assert!(s.panes[0].miller.is_col_spinning(1, 1.30));
            assert_eq!(s.panes[0].miller.cols[1].spinner_shown_at, Some(1.30));

            // Stale request id is ignored.
            on_listed(s, tx, 0, moves, 1, 99, Part::WHOLE, Ok(vec![make_entry("stale.txt", false)]));
            assert!(s.panes[0].miller.cols[1].entries.is_empty());

            // Matching request lands and completes enter_on_load.
            on_listed(s, tx, 0, moves, 1, 42, Part::WHOLE, Ok(vec![make_entry("fresh.txt", false)]));
            assert!(!s.panes[0].miller.cols[1].loading);
            assert_eq!(s.panes[0].miller.active_col, 1);
            assert!(s.panes[0].miller.cols[1].selected.contains("fresh.txt"));

            // Spinner stays visible during SPINNER_MIN_SECS (0.30s) then clears.
            tick_timers(s, tx, 1.45);
            assert!(s.panes[0].miller.is_col_spinning(1, 1.45));
            tick_timers(s, tx, 1.65);
            assert!(!s.panes[0].miller.is_col_spinning(1, 1.65));
        });
    }

    #[test]
    fn switching_active_column_bumps_live_and_export_chain_stops_before_loading_or_error() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);

            // Moving focus into col 1 changes pane.loc and must bump s.live[0].
            let live_before = s.live[0].load(Ordering::Relaxed);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert_eq!(s.panes[0].miller.active_col, 1);
            let live_after = s.live[0].load(Ordering::Relaxed);
            assert!(live_after > live_before, "s.live[0] must bump when active Miller column changes pane.loc");

            // Marking col 2 as loading (or errored) causes export_chain to stop at col 1 (no empty Ready column exported).
            assert_eq!(s.panes[0].miller.cols.len(), 3);
            s.panes[0].miller.cols[2].loading = true;
            let chain_loading = s.panes[0].miller.export_chain();
            assert_eq!(chain_loading.len(), 2, "export_chain must exclude loading child column");
            assert!(chain_loading[1].1.is_none(), "truncated last column must clear opened_child");

            s.panes[0].miller.cols[2].loading = false;
            s.panes[0].miller.cols[2].error = Some("network down".into());
            let chain_err = s.panes[0].miller.export_chain();
            assert_eq!(chain_err.len(), 2, "export_chain must exclude errored child column");
        });
    }

    #[test]
    fn placed_on_loading_column_preserves_request_id_and_purge_live_bumps_live() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert_eq!(s.panes[0].miller.active_col, 1);

            // Simulate active col 1 loading via Msg::MillerListed (`request_id = 77`).
            let loc1 = s.panes[0].miller.cols[1].loc.clone();
            s.panes[0].miller.cols[1].loading = true;
            s.panes[0].miller.cols[1].request_id = 77;
            s.panes[0].loading = true;

            // `pane::placed` must NOT cancel col 1's in-flight Miller request_id; it marks redo.
            crate::pane::placed(
                s,
                crate::actions::Placed {
                    left: Some((loc1.clone(), "Relatorios".into())),
                    arrived: Some((loc1.clone(), make_entry("Relatorios-v2", true))),
                },
                tx,
            );
            assert_eq!(s.panes[0].miller.cols[1].request_id, 77, "placed must not zero in-flight Miller request_id");
            assert!(s.panes[0].miller.cols[1].redo, "placed on loading Miller column must set redo");

            // `apply_col_page` Err arm preserves `redo`.
            let out = apply_col_page(&mut s.panes[0].miller.cols[1], s.panes[0].sort, Part::WHOLE, Err("net".into()));
            assert!(out.redo, "Err arm must preserve pending redo");

            // `purge_matching_locations_live` bumps s.live[0] when truncating active col 1 changes pane.loc.
            s.panes[0].loading = false;
            let live_before = s.live[0].load(Ordering::Relaxed);
            let root_gone = purge_matching_locations_live(s, 0, |l| l == &loc1);
            assert!(!root_gone);
            assert_eq!(s.panes[0].miller.active_col, 0);
            assert!(
                s.live[0].load(Ordering::Relaxed) > live_before,
                "purge_matching_locations_live must bump s.live[0] when pane.loc changes"
            );
        });
    }

    #[test]
    fn sync_root_listed_returns_deferred_redo_and_sync_to_pane_preserves_pane_loading() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.cols.len(), 2);
            let loc0 = s.panes[0].miller.cols[0].loc.clone();

            // Pane-level load is in flight (`pane.loading == true`, `col.request_id == 0`, `col.loading == false`).
            s.panes[0].loading = true;
            s.panes[0].miller.cols[0].request_id = 0;
            s.panes[0].miller.cols[0].loading = false;
            s.panes[0].miller.cols[0].redo = true;
            s.panes[0].miller.evict_cache(&loc0);

            // Same-column `sync_to_pane` must preserve `pane.loading == true`.
            let loc_changed = sync_to_pane(&mut s.panes[0]);
            assert!(!loc_changed);
            assert!(s.panes[0].loading, "same-column sync_to_pane must preserve pane-level loading");

            // Intermediate page (`pane.loading == true`) preserves `col.redo` and returns false.
            assert!(!sync_root_listed(&mut s.panes[0]));
            assert!(s.panes[0].miller.cols[0].redo, "intermediate page must keep col.redo set");
            assert!(s.panes[0].loading, "intermediate page must keep pane.loading true");
            assert!(!s.panes[0].miller.cols[0].loading, "col.loading only tracks Msg::MillerListed");

            // Final page (`pane.loading == false`) returns `true` for redo and skips caching stale entries.
            s.panes[0].loading = false;
            assert!(sync_root_listed(&mut s.panes[0]), "final page must return redo = true");
            assert!(!s.panes[0].miller.cols[0].redo);
            assert!(s.panes[0].miller.get_cache(&loc0).is_none(), "stale redo listing must not be cached");
        });
    }

    #[test]
    fn bring_into_view_sets_renaming_loc_and_select_for_action_cancels_rename() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            click_row(s, tx, 0, 0, "Documentos", false, false);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert_eq!(s.panes[0].miller.active_col, 1);
            let loc1 = s.panes[0].miller.cols[1].loc.clone();

            // Simulate New Folder / New File reveal+rename in col 1.
            s.panes[0].reveal = Some(("Relatorios".into(), "Relatorios".into()));
            s.panes[0].rename_after_reveal = true;
            assert!(crate::bring_into_view(s, 0, tx));
            assert!(s.renaming.is_some());
            assert_eq!(s.renaming_loc.as_ref(), Some(&loc1), "bring_into_view must record renaming_loc");

            // Right-clicking or starting drag on a row in col 0 cancels the active rename cleanly.
            activate_for_drag(s, 0, 0, "Leia-me.txt");
            assert!(s.renaming.is_none(), "select_for_action must cancel active rename");
            assert!(s.renaming_loc.is_none());
        });
    }

    #[test]
    fn scroll_tween_steps_without_view_rebuild_and_sibling_sets_anim_dir() {
        let mut rt = mock_runtime();
        rt.update(|s, tx| {
            s.settings.animations = true;
            s.now = 10.0;
            s.views[0].rect = [0.0, 0.0, 500.0, 600.0];
            s.panes[0].miller.viewport_w = 500.0;
            close_split(s, 0, Some(tx));
            assert!(!s.panes[0].is_miller_split());

            // 1. Open Documentos -> col 1, then Relatorios -> col 2 (total width > 500pt -> starts ScrollTween).
            assert!(open_side_column_from_unsplit(s, tx, 0, "Documentos"));
            assert_eq!(s.panes[0].miller.cols[1].anim_dir, 1);
            click_row(s, tx, 0, 1, "Relatorios", false, false);
            assert!(s.panes[0].miller.anim.scroll_tween.is_some(), "overflowing column starts ScrollTween");

            // Stepping ScrollTween in tick_timers MUST return false (zero view() rebuilds!).
            assert!(!tick_timers(s, tx, 10.05), "ScrollTween step must not dirty view()");
            assert!(s.panes[0].miller.anim.scroll_tween.is_some());
            assert!(!tick_timers(s, tx, 10.30), "ScrollTween finish must not dirty view()");
            assert!(s.panes[0].miller.anim.scroll_tween.is_none());

            // 2. Sibling folder switch sets anim_dir = +2 / -2 for vertical GPU SharedAxis swap.
            click_row(s, tx, 0, 0, "Fotos", false, false);
            assert_eq!(s.panes[0].miller.cols[1].anim_dir, 2);
            click_row(s, tx, 0, 0, "Documentos", false, false);
            assert_eq!(s.panes[0].miller.cols[1].anim_dir, -2);
        });
    }

    #[test]
    fn update_local_modified_files_syncs_active_column_to_pane() {
        let base = std::env::temp_dir().join(format!("oe-miller-mod-sync-{}", std::process::id()));
        let sub = base.join("sub");
        let note = sub.join("note.txt");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&note, b"hi").unwrap();

        let mut s = State::placeholder();
        let mut col0 = MillerCol::new(Location::Local(base.clone()));
        col0.entries = crate::model::read_local(&base, false).unwrap();
        col0.opened_child = Some("sub".into());
        col0.folder_time = crate::model::folder_time(&base);

        let mut col1 = MillerCol::new(Location::Local(sub.clone()));
        col1.entries = crate::model::read_local(&sub, false).unwrap();
        col1.folder_time = crate::model::folder_time(&sub);

        s.panes[0].miller.cols = vec![col0, col1];
        s.panes[0].miller.active_col = 1;
        sync_to_pane(&mut s.panes[0]);
        assert_eq!(
            s.panes[0].entries.iter().find(|e| e.id == "note.txt").and_then(|e| e.size),
            Some(2),
        );

        std::fs::write(&note, b"hello world").unwrap();
        // Match recorded folder_time to simulate in-place write that didn't update dir mtime.
        s.panes[0].miller.cols[1].folder_time = crate::model::folder_time(&sub);
        let col_ver_before = s.panes[0].miller.cols[1].version;
        let pane_ver_before = s.panes[0].version;
        let files = std::collections::HashSet::from([note]);
        let res = update_local_modified_files(&mut s, 0, &sub, &files);
        assert_eq!(res, Some(true), "expected active Miller column to update in place");
        assert_eq!(s.panes[0].miller.cols[1].version, col_ver_before + 1);
        assert_eq!(s.panes[0].version, pane_ver_before + 1, "expected pane version bump from sync");
        assert_eq!(
            s.panes[0].entries.iter().find(|e| e.id == "note.txt").and_then(|e| e.size),
            Some(11),
            "expected pane.entries synced with updated Miller column metadata",
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
