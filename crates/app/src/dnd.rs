//! Drag and drop planning, hit-testing, hover feedback, and drop execution.

use std::path::PathBuf;
#[cfg(windows)]
use std::sync::Arc;
use std::time::SystemTime;

use openexplorer_i18n::{t, tr};
use rune::{DragItem, Mods, Tx};

use crate::layout::MAX_PANES;
#[cfg(windows)]
use crate::layout::PICKER_PANE;
use crate::model::{Entry, Location, Pane, Space};
use crate::{
    State, actions, autoscroll, encrypted, folder_in, lasso, load, model, network,
    ops, servers, transfers, tree,
};
#[cfg(windows)]
use crate::{Msg, dragout, dragwheel, relay};


/// Hover duration (seconds) before a dragged payload spring-loads a collapsed folder or Miller
/// column folder (matches `runtime.rs`'s 0.6s threshold).
pub(crate) const SPRING_LOAD_DELAY_SECS: f64 = 0.60;

/// Formats a Miller column folder drop / spring-load key (`"m:{col_idx}:{id}"`).
pub(crate) fn format_miller_spring_key(col_idx: usize, id: &str) -> String {
    format!("m:{col_idx}:{id}")
}

/// Parses a Miller column folder drop / spring-load key produced by [`format_miller_spring_key`].
pub(crate) fn parse_miller_spring_key(key: &str) -> Option<(usize, &str)> {
    let rest = key.strip_prefix("m:")?;
    let (ci, id) = rest.split_once(':')?;
    Some((ci.parse().ok()?, id))
}

/// Whether `path` is `ancestor` itself or inside it, comparing whole path components and respecting
/// [`ops::IGNORES_CASE`] on Windows and macOS.
pub(crate) fn path_within(path: &std::path::Path, ancestor: &std::path::Path) -> bool {
    let comp_eq = |a: &std::ffi::OsStr, b: &std::ffi::OsStr| -> bool {
        if ops::IGNORES_CASE {
            a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
        } else {
            a == b
        }
    };
    let mut anc = ancestor.components();
    let Some(first) = anc.next() else { return false };
    let mut sub = path.components();
    let Some(sub_first) = sub.next() else { return false };
    if !comp_eq(first.as_os_str(), sub_first.as_os_str()) {
        return false;
    }
    for a in anc {
        let Some(b) = sub.next() else { return false };
        if !comp_eq(a.as_os_str(), b.as_os_str()) {
            return false;
        }
    }
    true
}

/// Whether pane `p` is displaying an expanded inline Details tree.
fn is_expanded_details(s: &State, p: usize) -> bool {
    let pane = &s.panes[p];
    pane.shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty()
}

/// The ids (or expanded Details row keys) a drag that started on `id` carries: the selection if
/// `id` is in it, else `id`. In expanded Details view, omits descendants whose ancestor is also
/// selected so moving/copying a folder never dispatches its children a second time.
pub(crate) fn dragged_ids(pane: &Pane, id: &str) -> Vec<String> {
    if pane.selected.contains(id) {
        if pane.shown_mode() == model::ViewMode::Details
            && pane.expand.has_expanded()
            && !pane.expand.rows.is_empty()
        {
            return pane
                .expand
                .rows
                .iter()
                .filter_map(|r| match r {
                    crate::expand::VisibleRow::Item { key, ancestor_keys, .. }
                        if pane.selected.contains(key)
                            && !ancestor_keys.iter().any(|anc| pane.selected.contains(anc)) =>
                    {
                        Some(key.clone())
                    }
                    _ => None,
                })
                .collect();
        }
        pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).map(|e| e.id.clone()).collect()
    } else {
        vec![id.to_string()]
    }
}

/// The ids a drag starting on `id` in Miller column `col` carries: the column's selection if `id`
/// is in it, else `id`.
fn dragged_ids_in_col(col: &crate::miller::MillerCol, id: &str) -> Vec<String> {
    if col.selected.contains(id) {
        col.entries.iter().filter(|e| col.selected.contains(&e.id)).map(|e| e.id.clone()).collect()
    } else {
        vec![id.to_string()]
    }
}

/// Resolves dragged `ids` (root entry ids or expanded Details row keys) into `(parent_loc, entries)`
/// groups, preserving first-seen parent order and omitting descendants whose ancestor is in `ids`.
pub(crate) fn dragged_groups_for(s: &State, p: usize, ids: &[String]) -> Vec<(Location, Vec<Entry>)> {
    let pane = &s.panes[p];
    let mut groups: Vec<(Location, Vec<Entry>)> = Vec::new();
    if is_expanded_details(s, p) {
        let id_set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
        for key in ids {
            let (parent_loc, entry) = match pane.expand.row_by_key(key) {
                Some(crate::expand::VisibleRow::Item { parent_loc, entry, ancestor_keys, .. }) => {
                    if ancestor_keys.iter().any(|anc| id_set.contains(anc.as_str())) {
                        continue;
                    }
                    (parent_loc.clone(), entry.clone())
                }
                Some(_) => continue,
                None if !crate::expand::is_nested_key(key) => {
                    let Some(e) = pane.entry(key) else { continue };
                    (pane.loc.clone(), e.clone())
                }
                None => continue,
            };
            if let Some((_, list)) = groups.iter_mut().find(|(loc, _)| *loc == parent_loc) {
                list.push(entry);
            } else {
                groups.push((parent_loc, vec![entry]));
            }
        }
        return groups;
    }
    let items: Vec<Entry> = ids.iter().filter_map(|id| pane.entry(id).cloned()).collect();
    if !items.is_empty() {
        groups.push((pane.loc.clone(), items));
    }
    groups
}

/// Resolves dragged `ids` from a specific Miller column `col_idx` in pane `p`.
pub(crate) fn dragged_groups_for_col(s: &State, p: usize, col_idx: usize, ids: &[String]) -> Vec<(Location, Vec<Entry>)> {
    let Some(col) = s.panes[p].miller.cols.get(col_idx) else {
        return Vec::new();
    };
    let items: Vec<Entry> = ids.iter().filter_map(|id| col.entry(id).cloned()).collect();
    if items.is_empty() {
        Vec::new()
    } else {
        vec![(col.loc.clone(), items)]
    }
}

pub(crate) fn drag_item(s: &State, p: usize, id: &str) -> Option<DragItem> {
    let ids = dragged_ids(&s.panes[p], id);
    let groups = dragged_groups_for(s, p, &ids);
    // Drive and server items go out as virtual files through a drag of our own; Rune's needs
    // files on disk.
    #[cfg(windows)]
    if groups
        .first()
        .is_some_and(|(loc, _)| matches!(loc, Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. }))
        || (groups.is_empty() && matches!(s.panes[p].loc, Location::Drive { .. } | Location::Server { .. }))
    {
        start_drive_drag_groups(s, p, groups);
        return None;
    }
    let paths = paths_for_groups(s, &s.panes[p].title(), &groups, true);
    if paths.is_empty() {
        return None;
    }
    let item = paths.into_iter().fold(DragItem::new(), DragItem::file).within_app();
    // Real files may move: with Shift into the other pane, or as Explorer decides (into the
    // Recycle Bin, a folder on the same disk). The simulated drive's placeholders only copy.
    let all_local = if groups.is_empty() {
        matches!(s.panes[p].loc, Location::Local(_) | Location::Found(_))
    } else {
        groups.iter().all(|(loc, _)| matches!(loc, Location::Local(_) | Location::Found(_)))
    };
    Some(if all_local { item.allow_move() } else { item })
}

/// Column-aware [`drag_item`] for Miller Columns: reads `s.panes[p].miller.cols[col_idx]` directly
/// so dragging from a non-active column carries that column's items rather than `active_col`'s.
pub(crate) fn drag_item_in_col(s: &State, p: usize, col_idx: usize, id: &str) -> Option<DragItem> {
    let Some(col) = s.panes[p].miller.cols.get(col_idx) else {
        return drag_item(s, p, id);
    };
    let ids = dragged_ids_in_col(col, id);
    let groups = dragged_groups_for_col(s, p, col_idx, &ids);
    #[cfg(windows)]
    if groups
        .first()
        .is_some_and(|(loc, _)| matches!(loc, Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. }))
        || (groups.is_empty() && matches!(col.loc, Location::Drive { .. } | Location::Server { .. }))
    {
        start_drive_drag_groups(s, p, groups);
        return None;
    }
    let label = drop_place_name_for(s, &col.loc, &s.panes[p].title());
    let paths = paths_for_groups(s, &label, &groups, true);
    if paths.is_empty() {
        return None;
    }
    let item = paths.into_iter().fold(DragItem::new(), DragItem::file).within_app();
    let all_local = if groups.is_empty() {
        matches!(col.loc, Location::Local(_) | Location::Found(_))
    } else {
        groups.iter().all(|(loc, _)| matches!(loc, Location::Local(_) | Location::Found(_)))
    };
    Some(if all_local { item.allow_move() } else { item })
}

/// Files on disk for the dragged entries, written first when `materialize` is set; without it
/// this only names the paths. Simulated files become small placeholder files in the temp
/// folder. Drive items have none: they're dragged as virtual files (see [`start_drive_drag`]).
pub(crate) fn paths_for(s: &State, p: usize, ids: &[String], materialize: bool) -> Vec<PathBuf> {
    let groups = dragged_groups_for(s, p, ids);
    paths_for_groups(s, &s.panes[p].title(), &groups, materialize)
}

fn paths_for_groups(s: &State, title: &str, groups: &[(Location, Vec<Entry>)], materialize: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for (loc, entries) in groups {
        match loc {
            Location::Local(_) | Location::Found(_) => {
                out.extend(entries.iter().filter_map(|e| loc.local_path(e)));
            }
            // The disks themselves don't drag.
            Location::Computer
            | Location::Drive { .. }
            | Location::DriveSearch(_)
            | Location::Server { .. } => {}
            Location::Mock(segs) => {
                let dir = s.temp.join(if segs.is_empty() { "Meu Drive".to_string() } else { segs.join("_") });
                if materialize && std::fs::create_dir_all(&dir).is_err() {
                    continue;
                }
                for e in entries {
                    let path = dir.join(&e.name);
                    let ok = if !materialize {
                        true
                    } else if e.is_dir {
                        std::fs::create_dir_all(&path).is_ok()
                    } else {
                        path.exists() || std::fs::write(&path, format!("Arquivo simulado: {title}/{}\n", e.name)).is_ok()
                    };
                    if ok {
                        out.push(path);
                    }
                }
            }
        }
    }
    out
}

/// Starts dragging the Drive (or server) items `ids` of pane `p` out as virtual files (see
/// [`dragout`]): nothing is fetched until the drop, so any number and size of files and folders
/// go.
#[cfg(windows)]
#[allow(dead_code)]
pub(crate) fn start_drive_drag(s: &State, p: usize, ids: Vec<String>) {
    let groups = dragged_groups_for(s, p, &ids);
    start_drive_drag_groups(s, p, groups);
}

#[cfg(windows)]
fn start_drive_drag_groups(s: &State, p: usize, groups: Vec<(Location, Vec<Entry>)>) {
    if groups.is_empty() {
        return;
    }
    let first_loc = &groups[0].0;
    let source: Arc<dyn dragout::Files> = match first_loc {
        Location::Drive { email, .. } => {
            if !groups.iter().all(|(l, _)| matches!(l, Location::Drive { email: e, .. } if e == email)) {
                return;
            }
            let Some(drive) = s.drives.get(email).cloned() else {
                return;
            };
            let files = groups.iter().flat_map(|(_, items)| items.iter().map(actions::drive_file)).collect();
            Arc::new(dragout::DriveSource { drive, files })
        }
        Location::DriveSearch(_) => {
            let items: Vec<&Entry> = groups.iter().flat_map(|(_, v)| v.iter()).collect();
            let Some(first_email) = items.first().and_then(|e| actions::item_account(first_loc, e)) else {
                return;
            };
            if !items.iter().all(|e| actions::item_account(first_loc, e) == Some(first_email)) {
                return;
            }
            let Some(drive) = s.drives.get(first_email).cloned() else {
                return;
            };
            Arc::new(dragout::DriveSource { drive, files: items.iter().map(|e| actions::drive_file(e)).collect() })
        }
        Location::Server { server, .. } => {
            if !groups.iter().all(|(l, _)| matches!(l, Location::Server { server: sv, .. } if sv.id == server.id)) {
                return;
            }
            let top = groups
                .iter()
                .flat_map(|(loc, items)| {
                    items
                        .iter()
                        .filter_map(move |e| servers::path_of(loc, e).map(|path| (path, e.clone())))
                })
                .collect();
            Arc::new(relay::ServerFiles { pool: s.servers.pool.clone(), server: (**server).clone(), top })
        }
        _ => return,
    };
    // SAFETY: plain Win32 queries; the window pressed on is in front, and is this process's.
    let hwnd = unsafe {
        let w = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        let mut pid = 0;
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(w, &mut pid);
        if pid == std::process::id() { w as isize } else { 0 }
    };
    if hwnd == 0 {
        return;
    }
    let (out, wake) = (s.outbox.clone(), s.waker.clone());
    // Over this window the pointer says what a drop there would do (Windows would show "can't"
    // everywhere: Rune's drop target takes no drag without files on disk), and the app hears
    // where the drag is, to scroll what's under it.
    let pointing = (p != PICKER_PANE).then(|| {
        *s.drive_map.borrow_mut() = Some(DriveMap {
            from: p,
            groups: groups.clone(),
            shown: shown_key(s),
            map: drop_map_for_groups(s, p, &groups),
        });
        let map = s.drive_map.clone();
        let (out, wake, last) = (s.outbox.clone(), s.waker.clone(), std::cell::Cell::new(None));
        Box::new(move |at: Option<(f32, f32)>, copy| {
            if last.replace(at) != at
                && out.send(Msg::DriveDragAt { at }).is_ok()
                && let Some(w) = &wake
            {
                w();
            }
            let landing = map.try_borrow().ok()?.as_ref()?.map.at(at?, copy);
            Some(match landing {
                Landing::Stay | Landing::Refused(_) => dragout::Pointer::No,
                Landing::Into { moves: true, .. } => dragout::Pointer::Move,
                Landing::Into { .. } => dragout::Pointer::Copy,
            })
        }) as dragout::Pointing
    });
    dragout::start(
        hwnd,
        source,
        pointing,
        Box::new(move |ended| {
            let _ = out.send(Msg::DragEnded { from: p, groups, ended });
            if let Some(w) = &wake {
                w();
            }
        }),
    );
}

/// A drag of Drive or server items ended: let go over a pane, or a folder of a pane's tree or
/// list (its own pane's included), they land where [`drop_map_for_groups`] says, as the pointer
/// said: moved within one place (see [`actions::moves_in_place`]) as Recortar + Colar would,
/// copied between places or with Ctrl, as the arrows between the panes copy. Uses the snapshotted
/// `groups` captured at drag start so spring-loading or truncating Miller columns mid-drag can
/// never retarget the wrong folder or file.
#[cfg(windows)]
pub(crate) fn drive_drag_ended(s: &mut State, from: usize, groups: Vec<(Location, Vec<Entry>)>, ended: dragout::Ended) {
    // What it scrolled stops with it, and the map its pointer read.
    s.autoscroll = None;
    s.spring_load = None;
    dragwheel::stop();
    s.drive_map.borrow_mut().take();
    match ended {
        dragout::Ended::InApp { at, copy } => {
            // Procurar pasta's window has a pane of its own; let go there, the point is in that
            // window, not over the main window's panes.
            if from == PICKER_PANE {
                return;
            }
            match drop_map_for_groups(s, from, &groups).at(at, copy) {
                Landing::Stay => {}
                Landing::Refused(why) => {
                    if let Some(why) = why {
                        s.status = why;
                    }
                }
                Landing::Into { pane, to, moves } => {
                    s.active = pane;
                    if groups.is_empty() {
                        return;
                    }
                    for (loc, _) in &groups {
                        if !actions::items_editable(loc) {
                            s.status = match loc {
                                Location::Mock(_) => actions::why_not(loc),
                                _ => t!("actions.cant_copy_from_here").into(),
                            };
                            return;
                        }
                    }
                    let mode = if moves && groups.iter().all(|(loc, _)| actions::cuttable(loc)) {
                        actions::ClipMode::Cut
                    } else {
                        actions::ClipMode::Copy
                    };
                    actions::transfer_groups_to(s, mode, groups, to);
                }
            }
        }
        dragout::Ended::Outside => s.status = t!("main.downloading_to_where_the_items").into(),
        dragout::Ended::Cancelled => {}
    }
}

/// A drag of Drive or server items moved over the main window to `at` (window points), or off
/// it: over a pane, the list or tree under it scrolls near their edges and with the wheel, as
/// for a drag of files (Rune's drop events, which start that for those, don't come for these).
#[cfg(windows)]
pub(crate) fn drive_drag_at(s: &mut State, at: Option<(f32, f32)>, tx: &mut Tx) {
    match at.and_then(|at| Some((pane_at(s, at)?, at))) {
        Some((p, at)) => {
            autoscroll::moved(&mut s.autoscroll, p, at, tx.clock(), tx);
            update_spring_load(s, row_at(s, p, at), tx);
            if let Some(waker) = &s.waker {
                dragwheel::start(&s.outbox, waker);
            }
        }
        None => {
            s.autoscroll = None;
            s.spring_load = None;
            dragwheel::stop();
        }
    }
}

/// The shown pane at `at` (main window points) showing a folder, if any: a hidden pane keeps
/// the place it last had, and a pane on the "+" picker shows no folder.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn pane_at(s: &State, (x, y): (f32, f32)) -> Option<usize> {
    (0..s.settings.pane_layout.count())
        .find(|&p| {
            let [left, top, w, h] = s.pane_rects[p];
            x >= left && x < left + w && y >= top && y < top + h
        })
        .filter(|&p| !s.tabs[p].is_picker())
}

/// Where a drag of Drive or server items lands. Rune's drop routing doesn't see those drags
/// (they carry no files on disk), so the app works it out from where the pointer is, for the
/// pointer as the drag goes (`dragout`) and for the drop: the same answer for both. Only
/// Windows drags Drive items out (`dragout`), so elsewhere only tests read the map.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Landing {
    /// Nothing happens, and nothing to say why: over the list the items came from, or moved
    /// into the folder they're in. The pointer says "can't drop", as where nothing can.
    Stay,
    /// It can't land here; the reason, where there's one to say.
    Refused(Option<String>),
    /// Into folder `to`, of pane `pane`; moved, or copied.
    Into { pane: usize, to: Location, moves: bool },
}

/// What letting go over one place does, before Ctrl is counted.
#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Spot {
    Stay,
    Refused(Option<String>),
    /// `same`: the folder the items are in, where only a copy (Ctrl) does something.
    Into { to: Location, moves: bool, same: bool },
}

/// Where a drag of Drive or server items of pane `from` lands, for each shown pane (a pane on
/// the "+" picker shows no folder): its folder (the tabs and bars too), its tree's lines and
/// its list's folders, decided once as the drag starts. Where the pointer is on the tree and
/// the list is read with their scroll as it is then.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct DropMap {
    pub(crate) panes: Vec<PaneSpots>,
}

/// One column inside a Miller columns pane for [`DropMap`] hit-testing.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct MillerColSpot {
    left: f32,
    width: f32,
    scroll_y: std::rc::Rc<std::cell::Cell<f32>>,
    body: Spot,
    items: Vec<Option<Spot>>,
}

/// Horizontal strip geometry and per-column drop targets for a Miller columns pane.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct MillerSpots {
    strip_rect: [f32; 4],
    scroll: std::rc::Rc<std::cell::Cell<lasso::Scroll>>,
    row_h: f32,
    cols: Vec<MillerColSpot>,
}

impl MillerSpots {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn spot_at(&self, (x, y): (f32, f32)) -> Option<&Spot> {
        let [left, top, w, h] = self.strip_rect;
        if w <= 0.0 || h <= 0.0 || x < left || x >= left + w || y < top || y >= top + h {
            return None;
        }
        let cx = (x - left) + self.scroll.get().x;
        let col = self.cols.iter().find(|c| cx >= c.left && cx < c.left + c.width)?;
        let row_y = (y - top - 4.0) + col.scroll_y.get();
        if row_y >= 0.0 {
            let idx = (row_y / self.row_h.max(1.0)).floor() as usize;
            if let Some(Some(spot)) = col.items.get(idx) {
                return Some(spot);
            }
        }
        Some(&col.body)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct PaneSpots {
    pub(crate) p: usize,
    /// The pane, its tabs included unless file explorer mode puts them in the title bar, in main
    /// window points.
    rect: [f32; 4],
    folder: Spot,
    /// The tree's viewport and each line's spot (`Refused(None)` for headings and notes).
    /// Each row's bottom edge, down the tree, and where a drop on it lands.
    pub(crate) tree: Option<(autoscroll::Watch, Vec<(f32, Spot)>)>,
    /// The list's viewport, how it lays its items out, its rows' width in Details, and each
    /// item's spot: `None` for files and for the items dragged, which leave it to the pane.
    pub(crate) list: (autoscroll::Watch, lasso::Flow, f32, Vec<Option<Spot>>),
    /// Per-column bodies and folder rows when this pane has Miller side columns open.
    pub(crate) miller: Option<MillerSpots>,
}

impl DropMap {
    /// Where letting go at `at` (main window points) lands, with Ctrl held if `copy`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn at(&self, at: (f32, f32), copy: bool) -> Landing {
        let (x, y) = at;
        let Some(pane) = self.panes.iter().find(|q| {
            let [left, top, w, h] = q.rect;
            x >= left && x < left + w && y >= top && y < top + h
        }) else {
            return Landing::Refused(None);
        };
        const OFF: Spot = Spot::Refused(None);
        let on_tree = pane.tree.as_ref().and_then(|(watch, lines)| {
            let (_, y) = watch.content_at(at)?;
            Some(lines.iter().find(|(bottom, _)| y < *bottom).map_or(&OFF, |(_, spot)| spot))
        });
        let on_body = || match &pane.miller {
            Some(m) => m.spot_at(at),
            None => {
                let (watch, flow, width, items) = &pane.list;
                let (x, y) = watch.content_at(at)?;
                items.get(flow.item_at([x, y - flow.header], items.len(), *width)?)?.as_ref()
            }
        };
        match on_tree.or_else(on_body).unwrap_or(&pane.folder) {
            Spot::Stay => Landing::Stay,
            Spot::Refused(why) => Landing::Refused(why.clone()),
            Spot::Into { same: true, .. } if !copy => Landing::Stay,
            Spot::Into { to, moves, .. } => Landing::Into { pane: pane.p, to: to.clone(), moves: *moves && !copy },
        }
    }
}

/// The map a drag of Drive or server items under way reads (see `State::drive_map`), and what
/// the panes showed when it was made. Holds the snapshotted `(parent_loc, entries)` groups from
/// drag start so spring-loading or truncating columns mid-drag never shifts the dragged items.
pub(crate) struct DriveMap {
    pub(crate) from: usize,
    pub(crate) groups: Vec<(Location, Vec<Entry>)>,
    pub(crate) shown: ShownKey,
    pub(crate) map: DropMap,
}

#[derive(Clone, Debug, PartialEq)]
struct PaneShownKey {
    moves: u64,
    version: u64,
    view_mode: model::ViewMode,
    show_tree: bool,
    is_picker: bool,
    expanded_len: usize,
    miller_cols: usize,
    miller_active: usize,
    miller_version: u64,
    miller_scroll_hash: u64,
    zoom_bits: u32,
}

/// What the drop map depends on: the tree's lines and, for each shown pane, its folder, its
/// listing, its view, its expanded/Miller column state, and whether its tree shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShownKey {
    tree: u64,
    panes: Vec<PaneShownKey>,
}

pub(crate) fn shown_key(s: &State) -> ShownKey {
    let panes = (0..s.settings.pane_layout.count())
        .map(|q| {
            let p = &s.panes[q];
            PaneShownKey {
                moves: p.moves,
                version: p.version,
                view_mode: p.view_mode,
                show_tree: s.show_tree[q],
                is_picker: s.tabs[q].is_picker(),
                expanded_len: p.expand.expanded.len(),
                miller_cols: p.miller.cols.len(),
                miller_active: p.miller.active_col,
                miller_version: p.miller.cols.iter().map(|c| c.version).sum(),
                miller_scroll_hash: p
                    .miller
                    .cols
                    .iter()
                    .fold(0u64, |acc, c| acc.wrapping_mul(31).wrapping_add(u64::from(c.scroll_y.get().to_bits()))),
                zoom_bits: s.zoom[q].row_height().to_bits(),
            }
        })
        .collect();
    ShownKey { tree: s.tree.version, panes }
}

/// `poll`, during a drag of Drive or server items: its map made again once a pane or the tree
/// shows something else (a listing or a tree's folders arrived), so the pointer keeps saying
/// what a drop does where it is.
pub(crate) fn refresh_drive_map(s: &State) {
    let Ok(mut held) = s.drive_map.try_borrow_mut() else { return };
    let Some(drag) = held.as_mut() else { return };
    let shown = shown_key(s);
    if drag.shown != shown {
        drag.map = drop_map_for_groups(s, drag.from, &drag.groups);
        drag.shown = shown;
    }
}

/// [`DropMap`] for a drag of the items `ids` of pane `from`.
#[cfg(test)]
pub(crate) fn drop_map(s: &State, from: usize, ids: &[String]) -> DropMap {
    let groups = dragged_groups_for(s, from, ids);
    drop_map_for_groups(s, from, &groups)
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn drop_map_for_groups(s: &State, from: usize, groups: &[(Location, Vec<Entry>)]) -> DropMap {
    let sources: Vec<Location> = if groups.is_empty() {
        vec![s.panes[from].loc.clone()]
    } else {
        groups.iter().map(|(l, _)| l.clone()).collect()
    };
    let is_carried_dir = |parent: &Location, e: &Entry| {
        e.is_dir
            && groups
                .iter()
                .any(|(src_loc, entries)| src_loc == parent && entries.iter().any(|it| it.id == e.id))
    };
    let spot = |to: &Location| -> Spot {
        // Lixeira's items, the shared drives themselves: nothing copies them (`copy_into`).
        if sources.iter().any(|src| !actions::items_editable(src)) {
            return Spot::Refused(Some(t!("actions.cant_copy_from_here").into()));
        }
        if !actions::editable(to) {
            return Spot::Refused(Some(actions::why_not(to)));
        }
        if into_itself_groups(groups, to) {
            return Spot::Refused(Some(format!("{}.", t!("main.a_folder_cant_go_into"))));
        }
        if groups.len() > 1 && !actions::multi_group_supported(groups, to) {
            return Spot::Refused(Some(t!("actions.multi_folder_not_supported").into()));
        }
        let moves = sources.iter().all(|src| actions::cuttable(src) && actions::moves_in_place(s, src, to));
        let same = !sources.is_empty() && sources.iter().all(|src| same_folder(src, to));
        Spot::Into { to: to.clone(), moves, same }
    };
    let same_all = |to: &Location| !sources.is_empty() && sources.iter().all(|src| same_folder(src, to));
    let panes = (0..s.settings.pane_layout.count())
        .filter(|&q| !s.tabs[q].is_picker())
        .map(|q| {
            let pane = &s.panes[q];
            let folder = if q == from && same_all(&pane.loc) { Spot::Stay } else { spot(&pane.loc) };
            let tree = s.show_tree[q].then(|| {
                let mut bottom = 0.0;
                let lines = tree::lines(s, q)
                    .iter()
                    .map(|line| {
                        bottom += line.height();
                        let spot = match line {
                            tree::Line::Node { node, .. } => match &node.id {
                                // Rede, which lists the computers.
                                tree::NodeId::Network => Spot::Refused(Some(format!("{}.", t!("main.drop_in_one_of_the")))),
                                tree::NodeId::CloudsGroup | tree::NodeId::RecentGroup | tree::NodeId::Recent(_) => Spot::Refused(None),
                                tree::NodeId::Pinned(_) => match &node.to {
                                    Some(to) if actions::editable(to) => spot(to),
                                    _ => Spot::Refused(None),
                                },
                                _ => match &node.to {
                                    Some(to) => spot(to),
                                    None => Spot::Refused(None),
                                },
                            },
                            _ => Spot::Refused(None),
                        };
                        (bottom, spot)
                    })
                    .collect();
                (s.edges[q].tree.clone(), lines)
            });
            let miller = pane.is_miller_split().then(|| {
                let default_w = crate::layout::clamp_miller_col(s.layout.miller_col_w);
                let vp_w = if s.views[q].rect[2] > 0.0 {
                    s.views[q].rect[2]
                } else {
                    pane.miller.viewport_w
                };
                let widths = pane.miller.layout_widths(default_w, vp_w);
                let mut left = 0.0f32;
                let mut cols = Vec::with_capacity(pane.miller.cols.len());
                for (ci, col) in pane.miller.cols.iter().enumerate() {
                    let width = widths.get(ci).copied().unwrap_or_else(|| pane.miller.col_width(ci, default_w));
                    let body = if q == from && same_all(&col.loc) { Spot::Stay } else { spot(&col.loc) };
                    let col_items = col
                        .entries
                        .iter()
                        .map(|e| {
                            (e.is_dir && !is_carried_dir(&col.loc, e))
                                .then(|| spot(&encrypted::opened(s, folder_in(&col.loc, e))))
                        })
                        .collect();
                    cols.push(MillerColSpot { left, width, scroll_y: col.scroll_y.clone(), body, items: col_items });
                    left += width + crate::miller::DIVIDER_W;
                }
                MillerSpots {
                    strip_rect: s.views[q].rect,
                    scroll: s.views[q].scroll.clone(),
                    row_h: s.zoom[q].row_height().max(1.0),
                    cols,
                }
            });
            let items = if miller.is_some() {
                Vec::new()
            } else if is_expanded_details(s, q) {
                pane.expand
                    .rows
                    .iter()
                    .map(|row| match row {
                        crate::expand::VisibleRow::Item { parent_loc, entry, .. }
                            if entry.is_dir && !is_carried_dir(parent_loc, entry) =>
                        {
                            Some(spot(&encrypted::opened(s, folder_in(parent_loc, entry))))
                        }
                        _ => None,
                    })
                    .collect()
            } else {
                pane.entries
                    .iter()
                    .map(|e| {
                        (e.is_dir && !is_carried_dir(&pane.loc, e))
                            .then(|| spot(&encrypted::opened(s, folder_in(&pane.loc, e))))
                    })
                    .collect()
            };
            let list = (s.edges[q].list.clone(), s.views[q].flow.get(), details_columns_width(s, q), items);
            PaneSpots { p: q, rect: s.pane_rects[q], folder, tree, list, miller }
        })
        .collect();
    DropMap { panes }
}

/// Whether `dest` is one of the items `ids` of pane `from`, or inside one: a folder dragged
/// onto its own row of the tree, or a row under it (including nested Details and Miller columns).
#[cfg(test)]
pub(crate) fn into_itself(s: &State, from: usize, ids: &std::collections::HashSet<&str>, dest: &Location) -> bool {
    let id_vec: Vec<String> = ids.iter().map(|id| (*id).to_string()).collect();
    let groups = dragged_groups_for(s, from, &id_vec);
    into_itself_groups(&groups, dest)
}

#[cfg_attr(not(windows), allow(dead_code))]
fn into_itself_groups(groups: &[(Location, Vec<Entry>)], dest: &Location) -> bool {
    match dest {
        Location::Local(dest_dir) => groups.iter().any(|(src_loc, entries)| {
            entries
                .iter()
                .filter(|e| e.is_dir)
                .filter_map(|e| src_loc.local_path(e))
                .any(|src_path| path_within(dest_dir, &src_path))
        }),
        Location::Drive { space, path, .. } => {
            let shared = match space {
                Space::Shared { id, .. } => Some(id.as_str()),
                _ => None,
            };
            groups.iter().any(|(_, entries)| {
                entries.iter().filter(|e| e.is_dir).any(|e| {
                    let target = e.target.as_deref().unwrap_or(&e.id);
                    shared == Some(e.id.as_str())
                        || shared == Some(target)
                        || path.iter().any(|(id, _)| id == &e.id || id == target)
                })
            })
        }
        Location::Server { server, path, .. } => groups.iter().any(|(src_loc, entries)| match src_loc {
            Location::Server { server: source, .. } => entries.iter().filter(|e| e.is_dir).any(|e| {
                let segs = servers::segs_of(src_loc, e);
                (source.id == server.id && path.starts_with(&segs))
                    || (server.protocol == openexplorer_remote::Protocol::Crypt
                        && server.base_id == source.id
                        && server.base_path.starts_with(&segs))
            }),
            _ => false,
        }),
        Location::Mock(dest_segs) => groups.iter().any(|(src_loc, entries)| match src_loc {
            Location::Mock(src_segs) => entries.iter().filter(|e| e.is_dir).any(|e| {
                dest_segs.len() > src_segs.len()
                    && dest_segs.starts_with(src_segs)
                    && dest_segs[src_segs.len()] == e.name
            }),
            _ => false,
        }),
        _ => false,
    }
}

/// The list or tree under a file drag scrolled, its pointer maybe held still: the folder lit
/// is unlit unless it's still the one under the pointer, for Rune hears the drag again only once
/// it moves. On Windows, once another folder comes under it, the pointer is moved a point so it
/// does (see `dragwheel::nudge`). True when the view changed.
pub(crate) fn drag_scrolled(s: &mut State) -> bool {
    let under = s.autoscroll.as_ref().and_then(|d| row_at(s, d.pane, d.at));
    if s.drag_under != under {
        s.drag_under = under.clone();
        #[cfg(windows)]
        dragwheel::nudge();
    }
    if s.drop_row.is_some() && s.drop_row != under {
        s.drop_row = None;
        s.spring_load = None;
        return true;
    }
    false
}

/// The folder row at `at` (window points) in pane `p`: a line of its tree, a Miller column
/// folder row, an expanded Details folder row, or a flat list folder row.
pub(crate) fn row_at(s: &State, p: usize, at: (f32, f32)) -> Option<DropRow> {
    if s.show_tree[p]
        && let Some((_, y)) = s.edges[p].tree.content_at(at)
    {
        let lines = tree::lines(s, p);
        return match tree::line_at(&lines, y) {
            Some(line @ tree::Line::Node { .. }) => Some(DropRow::Tree(p, line.key())),
            _ => None,
        };
    }
    let pane = &s.panes[p];
    if pane.is_miller_split() {
        return miller_folder_at(s, p, at);
    }
    if is_expanded_details(s, p) {
        let idx = list_item_at(s, p, at)?;
        return match pane.expand.rows.get(idx)? {
            crate::expand::VisibleRow::Item { key, entry, .. } if entry.is_dir => {
                Some(DropRow::List(p, key.clone()))
            }
            _ => None,
        };
    }
    let e = pane.entries.get(list_item_at(s, p, at)?)?;
    e.is_dir.then(|| DropRow::List(p, e.id.clone()))
}

fn miller_folder_at(s: &State, p: usize, (x, y): (f32, f32)) -> Option<DropRow> {
    let [left, top, w, h] = s.views[p].rect;
    if w <= 0.0 || h <= 0.0 || x < left || x >= left + w || y < top || y >= top + h {
        return None;
    }
    let cx = (x - left) + s.views[p].scroll.get().x;
    let default_w = crate::layout::clamp_miller_col(s.layout.miller_col_w);
    let pane = &s.panes[p];
    let widths = pane.miller.layout_widths(default_w, w);
    let row_h = s.zoom[p].row_height().max(1.0);
    let mut col_left = 0.0f32;
    for (ci, col) in pane.miller.cols.iter().enumerate() {
        let cw = widths.get(ci).copied().unwrap_or_else(|| pane.miller.col_width(ci, default_w));
        if cx >= col_left && cx < col_left + cw {
            let row_y = (y - top - 4.0) + col.scroll_y.get();
            if row_y < 0.0 {
                return None;
            }
            let idx = (row_y / row_h).floor() as usize;
            let e = col.entries.get(idx)?;
            return e.is_dir.then(|| DropRow::List(p, format_miller_spring_key(ci, &e.id)));
        }
        col_left += cw + crate::miller::DIVIDER_W;
    }
    None
}

fn details_columns_width(s: &State, p: usize) -> f32 {
    let mut w = s.layout.columns[p];
    let pane = &s.panes[p];
    if is_expanded_details(s, p) && pane.expand.max_depth_visible > 0 {
        w[0] = w[0].max(crate::expand::name_col_min_width(s.zoom[p].icon_size(), pane.expand.max_depth_visible));
    }
    w.iter().sum()
}

/// The item of pane `p`'s list at `at` (window points), as its view lays them out.
pub(crate) fn list_item_at(s: &State, p: usize, at: (f32, f32)) -> Option<usize> {
    let (x, y) = s.edges[p].list.content_at(at)?;
    let flow = s.views[p].flow.get();
    let count = if is_expanded_details(s, p) {
        s.panes[p].expand.rows.len()
    } else {
        s.panes[p].entries.len()
    };
    flow.item_at([x, y - flow.header], count, details_columns_width(s, p))
}

/// Whether `a` and `b` are the same folder: for Drive, by its account and id, whatever path
/// reached it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn same_folder(a: &Location, b: &Location) -> bool {
    match (actions::drive_folder(a), actions::drive_folder(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// What a file drag let go over pane `p` would do there, decided while it hovers so the cursor
/// and the words under the drag's picture say it before the drop (see [`drop_feedback`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DropPlan {
    /// Nothing; the words say why (`None`: the files are in this folder already).
    Refuse(Option<&'static str>),
    Copy,
    Move,
    /// Up to the cloud or server folder the pane shows; `remove` deletes the originals once
    /// they are there, as Recortar + Colar does.
    Upload { remove: bool },
}

/// Whether every dragged item already resides directly in `to` (preventing no-op drops onto the
/// exact same parent folder while still allowing cross-depth and cross-column drops inside one
/// pane).
fn is_same_source_folder(s: &State, p: usize, to: &Location, files: &[PathBuf]) -> bool {
    let Some((from, _)) = s.last_drag.as_ref().filter(|(_, paths)| paths.as_slice() == files) else {
        return false;
    };
    match to {
        Location::Local(dir) => !files.is_empty() && files.iter().all(|f| f.parent() == Some(dir.as_path())),
        _ => *from == p && same_folder(&s.panes[*from].loc, to),
    }
}

/// Explorer's rule: a folder on the same disk moves, another disk or a cloud copies, Shift
/// moves and Ctrl copies. Only a drag that started in this app may move: Rune answers another
/// app's drag that its files moved, and that app may then delete them at once, before the move
/// here has run. Another app's files are copied, Shift or not.
pub(crate) fn drop_plan(s: &State, p: usize, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    let to = &s.panes[p].loc;
    if is_same_source_folder(s, p, to, files) {
        return DropPlan::Refuse(None);
    }
    drop_plan_to(s, to, files, mods, offered)
}

/// [`drop_plan`] for a drop into the folder `to`, wherever the pane it's dropped on shows.
pub(crate) fn drop_plan_to(s: &State, to: &Location, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    plan_into(s, to, files, mods, offered, false)
}

/// The plan as files land in `to` (`None`: the tree's Rede), `op` being the operation the drag
/// reported. A reported move is counted as this app's own drag (the only kind offered one) even
/// when the drag's end came first and forgot it (`State::last_drag`).
pub(crate) fn landing_plan(s: &State, to: Option<&Location>, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, op: Option<rune::DragOperation>) -> DropPlan {
    match to {
        Some(to) => plan_into(s, to, files, mods, offered, op == Some(rune::DragOperation::Move)),
        None => folder_drop_plan(s, None, files, mods, offered),
    }
}

/// [`drop_plan_to`]; `moving_drag`: this app's own drag that may move, whatever `last_drag` says.
pub(crate) fn plan_into(s: &State, to: &Location, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, moving_drag: bool) -> DropPlan {
    let dragged = s.last_drag.as_ref().filter(|(_, paths)| paths.as_slice() == files);
    // Ours, and free to move: started in a pane showing a folder on disk (only those drags
    // offer a move, see `drag_item`).
    let ours = dragged.filter(|(from, _)| matches!(s.panes[*from].loc, Location::Local(_) | Location::Found(_)));
    let may_move = (ours.is_some() || moving_drag) && offered.contains(rune::DragOperation::Move);
    let may_copy = offered.contains(rune::DragOperation::Copy);
    let one_disk = match to {
        Location::Local(dir) => files.first().is_some_and(|f| same_disk(f, dir)),
        _ => false,
    };
    let wanted_move = match (mods.shift, mods.ctrl) {
        (true, false) => true,
        (false, true) => false,
        _ => one_disk,
    };
    let moving = may_move && (wanted_move || !may_copy);
    if !moving && !may_copy {
        return DropPlan::Refuse(None);
    }
    match to {
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => {
            DropPlan::Refuse(Some(t!("main.search_results_arent_a_folder")))
        }
        Location::Local(dir) if network::is_server(dir) => DropPlan::Refuse(Some(t!("main.drop_in_one_of_the"))),
        Location::Computer => DropPlan::Refuse(Some(t!("main.drop_in_a_folder_on"))),
        Location::Server { .. } | Location::Drive { .. } if files.iter().all(|f| f.starts_with(&s.temp)) => {
            DropPlan::Refuse(Some(t!("main.items_of_the_simulated_drive")))
        }
        // Drive's views (Recentes, Com estrela, Lixeira, the shared drives' list) aren't folders.
        Location::Drive { .. } if actions::drive_folder(to).is_none() => DropPlan::Refuse(Some(t!("main.open_a_drive_folder_to"))),
        // A bin, a MEGA account's top, B2's list of buckets.
        Location::Server { .. } if !actions::editable(to) => DropPlan::Refuse(Some(t!("main.this_folder_takes_no_items"))),
        Location::Server { .. } | Location::Drive { .. } => DropPlan::Upload { remove: moving },
        Location::Local(dir) if files.iter().any(|f| path_within(dir, f)) => {
            DropPlan::Refuse(Some(t!("main.a_folder_cant_go_into")))
        }
        Location::Local(dir) if files.iter().all(|f| f.parent() == Some(dir.as_path())) => DropPlan::Refuse(None),
        Location::Local(_) if moving => DropPlan::Move,
        Location::Local(_) | Location::Mock(_) => DropPlan::Copy,
    }
}

/// Whether `a` and `b` are on one disk, where Explorer moves what's dragged between them:
/// the same volume on Windows (a folder where another disk is mounted is that disk), the same
/// device elsewhere (the folder followed through a link, the item itself not).
pub(crate) fn same_disk(a: &std::path::Path, b: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        ops::volume_path(a).is_some_and(|v| ops::volume_path(b) == Some(v))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (item, folder) = (std::fs::symlink_metadata(a).ok().map(|m| m.dev()), std::fs::metadata(b).ok().map(|m| m.dev()));
        item.is_some_and(|d| folder == Some(d))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (a, b);
        false
    }
}

/// How long files dragged out of a pane are looked for, in seconds (see `State::drag_left`).
pub(crate) const DRAG_LEFT_WATCH: f64 = 4.0;

/// A drag that started in pane `p` ended: its files are looked for a while.
pub(crate) fn watch_dragged(s: &mut State, p: usize, paths: Vec<PathBuf>, tx: &mut Tx) {
    s.spring_load = None;
    s.drop_row = None;
    if paths.is_empty() {
        return;
    }
    let now = tx.clock();
    s.drag_left = Some((p, paths, now + DRAG_LEFT_WATCH));
    tx.wake_at(now);
}

/// `poll`: files dragged out of a pane that are gone (moved by Explorer, into the Recycle Bin)
/// have the pane read again.
pub(crate) fn dragged_away(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Some((p, paths, until)) = &s.drag_left else { return false };
    let (p, until) = (*p, *until);
    if paths.iter().any(|f| !f.exists()) {
        s.drag_left = None;
        load(s, p);
        s.status = t!("common.drag_ended_moved").into();
        return true;
    }
    if now >= until {
        s.drag_left = None;
    } else {
        tx.wake_at(now + 0.25);
    }
    false
}

/// `El::drop_feedback` of pane `p`: the cursor's badge and, on Windows, the words the system
/// writes under the drag's picture ("Copiar para Documentos"), as Explorer's own windows do.
pub(crate) fn drop_feedback(s: &State, p: usize, info: &rune::DropInfo<'_>) -> rune::DropFeedback {
    feedback_of(drop_plan(s, p, info.paths(), info.mods(), info.allowed()), || drop_place_name(s, p))
}

/// The cursor's badge and the words under the drag's picture for `plan`, into the folder
/// `name` gives the name of.
pub(crate) fn feedback_of(plan: DropPlan, name: impl FnOnce() -> String) -> rune::DropFeedback {
    use rune::{DropDescription, DropDescriptionKind as Kind, DropFeedback};
    let to = |kind, words: &str| DropDescription::new(kind, words).insert(name());
    match plan {
        DropPlan::Refuse(None) => DropFeedback::none(),
        DropPlan::Refuse(Some(why)) => DropFeedback::none().description(DropDescription::none(why)),
        DropPlan::Copy => DropFeedback::copy().description(to(Kind::Copy, t!("main.drop_copy_to"))),
        DropPlan::Upload { remove: false } => DropFeedback::copy().description(to(Kind::Copy, t!("main.drop_upload_to"))),
        DropPlan::Move | DropPlan::Upload { remove: true } => DropFeedback::move_files().description(to(Kind::Move, t!("main.drop_move_to"))),
    }
}

/// The status bar while a file drag is over a drop target that planned `plan` (`None`: it
/// left): why it can't land there, taken back as it moves on. Only Windows writes it under the
/// drag's picture.
pub(crate) fn drop_note(s: &mut State, plan: Option<DropPlan>) {
    if let Some(DropPlan::Refuse(Some(why))) = plan {
        s.status = format!("{why}.");
        s.drop_note = Some(s.status.clone());
    } else if let Some(note) = s.drop_note.take()
        && s.status == note
    {
        s.status.clear();
    }
}

/// A folder row that takes file drops of its own: a line of pane `p`'s tree, by its key, or a
/// folder of its list, by its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DropRow {
    Tree(usize, String),
    List(usize, String),
}

/// [`drop_plan_to`] for a folder row going to `to` (`None` for the tree's Rede, which lists the
/// computers).
pub(crate) fn folder_drop_plan(s: &State, to: Option<&Location>, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    match to {
        Some(to) => drop_plan_to(s, to, files, mods, offered),
        None => DropPlan::Refuse(Some(t!("main.drop_in_one_of_the"))),
    }
}

/// `El::drop_feedback` of the folder row `name`, going to `to`.
pub(crate) fn folder_drop_feedback(s: &State, to: Option<&Location>, name: &str, info: &rune::DropInfo<'_>) -> rune::DropFeedback {
    feedback_of(folder_drop_plan(s, to, info.paths(), info.mods(), info.allowed()), || name.to_string())
}

/// Updates `s.spring_load` when a drag hovers over a collapsed folder in Details or a folder in
/// Miller columns, scheduling a wakeup after [`SPRING_LOAD_DELAY_SECS`].
fn update_spring_load(s: &mut State, row: Option<DropRow>, tx: &mut Tx) {
    let Some(DropRow::List(p, key)) = row else {
        s.spring_load = None;
        return;
    };
    let pane = &s.panes[p];
    let mode = pane.shown_mode();
    let eligible = if pane.is_miller_split() {
        parse_miller_spring_key(&key).is_some_and(|(ci, id)| {
            pane.miller
                .cols
                .get(ci)
                .is_some_and(|c| c.opened_child.as_deref() != Some(id))
        })
    } else if mode == model::ViewMode::Details && s.settings.expandable_folders {
        !pane.expand.expanded.contains(&key)
    } else {
        false
    };
    if !eligible {
        s.spring_load = None;
        return;
    }
    let moves = pane.moves;
    if s.spring_load.as_ref().is_some_and(|sl| sl.pane == p && sl.moves == moves && sl.key == key) {
        return;
    }
    let now = tx.clock();
    s.spring_load = Some(crate::expand::SpringLoad { pane: p, moves, key, hovered_since: now });
    tx.wake_at(now + SPRING_LOAD_DELAY_SECS + 0.02);
}

/// A file drag came over (`over`) or left the folder row `row`, going to `to`: lit where the
/// drop would do something, as a pane is.
pub(crate) fn folder_drop_hover(s: &mut State, row: DropRow, to: Option<&Location>, over: bool, tx: &mut Tx) {
    let plan = over.then(|| folder_drop_plan(s, to, tx.drag_paths().unwrap_or_default(), tx.drag_mods(), tx.drag_operations()));
    if plan.is_some_and(|plan| !matches!(plan, DropPlan::Refuse(_))) {
        s.drop_row = Some(row.clone());
        update_spring_load(s, Some(row), tx);
    } else {
        if s.drop_row.as_ref() == Some(&row) {
            s.drop_row = None;
        }
        if matches!(&row, DropRow::List(p, k) if s.spring_load.as_ref().is_some_and(|sl| sl.pane == *p && sl.key == *k)) {
            s.spring_load = None;
        }
    }
    drop_note(s, plan);
}

pub(crate) fn silent_drop_refuse(s: &mut State, row: DropRow) {
    if s.drop_row.as_ref() == Some(&row) {
        s.drop_row = None;
    }
    if matches!(&row, DropRow::List(p, k) if s.spring_load.as_ref().is_some_and(|sl| sl.pane == *p && sl.key == *k)) {
        s.spring_load = None;
    }
    if let Some(note) = s.drop_note.take()
        && s.status == note
    {
        s.status.clear();
    }
}

/// The key of the line of pane `p`'s tree, or the id of the folder of its list, that a file
/// drag is over: for the rows' version, so the lit row is drawn again.
pub(crate) fn drop_row_of(s: &State, p: usize, list: bool) -> Option<&str> {
    match &s.drop_row {
        Some(DropRow::Tree(q, key)) if *q == p && !list => Some(key),
        Some(DropRow::List(q, id)) if *q == p && list => Some(id),
        _ => None,
    }
}

/// The folder pane `p` shows, by the name the drop words give it: its last step.
pub(crate) fn drop_place_name(s: &State, p: usize) -> String {
    drop_place_name_for(s, &s.panes[p].loc, &s.panes[p].title())
}

fn drop_place_name_for(s: &State, loc: &Location, fallback: &str) -> String {
    match loc {
        Location::Local(dir) => match dir.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            None => s.drive_names.get(dir).cloned().unwrap_or_else(|| dir.display().to_string()),
        },
        Location::Drive { space, path, .. } => match (path.last(), space) {
            (Some((_, name)), _) => name.clone(),
            (None, Space::Shared { name, .. }) => name.clone(),
            (None, other) => other.label().to_string(),
        },
        Location::Server { server, path, .. } => path.last().cloned().unwrap_or_else(|| server.name.clone()),
        Location::Mock(segs) => segs.last().cloned().unwrap_or_else(|| t!("common.my_drive").into()),
        _ => fallback.to_string(),
    }
}

fn miller_col_loc(s: &State, p: usize, col_idx: usize) -> Option<&Location> {
    if let Some(col) = s.panes[p].miller.cols.get(col_idx) {
        Some(&col.loc)
    } else if col_idx == 0 && s.panes[p].miller.cols.is_empty() {
        Some(&s.panes[p].loc)
    } else {
        None
    }
}

fn miller_col_plan(
    s: &State,
    p: usize,
    col_idx: usize,
    files: &[PathBuf],
    mods: Mods,
    offered: rune::DragOperations,
) -> DropPlan {
    let Some(loc) = miller_col_loc(s, p, col_idx) else {
        return DropPlan::Refuse(None);
    };
    if is_same_source_folder(s, p, loc, files) {
        return DropPlan::Refuse(None);
    }
    drop_plan_to(s, loc, files, mods, offered)
}

/// `El::drop_feedback` targeting Miller column `col_idx` of pane `p` directly (not `active_col`).
pub(crate) fn miller_col_feedback(
    s: &State,
    p: usize,
    col_idx: usize,
    info: &rune::DropInfo<'_>,
) -> rune::DropFeedback {
    let plan = miller_col_plan(s, p, col_idx, info.paths(), info.mods(), info.allowed());
    feedback_of(plan, || {
        miller_col_loc(s, p, col_idx)
            .map(|loc| drop_place_name_for(s, loc, &s.panes[p].title()))
            .unwrap_or_else(|| drop_place_name(s, p))
    })
}

/// `El::on_drop_hover` / `on_drop_move` targeting Miller column `col_idx` of pane `p` directly.
pub(crate) fn miller_col_drop_hover(s: &mut State, p: usize, col_idx: usize, over: bool, tx: &mut Tx) {
    let paths = tx.drag_paths().unwrap_or_default();
    let plan = over.then(|| miller_col_plan(s, p, col_idx, paths, tx.drag_mods(), tx.drag_operations()));
    s.panes[p].drop_over = plan.is_some_and(|plan| !matches!(plan, DropPlan::Refuse(_)));
    if !over
        && s.spring_load
            .as_ref()
            .is_some_and(|sl| sl.pane == p && parse_miller_spring_key(&sl.key).is_some_and(|(ci, _)| ci == col_idx))
    {
        s.spring_load = None;
    }
    drop_note(s, plan);
}

/// `El::on_drop_files` targeting Miller column `col_idx` of pane `p` directly (not `active_col`).
pub(crate) fn miller_col_dropped(
    s: &mut State,
    p: usize,
    col_idx: usize,
    files: &[PathBuf],
    mods: Mods,
    offered: rune::DragOperations,
    op: Option<rune::DragOperation>,
) {
    let Some(to) = miller_col_loc(s, p, col_idx).cloned() else {
        return;
    };
    let back = is_same_source_folder(s, p, &to, files);
    let plan = if back { DropPlan::Refuse(None) } else { landing_plan(s, Some(&to), files, mods, offered, op) };
    dropped_into(s, p, to, files, plan);
}

/// `El::on_drop_files` of pane `p`, with the keys held as the files are let go, what their
/// source allows and the operation the drag reported: [`landing_plan`] for the pane's folder,
/// nothing back on the pane the drag came from.
pub(crate) fn dropped(s: &mut State, p: usize, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, op: Option<rune::DragOperation>) {
    let to = s.panes[p].loc.clone();
    let back = is_same_source_folder(s, p, &to, files);
    let plan = if back { DropPlan::Refuse(None) } else { landing_plan(s, Some(&to), files, mods, offered, op) };
    dropped_into(s, p, to, files, plan);
}

/// Files let go over the folder `to` in pane `p`: the one it shows, or one of its tree's or
/// list's (the folder the drag came from included), doing what `plan` says for `to`. The plan
/// is made again as they land, not taken from the feedback offered: the list or tree may have
/// scrolled under a pointer held still since, bringing another folder under it.
pub(crate) fn dropped_into(s: &mut State, p: usize, to: Location, files: &[PathBuf], plan: DropPlan) {
    s.spring_load = None;
    s.drop_row = None;
    let ours = s.last_drag.take().filter(|(_, paths)| paths.as_slice() == files);
    let moving = match plan {
        DropPlan::Refuse(_) => {
            // The drag's end may have come first and said the files moved or were copied (see
            // `ui::wire_entry_interactions`): nothing was.
            if [t!("common.drag_ended_moved"), t!("ui.drag_ended_copied")].contains(&s.status.as_str()) {
                s.status.clear();
            }
            return;
        }
        DropPlan::Move | DropPlan::Upload { remove: true } => true,
        DropPlan::Copy | DropPlan::Upload { remove: false } => false,
    };
    // A move leaves the folders the files came from: they're read again with this one.
    let mut reload_from: Vec<Location> = ours.map(|(from, _)| s.panes[from].loc.clone()).into_iter().collect();
    if moving {
        for parent in files.iter().filter_map(|f| f.parent()) {
            let at = Location::Local(parent.to_path_buf());
            if !reload_from.contains(&at) {
                reload_from.push(at);
            }
        }
    }
    s.active = p;
    let loc = to;
    let reload = std::iter::once(loc.clone()).chain(reload_from.into_iter().filter(|l| moving && *l != loc)).collect::<Vec<_>>();
    let (mut done, mut skipped) = (0, 0);
    match &loc {
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => {
            s.status = t!("main.search_results_arent_a_folder_drop_the").into();
            return;
        }
        Location::Local(dir) if network::is_server(dir) => {
            s.status = t!("main.these_are_the_computers_shared").into();
            return;
        }
        Location::Computer => {
            s.status = t!("main.these_are_the_computers_disks").into();
            return;
        }
        Location::Server { .. } => {
            let real: Vec<PathBuf> = files.iter().filter(|f| !f.starts_with(&s.temp)).cloned().collect();
            if real.is_empty() {
                s.status = nothing_to_upload();
                return;
            }
            servers::upload(s, real, &loc, moving, reload);
            return;
        }
        Location::Drive { .. } => {
            // Files and folders from Explorer (or the other pane) go up to this Drive folder;
            // the simulated drive's items are placeholders in the temp folder and stay out.
            let real: Vec<PathBuf> = files.iter().filter(|f| !f.starts_with(&s.temp)).cloned().collect();
            if real.is_empty() {
                s.status = nothing_to_upload();
                return;
            }
            let left_out = files.len() - real.len();
            actions::upload(s, real, &loc, moving, reload);
            if left_out > 0 {
                s.status = tr!("main.items_of_the_simulated_drive_arent_uploaded", left_out);
            }
            return;
        }
        Location::Local(dir) => {
            // Files and folders from Explorer (or the other pane) copy, or move with Shift, in
            // the background with a bar; collisions prompt the user just like Copiar + Colar.
            let sources: Vec<PathBuf> = files.iter().filter(|f| f.parent() != Some(dir.as_path())).cloned().collect();
            if !sources.is_empty() {
                let op = if moving { transfers::Op::Move } else { transfers::Op::Copy };
                actions::local_transfer(s, op, sources, dir.clone(), reload, None);
            }
            return;
        }
        Location::Mock(segs) => {
            for f in files {
                let Some(name) = f.file_name() else { continue };
                let meta = std::fs::metadata(f).ok();
                let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
                let name = name.to_string_lossy().into_owned();
                let entry = Entry {
                    id: name.clone(),
                    name,
                    is_dir,
                    size: if is_dir { None } else { meta.as_ref().map(|m| m.len()) },
                    modified: Some(SystemTime::now()),
                    target: None,
                    mime: None,
                    md5: None,
                    starred: false,
                    drive_origin: None,
                };
                if s.mock.add(segs, entry) { done += 1 } else { skipped += 1 }
            }
        }
    }
    s.status = tr!("main.uploaded_simulated_done_skipped_already", done, skipped);
    for q in 0..MAX_PANES {
        if s.panes[q].loc == loc {
            load(s, q);
        }
    }
}

/// Files dropped on a server or Drive folder that are only the simulated drive's placeholders.
pub(crate) fn nothing_to_upload() -> String {
    t!("main.nothing_to_upload_drag_files").into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir,
            size: (!is_dir).then_some(12),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    #[test]
    fn dragged_ids_and_groups_omit_descendants_when_ancestor_is_selected() {
        let mut s = State::placeholder();
        s.settings.expandable_folders = true;
        let root = PathBuf::from(if cfg!(windows) { r"C:\Root" } else { "/root" });
        let alpha = root.join("Alpha");
        let root_loc = Location::Local(root);
        let alpha_loc = Location::Local(alpha);

        let pane = &mut s.panes[0];
        pane.view_mode = model::ViewMode::Details;
        pane.loc = root_loc.clone();
        pane.entries = vec![mk_entry("Alpha", true), mk_entry("top.txt", false)];
        pane.expand.expanded.insert("Alpha".into());
        pane.expand.nodes.insert(
            "Alpha".into(),
            crate::expand::ChildState::Ready {
                loc: alpha_loc,
                entries: vec![mk_entry("child.txt", false)],
                folder_time: None,
            },
        );
        crate::expand::rebuild_pane(&mut s, 0);

        let child_key = crate::expand::child_key("Alpha", "child.txt");
        s.panes[0].selected = ["Alpha".to_string(), child_key.clone(), "top.txt".to_string()].into();

        let ids = dragged_ids(&s.panes[0], "Alpha");
        assert_eq!(ids, vec!["Alpha".to_string(), "top.txt".to_string()]);

        let raw_with_descendant = vec!["Alpha".to_string(), child_key, "top.txt".to_string()];
        let groups = dragged_groups_for(&s, 0, &raw_with_descendant);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, root_loc);
        let names: Vec<&str> = groups[0].1.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "top.txt"]);
    }

    #[test]
    fn into_itself_blocks_crypt_destination_and_case_folded_local() {
        use openexplorer_remote::{Protocol, Server};

        let mut s = State::placeholder();
        let base = Server {
            id: "base-nas".into(),
            name: "NAS".into(),
            protocol: Protocol::Sftp,
            brand: None,
            host: "127.0.0.1".into(),
            port: 22,
            user: "u".into(),
            root: "/srv".into(),
            key: None,
            host_key: None,
            cert: None,
            connections: 4,
            implicit: false,
            base_id: String::new(),
            base_path: Vec::new(),
            base: None,
        };
        let crypt = Server {
            id: "crypt-vault".into(),
            name: "Vault".into(),
            protocol: Protocol::Crypt,
            base_id: base.id.clone(),
            base_path: vec!["Docs".into(), "Vault".into()],
            base: Some(Box::new(base.clone())),
            ..base.clone()
        };
        s.panes[0].loc = Location::Server { server: Box::new(base.clone()), path: Vec::new(), find: None };
        s.panes[0].entries = vec![mk_entry("Docs", true), mk_entry("readme.txt", false)];
        let crypt_dest = Location::Server { server: Box::new(crypt), path: vec!["Sub".into()], find: None };

        let dir_ids: std::collections::HashSet<&str> = ["Docs"].into();
        assert!(into_itself(&s, 0, &dir_ids, &crypt_dest), "ancestor dir into nested crypt must be refused");
        let file_ids: std::collections::HashSet<&str> = ["readme.txt"].into();
        assert!(!into_itself(&s, 0, &file_ids, &crypt_dest), "non-dir file is not into_itself");

        if ops::IGNORES_CASE {
            let (root, sub, sibling) = if cfg!(windows) {
                (PathBuf::from(r"C:\Projects"), PathBuf::from(r"c:\projects\alpha\sub"), PathBuf::from(r"c:\projects\alphabet"))
            } else {
                (PathBuf::from("/Projects"), PathBuf::from("/projects/alpha/sub"), PathBuf::from("/projects/alphabet"))
            };
            s.panes[0].loc = Location::Local(root);
            s.panes[0].entries = vec![mk_entry("Alpha", true)];
            let ids: std::collections::HashSet<&str> = ["Alpha"].into();
            assert!(into_itself(&s, 0, &ids, &Location::Local(sub)));
            assert!(!into_itself(&s, 0, &ids, &Location::Local(sibling)));
        }
    }
}

