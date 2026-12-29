//! Inline expandable folders (tree-table outline) for Details view.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use openexplorer_gdrive::DriveFile;
use openexplorer_i18n::{t, tr};
use rune::Tx;

use crate::model::{Entry, Location, Pane, SortCol, Space};
use crate::{
    AccountRef, Msg, Part, State, actions, background, box_cloud, cache, catch_panic, encrypted, entry_of,
    folder_in, layout, model, mounts, network, onedrive, servers,
};

/// Maximum nesting depth allowed for inline folder expansion.
pub const MAX_DEPTH: u16 = 16;

/// Maximum number of visible rows materialized by an expanded tree.
pub const MAX_VISIBLE_ROWS: usize = 50_000;

/// Delay (seconds) before showing the inline spinner for an async folder load.
pub const SPINNER_DELAY_SECS: f64 = 0.26;

/// Minimum time (seconds) the spinner stays visible once shown, preventing sub-frame flicker.
pub const SPINNER_MIN_SECS: f64 = 0.30;

/// Maximum cached folder listings kept per pane for instant re-expand and `Details ↔ Columns`.
const CACHE_CAP: usize = 64;

/// Unit separator used to construct collision-free hierarchical row keys.
const KEY_SEP: char = '\x1f';

/// Builds a collision-free row key for a nested item beneath `parent_key`.
pub fn child_key(parent_key: &str, entry_id: &str) -> String {
    format!("{parent_key}{KEY_SEP}{entry_id}")
}

/// Whether `key` identifies a nested row (depth >= 1) rather than a root entry.
pub fn is_nested_key(key: &str) -> bool {
    key.contains(KEY_SEP)
}

/// The parent row key of a nested key, or `None` for a root entry key.
pub fn parent_key_of(key: &str) -> Option<&str> {
    key.rsplit_once(KEY_SEP).map(|(parent, _)| parent)
}

/// The underlying [`Entry::id`] segment of a root or nested row key.
pub fn entry_id_of(key: &str) -> &str {
    key.rsplit_once(KEY_SEP).map_or(key, |(_, id)| id)
}

/// Whether `key` is a strict descendant of `ancestor_key`.
pub fn is_descendant_key(key: &str, ancestor_key: &str) -> bool {
    key.len() > ancestor_key.len()
        && key.starts_with(ancestor_key)
        && key.as_bytes()[ancestor_key.len()] == KEY_SEP as u8
}

/// Synthetic key for an inline status/placeholder note row under `parent_key`.
pub(crate) fn note_row_key(parent_key: &str) -> String {
    format!("{parent_key}{KEY_SEP}__note")
}

/// Kind of synthetic placeholder row shown under an expanded folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteKind {
    Loading,
    Empty,
    Error(String),
}

/// A single flattened row rendered in Details view when inline expansion is active.
#[derive(Clone, Debug)]
pub enum VisibleRow {
    Item {
        key: String,
        parent_loc: Location,
        entry: Entry,
        depth: u16,
        expanded: bool,
        #[allow(dead_code)] // Checked in unit tests
        loading: bool,
        show_spinner: bool,
        expandable: bool,
        ancestor_keys: Vec<String>,
    },
    Note {
        key: String,
        parent_key: String,
        #[allow(dead_code)] // Exposed by VisibleRow::parent_loc
        parent_loc: Location,
        depth: u16,
        kind: NoteKind,
        ancestor_keys: Vec<String>,
    },
}

impl VisibleRow {
    pub fn key(&self) -> &str {
        match self {
            VisibleRow::Item { key, .. } | VisibleRow::Note { key, .. } => key,
        }
    }

    #[cfg(test)]
    pub fn depth(&self) -> u16 {
        match self {
            VisibleRow::Item { depth, .. } | VisibleRow::Note { depth, .. } => *depth,
        }
    }

    pub fn ancestor_keys(&self) -> &[String] {
        match self {
            VisibleRow::Item { ancestor_keys, .. } | VisibleRow::Note { ancestor_keys, .. } => ancestor_keys,
        }
    }

    pub fn entry(&self) -> Option<&Entry> {
        match self {
            VisibleRow::Item { entry, .. } => Some(entry),
            VisibleRow::Note { .. } => None,
        }
    }

    #[cfg(test)]
    pub fn parent_loc(&self) -> &Location {
        match self {
            VisibleRow::Item { parent_loc, .. } | VisibleRow::Note { parent_loc, .. } => parent_loc,
        }
    }
}

/// Loaded, loading, or failed listing state for one expanded folder key.
#[derive(Clone, Debug)]
pub enum ChildState {
    Loading {
        loc: Location,
        request: u64,
        started_at: f64,
        spinner_shown_at: Option<f64>,
    },
    Ready {
        loc: Location,
        entries: Vec<Entry>,
        folder_time: Option<SystemTime>,
    },
    Failed {
        loc: Location,
        message: String,
    },
}

impl ChildState {
    fn loc(&self) -> &Location {
        match self {
            ChildState::Loading { loc, .. } | ChildState::Ready { loc, .. } | ChildState::Failed { loc, .. } => loc,
        }
    }
}

/// Pending spring-loaded folder expansion while a file drag hovers over a collapsed folder.
#[derive(Clone, Debug)]
pub struct SpringLoad {
    pub pane: usize,
    pub moves: u64,
    pub key: String,
    pub hovered_since: f64,
}

/// Held background listing completion awaiting `SPINNER_MIN_SECS` before revealing.
/// Fields: `(reveal_at, loc, result, cache_result)`.
type PendingFinish = (f64, Location, Result<Vec<Entry>, String>, bool);

/// Per-pane inline folder expansion state.
#[derive(Clone, Debug, Default)]
pub struct ExpandState {
    pub expanded: HashSet<String>,
    pub nodes: HashMap<String, ChildState>,
    pub rows: Vec<VisibleRow>,
    pub hidden_selection: HashMap<String, HashSet<String>>,
    /// Per-pane LRU listing cache (cap 64) for instant re-expand and `Details ↔ Columns` sharing.
    pub cache: Vec<(Location, Vec<Entry>, Option<SystemTime>)>,
    pub has_expandable_root: bool,
    pub max_depth_visible: u16,
    partial_pages: HashMap<String, Vec<Entry>>,
    pending_finish: HashMap<String, PendingFinish>,
    cancel_flags: HashMap<String, Arc<AtomicBool>>,
    redo_keys: HashSet<String>,
    /// Deterministic 60 Hz M3 Emphasized reveal/collapse animation (zero Rune springs).
    pub anim: crate::anim::ExpandAnim,
}

impl ExpandState {
    fn cancel_key(&mut self, key: &str) {
        if let Some(flag) = self.cancel_flags.remove(key) {
            flag.store(true, Ordering::Relaxed);
        }
        self.redo_keys.remove(key);
    }

    /// Clears all expansion state, visible rows, and cached listings (called on `Pane::go`).
    pub fn clear(&mut self) {
        for flag in self.cancel_flags.values() {
            flag.store(true, Ordering::Relaxed);
        }
        self.cancel_flags.clear();
        self.redo_keys.clear();
        self.expanded.clear();
        self.nodes.clear();
        self.rows.clear();
        self.hidden_selection.clear();
        self.cache.clear();
        self.has_expandable_root = false;
        self.max_depth_visible = 0;
        self.partial_pages.clear();
        self.pending_finish.clear();
        self.anim.clear();
    }

    /// Drops remembered collapsed selections (called whenever the user changes selection elsewhere).
    pub fn clear_hidden_selection(&mut self) {
        self.hidden_selection.clear();
    }

    /// Drops cached per-pane subfolder listings (called on manual Refresh / resync / hidden toggle).
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    /// Whether any folder is currently expanded in this pane.
    pub fn has_expanded(&self) -> bool {
        !self.expanded.is_empty()
    }

    /// Whether any expanded local disk folder is not currently covered by `watch`.
    pub(crate) fn has_uncovered_local(&self, watch: &crate::local_watch::LocalWatch) -> bool {
        self.expanded.iter().any(|key| {
            matches!(
                self.nodes.get(key),
                Some(ChildState::Ready { loc: Location::Local(dir), folder_time: Some(_), .. })
                    if !watch.covers_dir(dir)
            )
        })
    }

    /// Looks up `loc` in the per-pane LRU cache, promoting it to most-recently-used.
    pub fn cache_get(&mut self, loc: &Location) -> Option<(Vec<Entry>, Option<SystemTime>)> {
        let pos = self.cache.iter().position(|(l, _, _)| l == loc)?;
        let item = self.cache.remove(pos);
        let out = (item.1.clone(), item.2);
        self.cache.push(item);
        Some(out)
    }

    /// Inserts or refreshes `loc` in the per-pane LRU cache (capped at [`CACHE_CAP`]).
    pub fn cache_put(&mut self, loc: Location, entries: Vec<Entry>, folder_time: Option<SystemTime>) {
        if let Some(pos) = self.cache.iter().position(|(l, _, _)| l == &loc) {
            self.cache.remove(pos);
        }
        if self.cache.len() >= CACHE_CAP {
            self.cache.remove(0);
        }
        self.cache.push((loc, entries, folder_time));
    }

    /// Removes `loc` (and any matching Drive folder alias) from the per-pane LRU cache.
    pub fn cache_invalidate(&mut self, loc: &Location) {
        let drive = actions::drive_folder(loc);
        self.cache.retain(|(l, _, _)| {
            l != loc && !(drive.is_some() && actions::drive_folder(l) == drive)
        });
    }

    /// Looks up a visible row by its row key.
    pub fn row_by_key(&self, key: &str) -> Option<&VisibleRow> {
        self.rows.iter().find(|r| r.key() == key)
    }

    /// Returns the flat row index of `key` in `self.rows`.
    pub fn index_of_key(&self, key: &str) -> Option<usize> {
        self.rows.iter().position(|r| r.key() == key)
    }

    /// Resolves `(parent_location, entry)` for `key` across expanded rows or flat root entries.
    pub fn parent_and_entry_of(&self, pane: &Pane, key: &str) -> Option<(Location, Entry)> {
        if let Some(VisibleRow::Item { parent_loc, entry, .. }) = self.row_by_key(key) {
            return Some((parent_loc.clone(), entry.clone()));
        }
        if !is_nested_key(key) {
            return pane.entry(key).map(|e| (pane.loc.clone(), e.clone()));
        }
        None
    }

    /// Rebuilds `self.rows`, `has_expandable_root`, and `max_depth_visible` from root entries
    /// and all currently expanded subtrees. Prunes orphaned expanded keys no longer present.
    pub fn rebuild(
        &mut self,
        root_loc: &Location,
        root_entries: &[Entry],
        sort: (SortCol, bool),
        show_hidden: bool,
        enabled: bool,
        now: f64,
    ) {
        self.rebuild_with_prune(root_loc, root_entries, sort, show_hidden, enabled, now, true);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn rebuild_with_prune(
        &mut self,
        root_loc: &Location,
        root_entries: &[Entry],
        sort: (SortCol, bool),
        show_hidden: bool,
        enabled: bool,
        now: f64,
        prune_orphans: bool,
    ) {
        self.has_expandable_root = enabled && root_entries.iter().any(|e| is_expandable(root_loc, e));
        self.max_depth_visible = 0;

        if !enabled || self.expanded.is_empty() {
            let cap = root_entries.len().min(MAX_VISIBLE_ROWS);
            self.rows.clear();
            self.rows.reserve(cap);
            for e in root_entries.iter().take(MAX_VISIBLE_ROWS) {
                self.rows.push(VisibleRow::Item {
                    key: e.id.clone(),
                    parent_loc: root_loc.clone(),
                    entry: e.clone(),
                    depth: 0,
                    expanded: false,
                    loading: false,
                    show_spinner: false,
                    expandable: enabled && is_expandable(root_loc, e),
                    ancestor_keys: Vec::new(),
                });
            }
            return;
        }

        let mut out = Vec::with_capacity(root_entries.len().min(MAX_VISIBLE_ROWS));
        let mut max_depth = 0u16;
        let mut ancestors = Vec::new();
        let mut visited = HashSet::new();
        self.flatten_level(
            root_loc,
            root_entries,
            None,
            0,
            sort,
            show_hidden,
            now,
            &mut ancestors,
            &mut out,
            &mut max_depth,
            &mut visited,
        );
        // Prune orphaned expanded keys (e.g. deleted or renamed folders) only once root finished loading.
        if prune_orphans && out.len() < MAX_VISIBLE_ROWS {
            let keep = |k: &String| visited.contains(k.as_str());
            self.expanded.retain(|k| keep(k));
            self.nodes.retain(|k, _| keep(k));
            self.cancel_flags.retain(|k, flag| {
                let alive = keep(k);
                if !alive {
                    flag.store(true, Ordering::Relaxed);
                }
                alive
            });
            self.redo_keys.retain(|k| keep(k));
            self.partial_pages.retain(|k, _| keep(k));
            self.pending_finish.retain(|k, _| keep(k));
        }
        self.rows = out;
        self.max_depth_visible = max_depth;
    }

    #[allow(clippy::too_many_arguments)]
    fn flatten_level(
        &self,
        parent_loc: &Location,
        entries: &[Entry],
        parent_key: Option<&str>,
        depth: u16,
        sort: (SortCol, bool),
        show_hidden: bool,
        now: f64,
        ancestors: &mut Vec<String>,
        out: &mut Vec<VisibleRow>,
        max_depth: &mut u16,
        visited: &mut HashSet<String>,
    ) {
        for e in entries {
            if out.len() >= MAX_VISIBLE_ROWS {
                return;
            }
            let key = match parent_key {
                None => e.id.clone(),
                Some(pk) => child_key(pk, &e.id),
            };
            let can_expand = depth < MAX_DEPTH && is_expandable(parent_loc, e);
            let is_expanded = can_expand && self.expanded.contains(&key);
            if is_expanded {
                visited.insert(key.clone());
            }
            let (loading, show_spinner) = if is_expanded {
                match self.nodes.get(&key) {
                    Some(ChildState::Loading { started_at, spinner_shown_at, .. }) => (
                        true,
                        spinner_shown_at.is_some() || now >= *started_at + SPINNER_DELAY_SECS,
                    ),
                    _ => (false, false),
                }
            } else {
                (false, false)
            };
            *max_depth = (*max_depth).max(depth);
            out.push(VisibleRow::Item {
                key: key.clone(),
                parent_loc: parent_loc.clone(),
                entry: e.clone(),
                depth,
                expanded: is_expanded,
                loading,
                show_spinner,
                expandable: can_expand,
                ancestor_keys: ancestors.clone(),
            });
            if is_expanded && out.len() < MAX_VISIBLE_ROWS {
                ancestors.push(key.clone());
                self.flatten_children(
                    parent_loc,
                    e,
                    &key,
                    depth + 1,
                    sort,
                    show_hidden,
                    now,
                    ancestors,
                    out,
                    max_depth,
                    visited,
                );
                ancestors.pop();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn flatten_children(
        &self,
        parent_loc: &Location,
        entry: &Entry,
        key: &str,
        child_depth: u16,
        sort: (SortCol, bool),
        show_hidden: bool,
        now: f64,
        ancestors: &mut Vec<String>,
        out: &mut Vec<VisibleRow>,
        max_depth: &mut u16,
        visited: &mut HashSet<String>,
    ) {
        match self.nodes.get(key) {
            Some(ChildState::Ready { loc, entries, .. }) => {
                let mut sorted = filter_entries_for_display(loc, entries, show_hidden);
                model::sort_entries(loc, sort, &mut sorted);
                if sorted.is_empty() {
                    *max_depth = (*max_depth).max(child_depth);
                    out.push(VisibleRow::Note {
                        key: note_row_key(key),
                        parent_key: key.to_string(),
                        parent_loc: loc.clone(),
                        depth: child_depth,
                        kind: NoteKind::Empty,
                        ancestor_keys: ancestors.clone(),
                    });
                } else {
                    self.flatten_level(
                        loc,
                        &sorted,
                        Some(key),
                        child_depth,
                        sort,
                        show_hidden,
                        now,
                        ancestors,
                        out,
                        max_depth,
                        visited,
                    );
                }
            }
            Some(ChildState::Loading { loc, .. }) => {
                if let Some(partial) = self.partial_pages.get(key)
                    && !partial.is_empty()
                {
                    let mut sorted = filter_entries_for_display(loc, partial, show_hidden);
                    model::sort_entries(loc, sort, &mut sorted);
                    self.flatten_level(
                        loc,
                        &sorted,
                        Some(key),
                        child_depth,
                        sort,
                        show_hidden,
                        now,
                        ancestors,
                        out,
                        max_depth,
                        visited,
                    );
                }
                if out.len() < MAX_VISIBLE_ROWS {
                    *max_depth = (*max_depth).max(child_depth);
                    out.push(VisibleRow::Note {
                        key: note_row_key(key),
                        parent_key: key.to_string(),
                        parent_loc: loc.clone(),
                        depth: child_depth,
                        kind: NoteKind::Loading,
                        ancestor_keys: ancestors.clone(),
                    });
                }
            }
            Some(ChildState::Failed { loc, message }) => {
                *max_depth = (*max_depth).max(child_depth);
                out.push(VisibleRow::Note {
                    key: note_row_key(key),
                    parent_key: key.to_string(),
                    parent_loc: loc.clone(),
                    depth: child_depth,
                    kind: NoteKind::Error(message.clone()),
                    ancestor_keys: ancestors.clone(),
                });
            }
            None => {
                *max_depth = (*max_depth).max(child_depth);
                out.push(VisibleRow::Note {
                    key: note_row_key(key),
                    parent_key: key.to_string(),
                    parent_loc: folder_in(parent_loc, entry),
                    depth: child_depth,
                    kind: NoteKind::Loading,
                    ancestor_keys: ancestors.clone(),
                });
            }
        }
    }
}

fn filter_entries_for_display(loc: &Location, entries: &[Entry], show_hidden: bool) -> Vec<Entry> {
    if show_hidden || !matches!(loc, Location::Local(_) | Location::Server { .. }) {
        return entries.to_vec();
    }
    entries.iter().filter(|e| !e.name.starts_with('.')).cloned().collect()
}

/// Whether `entry` inside `parent` can be expanded inline in Details view.
pub(crate) fn loc_can_expand(parent: &Location) -> bool {
    match parent {
        Location::Computer | Location::Found(_) | Location::DriveSearch(_) => false,
        Location::Server { find: Some(_), .. } => false,
        Location::Drive { space: Space::Search(_), path, .. } if path.is_empty() => false,
        Location::Server { find: None, .. } => !onedrive::in_bin(parent) && !box_cloud::in_bin(parent),
        Location::Local(_) | Location::Mock(_) | Location::Drive { .. } => true,
    }
}

pub(crate) fn is_expandable(parent: &Location, entry: &Entry) -> bool {
    if !entry.is_dir || !loc_can_expand(parent) {
        return false;
    }
    match parent {
        Location::Server { server, find: None, .. } => {
            let segs = servers::segs_of(parent, entry);
            !onedrive::bin_node(server, &segs) && !box_cloud::bin_node(server, &segs)
        }
        _ => true,
    }
}

/// Rebuilds `pane`'s visible tree rows using the current app settings and clock.
pub(crate) fn rebuild_pane(s: &mut State, p: usize) {
    let show_hidden = s.settings.show_hidden;
    let enabled = s.settings.expandable_folders;
    let now = s.now;
    let pane = &mut s.panes[p];
    let prune = !pane.loading;
    pane.expand.rebuild_with_prune(&pane.loc, &pane.entries, pane.sort, show_hidden, enabled, now, prune);
}

/// Toggles inline expansion for `key` in pane `p`.
/// If currently loading, cancels the load; if expanded, collapses; otherwise expands.
pub(crate) fn toggle(s: &mut State, tx: &mut Tx, p: usize, key: &str) {
    if p >= s.panes.len() || !s.settings.expandable_folders {
        return;
    }
    s.active = p;
    if matches!(s.panes[p].expand.nodes.get(key), Some(ChildState::Loading { .. })) {
        cancel_node(s, p, key);
    } else if s.panes[p].expand.expanded.contains(key) {
        collapse_node(s, p, key);
    } else {
        expand_node(s, tx, p, key);
    }
    if s.panes[p].expand.anim.is_active() {
        tx.wake_after(std::time::Duration::ZERO);
    }
}

/// Cancels an in-flight async subfolder listing and collapses its node cleanly.
pub(crate) fn cancel_node(s: &mut State, p: usize, key: &str) {
    if p >= s.panes.len() {
        return;
    }
    let exp = &mut s.panes[p].expand;
    exp.expanded.remove(key);
    exp.cancel_key(key);
    exp.nodes.remove(key);
    exp.partial_pages.remove(key);
    exp.pending_finish.remove(key);
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p)
        && s.renaming_key.as_deref().is_some_and(|rk| is_descendant_key(rk, key))
    {
        actions::cancel_rename(s);
    }

    rebuild_pane(s, p);
    s.panes[p].version += 1;
}

/// Expands folder row `key` in pane `p`, loading its children synchronously (local disk / mock /
/// cache) or asynchronously on a background thread (UNC/WSL / Drive / clouds / servers).
pub(crate) fn expand_node(s: &mut State, tx: &mut Tx, p: usize, key: &str) {
    if p >= s.panes.len() || !s.settings.expandable_folders {
        return;
    }
    if s.panes[p].expand.rows.is_empty() && !s.panes[p].entries.is_empty() {
        rebuild_pane(s, p);
    }
    let (parent_loc, entry, ancestor_keys) = match s.panes[p].expand.row_by_key(key) {
        Some(VisibleRow::Item { parent_loc, entry, depth, expandable, ancestor_keys, .. })
            if *expandable && *depth < MAX_DEPTH =>
        {
            (parent_loc.clone(), entry.clone(), ancestor_keys.clone())
        }
        _ => return,
    };

    let raw_child = folder_in(&parent_loc, &entry);
    let child_loc = encrypted::opened(s, raw_child);
    if encrypted::of_entry(s, &parent_loc, &entry).is_some() && encrypted::asks(s, p, &child_loc) {
        return;
    }

    if is_cycle(&s.panes[p], &parent_loc, &entry, &child_loc, &ancestor_keys) {
        return;
    }

    // Simulated drive: synchronous in-memory listing.
    if let Location::Mock(segs) = &child_loc {
        let entries = s.mock.list(segs);
        apply_sync_ready(s, p, key, child_loc, entries, None);
        if s.panes[p].expand.anim.is_active() {
            tx.wake_after(std::time::Duration::ZERO);
        }
        return;
    }

    // Local disk (non-UNC/WSL): reuse cache if folder_time matches, else read synchronously.
    if let Location::Local(dir) = &child_loc
        && !network::is_remote(dir)
    {
        let ft = if mounts::on_local_disk(dir) { model::folder_time(dir) } else { None };
        if let Some((cached_entries, cached_ft)) = s.panes[p].expand.cache_get(&child_loc)
            && ft.is_some()
            && cached_ft == ft
        {
            apply_sync_ready(s, p, key, child_loc, cached_entries, ft);
            if s.panes[p].expand.anim.is_active() {
                tx.wake_after(std::time::Duration::ZERO);
            }
            return;
        }
        let show_hidden = s.settings.show_hidden;
        match model::read_local(dir, show_hidden) {
            Ok(entries) => {
                apply_sync_ready(s, p, key, child_loc, entries, ft);
                if s.panes[p].expand.anim.is_active() {
                    tx.wake_after(std::time::Duration::ZERO);
                }
            }
            Err(e) => {
                let msg = format!("{}: {e}", dir.display());
                apply_sync_failed(s, p, key, child_loc, msg);
            }
        }
        return;
    }

    // Remote / cloud / UNC: serve cached entries immediately as placeholder while revalidating
    // in the background so stale remote listings are never shown permanently as current.
    let placeholder = s.panes[p]
        .expand
        .cache_get(&child_loc)
        .map(|(entries, _)| entries)
        .or_else(|| {
            cache::key(&child_loc)
                .and_then(|k| s.cache.get(&k))
                .map(|listing| listing.entries.to_vec())
        });

    start_async_load(s, tx, p, key, child_loc, placeholder);
}

fn trigger_expand_anim(s: &mut State, p: usize, parent_key: &str) {
    if !s.settings.animations || s.headless {
        s.panes[p].expand.anim.clear();
        return;
    }
    let Some(parent_idx) = s.panes[p].expand.index_of_key(parent_key) else {
        return;
    };
    let child_start = parent_idx + 1;
    let mut child_end = child_start;
    let rows = &s.panes[p].expand.rows;
    while child_end < rows.len() && is_descendant_key(rows[child_end].key(), parent_key) {
        child_end += 1;
    }
    let row_h = s.zoom[p].row_height();
    let now = s.now;
    s.panes[p].expand.anim.start_expand(child_start, child_end, row_h, now);
}

fn apply_sync_ready(
    s: &mut State,
    p: usize,
    key: &str,
    loc: Location,
    entries: Vec<Entry>,
    folder_time: Option<SystemTime>,
) {
    let pane = &mut s.panes[p];
    pane.expand.cache_put(loc.clone(), entries.clone(), folder_time);
    pane.expand.expanded.insert(key.to_string());
    pane.expand.partial_pages.remove(key);
    pane.expand.pending_finish.remove(key);
    pane.expand.nodes.insert(key.to_string(), ChildState::Ready { loc, entries, folder_time });
    rebuild_pane(s, p);
    trigger_expand_anim(s, p, key);
    restore_hidden_selection(&mut s.panes[p], key);
    s.panes[p].version += 1;
}

fn apply_sync_failed(s: &mut State, p: usize, key: &str, loc: Location, message: String) {
    let pane = &mut s.panes[p];
    pane.expand.expanded.insert(key.to_string());
    pane.expand.partial_pages.remove(key);
    pane.expand.pending_finish.remove(key);
    pane.expand.nodes.insert(key.to_string(), ChildState::Failed { loc, message });
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p)
        && s.renaming_key.as_deref().is_some_and(|rk| is_descendant_key(rk, key))
    {
        actions::cancel_rename(s);
    }

    rebuild_pane(s, p);
    s.panes[p].version += 1;
}

fn restore_hidden_selection(pane: &mut Pane, key: &str) {
    let Some(saved) = pane.expand.hidden_selection.remove(key) else {
        return;
    };
    let live: HashSet<&str> = pane
        .expand
        .rows
        .iter()
        .filter_map(|r| match r {
            VisibleRow::Item { key, .. } => Some(key.as_str()),
            VisibleRow::Note { .. } => None,
        })
        .collect();
    for sel in saved {
        if live.contains(sel.as_str()) {
            pane.selected.insert(sel);
        }
    }
}

/// Checks whether expanding `child_loc` from `parent_loc` would form an ancestor loop
/// (local symlink/junction cycle or Google Drive folder shortcut cycle).
fn is_cycle(
    pane: &Pane,
    parent_loc: &Location,
    entry: &Entry,
    child_loc: &Location,
    ancestor_keys: &[String],
) -> bool {
    match child_loc {
        Location::Local(child_path) => {
            // Never perform synchronous filesystem metadata/canonicalize on UNC, WSL, or network paths.
            if network::is_remote(child_path) {
                return false;
            }
            if !is_local_folder_link(child_path) {
                return false;
            }
            let ancestors = local_ancestor_paths(pane, parent_loc, ancestor_keys);
            is_local_cycle(&ancestors, child_path)
        }
        Location::Drive { .. } => {
            let Location::Drive { path: parent_path, .. } = parent_loc else {
                return false;
            };
            let target_id = entry.target.as_deref().unwrap_or(&entry.id);
            parent_path.iter().any(|(id, _)| id == target_id)
        }
        _ => false,
    }
}

fn is_local_folder_link(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

fn local_ancestor_paths(pane: &Pane, parent_loc: &Location, ancestor_keys: &[String]) -> Vec<PathBuf> {
    let mut paths = Vec::with_capacity(ancestor_keys.len() + 2);
    if let Location::Local(root) = &pane.loc {
        paths.push(root.clone());
    }
    for ak in ancestor_keys {
        if let Some(ChildState::Ready { loc: Location::Local(p), .. }) = pane.expand.nodes.get(ak) {
            paths.push(p.clone());
        }
    }
    if let Location::Local(parent) = parent_loc
        && !paths.iter().any(|p| p == parent)
    {
        paths.push(parent.clone());
    }
    paths
}

/// Returns true if `candidate`'s canonical path matches any path in `ancestors` (or is an
/// ancestor of one, which happens when a symlink/junction points upwards into the tree).
pub(crate) fn is_local_cycle(ancestors: &[PathBuf], candidate: &Path) -> bool {
    let Ok(canon_cand) = std::fs::canonicalize(candidate) else {
        return false;
    };
    for anc in ancestors {
        if let Ok(canon_anc) = std::fs::canonicalize(anc)
            && (canon_cand == canon_anc || canon_anc.starts_with(&canon_cand))
        {
            return true;
        }
    }
    false
}

fn start_async_load(
    s: &mut State,
    tx: &mut Tx,
    p: usize,
    key: &str,
    child_loc: Location,
    keep_partial: Option<Vec<Entry>>,
) {
    let request = s.expand_req.fetch_add(1, Ordering::Relaxed) + 1;
    let moves = s.panes[p].moves;
    let now = s.now;
    let show_hidden = s.settings.show_hidden;
    let has_placeholder = keep_partial.as_ref().is_some_and(|v| !v.is_empty());
    let cancel = Arc::new(AtomicBool::new(false));

    let pane = &mut s.panes[p];
    pane.expand.cancel_key(key);
    pane.expand.cancel_flags.insert(key.to_string(), cancel.clone());
    pane.expand.expanded.insert(key.to_string());
    pane.expand.pending_finish.remove(key);
    match keep_partial {
        Some(entries) if !entries.is_empty() => {
            pane.expand.partial_pages.insert(key.to_string(), entries);
        }
        _ => {
            pane.expand.partial_pages.remove(key);
        }
    }
    pane.expand.nodes.insert(
        key.to_string(),
        ChildState::Loading {
            loc: child_loc.clone(),
            request,
            started_at: now,
            spinner_shown_at: None,
        },
    );
    rebuild_pane(s, p);
    s.panes[p].version += 1;
    tx.wake_at(now + SPINNER_DELAY_SECS);

    let key_owned = key.to_string();
    match child_loc {
        Location::Local(dir) => {
            background(s, move |emit| {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let result = catch_panic(t!("common.list"), || {
                    model::read_local(&dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display()))
                });
                if !cancel.load(Ordering::Relaxed) {
                    emit(Msg::ExpandListed { pane: p, moves, key: key_owned, request, part: Part::WHOLE, result });
                }
            });
        }
        Location::Drive { email, space, path } => {
            spawn_drive_load(s, p, moves, key_owned, request, email, space, path, has_placeholder, cancel);
        }
        Location::Server { server, path, .. } => {
            spawn_server_load(s, p, moves, key_owned, request, *server, path, show_hidden, has_placeholder, cancel);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_drive_load(
    s: &State,
    p: usize,
    moves: u64,
    key: String,
    request: u64,
    email: String,
    space: Space,
    path: Vec<(String, String)>,
    has_placeholder: bool,
    cancel: Arc<AtomicBool>,
) {
    let account = AccountRef::of(s, &email);
    let loc_for_cache = Location::Drive { email: email.clone(), space: space.clone(), path: path.clone() };
    let cache_k = cache::key(&loc_for_cache);
    let folder = path.last().map(|(id, _)| id.clone());
    background(s, move |emit| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let send = |part, result| Msg::ExpandListed { pane: p, moves, key: key.clone(), request, part, result };
        let mut quiet = has_placeholder;
        if !quiet && let Some(listing) = cache_k.as_ref().and_then(cache::load_disk) {
            emit(send(Part::Cached, Ok(listing.entries.to_vec())));
            quiet = true;
        }
        let drive = match account.open(emit) {
            Ok(d) => d,
            Err(e) => {
                if !cancel.load(Ordering::Relaxed) {
                    emit(send(Part::Page { first: !quiet, more: false }, Err(e)));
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
            let entries: Vec<Entry> = files.into_iter().map(entry_of).collect();
            if quiet {
                gathered.extend(entries);
                if !more {
                    emit(send(Part::WHOLE, Ok(std::mem::take(&mut gathered))));
                }
            } else {
                emit(send(Part::Page { first, more }, Ok(entries)));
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
            (Space::SharedDrives, _) => drive.shared_drives().map(|list| {
                let entries: Vec<Entry> = list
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
                    emit(send(Part::WHOLE, Ok(entries)));
                }
            }),
            _ => Ok(()),
        });
        if let Err(e) = result
            && !cancel.load(Ordering::Relaxed)
        {
            emit(send(Part::Page { first: first && !quiet, more: false }, Err(e)));
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_server_load(
    s: &State,
    p: usize,
    moves: u64,
    key: String,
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
        let send = |part, result| Msg::ExpandListed { pane: p, moves, key: key.clone(), request, part, result };
        let dir = server.path(&path);
        let mut first = true;
        let mut gathered = Vec::new();
        let cancel_page = cancel.clone();
        let result = catch_panic(t!("common.list"), || {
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
                            emit(send(Part::WHOLE, Ok(std::mem::take(&mut gathered))));
                        }
                    } else {
                        emit(send(Part::Page { first, more }, Ok(entries)));
                        first = false;
                    }
                    !cancel_page.load(Ordering::Relaxed)
                })
            })
        });
        if let Err(e) = result
            && !cancel.load(Ordering::Relaxed)
        {
            emit(send(Part::Page { first: first && !has_placeholder, more: false }, Err(e)));
        }
    });
}

/// Collapses folder `key` in pane `p`, remembering any selected descendants in `hidden_selection`
/// so an immediate re-expand restores them, and moving `cursor` to `key` if it was inside.
pub(crate) fn collapse_node(s: &mut State, p: usize, key: &str) {
    if p >= s.panes.len() {
        return;
    }
    let prev_parent_idx = s.panes[p].expand.index_of_key(key);
    let prev_removed = s.panes[p]
        .expand
        .rows
        .iter()
        .filter(|r| is_descendant_key(r.key(), key))
        .count();

    let pane = &mut s.panes[p];
    pane.expand.expanded.remove(key);

    // Save any selected descendants so re-expanding before changing selection restores them.
    let mut hidden = HashSet::new();
    pane.selected.retain(|sel| {
        if is_descendant_key(sel, key) {
            hidden.insert(sel.clone());
            false
        } else {
            true
        }
    });
    if !hidden.is_empty() {
        pane.expand.hidden_selection.insert(key.to_string(), hidden);
    }

    if pane.cursor.as_deref().is_some_and(|c| is_descendant_key(c, key)) {
        pane.cursor = Some(key.to_string());
    }
    if pane.anchor.as_deref().is_some_and(|a| is_descendant_key(a, key)) {
        pane.anchor = Some(key.to_string());
    }

    // Cancel any active loads inside the collapsed subtree.
    pane.expand.nodes.retain(|k, state| {
        let inside = k == key || is_descendant_key(k, key);
        !(inside && matches!(state, ChildState::Loading { .. }))
    });
    pane.expand.cancel_flags.retain(|k, flag| {
        let inside = k == key || is_descendant_key(k, key);
        if inside {
            flag.store(true, Ordering::Relaxed);
            false
        } else {
            true
        }
    });
    pane.expand.redo_keys.retain(|k| k != key && !is_descendant_key(k, key));
    pane.expand.partial_pages.retain(|k, _| k != key && !is_descendant_key(k, key));
    pane.expand.pending_finish.retain(|k, _| k != key && !is_descendant_key(k, key));

    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p)
        && s.renaming_key.as_deref().is_some_and(|rk| is_descendant_key(rk, key))
    {
        actions::cancel_rename(s);
    }

    rebuild_pane(s, p);
    if s.settings.animations
        && !s.headless
        && prev_removed > 0
        && let Some(parent_idx) = prev_parent_idx
    {
        let row_h = s.zoom[p].row_height();
        let now = s.now;
        s.panes[p].expand.anim.start_collapse(parent_idx + 1, prev_removed, row_h, now);
    } else {
        s.panes[p].expand.anim.clear();
    }
    s.panes[p].version += 1;
}

/// Collapses `ancestor_key` (from clicking an indent guide line) and scrolls it into view.
pub(crate) fn collapse_ancestor(s: &mut State, tx: &mut Tx, p: usize, ancestor_key: &str) {
    if p >= s.panes.len() {
        return;
    }
    s.active = p;
    collapse_node(s, p, ancestor_key);
    if s.panes[p].expand.anim.is_active() {
        tx.wake_after(std::time::Duration::ZERO);
    }
    tx.scroll_into_view_in(crate::pane_key(p), crate::row_key(ancestor_key));
}

/// Retries a failed expanded folder row in pane `p`.
pub(crate) fn retry_node(s: &mut State, tx: &mut Tx, p: usize, parent_key: &str) {
    if p >= s.panes.len() {
        return;
    }
    s.active = p;
    if let Some(ChildState::Failed { loc, .. }) = s.panes[p].expand.nodes.remove(parent_key) {
        s.panes[p].expand.cache_invalidate(&loc);
    }
    s.panes[p].expand.expanded.remove(parent_key);
    expand_node(s, tx, p, parent_key);
}

/// Whether `loc`'s backing Drive account or remote server is still registered in `s`.
pub(crate) fn location_still_registered(s: &State, loc: &Location) -> bool {
    match loc {
        Location::Drive { email, .. } => s.accounts.iter().any(|a| a.email == *email),
        Location::DriveSearch(_) => !s.accounts.is_empty(),
        Location::Server { server, .. } => s.servers.list.iter().any(|sv| sv.id == server.id),
        _ => true,
    }
}

/// Locates the pane (active `s.panes[p]` or stashed `s.tabs[tp].items[ti].pane`) that owns
/// in-flight `request` for `key`.
enum TargetPane {
    Active(usize),
    Stashed(usize, usize),
}

fn find_loading_pane(s: &State, hint_pane: usize, key: &str, request: u64) -> Option<TargetPane> {
    let matches_req = |pane: &Pane| {
        matches!(pane.expand.nodes.get(key), Some(ChildState::Loading { request: req, .. }) if *req == request)
    };
    if hint_pane < s.panes.len() && matches_req(&s.panes[hint_pane]) {
        return Some(TargetPane::Active(hint_pane));
    }
    for (p, pane) in s.panes.iter().enumerate() {
        if p != hint_pane && matches_req(pane) {
            return Some(TargetPane::Active(p));
        }
    }
    for (tp, strip) in s.tabs.iter().enumerate() {
        for (ti, item) in strip.items.iter().enumerate() {
            if let Some(pane) = item.pane.as_ref()
                && matches_req(pane)
            {
                return Some(TargetPane::Stashed(tp, ti));
            }
        }
    }
    None
}

/// Receives a background listing page for an inline-expanded subfolder, routing by unique
/// `request` id across both active panes and stashed tabs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn on_listed(
    s: &mut State,
    tx: &mut Tx,
    pane: usize,
    _moves: u64,
    key: String,
    request: u64,
    part: Part,
    result: Result<Vec<Entry>, String>,
) {
    let Some(target) = find_loading_pane(s, pane, &key, request) else {
        return;
    };
    let (loc, spinner_shown_at, redo) = {
        let target_pane = match target {
            TargetPane::Active(p) => &s.panes[p],
            TargetPane::Stashed(tp, ti) => s.tabs[tp].items[ti].pane.as_ref().expect("matched stashed pane"),
        };
        let redo = target_pane.expand.redo_keys.contains(&key);
        match target_pane.expand.nodes.get(&key) {
            Some(ChildState::Loading { loc, request: req, spinner_shown_at, .. }) if *req == request => {
                (loc.clone(), *spinner_shown_at, redo)
            }
            _ => return,
        }
    };

    if !location_still_registered(s, &loc) {
        let show_hidden = s.settings.show_hidden;
        let enabled = s.settings.expandable_folders;
        match target {
            TargetPane::Active(p) => cancel_node(s, p, &key),
            TargetPane::Stashed(tp, ti) => {
                if let Some(stashed) = s.tabs[tp].items[ti].pane.as_mut() {
                    purge_matching_locations(stashed, |l| l == &loc, show_hidden, enabled);
                }
            }
        }
        return;
    }

    match target {
        TargetPane::Active(p) => {
            apply_active_listed(s, tx, p, key, loc, spinner_shown_at, redo, part, result);
        }
        TargetPane::Stashed(tp, ti) => {
            apply_stashed_listed(s, tp, ti, key, loc, redo, part, result);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_active_listed(
    s: &mut State,
    tx: &mut Tx,
    pane: usize,
    key: String,
    loc: Location,
    spinner_shown_at: Option<f64>,
    redo: bool,
    part: Part,
    result: Result<Vec<Entry>, String>,
) {
    match part {
        Part::Cached => {
            if let Ok(entries) = result {
                s.panes[pane].expand.partial_pages.insert(key, entries);
                rebuild_pane(s, pane);
                s.panes[pane].version += 1;
            }
        }
        Part::Page { first, more } => match result {
            Ok(entries) => {
                if first {
                    s.panes[pane].expand.partial_pages.insert(key.clone(), entries);
                } else {
                    s.panes[pane].expand.partial_pages.entry(key.clone()).or_default().extend(entries);
                }
                if more {
                    rebuild_pane(s, pane);
                    s.panes[pane].version += 1;
                    return;
                }
                let final_entries = s.panes[pane].expand.partial_pages.remove(&key).unwrap_or_default();
                conclude_node(s, tx, pane, &key, loc, spinner_shown_at, redo, true, Ok(final_entries));
            }
            Err(err) => {
                let has_partial = !first
                    && s.panes[pane]
                        .expand
                        .partial_pages
                        .get(&key)
                        .is_some_and(|v| !v.is_empty());
                if has_partial {
                    let partial = s.panes[pane].expand.partial_pages.remove(&key).unwrap_or_default();
                    crate::fail(s, tr!("main.couldnt_finish_the_listing_showing", error = err));
                    conclude_node(s, tx, pane, &key, loc, spinner_shown_at, redo, false, Ok(partial));
                } else {
                    conclude_node(s, tx, pane, &key, loc, spinner_shown_at, redo, false, Err(err));
                }
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_stashed_listed(
    s: &mut State,
    tp: usize,
    ti: usize,
    key: String,
    loc: Location,
    redo: bool,
    part: Part,
    result: Result<Vec<Entry>, String>,
) {
    let show_hidden = s.settings.show_hidden;
    let enabled = s.settings.expandable_folders;
    let now = s.now;
    let mut cache_entries: Option<(cache::Key, Arc<Vec<Entry>>)> = None;
    if let Some(pane) = s.tabs[tp].items[ti].pane.as_mut() {
        match part {
            Part::Cached => {
                if let Ok(entries) = result {
                    pane.expand.partial_pages.insert(key, entries);
                }
            }
            Part::Page { first, more } => match result {
                Ok(entries) => {
                    if first {
                        pane.expand.partial_pages.insert(key.clone(), entries);
                    } else {
                        pane.expand.partial_pages.entry(key.clone()).or_default().extend(entries);
                    }
                    if more {
                        return;
                    }
                    let final_entries = pane.expand.partial_pages.remove(&key).unwrap_or_default();
                    pane.expand.pending_finish.remove(&key);
                    pane.expand.cancel_flags.remove(&key);
                    if !redo {
                        pane.expand.redo_keys.remove(&key);
                    }
                    let ft = match &loc {
                        Location::Local(dir) if mounts::on_local_disk(dir) => model::folder_time(dir),
                        _ => None,
                    };
                    if !redo {
                        if let Some(k) = cache::key(&loc) {
                            cache_entries = Some((k, Arc::new(final_entries.clone())));
                        }
                        pane.expand.cache_put(loc.clone(), final_entries.clone(), ft);
                    }
                    pane.expand.nodes.insert(
                        key.clone(),
                        ChildState::Ready { loc, entries: final_entries, folder_time: ft },
                    );
                    let prune = !pane.loading;
                    pane.expand.rebuild_with_prune(&pane.loc, &pane.entries, pane.sort, show_hidden, enabled, now, prune);
                    restore_hidden_selection(pane, &key);
                    pane.version += 1;
                }
                Err(message) => {
                    pane.expand.partial_pages.remove(&key);
                    pane.expand.pending_finish.remove(&key);
                    pane.expand.cancel_flags.remove(&key);
                    if !redo {
                        pane.expand.redo_keys.remove(&key);
                    }
                    pane.expand.nodes.insert(key, ChildState::Failed { loc, message });
                    let prune = !pane.loading;
                    pane.expand.rebuild_with_prune(&pane.loc, &pane.entries, pane.sort, show_hidden, enabled, now, prune);
                    pane.version += 1;
                }
            },
        }
    }
    if let Some((k, entries)) = cache_entries {
        s.cache.put(k, entries, None);
    }
}

#[allow(clippy::too_many_arguments)]
fn conclude_node(
    s: &mut State,
    tx: &mut Tx,
    pane: usize,
    key: &str,
    loc: Location,
    spinner_shown_at: Option<f64>,
    redo: bool,
    cache_result: bool,
    result: Result<Vec<Entry>, String>,
) {
    if !redo
        && let Some(shown_at) = spinner_shown_at
        && s.now < shown_at + SPINNER_MIN_SECS
    {
        s.panes[pane]
            .expand
            .pending_finish
            .insert(key.to_string(), (shown_at + SPINNER_MIN_SECS, loc, result, cache_result));
        return;
    }
    let keep_partial = result.as_ref().ok().cloned();
    finish_node(s, pane, key, loc.clone(), result, cache_result && !redo);
    if s.panes[pane].expand.anim.is_active() {
        tx.wake_after(std::time::Duration::ZERO);
    }
    if redo && s.panes[pane].expand.expanded.contains(key) {
        s.panes[pane].expand.cache_invalidate(&loc);
        start_async_load(s, tx, pane, key, loc, keep_partial);
    }
}

fn finish_node(
    s: &mut State,
    pane: usize,
    key: &str,
    loc: Location,
    result: Result<Vec<Entry>, String>,
    cache_result: bool,
) {
    s.panes[pane].expand.partial_pages.remove(key);
    s.panes[pane].expand.pending_finish.remove(key);
    s.panes[pane].expand.cancel_flags.remove(key);
    s.panes[pane].expand.redo_keys.remove(key);
    match result {
        Ok(entries) => {
            let ft = match &loc {
                Location::Local(dir) if mounts::on_local_disk(dir) => model::folder_time(dir),
                _ => None,
            };
            if cache_result {
                if let Some(k) = cache::key(&loc) {
                    s.cache.put(k, Arc::new(entries.clone()), None);
                }
                s.panes[pane].expand.cache_put(loc.clone(), entries.clone(), ft);
            }
            s.panes[pane]
                .expand
                .nodes
                .insert(key.to_string(), ChildState::Ready { loc, entries, folder_time: ft });
            rebuild_pane(s, pane);
            trigger_expand_anim(s, pane, key);
            restore_hidden_selection(&mut s.panes[pane], key);
        }
        Err(message) => {
            s.panes[pane]
                .expand
                .nodes
                .insert(key.to_string(), ChildState::Failed { loc, message });
            rebuild_pane(s, pane);
        }
    }
    crate::drop_stale_rename(s, pane);
    s.panes[pane].version += 1;
}

/// Reloads any expanded nodes marked dirty while this tab was stashed (called from `tabs::bring_in`).
pub(crate) fn reload_dirty_nodes(s: &mut State, tx: &mut Tx, p: usize) -> bool {
    if p >= s.panes.len() || s.panes[p].expand.redo_keys.is_empty() {
        return false;
    }
    let dirty: Vec<String> = s.panes[p].expand.redo_keys.drain().collect();
    let mut targets = Vec::new();
    for key in dirty {
        if !s.panes[p].expand.expanded.contains(&key) {
            continue;
        }
        match s.panes[p].expand.nodes.get(&key) {
            Some(ChildState::Ready { loc, entries, .. }) => {
                targets.push((key, loc.clone(), Some(entries.clone())));
            }
            Some(ChildState::Failed { loc, .. }) => {
                targets.push((key, loc.clone(), None));
            }
            Some(ChildState::Loading { .. }) => {
                s.panes[p].expand.redo_keys.insert(key);
            }
            None => {}
        }
    }
    let any = !targets.is_empty();
    reload_targets(s, tx, p, targets);
    any
}

/// Advances delayed-spinner and minimum-spinner-display timers across all panes.
/// Returns `true` if any pane's visual state changed and needs a repaint.
pub(crate) fn tick_timers(s: &mut State, tx: &mut Tx, now: f64) -> bool {
    let mut any_changed = false;
    for p in 0..s.panes.len() {
        let mut changed = false;

        // 1. Reveal any finished loads whose minimum spinner window has elapsed.
        let due_keys: Vec<String> = s.panes[p]
            .expand
            .pending_finish
            .iter()
            .filter(|(_, (at, _, _, _))| *at <= now)
            .map(|(k, _)| k.clone())
            .collect();
        for key in due_keys {
            if let Some((_, loc, result, cache_result)) = s.panes[p].expand.pending_finish.remove(&key) {
                let redo = s.panes[p].expand.redo_keys.contains(&key);
                let keep_partial = result.as_ref().ok().cloned();
                finish_node(s, p, &key, loc.clone(), result, cache_result && !redo);
                if s.panes[p].expand.anim.is_active() {
                    tx.wake_after(std::time::Duration::ZERO);
                }
                if redo && s.panes[p].expand.expanded.contains(&key) {
                    s.panes[p].expand.cache_invalidate(&loc);
                    start_async_load(s, tx, p, &key, loc, keep_partial);
                }
                changed = true;
            }
        }

        // 2. Flip `spinner_shown_at` on any loading node past `SPINNER_DELAY_SECS`.
        let mut flipped = false;
        for state in s.panes[p].expand.nodes.values_mut() {
            if let ChildState::Loading { started_at, spinner_shown_at, .. } = state
                && spinner_shown_at.is_none()
                && now >= *started_at + SPINNER_DELAY_SECS
            {
                *spinner_shown_at = Some(now);
                flipped = true;
            }
        }
        if flipped {
            let show_hidden = s.settings.show_hidden;
            let enabled = s.settings.expandable_folders;
            let pane = &mut s.panes[p];
            let prune = !pane.loading;
            pane.expand.rebuild_with_prune(&pane.loc, &pane.entries, pane.sort, show_hidden, enabled, now, prune);
            pane.version += 1;
            changed = true;
        }
        any_changed |= changed;
    }
    any_changed
}

/// Earliest upcoming timer deadline across all panes (for `tx.wake_at`), if any.
pub(crate) fn next_timer_at(s: &State) -> Option<f64> {
    let mut next: Option<f64> = None;
    let mut push = |t: f64| {
        next = Some(next.map_or(t, |cur| cur.min(t)));
    };
    for pane in &s.panes {
        for state in pane.expand.nodes.values() {
            if let ChildState::Loading { started_at, spinner_shown_at: None, .. } = state {
                push(*started_at + SPINNER_DELAY_SECS);
            }
        }
        for (reveal_at, _, _, _) in pane.expand.pending_finish.values() {
            push(*reveal_at);
        }
    }
    next
}

/// Re-reads any expanded local folders in pane `p` whose directory mtime changed on disk
/// (optionally skipping those covered by `local_watch`), refreshing them in place without collapsing.
pub(crate) fn refresh_local_if_changed(s: &mut State, p: usize, skip_covered: bool) -> bool {
    if p >= s.panes.len() || s.panes[p].expand.expanded.is_empty() {
        return false;
    }
    let to_reload: Vec<(String, PathBuf)> = s.panes[p]
        .expand
        .expanded
        .iter()
        .filter_map(|key| match s.panes[p].expand.nodes.get(key) {
            Some(ChildState::Ready { loc: Location::Local(dir), folder_time: Some(prev_ft), .. })
                if (!skip_covered || !s.local_watch.covers_dir(dir)) && model::folder_time(dir) != Some(*prev_ft) =>
            {
                Some((key.clone(), dir.clone()))
            }
            _ => None,
        })
        .collect();
    refresh_local_keys(s, p, to_reload, None)
}

/// Refreshes any expanded local folder in pane `p` matching `dir` (called by `local_watch`).
pub(crate) fn refresh_local_dir(s: &mut State, p: usize, dir: &std::path::Path, tx: &mut Tx) -> bool {
    refresh_local_dir_if_stale(s, p, dir, None, tx)
}

/// Refreshes any expanded local folder in pane `p` matching `dir` whose recorded `folder_time`
/// differs from `only_if_time_ne` (or unconditionally when `None`).
pub(crate) fn refresh_local_dir_if_stale(
    s: &mut State,
    p: usize,
    dir: &std::path::Path,
    only_if_time_ne: Option<Option<std::time::SystemTime>>,
    tx: &mut Tx,
) -> bool {
    if p >= s.panes.len() || s.panes[p].expand.expanded.is_empty() {
        return false;
    }
    let to_reload: Vec<(String, PathBuf)> = s.panes[p]
        .expand
        .expanded
        .iter()
        .filter_map(|key| match s.panes[p].expand.nodes.get(key) {
            Some(ChildState::Ready { loc: Location::Local(node_dir), folder_time, .. })
                if crate::local_watch::same_dir(node_dir, dir)
                    && only_if_time_ne.is_none_or(|cur| *folder_time != cur) =>
            {
                Some((key.clone(), node_dir.clone()))
            }
            _ => None,
        })
        .collect();
    refresh_local_keys(s, p, to_reload, Some(tx))
}

/// Updates already-known root entries inside `pane.expand.rows` in place after metadata changes
/// that preserved sort order, avoiding a full tree rebuild.
pub(crate) fn patch_root_rows(pane: &mut Pane, updates: &[(&str, Option<u64>, Option<std::time::SystemTime>)]) {
    if pane.expand.rows.is_empty() || updates.is_empty() {
        return;
    }
    for row in &mut pane.expand.rows {
        if let VisibleRow::Item { depth: 0, entry, .. } = row
            && let Some(&(_, size, modified)) = updates.iter().find(|(id, _, _)| *id == entry.id.as_str())
        {
            entry.size = size;
            entry.modified = modified;
        }
    }
}

/// Updates modified metadata for known entries inside any expanded local folder matching `dir`.
/// Returns `None` when a full folder reload is needed (e.g. `folder_time` changed or an unknown
/// or removed entry was reported), `Some(true)` if entries changed, `Some(false)` if unchanged.
pub(crate) fn update_local_modified_files(
    s: &mut State,
    p: usize,
    dir: &std::path::Path,
    files: &std::collections::HashSet<PathBuf>,
    tx: &mut Tx,
) -> Option<bool> {
    if p >= s.panes.len() || s.panes[p].expand.expanded.is_empty() {
        return Some(false);
    }
    let targets: Vec<(String, PathBuf, Option<std::time::SystemTime>)> = s.panes[p]
        .expand
        .expanded
        .iter()
        .filter_map(|key| match s.panes[p].expand.nodes.get(key) {
            Some(ChildState::Ready { loc: Location::Local(node_dir), folder_time, .. })
                if crate::local_watch::same_dir(node_dir, dir) =>
            {
                Some((key.clone(), node_dir.clone(), *folder_time))
            }
            _ => None,
        })
        .collect();
    if targets.is_empty() {
        return Some(false);
    }
    let show_hidden = s.settings.show_hidden;
    let sort = s.panes[p].sort;
    let mut changed = false;
    let mut needs_rebuild = false;
    for (key, node_dir, recorded_ft) in targets {
        if model::folder_time(&node_dir) != recorded_ft {
            return None;
        }
        let ChildState::Ready { entries, .. } = s.panes[p].expand.nodes.get_mut(&key)? else {
            return None;
        };
        if matches!(sort.0, model::SortCol::Size | model::SortCol::Modified)
            && entries.windows(2).any(|w| !model::sorted_pair(sort, &w[0], &w[1]))
        {
            model::sort_entries(&Location::Local(node_dir.clone()), sort, entries);
        }
        let (node_changed, reordered) =
            crate::local_watch::apply_modified_in_place(entries, sort, show_hidden, files)?;
        if !node_changed {
            continue;
        }
        changed = true;
        if reordered {
            needs_rebuild = true;
            model::sort_entries(&Location::Local(node_dir.clone()), sort, entries);
        }
        let updated = entries.clone();
        if !needs_rebuild && !s.panes[p].expand.rows.is_empty() {
            let by_id: HashMap<&str, &Entry> =
                updated.iter().map(|e| (e.id.as_str(), e)).collect();
            let prefix = format!("{key}{KEY_SEP}");
            for row in &mut s.panes[p].expand.rows {
                if let VisibleRow::Item { key: rkey, entry, .. } = row
                    && let Some(child_id) = rkey.strip_prefix(&prefix)
                    && !child_id.contains(KEY_SEP)
                    && let Some(src) = by_id.get(child_id)
                {
                    entry.size = src.size;
                    entry.modified = src.modified;
                }
            }
        }
        s.panes[p]
            .expand
            .cache_put(Location::Local(node_dir), updated, recorded_ft);
    }
    if needs_rebuild {
        crate::scroll_anchor::capture_for_refresh(s, p, tx);
        rebuild_pane(s, p);
    }
    if changed {
        s.panes[p].version += 1;
    }
    Some(changed)
}

fn refresh_local_keys(
    s: &mut State,
    p: usize,
    to_reload: Vec<(String, PathBuf)>,
    tx: Option<&mut Tx>,
) -> bool {
    if to_reload.is_empty() {
        return false;
    }
    let show_hidden = s.settings.show_hidden;
    let sort = s.panes[p].sort;
    let mut updates = Vec::new();
    for (key, dir) in to_reload {
        let loc = Location::Local(dir.clone());
        let ft = model::folder_time(&dir);
        match model::read_local(&dir, show_hidden) {
            Ok(mut entries) => {
                let unchanged = match s.panes[p].expand.nodes.get(&key) {
                    Some(ChildState::Ready { entries: prev, .. }) if prev.len() == entries.len() => {
                        let mut prev_sorted = prev.clone();
                        model::sort_entries(&loc, sort, &mut prev_sorted);
                        model::sort_entries(&loc, sort, &mut entries);
                        prev_sorted == entries
                    }
                    _ => false,
                };
                if unchanged {
                    if let Some(ChildState::Ready { folder_time, .. }) = s.panes[p].expand.nodes.get_mut(&key) {
                        *folder_time = ft;
                    }
                    continue;
                }
                updates.push((key, loc, ft, Ok(entries)));
            }
            Err(e) => {
                let message = format!("{}: {e}", dir.display());
                if matches!(
                    s.panes[p].expand.nodes.get(&key),
                    Some(ChildState::Failed { message: prev, .. }) if prev == &message
                ) {
                    continue;
                }
                updates.push((key, loc, ft, Err(message)));
            }
        }
    }
    if updates.is_empty() {
        return false;
    }
    if let Some(tx) = tx {
        crate::scroll_anchor::capture_for_refresh(s, p, tx);
    }
    for (key, loc, ft, res) in updates {
        match res {
            Ok(entries) => {
                s.panes[p].expand.cache_put(loc.clone(), entries.clone(), ft);
                s.panes[p]
                    .expand
                    .nodes
                    .insert(key, ChildState::Ready { loc, entries, folder_time: ft });
            }
            Err(message) => {
                s.panes[p].expand.cache_invalidate(&loc);
                s.panes[p]
                    .expand
                    .nodes
                    .insert(key, ChildState::Failed { loc, message });
            }
        }
    }
    rebuild_pane(s, p);
    prune_expanded_selection(&mut s.panes[p]);
    crate::drop_stale_rename(s, p);
    s.panes[p].version += 1;
    true
}

/// Applies an incremental `Msg::Placed` update in place to matching expanded `Ready` nodes and
/// `expand.cache` entries without triggering redundant remote reloads; marks matching in-flight
/// `Loading` nodes with `redo = true`.
pub(crate) fn apply_placed(
    s: &mut State,
    p: usize,
    left: Option<(&Location, &str)>,
    arrived: Option<(&Location, &Entry)>,
) -> bool {
    if p >= s.panes.len() {
        return false;
    }
    let matches_loc = |candidate: &Location, target: &Location| {
        let drive = actions::drive_folder(target);
        candidate == target || (drive.is_some() && actions::drive_folder(candidate) == drive)
    };
    let mut changed = false;

    if let Some((from_loc, id)) = left {
        for (loc, entries, _) in &mut s.panes[p].expand.cache {
            if matches_loc(loc, from_loc) {
                entries.retain(|e| e.id != id);
            }
        }
        let mut redo_add = Vec::new();
        for (key, state) in &mut s.panes[p].expand.nodes {
            match state {
                ChildState::Ready { loc, entries, .. } if matches_loc(loc, from_loc) => {
                    let before = entries.len();
                    entries.retain(|e| e.id != id);
                    if entries.len() != before {
                        changed = true;
                    }
                }
                ChildState::Loading { loc, .. } if matches_loc(loc, from_loc) => {
                    redo_add.push(key.clone());
                }
                _ => {}
            }
        }
        s.panes[p].expand.redo_keys.extend(redo_add);
    }

    if let Some((to_loc, entry)) = arrived {
        let upsert = |entries: &mut Vec<Entry>| {
            if let Some(slot) = entries.iter_mut().find(|e| e.id == entry.id) {
                *slot = entry.clone();
            } else {
                entries.push(entry.clone());
            }
        };
        for (loc, entries, _) in &mut s.panes[p].expand.cache {
            if matches_loc(loc, to_loc) {
                upsert(entries);
            }
        }
        let mut redo_add = Vec::new();
        for (key, state) in &mut s.panes[p].expand.nodes {
            match state {
                ChildState::Ready { loc, entries, .. } if matches_loc(loc, to_loc) => {
                    upsert(entries);
                    changed = true;
                }
                ChildState::Loading { loc, .. } if matches_loc(loc, to_loc) => {
                    redo_add.push(key.clone());
                }
                _ => {}
            }
        }
        s.panes[p].expand.redo_keys.extend(redo_add);
    }

    if changed {
        rebuild_pane(s, p);
        prune_expanded_selection(&mut s.panes[p]);
        crate::drop_stale_rename(s, p);
        s.panes[p].version += 1;
    }
    changed
}

/// Clears per-pane expand cache and reloads every currently expanded folder in pane `p`
/// (used by F5 Refresh and Show hidden items toggle).
pub(crate) fn reload_all_expanded(s: &mut State, tx: &mut Tx, p: usize) {
    if p >= s.panes.len() {
        return;
    }
    s.panes[p].expand.clear_cache();
    if s.panes[p].expand.expanded.is_empty() {
        return;
    }
    let targets: Vec<(String, Location, Option<Vec<Entry>>)> = s.panes[p]
        .expand
        .expanded
        .iter()
        .filter_map(|key| match s.panes[p].expand.nodes.get(key) {
            Some(ChildState::Ready { loc, entries, .. }) => Some((key.clone(), loc.clone(), Some(entries.clone()))),
            Some(ChildState::Failed { loc, .. } | ChildState::Loading { loc, .. }) => {
                Some((key.clone(), loc.clone(), None))
            }
            None => None,
        })
        .collect();
    reload_targets(s, tx, p, targets);
}

/// Refreshes expanded Drive nodes (and invalidates `expand.cache`) for `email`.
/// When `changed_locs` is `None` (`resync`), evicts and reloads all Drive folders for `email`.
pub(crate) fn reload_drive_changes(
    s: &mut State,
    tx: &mut Tx,
    p: usize,
    email: &str,
    changed_locs: Option<&[Location]>,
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
    s.panes[p].expand.cache.retain(|(l, _, _)| !matches_drive(l));
    if s.panes[p].expand.expanded.is_empty() {
        return;
    }
    let mut targets = Vec::new();
    let mut redo_add = Vec::new();
    let keys: Vec<String> = s.panes[p].expand.expanded.iter().cloned().collect();
    for key in keys {
        match s.panes[p].expand.nodes.get(&key) {
            Some(ChildState::Ready { loc, entries, .. }) if matches_drive(loc) => {
                targets.push((key, loc.clone(), Some(entries.clone())));
            }
            Some(ChildState::Failed { loc, .. }) if matches_drive(loc) => {
                targets.push((key, loc.clone(), None));
            }
            Some(ChildState::Loading { loc, .. }) if matches_drive(loc) => {
                redo_add.push(key);
            }
            _ => {}
        }
    }
    s.panes[p].expand.redo_keys.extend(redo_add);
    reload_targets(s, tx, p, targets);
}

/// Cancels and removes all expanded nodes and cached entries whose `Location` matches `pred`
/// (along with their descendants), rebuilding rows and pruning selection.
pub(crate) fn purge_matching_locations(
    pane: &mut Pane,
    pred: impl Fn(&Location) -> bool,
    show_hidden: bool,
    enabled: bool,
) {
    pane.expand.cache.retain(|(l, _, _)| !pred(l));
    let doomed: Vec<String> = pane
        .expand
        .nodes
        .iter()
        .filter(|(_, st)| pred(st.loc()))
        .map(|(k, _)| k.clone())
        .collect();
    if doomed.is_empty() {
        return;
    }
    let is_doomed = |k: &str| doomed.iter().any(|d| k == d || is_descendant_key(k, d));
    pane.expand.expanded.retain(|k| !is_doomed(k));
    pane.expand.nodes.retain(|k, _| !is_doomed(k));
    pane.expand.cancel_flags.retain(|k, flag| {
        if is_doomed(k) {
            flag.store(true, Ordering::Relaxed);
            false
        } else {
            true
        }
    });
    pane.expand.redo_keys.retain(|k| !is_doomed(k));
    pane.expand.partial_pages.retain(|k, _| !is_doomed(k));
    pane.expand.pending_finish.retain(|k, _| !is_doomed(k));
    pane.expand.hidden_selection.retain(|k, _| !is_doomed(k));
    pane.selected.retain(|k| !is_doomed(k));
    if pane.cursor.as_deref().is_some_and(is_doomed) {
        pane.cursor = None;
    }
    if pane.anchor.as_deref().is_some_and(is_doomed) {
        pane.anchor = None;
    }
    let prune = !pane.loading;
    pane.expand
        .rebuild_with_prune(&pane.loc, &pane.entries, pane.sort, show_hidden, enabled, 0.0, prune);
    pane.version += 1;
}

/// Refreshes any expanded folder in pane `p` that matches `loc` in place without collapsing it
/// (for file operations, `Msg::Done`, and cloud watchers).
pub(crate) fn reload_matching_location(s: &mut State, tx: &mut Tx, p: usize, loc: &Location) {
    if p >= s.panes.len() {
        return;
    }
    s.panes[p].expand.cache_invalidate(loc);
    if s.panes[p].expand.expanded.is_empty() {
        return;
    }
    let drive_target = actions::drive_folder(loc);
    let matches_loc = |candidate: &Location| {
        candidate == loc || (drive_target.is_some() && actions::drive_folder(candidate) == drive_target)
    };
    let mut targets: Vec<(String, Location, Option<Vec<Entry>>)> = Vec::new();
    let mut redo_add = Vec::new();
    let keys: Vec<String> = s.panes[p].expand.expanded.iter().cloned().collect();
    for key in keys {
        match s.panes[p].expand.nodes.get(&key) {
            Some(ChildState::Ready { loc: node_loc, entries, .. }) if matches_loc(node_loc) => {
                targets.push((key, node_loc.clone(), Some(entries.clone())));
            }
            Some(ChildState::Failed { loc: node_loc, .. }) if matches_loc(node_loc) => {
                targets.push((key, node_loc.clone(), None));
            }
            Some(ChildState::Loading { loc: node_loc, .. }) if matches_loc(node_loc) => {
                redo_add.push(key);
            }
            _ => {}
        }
    }
    s.panes[p].expand.redo_keys.extend(redo_add);
    reload_targets(s, tx, p, targets);
}

fn reload_targets(s: &mut State, tx: &mut Tx, p: usize, targets: Vec<(String, Location, Option<Vec<Entry>>)>) {
    if targets.is_empty() {
        return;
    }
    let show_hidden = s.settings.show_hidden;
    let mut sync_changed = false;
    for (key, node_loc, prev_entries) in targets {
        match &node_loc {
            Location::Mock(segs) => {
                let entries = s.mock.list(segs);
                s.panes[p].expand.cache_put(node_loc.clone(), entries.clone(), None);
                s.panes[p]
                    .expand
                    .nodes
                    .insert(key, ChildState::Ready { loc: node_loc, entries, folder_time: None });
                sync_changed = true;
            }
            Location::Local(dir) if !network::is_remote(dir) => {
                let ft = if mounts::on_local_disk(dir) { model::folder_time(dir) } else { None };
                match model::read_local(dir, show_hidden) {
                    Ok(entries) => {
                        s.panes[p].expand.cache_put(node_loc.clone(), entries.clone(), ft);
                        s.panes[p]
                            .expand
                            .nodes
                            .insert(key, ChildState::Ready { loc: node_loc, entries, folder_time: ft });
                    }
                    Err(e) => {
                        let msg = format!("{}: {e}", dir.display());
                        s.panes[p].expand.nodes.insert(
                            key,
                            ChildState::Failed { loc: node_loc, message: msg },
                        );
                    }
                }
                sync_changed = true;
            }
            _ => {
                start_async_load(s, tx, p, &key, node_loc, prev_entries);
            }
        }
    }
    if sync_changed {
        rebuild_pane(s, p);
        prune_expanded_selection(&mut s.panes[p]);
        s.panes[p].version += 1;
    }
}

fn prune_expanded_selection(pane: &mut Pane) {
    let live: HashSet<&str> = pane
        .expand
        .rows
        .iter()
        .filter_map(|r| match r {
            VisibleRow::Item { key, .. } => Some(key.as_str()),
            VisibleRow::Note { .. } => None,
        })
        .collect();
    pane.selected.retain(|k| live.contains(k.as_str()));
    if pane.anchor.as_deref().is_some_and(|a| !live.contains(a)) {
        pane.anchor = None;
    }
    if pane.cursor.as_deref().is_some_and(|c| !live.contains(c)) {
        pane.cursor = None;
    }
}

/// Groups currently selected items in `pane` by their parent [`Location`], omitting any
/// descendant whose ancestor folder is already selected (preventing duplicate/flattened ops).
/// Fast-paths flat views (no expanded folders) into a single `(pane.loc, entries)` group.
pub(crate) fn selected_groups(pane: &Pane) -> Vec<(Location, Vec<Entry>)> {
    if pane.selected.is_empty() {
        return Vec::new();
    }
    if pane.expand.expanded.is_empty() || pane.expand.rows.is_empty() {
        let items: Vec<Entry> = pane
            .entries
            .iter()
            .filter(|e| pane.selected.contains(&e.id))
            .cloned()
            .collect();
        return if items.is_empty() { Vec::new() } else { vec![(pane.loc.clone(), items)] };
    }
    let mut groups: Vec<(Location, Vec<Entry>)> = Vec::new();
    for row in &pane.expand.rows {
        let VisibleRow::Item { key, parent_loc, entry, ancestor_keys, .. } = row else { continue };
        if !pane.selected.contains(key) {
            continue;
        }
        if ancestor_keys.iter().any(|anc| pane.selected.contains(anc)) {
            continue;
        }
        if let Some((_, list)) = groups.iter_mut().find(|(loc, _)| loc == parent_loc) {
            list.push(entry.clone());
        } else {
            groups.push((parent_loc.clone(), vec![entry.clone()]));
        }
    }
    groups
}

/// Minimum Name column width (pt) so the deepest visible nesting level always leaves
/// at least 12 characters (~96 pt) of readable filename text.
pub(crate) fn name_col_min_width(zoom_icon_px: f32, max_depth: u16) -> f32 {
    const LEADING_PX: f32 = 6.0;
    const TRAILING_PX: f32 = 6.0;
    const CHEVRON_AND_GAP: f32 = crate::ui::expand::CHEVRON_BOX + 4.0;
    const ICON_GAP: f32 = 6.0;
    const MIN_TEXT_W: f32 = 96.0;

    let indent = f32::from(max_depth) * crate::ui::expand::INDENT_STEP;
    let needed = LEADING_PX + indent + CHEVRON_AND_GAP + zoom_icon_px + ICON_GAP + MIN_TEXT_W + TRAILING_PX;
    needed.clamp(layout::COL_MIN[0], layout::COL_MAX)
}

/// Exports the active expanded branch from Details view into a Miller column chain
/// `[(location, selected_entry_id, entries), ...]` without re-fetching any loaded folders.
pub(crate) fn export_chain_for_miller(pane: &Pane) -> Vec<(Location, Option<String>, Vec<Entry>)> {
    let branch = active_expanded_chain(pane);
    if branch.is_empty() {
        let root_sel = pane
            .cursor
            .as_deref()
            .filter(|c| !is_nested_key(c))
            .map(str::to_string);
        return vec![(pane.loc.clone(), root_sel, pane.entries.clone())];
    }

    let mut chain = Vec::with_capacity(branch.len() + 1);
    let first_id = entry_id_of(&branch[0]).to_string();
    chain.push((pane.loc.clone(), Some(first_id), pane.entries.clone()));

    for (i, folder_key) in branch.iter().enumerate() {
        let Some(ChildState::Ready { loc, entries, .. }) = pane.expand.nodes.get(folder_key) else {
            break;
        };
        let next_sel = if let Some(next_key) = branch.get(i + 1) {
            Some(entry_id_of(next_key).to_string())
        } else {
            pane.cursor
                .as_deref()
                .filter(|c| parent_key_of(c) == Some(folder_key.as_str()))
                .map(|c| entry_id_of(c).to_string())
        };
        chain.push((loc.clone(), next_sel, entries.clone()));
    }
    chain
}

fn active_expanded_chain(pane: &Pane) -> Vec<String> {
    // 1. Prefer the expanded chain containing `pane.cursor`.
    if let Some(cursor) = pane.cursor.as_deref()
        && let Some(row) = pane.expand.row_by_key(cursor)
    {
        let mut keys: Vec<String> = row
            .ancestor_keys()
            .iter()
            .filter(|k| matches!(pane.expand.nodes.get(*k), Some(ChildState::Ready { .. })))
            .cloned()
            .collect();
        if pane.expand.expanded.contains(cursor)
            && matches!(pane.expand.nodes.get(cursor), Some(ChildState::Ready { .. }))
        {
            keys.push(cursor.to_string());
        }
        if !keys.is_empty() {
            return keys;
        }
    }

    // 2. Otherwise follow the first ready expanded branch from root downward.
    let mut keys = Vec::new();
    let mut expected_depth = 0u16;
    for row in &pane.expand.rows {
        let VisibleRow::Item { key, depth, expanded, ancestor_keys, .. } = row else {
            continue;
        };
        if !expanded || !matches!(pane.expand.nodes.get(key), Some(ChildState::Ready { .. })) {
            continue;
        }
        if *depth == expected_depth && ancestor_keys.as_slice() == keys.as_slice() {
            keys.push(key.clone());
            expected_depth += 1;
        } else if !keys.is_empty() && *depth < expected_depth {
            break;
        }
    }
    keys
}

/// Imports a Miller column chain `[(location, selected_entry_id, entries), ...]` into Details
/// inline expansion state, expanding every opened column and mapping the active selection/cursor.
#[cfg(test)]
pub(crate) fn import_from_miller(
    pane: &mut Pane,
    chain: &[(Location, Option<String>, Vec<Entry>)],
    show_hidden: bool,
    now: f64,
) {
    if chain.is_empty() {
        return;
    }
    let mut current_key: Option<String> = None;
    for i in 0..chain.len().saturating_sub(1) {
        let Some(child_id) = chain[i].1.as_deref() else {
            break;
        };
        let folder_key = match &current_key {
            None => child_id.to_string(),
            Some(pk) => child_key(pk, child_id),
        };
        let (child_loc, _, child_entries) = &chain[i + 1];
        let ft = match child_loc {
            Location::Local(dir) if mounts::on_local_disk(dir) => model::folder_time(dir),
            _ => None,
        };
        pane.expand.cache_put(child_loc.clone(), child_entries.clone(), ft);
        pane.expand.expanded.insert(folder_key.clone());
        pane.expand.nodes.insert(
            folder_key.clone(),
            ChildState::Ready {
                loc: child_loc.clone(),
                entries: child_entries.clone(),
                folder_time: ft,
            },
        );
        current_key = Some(folder_key);
    }

    let target_key = match chain.last().and_then(|(_, sel, _)| sel.as_deref()) {
        Some(leaf_id) => Some(match &current_key {
            None => leaf_id.to_string(),
            Some(pk) => child_key(pk, leaf_id),
        }),
        None => current_key,
    };

    pane.expand
        .rebuild(&pane.loc, &pane.entries, pane.sort, show_hidden, true, now);
    if let Some(tk) = target_key {
        pane.selected = [tk.clone()].into();
        pane.anchor = Some(tk.clone());
        pane.cursor = Some(tk);
    }
    pane.version += 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: true,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn file(name: &str, size: u64) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: false,
            size: Some(size),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn make_mock_state() -> State {
        let mut s = State::placeholder();
        s.settings.expandable_folders = true;
        s.mock = model::MockDrive::empty();
        // Build a 3-level mock tree with duplicate sibling filenames.
        s.mock.add(&[], dir("a"));
        s.mock.add(&[], dir("b"));
        s.mock.add(&[], file("root.txt", 10));
        s.mock.add(&["a".into()], dir("sub"));
        s.mock.add(&["a".into()], file("README.md", 100));
        s.mock.add(&["a".into()], file("alpha.txt", 20));
        s.mock.add(&["a".into(), "sub".into()], file("deep.rs", 50));
        s.mock.add(&["b".into()], file("README.md", 200));
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].load_now(&s.mock, false);
        rebuild_pane(&mut s, 0);
        s
    }

    #[test]
    fn row_keys_do_not_collide_for_identical_sibling_names() {
        let s = make_mock_state();
        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.update(|s, tx| {
            expand_node(s, tx, 0, "a");
            expand_node(s, tx, 0, "b");
        });
        rt.update(|s, _| {
            let key_a = child_key("a", "README.md");
            let key_b = child_key("b", "README.md");
            assert_ne!(key_a, key_b);
            assert!(is_nested_key(&key_a));
            assert!(!is_nested_key("a"));
            assert_eq!(parent_key_of(&key_a), Some("a"));
            assert_eq!(parent_key_of("a"), None);
            assert_eq!(entry_id_of(&key_a), "README.md");
            assert_eq!(entry_id_of("a"), "a");

            let row_a = s.panes[0].expand.row_by_key(&key_a).expect("a/README.md row");
            let row_b = s.panes[0].expand.row_by_key(&key_b).expect("b/README.md row");
            assert_eq!(row_a.entry().unwrap().size, Some(100));
            assert_eq!(row_b.entry().unwrap().size, Some(200));
            assert_eq!(row_a.parent_loc(), &Location::Mock(vec!["a".into()]));
            assert_eq!(row_b.parent_loc(), &Location::Mock(vec!["b".into()]));
        });
    }

    #[test]
    fn multi_depth_flatten_sorting_and_ancestor_keys() {
        let mut s = make_mock_state();
        // Sort by size descending: folders stay first, files order by descending size.
        s.panes[0].sort = (SortCol::Size, false);
        s.panes[0].sort_entries();
        rebuild_pane(&mut s, 0);

        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.update(|s, tx| {
            expand_node(s, tx, 0, "a");
            let sub_key = child_key("a", "sub");
            expand_node(s, tx, 0, &sub_key);
        });
        rt.update(|s, _| {
            let sub_key = child_key("a", "sub");
            let deep_key = child_key(&sub_key, "deep.rs");
            let readme_key = child_key("a", "README.md");
            let alpha_key = child_key("a", "alpha.txt");

            let keys: Vec<(&str, u16)> = s.panes[0]
                .expand
                .rows
                .iter()
                .map(|r| (r.key(), r.depth()))
                .collect();
            // Inside `a`: folder `sub` first, then `README.md` (100B) before `alpha.txt` (20B).
            let i_sub = keys.iter().position(|(k, _)| *k == sub_key).unwrap();
            let i_deep = keys.iter().position(|(k, _)| *k == deep_key).unwrap();
            let i_readme = keys.iter().position(|(k, _)| *k == readme_key).unwrap();
            let i_alpha = keys.iter().position(|(k, _)| *k == alpha_key).unwrap();
            assert_eq!(i_deep, i_sub + 1);
            assert!(i_sub < i_readme && i_readme < i_alpha);

            let deep_row = s.panes[0].expand.row_by_key(&deep_key).unwrap();
            assert_eq!(deep_row.depth(), 2);
            assert_eq!(deep_row.ancestor_keys(), &[String::from("a"), sub_key.clone()]);
            assert_eq!(s.panes[0].expand.max_depth_visible, 2);
        });
    }

    #[test]
    fn max_depth_cap_and_local_symlink_loop_guard() {
        // 1. MAX_DEPTH cap: a chain of MAX_DEPTH+1 folders cannot expand past MAX_DEPTH.
        let mut s = State::placeholder();
        s.settings.expandable_folders = true;
        s.mock = model::MockDrive::empty();
        let mut segs: Vec<String> = Vec::new();
        for level in 0..=(MAX_DEPTH + 2) {
            let name = format!("d{level}");
            s.mock.add(&segs, dir(&name));
            segs.push(name);
        }
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].load_now(&s.mock, false);
        rebuild_pane(&mut s, 0);

        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.update(|s, tx| {
            let mut key = String::from("d0");
            for level in 0..=(MAX_DEPTH + 1) {
                expand_node(s, tx, 0, &key);
                key = child_key(&key, &format!("d{}", level + 1));
            }
            assert_eq!(s.panes[0].expand.max_depth_visible, MAX_DEPTH);
            let deepest_row = s.panes[0]
                .expand
                .rows
                .iter()
                .find(|r| r.depth() == MAX_DEPTH)
                .expect("row at MAX_DEPTH");
            match deepest_row {
                VisibleRow::Item { expandable, expanded, .. } => {
                    assert!(!expandable, "row at MAX_DEPTH must not be expandable");
                    assert!(!expanded);
                }
                _ => panic!("expected item row"),
            }
        });

        // 2. Local ancestor cycle guard: a path canonicalizing to itself or an ancestor is rejected.
        let tmp = std::env::temp_dir().join(format!("oe-expand-cycle-{}", std::process::id()));
        let child = tmp.join("child");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&child).unwrap();
        assert!(is_local_cycle(std::slice::from_ref(&tmp), &tmp), "same folder must be flagged as cycle");
        assert!(is_local_cycle(std::slice::from_ref(&child), &tmp), "upward target must be flagged as cycle");
        assert!(!is_local_cycle(std::slice::from_ref(&tmp), &child), "normal child folder is not a cycle");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collapse_saves_and_reexpand_restores_hidden_selection_until_cleared() {
        let s = make_mock_state();
        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        let readme_key = child_key("a", "README.md");

        rt.update(|s, tx| {
            expand_node(s, tx, 0, "a");
            s.panes[0].selected = [readme_key.clone(), "root.txt".into()].into();
            s.panes[0].cursor = Some(readme_key.clone());

            collapse_node(s, 0, "a");
            // Nested selection is hidden and cursor moves to collapsed parent `a`.
            assert!(!s.panes[0].selected.contains(&readme_key));
            assert!(s.panes[0].selected.contains("root.txt"));
            assert_eq!(s.panes[0].cursor.as_deref(), Some("a"));
            assert!(s.panes[0].expand.hidden_selection.get("a").is_some_and(|h| h.contains(&readme_key)));

            // Re-expanding immediately restores `a/README.md`.
            expand_node(s, tx, 0, "a");
            assert!(s.panes[0].selected.contains(&readme_key));
            assert!(s.panes[0].selected.contains("root.txt"));

            // Collapsing again, then changing selection elsewhere clears hidden_selection.
            collapse_node(s, 0, "a");
            s.panes[0].expand.clear_hidden_selection();
            expand_node(s, tx, 0, "a");
            assert!(!s.panes[0].selected.contains(&readme_key));
        });
    }

    #[test]
    fn selected_groups_handles_single_nested_and_multi_parent_selection() {
        let s = make_mock_state();
        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        let a_readme = child_key("a", "README.md");
        let a_alpha = child_key("a", "alpha.txt");
        let b_readme = child_key("b", "README.md");

        rt.update(|s, tx| {
            expand_node(s, tx, 0, "a");
            expand_node(s, tx, 0, "b");

            // Single-parent nested selection (both inside `a`).
            s.panes[0].selected = [a_readme.clone(), a_alpha.clone()].into();
            let groups = selected_groups(&s.panes[0]);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].0, Location::Mock(vec!["a".into()]));
            assert_eq!(groups[0].1.len(), 2);

            // Multi-parent selection (root + `a` + `b`).
            s.panes[0].selected = ["root.txt".into(), a_readme.clone(), b_readme.clone()].into();
            let groups = selected_groups(&s.panes[0]);
            assert_eq!(groups.len(), 3);
            assert_eq!(groups[0].0, Location::Mock(vec!["a".into()]));
            assert_eq!(groups[1].0, Location::Mock(vec!["b".into()]));
            assert_eq!(groups[2].0, Location::Mock(Vec::new()));
        });
    }

    #[test]
    fn spinner_delay_timer_and_name_col_min_width() {
        let mut s = make_mock_state();
        s.now = 10.0;
        let loc = Location::Mock(vec!["a".into()]);
        s.panes[0].expand.expanded.insert("a".into());
        s.panes[0].expand.nodes.insert(
            "a".into(),
            ChildState::Loading {
                loc: loc.clone(),
                request: 7,
                started_at: 10.0,
                spinner_shown_at: None,
            },
        );
        rebuild_pane(&mut s, 0);

        // Before 260ms: loading but spinner not shown yet.
        let mut tx = Tx::default();
        assert!(!tick_timers(&mut s, &mut tx, 10.20));
        match s.panes[0].expand.row_by_key("a").unwrap() {
            VisibleRow::Item { loading, show_spinner, .. } => {
                assert!(*loading);
                assert!(!*show_spinner);
            }
            _ => panic!("expected item"),
        }

        // At 260ms: timer flips spinner visible.
        assert!(tick_timers(&mut s, &mut tx, 10.26));
        match s.panes[0].expand.row_by_key("a").unwrap() {
            VisibleRow::Item { loading, show_spinner, .. } => {
                assert!(*loading);
                assert!(*show_spinner);
            }
            _ => panic!("expected item"),
        }

        // Listing finishing at 10.30 (< 10.26 + 0.30) is held until min spinner duration elapses.
        s.now = 10.30;
        let moves = s.panes[0].moves;
        on_listed(&mut s, &mut tx, 0, moves, "a".into(), 7, Part::WHOLE, Ok(vec![file("ok.txt", 1)]));
        assert!(matches!(s.panes[0].expand.nodes.get("a"), Some(ChildState::Loading { .. })));
        assert!(!tick_timers(&mut s, &mut tx, 10.50));
        assert!(tick_timers(&mut s, &mut tx, 10.56));
        assert!(matches!(s.panes[0].expand.nodes.get("a"), Some(ChildState::Ready { .. })));

        // Auto-widen floor increases by INDENT_STEP per depth and stays within COL_MIN..=COL_MAX.
        let w0 = name_col_min_width(16.0, 0);
        let w4 = name_col_min_width(16.0, 4);
        assert!(w0 >= layout::COL_MIN[0]);
        assert!((w4 - w0 - 4.0 * crate::ui::expand::INDENT_STEP).abs() < 0.01);
        assert!(name_col_min_width(40.0, MAX_DEPTH) <= layout::COL_MAX);
    }

    #[test]
    fn export_and_import_miller_chain_roundtrip() {
        let s = make_mock_state();
        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        let sub_key = child_key("a", "sub");
        let deep_key = child_key(&sub_key, "deep.rs");

        rt.update(|s, tx| {
            expand_node(s, tx, 0, "a");
            expand_node(s, tx, 0, &sub_key);
            s.panes[0].cursor = Some(deep_key.clone());

            let chain = export_chain_for_miller(&s.panes[0]);
            assert_eq!(chain.len(), 3);
            assert_eq!(chain[0].0, Location::Mock(Vec::new()));
            assert_eq!(chain[0].1.as_deref(), Some("a"));
            assert_eq!(chain[1].0, Location::Mock(vec!["a".into()]));
            assert_eq!(chain[1].1.as_deref(), Some("sub"));
            assert_eq!(chain[2].0, Location::Mock(vec!["a".into(), "sub".into()]));
            assert_eq!(chain[2].1.as_deref(), Some("deep.rs"));

            // Import into a clean Details pane with the same root.
            let mut imported = Pane::new(Location::Mock(Vec::new()));
            imported.load_now(&s.mock, false);
            import_from_miller(&mut imported, &chain, false, 1.0);

            assert!(imported.expand.expanded.contains("a"));
            assert!(imported.expand.expanded.contains(&sub_key));
            assert_eq!(imported.cursor.as_deref(), Some(deep_key.as_str()));
            assert!(imported.selected.contains(&deep_key));
            let row = imported.expand.row_by_key(&deep_key).expect("deep.rs materialized");
            assert_eq!(row.depth(), 2);
        });
    }

    #[test]
    fn toggle_cancels_in_flight_load_and_drops_stale_response() {
        let mut s = make_mock_state();
        s.now = 5.0;
        let moves = s.panes[0].moves;
        s.panes[0].expand.expanded.insert("a".into());
        let cancel = Arc::new(AtomicBool::new(false));
        s.panes[0].expand.cancel_flags.insert("a".into(), cancel.clone());
        s.panes[0].expand.nodes.insert(
            "a".into(),
            ChildState::Loading {
                loc: Location::Mock(vec!["a".into()]),
                request: 42,
                started_at: 5.0,
                spinner_shown_at: Some(5.26),
            },
        );
        rebuild_pane(&mut s, 0);

        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.update(|s, tx| {
            // Clicking toggle while loading cancels instead of leaving stuck loading state.
            toggle(s, tx, 0, "a");
            assert!(cancel.load(Ordering::Relaxed), "cancel flag flipped for background thread");
            assert!(!s.panes[0].expand.expanded.contains("a"));
            assert!(!s.panes[0].expand.nodes.contains_key("a"));

            // A late background response for request 42 is ignored.
            on_listed(s, tx, 0, moves, "a".into(), 42, Part::WHOLE, Ok(vec![file("late.txt", 1)]));
            assert!(!s.panes[0].expand.expanded.contains("a"));
            assert!(!s.panes[0].expand.nodes.contains_key("a"));
        });
    }

    #[test]
    fn selected_groups_omits_descendants_when_ancestor_folder_is_selected() {
        let s = make_mock_state();
        let mut rt = rune::Runtime::new(s, |_, _| rune::el(), (800.0, 600.0), rune::Env::new(false, 1.0));
        let sub_key = child_key("a", "sub");
        let deep_key = child_key(&sub_key, "deep.rs");
        let a_readme = child_key("a", "README.md");

        rt.update(|s, tx| {
            expand_node(s, tx, 0, "a");
            expand_node(s, tx, 0, &sub_key);

            // Selecting parent `a` together with its children and grandchildren emits ONLY `a` (plus sibling `root.txt`).
            s.panes[0].selected = ["a".into(), a_readme, sub_key, deep_key, "root.txt".into()].into();
            let groups = selected_groups(&s.panes[0]);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].0, Location::Mock(Vec::new()));
            let names: Vec<&str> = groups[0].1.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["a", "root.txt"]);
        });
    }

    #[test]
    fn rebuild_prunes_deleted_orphan_expanded_keys_and_on_listed_routes_to_stashed_tabs() {
        let mut s = make_mock_state();
        s.panes[0].expand.expanded.insert("ghost".into());
        s.panes[0].expand.nodes.insert(
            "ghost".into(),
            ChildState::Failed { loc: Location::Mock(vec!["ghost".into()]), message: "gone".into() },
        );
        rebuild_pane(&mut s, 0);
        assert!(!s.panes[0].expand.expanded.contains("ghost"), "deleted folder pruned from expanded");
        assert!(!s.panes[0].expand.nodes.contains_key("ghost"), "deleted folder pruned from nodes");

        // Route Msg::ExpandListed to a stashed tab by unique request id.
        let mut stashed = Pane::new(Location::Mock(Vec::new()));
        stashed.load_now(&s.mock, false);
        stashed.expand.expanded.insert("a".into());
        stashed.expand.nodes.insert(
            "a".into(),
            ChildState::Loading {
                loc: Location::Mock(vec!["a".into()]),
                request: 777,
                started_at: 1.0,
                spinner_shown_at: None,
            },
        );
        s.tabs[0].items.push(crate::tabs::TabSlot {
            id: 99,
            pane: Some(stashed),
            search: String::new(),
            searched: String::new(),
            search_scope: crate::model::DriveSearchScope::Here,
            name: None,
        });
        let mut tx = Tx::default();
        on_listed(&mut s, &mut tx, 0, 0, "a".into(), 777, Part::WHOLE, Ok(vec![file("arrived.txt", 5)]));
        let tab_pane = s.tabs[0].items.last().unwrap().pane.as_ref().unwrap();
        assert!(matches!(tab_pane.expand.nodes.get("a"), Some(ChildState::Ready { entries, .. }) if entries.len() == 1));
    }

    #[test]
    fn drop_stale_rename_does_not_fallback_nested_key_to_root_entry() {
        let mut s = make_mock_state();
        // Put a same-id entry ("README.md") in root so fallback to `pane.entry("README.md")` would be a bug.
        s.panes[0].entries.push(file("README.md", 1));
        let mut tx = Tx::default();
        expand_node(&mut s, &mut tx, 0, "a");
        let nested_key = child_key("a", "README.md");
        s.renaming = Some((0, file("README.md", 1)));
        s.renaming_key = Some(nested_key);
        s.renaming_loc = Some(Location::Mock(vec!["a".into()]));

        // Collapse `a` (or lose expanded state): nested rename must be cancelled even though root has "README.md".
        s.panes[0].expand.clear();
        crate::drop_stale_rename(&mut s, 0);
        assert!(s.renaming.is_none(), "stale nested rename must not fall back to root entry with same id");
    }

    #[test]
    fn update_local_modified_files_updates_expanded_row_and_bumps_version() {
        let base = std::env::temp_dir().join(format!("oe-expand-mod-{}", std::process::id()));
        let sub = base.join("sub");
        let note = sub.join("note.txt");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&note, b"hi").unwrap();

        let mut s = State::placeholder();
        s.panes[0].loc = Location::Local(base.clone());
        let sub_entry = crate::model::read_local(&base, false).unwrap().into_iter().next().unwrap();
        s.panes[0].entries = vec![sub_entry];
        let sub_entries = crate::model::read_local(&sub, false).unwrap();
        let initial_ft = model::folder_time(&sub);
        s.panes[0].expand.expanded.insert("sub".into());
        s.panes[0].expand.nodes.insert(
            "sub".into(),
            ChildState::Ready {
                loc: Location::Local(sub.clone()),
                entries: sub_entries,
                folder_time: initial_ft,
            },
        );
        rebuild_pane(&mut s, 0);
        let child_rkey = child_key("sub", "note.txt");
        assert!(
            s.panes[0].expand.rows.iter().any(|r| matches!(r, VisibleRow::Item { key, entry, .. } if key == &child_rkey && entry.size == Some(2))),
            "expected expanded note.txt row with initial size 2"
        );

        std::fs::write(&note, b"hello world").unwrap();
        // Match recorded folder_time to simulate in-place file write that didn't update dir mtime.
        if let Some(ChildState::Ready { folder_time, .. }) = s.panes[0].expand.nodes.get_mut("sub") {
            *folder_time = model::folder_time(&sub);
        }
        let ver_before = s.panes[0].version;
        let files = std::collections::HashSet::from([note.clone()]);
        let mut tx = Tx::default();
        let res = update_local_modified_files(&mut s, 0, &sub, &files, &mut tx);
        assert_eq!(res, Some(true), "expected expanded child note.txt to update in place");
        assert_eq!(s.panes[0].version, ver_before + 1, "expected pane version bump for virtual rows");
        let updated_size = s.panes[0].expand.rows.iter().find_map(|r| match r {
            VisibleRow::Item { key, entry, .. } if key == &child_rkey => entry.size,
            _ => None,
        });
        assert_eq!(updated_size, Some(11), "expected expanded row size updated to 11");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn update_local_modified_files_bumps_version_when_reordered() {
        let base = std::env::temp_dir().join(format!("oe-expand-mod-reorder-{}", std::process::id()));
        let sub = base.join("sub");
        let a = sub.join("a.txt");
        let b = sub.join("b.txt");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&a, [b'a'; 10]).unwrap();
        std::fs::write(&b, [b'b'; 20]).unwrap();

        let mut s = State::placeholder();
        s.panes[0].loc = Location::Local(base.clone());
        s.panes[0].sort = (model::SortCol::Size, true);
        let sub_entry = crate::model::read_local(&base, false).unwrap().into_iter().next().unwrap();
        s.panes[0].entries = vec![sub_entry];
        let mut sub_entries = crate::model::read_local(&sub, false).unwrap();
        model::sort_entries(&Location::Local(sub.clone()), s.panes[0].sort, &mut sub_entries);
        let initial_ft = model::folder_time(&sub);
        s.panes[0].expand.expanded.insert("sub".into());
        s.panes[0].expand.nodes.insert(
            "sub".into(),
            ChildState::Ready {
                loc: Location::Local(sub.clone()),
                entries: sub_entries,
                folder_time: initial_ft,
            },
        );
        rebuild_pane(&mut s, 0);
        let key_a = child_key("sub", "a.txt");
        let key_b = child_key("sub", "b.txt");
        let row_order = |rows: &[VisibleRow]| -> Vec<String> {
            rows.iter()
                .filter_map(|r| match r {
                    VisibleRow::Item { key, .. } if key == &key_a || key == &key_b => Some(key.clone()),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(row_order(&s.panes[0].expand.rows), vec![key_a.clone(), key_b.clone()]);

        std::fs::write(&a, [b'a'; 30]).unwrap();
        // Match recorded folder_time to simulate in-place write that didn't update dir mtime.
        if let Some(ChildState::Ready { folder_time, .. }) = s.panes[0].expand.nodes.get_mut("sub") {
            *folder_time = model::folder_time(&sub);
        }
        let ver_before = s.panes[0].version;
        let files = std::collections::HashSet::from([a]);
        let mut tx = Tx::default();
        let res = update_local_modified_files(&mut s, 0, &sub, &files, &mut tx);
        assert_eq!(res, Some(true), "expected reordered expanded child to update in place");
        assert_eq!(s.panes[0].version, ver_before + 1, "expected pane version bump after reorder rebuild");
        assert_eq!(row_order(&s.panes[0].expand.rows), vec![key_b, key_a.clone()]);
        let updated_size = s.panes[0].expand.rows.iter().find_map(|r| match r {
            VisibleRow::Item { key, entry, .. } if key == &key_a => entry.size,
            _ => None,
        });
        assert_eq!(updated_size, Some(30), "expected reordered row size updated to 30");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn update_local_modified_files_reorders_unsorted_ready_entries() {
        let base = std::env::temp_dir().join(format!("oe-expand-mod-unsorted-{}", std::process::id()));
        let sub = base.join("sub");
        let a = sub.join("a.txt");
        let b = sub.join("b.txt");
        let c = sub.join("c.txt");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&a, [b'a'; 10]).unwrap();
        std::fs::write(&b, [b'b'; 20]).unwrap();
        std::fs::write(&c, [b'c'; 30]).unwrap();

        let mut s = State::placeholder();
        s.panes[0].loc = Location::Local(base.clone());
        s.panes[0].sort = (model::SortCol::Size, true);
        let sub_entry = crate::model::read_local(&base, false).unwrap().into_iter().next().unwrap();
        s.panes[0].entries = vec![sub_entry];
        let mut sub_entries = crate::model::read_local(&sub, false).unwrap();
        // Keep raw Ready.entries intentionally unsorted by Size ascending: [b (20), a (10), c (30)].
        sub_entries.sort_by_key(|e| match e.name.as_str() {
            "b.txt" => 0,
            "a.txt" => 1,
            _ => 2,
        });
        assert_eq!(
            sub_entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["b.txt", "a.txt", "c.txt"]
        );
        let initial_ft = model::folder_time(&sub);
        s.panes[0].expand.expanded.insert("sub".into());
        s.panes[0].expand.nodes.insert(
            "sub".into(),
            ChildState::Ready {
                loc: Location::Local(sub.clone()),
                entries: sub_entries,
                folder_time: initial_ft,
            },
        );
        rebuild_pane(&mut s, 0);
        let key_a = child_key("sub", "a.txt");
        let key_b = child_key("sub", "b.txt");
        let key_c = child_key("sub", "c.txt");
        let row_order = |rows: &[VisibleRow]| -> Vec<String> {
            rows.iter()
                .filter_map(|r| match r {
                    VisibleRow::Item { key, .. } if key == &key_a || key == &key_b || key == &key_c => {
                        Some(key.clone())
                    }
                    _ => None,
                })
                .collect()
        };
        assert_eq!(
            row_order(&s.panes[0].expand.rows),
            vec![key_a.clone(), key_b.clone(), key_c.clone()]
        );

        // Grow a.txt from 10 to 25: raw [b (20), a (25), c (30)] still looks locally sorted to
        // immediate-neighbor checks, so unsorted Ready.entries would skip rebuild_pane.
        std::fs::write(&a, [b'a'; 25]).unwrap();
        if let Some(ChildState::Ready { folder_time, .. }) = s.panes[0].expand.nodes.get_mut("sub") {
            *folder_time = model::folder_time(&sub);
        }
        let ver_before = s.panes[0].version;
        let files = std::collections::HashSet::from([a]);
        let mut tx = Tx::default();
        let res = update_local_modified_files(&mut s, 0, &sub, &files, &mut tx);
        assert_eq!(res, Some(true), "expected reordered expanded child to update in place");
        assert_eq!(s.panes[0].version, ver_before + 1, "expected pane version bump after reorder rebuild");
        assert_eq!(
            row_order(&s.panes[0].expand.rows),
            vec![key_b, key_a.clone(), key_c]
        );
        let updated_size = s.panes[0].expand.rows.iter().find_map(|r| match r {
            VisibleRow::Item { key, entry, .. } if key == &key_a => entry.size,
            _ => None,
        });
        assert_eq!(updated_size, Some(25), "expected reordered row size updated to 25");
        let _ = std::fs::remove_dir_all(&base);
    }
}
