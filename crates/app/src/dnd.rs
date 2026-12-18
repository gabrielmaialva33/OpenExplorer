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
    servers, transfers, tree,
};
#[cfg(windows)]
use crate::{Msg, dragout, dragwheel, ops, relay};


/// The ids a drag that started on `id` carries: the selection if `id` is in it, else `id`.
pub(crate) fn dragged_ids(pane: &Pane, id: &str) -> Vec<String> {
    if pane.selected.contains(id) {
        pane.entries.iter().filter(|e| pane.selected.contains(&e.id)).map(|e| e.id.clone()).collect()
    } else {
        vec![id.to_string()]
    }
}

pub(crate) fn drag_item(s: &State, p: usize, id: &str) -> Option<DragItem> {
    // Drive and server items go out as virtual files through a drag of our own; Rune's needs
    // files on disk.
    #[cfg(windows)]
    if matches!(s.panes[p].loc, Location::Drive { .. } | Location::Server { .. }) {
        start_drive_drag(s, p, dragged_ids(&s.panes[p], id));
        return None;
    }
    let paths = paths_for(s, p, &dragged_ids(&s.panes[p], id), true);
    if paths.is_empty() {
        return None;
    }
    let item = paths.into_iter().fold(DragItem::new(), DragItem::file).within_app();
    // Real files may move: with Shift into the other pane, or as Explorer decides (into the
    // Recycle Bin, a folder on the same disk). The simulated drive's placeholders only copy.
    Some(if matches!(s.panes[p].loc, Location::Local(_) | Location::Found(_)) { item.allow_move() } else { item })
}

/// Files on disk for the dragged entries, written first when `materialize` is set; without it
/// this only names the paths. Simulated files become small placeholder files in the temp
/// folder. Drive items have none: they're dragged as virtual files (see [`start_drive_drag`]).
pub(crate) fn paths_for(s: &State, p: usize, ids: &[String], materialize: bool) -> Vec<PathBuf> {
    let pane = &s.panes[p];
    match &pane.loc {
        Location::Local(_) | Location::Found(_) => ids.iter().filter_map(|id| pane.entry(id)).filter_map(|e| pane.loc.local_path(e)).collect(),
        // The disks themselves don't drag.
        Location::Computer | Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => Vec::new(),
        Location::Mock(segs) => {
            let dir = s.temp.join(if segs.is_empty() { "Meu Drive".to_string() } else { segs.join("_") });
            if materialize && std::fs::create_dir_all(&dir).is_err() {
                return Vec::new();
            }
            ids.iter()
                .filter_map(|id| {
                    let e = pane.entry(id)?;
                    let path = dir.join(&e.name);
                    let ok = if !materialize {
                        true
                    } else if e.is_dir {
                        std::fs::create_dir_all(&path).is_ok()
                    } else {
                        path.exists() || std::fs::write(&path, format!("Arquivo simulado: {}/{}\n", pane.title(), e.name)).is_ok()
                    };
                    ok.then_some(path)
                })
                .collect()
        }
    }
}

/// Starts dragging the Drive (or server) items `ids` of pane `p` out as virtual files (see
/// [`dragout`]): nothing is fetched until the drop, so any number and size of files and folders
/// go.
#[cfg(windows)]
pub(crate) fn start_drive_drag(s: &State, p: usize, ids: Vec<String>) {
    let pane = &s.panes[p];
    let items: Vec<&Entry> = ids.iter().filter_map(|id| pane.entry(id)).collect();
    if items.is_empty() {
        return;
    }
    let source: Arc<dyn dragout::Files> = match &pane.loc {
        Location::Drive { email, .. } => {
            let Some(drive) = s.drives.get(email).cloned() else { return };
            Arc::new(dragout::DriveSource { drive, files: items.iter().map(|e| actions::drive_file(e)).collect() })
        }
        Location::DriveSearch(_) => {
            let Some(first_email) = items.first().and_then(|e| actions::item_account(&pane.loc, e)) else { return };
            if !items.iter().all(|e| actions::item_account(&pane.loc, e) == Some(first_email)) {
                return;
            }
            let Some(drive) = s.drives.get(first_email).cloned() else { return };
            Arc::new(dragout::DriveSource { drive, files: items.iter().map(|e| actions::drive_file(e)).collect() })
        }
        Location::Server { server, .. } => {
            let top = items.iter().filter_map(|e| servers::path_of(&pane.loc, e).map(|path| (path, (*e).clone()))).collect();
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
        *s.drive_map.borrow_mut() = Some(DriveMap { from: p, ids: ids.clone(), shown: shown_key(s), map: drop_map(s, p, &ids) });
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
            let _ = out.send(Msg::DragEnded { from: p, ids, ended });
            if let Some(w) = &wake {
                w();
            }
        }),
    );
}

/// A drag of Drive or server items ended: let go over a pane, or a folder of a pane's tree or
/// list (its own pane's included), they land where [`drop_map`] says, as the pointer said:
/// moved within one place (see [`actions::moves_in_place`]) as Recortar + Colar would, copied
/// between places or with Ctrl, as the arrows between the panes copy. Let go over another
/// app, that app is pulling them.
#[cfg(windows)]
pub(crate) fn drive_drag_ended(s: &mut State, from: usize, ids: Vec<String>, ended: dragout::Ended) {
    // What it scrolled stops with it, and the map its pointer read.
    s.autoscroll = None;
    dragwheel::stop();
    s.drive_map.borrow_mut().take();
    match ended {
        dragout::Ended::InApp { at, copy } => {
            // Procurar pasta's window has a pane of its own; let go there, the point is in that
            // window, not over the main window's panes.
            if from == PICKER_PANE {
                return;
            }
            match drop_map(s, from, &ids).at(at, copy) {
                Landing::Stay => {}
                Landing::Refused(why) => {
                    if let Some(why) = why {
                        s.status = why;
                    }
                }
                Landing::Into { pane, to, moves } => {
                    s.panes[from].selected = ids.into_iter().collect();
                    s.active = pane;
                    if moves {
                        actions::move_into(s, from, to)
                    } else {
                        actions::copy_into(s, from, to)
                    }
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
            if let Some(waker) = &s.waker {
                dragwheel::start(&s.outbox, waker);
            }
        }
        None => {
            s.autoscroll = None;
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
        let on_list = || {
            let (watch, flow, width, items) = &pane.list;
            let (x, y) = watch.content_at(at)?;
            items.get(flow.item_at([x, y - flow.header], items.len(), *width)?)?.as_ref()
        };
        match on_tree.or_else(on_list).unwrap_or(&pane.folder) {
            Spot::Stay => Landing::Stay,
            Spot::Refused(why) => Landing::Refused(why.clone()),
            Spot::Into { same: true, .. } if !copy => Landing::Stay,
            Spot::Into { to, moves, .. } => Landing::Into { pane: pane.p, to: to.clone(), moves: *moves && !copy },
        }
    }
}

/// The map a drag of Drive or server items under way reads (see `State::drive_map`), and what
/// the panes showed when it was made.
pub(crate) struct DriveMap {
    pub(crate) from: usize,
    pub(crate) ids: Vec<String>,
    pub(crate) shown: ShownKey,
    pub(crate) map: DropMap,
}

/// What the drop map depends on: the tree's lines and, for each shown pane, its folder, its
/// listing, its view and whether its tree shows.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ShownKey {
    tree: u64,
    panes: Vec<(u64, u64, model::ViewMode, bool, bool)>,
}

pub(crate) fn shown_key(s: &State) -> ShownKey {
    let panes = (0..s.settings.pane_layout.count()).map(|q| (s.panes[q].moves, s.panes[q].version, s.panes[q].view_mode, s.show_tree[q], s.tabs[q].is_picker())).collect();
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
        drag.map = drop_map(s, drag.from, &drag.ids);
        drag.shown = shown;
    }
}

/// [`DropMap`] for a drag of the items `ids` of pane `from`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn drop_map(s: &State, from: usize, ids: &[String]) -> DropMap {
    let source = &s.panes[from].loc;
    let ids: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let spot = |to: &Location| -> Spot {
        // Lixeira's items, the shared drives themselves: nothing copies them (`copy_into`).
        if !actions::items_editable(source) {
            return Spot::Refused(Some(t!("actions.cant_copy_from_here").into()));
        }
        if !actions::editable(to) {
            return Spot::Refused(Some(actions::why_not(to)));
        }
        if into_itself(s, from, &ids, to) {
            return Spot::Refused(Some(format!("{}.", t!("main.a_folder_cant_go_into"))));
        }
        let moves = actions::cuttable(source) && actions::moves_in_place(s, source, to);
        Spot::Into { to: to.clone(), moves, same: same_folder(source, to) }
    };
    let panes = (0..s.settings.pane_layout.count())
        .filter(|&q| !s.tabs[q].is_picker())
        .map(|q| {
            let pane = &s.panes[q];
            let folder = if q == from { Spot::Stay } else { spot(&pane.loc) };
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
            let items = pane.entries.iter().map(|e| (e.is_dir && !(q == from && ids.contains(e.id.as_str()))).then(|| spot(&encrypted::opened(s, folder_in(&pane.loc, e))))).collect();
            let list = (s.edges[q].list.clone(), s.views[q].flow.get(), s.layout.columns[q].iter().sum(), items);
            PaneSpots { p: q, rect: s.pane_rects[q], folder, tree, list }
        })
        .collect();
    DropMap { panes }
}

/// Whether `dest` is one of the items `ids` of pane `from`, or inside one: a folder dragged
/// onto its own row of the tree, or a row under it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn into_itself(s: &State, from: usize, ids: &std::collections::HashSet<&str>, dest: &Location) -> bool {
    let pane = &s.panes[from];
    match dest {
        Location::Drive { space, path, .. } => {
            let shared = match space {
                Space::Shared { id, .. } => Some(id),
                _ => None,
            };
            shared.into_iter().chain(path.iter().map(|(id, _)| id)).any(|id| ids.contains(id.as_str()))
        }
        Location::Server { server, path, .. } => match &pane.loc {
            Location::Server { server: source, .. } if source.id == server.id => {
                ids.iter().filter_map(|id| pane.entry(id)).any(|e| path.starts_with(&servers::segs_of(&pane.loc, e)))
            }
            _ => false,
        },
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
        return true;
    }
    false
}

/// The folder row at `at` (window points) in pane `p`: a line of its tree, or a folder of its
/// list.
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
    let e = &s.panes[p].entries[list_item_at(s, p, at)?];
    e.is_dir.then(|| DropRow::List(p, e.id.clone()))
}

/// The item of pane `p`'s list at `at` (window points), as its view lays them out.
pub(crate) fn list_item_at(s: &State, p: usize, at: (f32, f32)) -> Option<usize> {
    let (x, y) = s.edges[p].list.content_at(at)?;
    let flow = s.views[p].flow.get();
    flow.item_at([x, y - flow.header], s.panes[p].entries.len(), s.layout.columns[p].iter().sum())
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

/// Explorer's rule: a folder on the same disk moves, another disk or a cloud copies, Shift
/// moves and Ctrl copies. Only a drag that started in this app may move: Rune answers another
/// app's drag that its files moved, and that app may then delete them at once, before the move
/// here has run. Another app's files are copied, Shift or not.
pub(crate) fn drop_plan(s: &State, p: usize, files: &[PathBuf], mods: Mods, offered: rune::DragOperations) -> DropPlan {
    // Back onto the pane it came from: nothing. Onto a folder of that pane's tree it goes.
    if s.last_drag.as_ref().is_some_and(|(from, paths)| *from == p && paths.as_slice() == files) {
        return DropPlan::Refuse(None);
    }
    drop_plan_to(s, &s.panes[p].loc, files, mods, offered)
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
        Location::Local(dir) if files.iter().any(|f| dir.starts_with(f)) => {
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

/// A file drag came over (`over`) or left the folder row `row`, going to `to`: lit where the
/// drop would do something, as a pane is.
pub(crate) fn folder_drop_hover(s: &mut State, row: DropRow, to: Option<&Location>, over: bool, tx: &Tx) {
    let plan = over.then(|| folder_drop_plan(s, to, tx.drag_paths().unwrap_or_default(), tx.drag_mods(), tx.drag_operations()));
    if plan.is_some_and(|plan| !matches!(plan, DropPlan::Refuse(_))) {
        s.drop_row = Some(row);
    } else if s.drop_row.as_ref() == Some(&row) {
        s.drop_row = None;
    }
    drop_note(s, plan);
}

pub(crate) fn silent_drop_refuse(s: &mut State, row: DropRow) {
    if s.drop_row.as_ref() == Some(&row) {
        s.drop_row = None;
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
    match &s.panes[p].loc {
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
        _ => s.panes[p].title(),
    }
}

/// `El::on_drop_files` of pane `p`, with the keys held as the files are let go, what their
/// source allows and the operation the drag reported: [`landing_plan`] for the pane's folder,
/// nothing back on the pane the drag came from.
pub(crate) fn dropped(s: &mut State, p: usize, files: &[PathBuf], mods: Mods, offered: rune::DragOperations, op: Option<rune::DragOperation>) {
    let back = s.last_drag.as_ref().is_some_and(|(from, paths)| *from == p && paths.as_slice() == files);
    let to = s.panes[p].loc.clone();
    let plan = if back { DropPlan::Refuse(None) } else { landing_plan(s, Some(&to), files, mods, offered, op) };
    dropped_into(s, p, to, files, plan);
}

/// Files let go over the folder `to` in pane `p`: the one it shows, or one of its tree's or
/// list's (the folder the drag came from included), doing what `plan` says for `to`. The plan
/// is made again as they land, not taken from the feedback offered: the list or tree may have
/// scrolled under a pointer held still since, bringing another folder under it.
pub(crate) fn dropped_into(s: &mut State, p: usize, to: Location, files: &[PathBuf], plan: DropPlan) {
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

