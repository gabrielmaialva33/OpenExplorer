use super::*;

// ---------------------------------------------------------------------------------------------
// File list

/// The grip on a column's right edge, as in Windows Explorer: it moves with the pointer,
/// resizing that column and carrying the columns after it along. A double click puts the column
/// back to its default width.
fn col_grip(k: &Kit, p: usize, i: usize, edge: f32) -> El {
    grip(k, &format!("grip-{i}"), edge, 24.0, move |s| &mut s.layout.columns[p][i], layout::COLS[i], move |w| clamp_col(i, w))
}

/// A column grip at `edge` over a header `height` tall, changing the width `size` picks.
pub(crate) fn grip(k: &Kit, key: &str, edge: f32, height: f32, size: impl Fn(&mut State) -> &mut f32 + 'static, default: f32, clamp: impl Fn(f32) -> f32 + 'static) -> El {
    el().key(key.to_string())
        .role("separator")
        .label(t!("ui.drag_to_change_the_columns"))
        .absolute(edge - 4.0, 0.0)
        .w(8.0)
        .h(height)
        .cursor(Cursor::ResizeColumn)
        .hover(k.alpha(k.c.border_focus, 0.35))
        .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| {
            let step = d.dx;
            if resize(d, step, size(s), default, &clamp) {
                s.layout.save();
            }
        })
}

/// The app's overlay scroll bar style used inside modals and auxiliary windows.
pub(crate) fn bar_style(k: &Kit) -> rune_kit::ScrollBarStyle {
    rune_kit::ScrollBarStyle::from_kit(k).thumb(k.alpha(k.c.text_base, 0.3)).thumb_hover(k.alpha(k.c.text_base, 0.5)).width(8.0).hover_width(10.0)
}
/// The scroll view of pane `p`'s file list.
pub(crate) fn list_key(p: usize) -> String {
    format!("viewport-{p}")
}

/// The file list's column header, stuck to the top of its viewport.
pub(crate) const HEADER_H: f32 = crate::lasso::HEADER_H;

/// The words of the search whose results `loc` lists, folded as the search folds them; none
/// for a folder.
fn searched_words(loc: &Location) -> Vec<Vec<u8>> {
    let text = match loc {
        Location::Found(f) => &f.text,
        Location::Server { find: Some(text), .. } => text,
        Location::Drive { space: Space::Search(q), path, .. } if path.is_empty() => &q.text,
        Location::DriveSearch(q) => &q.text,
        _ => return Vec::new(),
    };
    crate::finder::words(text)
}

/// The rectangle a lasso in pane `p` draws, in the list's content (so it scrolls with the
/// rows), cut to what the viewport shows. Also draws the smooth fade-out on release.
fn lasso_rect(s: &State, k: &Kit, p: usize) -> Option<El> {
    let view = &s.views[p];
    let scroll = view.scroll.get();
    let (rect, alpha) = if let Some(l) = s.lasso.as_ref().filter(|l| l.pane == p && l.moved) {
        (l.rect(scroll), 1.0)
    } else {
        let fade = s.lasso_fade.filter(|f| f.pane == p)?;
        let a = fade.opacity(s.now);
        if a <= 0.01 {
            return None;
        }
        (fade.rect, a)
    };
    let [x0, y0, x1, y1] = rect;
    // Before the first layout says how big the viewport is, nothing is cut.
    let known = |size: f32, minus: f32| if size > 0.0 { (size - minus).max(0.0) } else { f32::MAX / 4.0 };
    let (left, right) = (scroll.x, scroll.x + known(view.rect[2], 0.0));
    let (top, bottom) = (scroll.y, scroll.y + known(scroll.h, HEADER_H));
    let (x0, x1) = (x0.clamp(left, right), x1.clamp(left, right));
    let (y0, y1) = (y0.clamp(top, bottom), y1.clamp(top, bottom));
    Some(
        el().key("lasso")
            .absolute(x0, HEADER_H + y0)
            .size(x1 - x0, y1 - y0)
            .radius(2.0)
            .fill(k.alpha(k.c.text_accent, 0.14 * alpha))
            .border(1.0, k.alpha(k.c.text_accent, 0.7 * alpha)),
    )
}

pub(super) const GRID_GAP: f32 = 8.0;
const GRID_PAD: f32 = 8.0;
pub(super) const LIST_COL_W: f32 = 230.0;
pub(super) const LIST_COL_GAP: f32 = 8.0;
pub(super) const LIST_HORIZ_MAX: usize = 2000;
/// List's columns built past each side of those in sight, so a scroll of a column or two needs
/// no view.
const LIST_SPARE_COLS: usize = 2;

pub(super) fn grid_columns_for(viewport_w: f32, tile_w: f32) -> usize {
    let avail = (viewport_w - 2.0 * GRID_PAD + GRID_GAP).max(tile_w + GRID_GAP);
    (avail / (tile_w + GRID_GAP)).floor().max(1.0) as usize
}

pub(super) fn list_rows_for(viewport_h: f32) -> usize {
    ((viewport_h - 8.0) / ROW_H).floor().max(1.0) as usize
}

/// Folder `e` of pane `p`'s list takes a file drag let go on it, into the folder a double click
/// opens, as Explorer's folders do; anywhere else on the list the drag lands in the folder the
/// pane shows. Lit with `lit` (fill, edge) while it's the drop's target. A folder being dragged
/// passes its own drag on to the pane.
/// The height of a group's name over Este Computador's tiles.
const TILES_HEAD_H: f32 = 30.0;
/// How thick a tile's capacity bar is.
const TILE_BAR_H: f32 = 9.0;

/// A group's name over Este Computador's tiles: Devices and drives, Clouds.
fn tiles_head(k: &Kit, key: &str, label: &str) -> El {
    row().key(key.to_string()).w_full().h(TILES_HEAD_H).px(GRID_PAD + 4.0).center_y().child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_muted))
}

/// One of Este Computador's disks as Explorer shows it: its icon, its name, a bar of the space
/// in use and "X free of Y" under it.
fn disk_tile(s: &State, k: &Kit, p: usize, e: &crate::model::Entry) -> El {
    let pane = &s.panes[p];
    let (tile_w, tile_h, icon_size) = ViewMode::Tiles.tile_metrics();
    let is_sel = pane.selected.contains(&e.id);
    let space = s.disk_space.get(Path::new(&e.id)).copied();
    let words = space.map(|sp| tr!("common.free_free_of_total", free = format_size(sp.free), total = whole_size(sp.total)));
    let mut tile = row()
        .key(row_key(&e.id))
        .role("row")
        .label(e.name.clone())
        .focus_selected(is_sel)
        .w(tile_w)
        .h(tile_h)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .radius(k.radius.sm)
        .clip_soft(k.radius.sm);
    tile = if is_sel { tile.fill(selection_fill(k)) } else { tile.hover(k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.05 })) };
    if s.active == p && !is_sel && pane.cursor.as_deref() == Some(e.id.as_str()) {
        tile = tile.outline(1.0, -1.0, k.c.border_focus);
    }
    // Not `shown`: the `/` in "Local Disk (/)" is a path.
    let mut about = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(text(e.name.clone()).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0))
        .child(capacity_bar(k, space.map(|sp| sp.used()), TILE_BAR_H));
    if let Some(words) = words {
        about = about.child(text(words).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0));
    }
    tile.child(entry_icon(s, &pane.loc, e, icon_size)).child(about)
}

/// Este Computador's Clouds: each account shown in Drives (see [`crate::tree::DrivesShown`]),
/// as a disk tile is, its quota in the bar where its service reports one and the hub's words
/// where it doesn't. A press opens the account. Not items of the pane: nothing selects, copies
/// or drops on them.
fn cloud_tiles(s: &State, k: &Kit, p: usize, cols: usize) -> Option<El> {
    let (tile_w, tile_h, icon_size) = ViewMode::Tiles.tile_metrics();
    let cards: Vec<HubCard> = hub_cards(s).into_iter().filter(|c| s.drives_shown.shows(&c.key)).collect();
    if cards.is_empty() {
        return None;
    }
    let mut out = col().key("clouds").w_full().pb(2.0 * GRID_PAD).child(tiles_head(k, "clouds-head", t!("ui.clouds")));
    for (n, chunk) in cards.chunks(cols.max(1)).enumerate() {
        let mut line = row().key(format!("cr-{n}")).w_full().h(tile_h + GRID_GAP).px(GRID_PAD).gap(GRID_GAP).items_start();
        for c in chunk {
            let title = format!("{} · {}", c.drive_name, c.email_or_addr);
            let (used, words) = match &c.quota {
                HubQuota::Known { total, free, used_frac, .. } => (Some(Some(*used_frac)), tr!("common.free_free_of_total", free = format_size(*free), total = whole_size(*total))),
                HubQuota::UnlimitedUsed { used, .. } => (None, tr!("ui.size_used_unlimited", size = format_size(*used))),
                HubQuota::Loading => (Some(None), String::new()),
                HubQuota::Info(info) => (None, info.clone()),
            };
            let mut about = col().grow(1.0).min_w(0.0).gap(4.0).child(text(title.clone()).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).help_when_truncated(title.clone()));
            if let Some(used) = used {
                about = about.child(capacity_bar(k, used, TILE_BAR_H));
            }
            if !words.is_empty() {
                about = about.child(text(words).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0));
            }
            let to = c.open_loc.clone();
            line = line.child(
                row()
                    .key(format!("cloud:{}", c.key))
                    .role("button")
                    .label(title)
                    .w(tile_w)
                    .h(tile_h)
                    .px(8.0)
                    .gap(10.0)
                    .center_y()
                    .radius(k.radius.sm)
                    .hover(k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.05 }))
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| navigate(s, p, to.clone()))
                    .child(row().size(icon_size, icon_size).center().child(icon(c.provider.icon(), icon_size - 10.0)))
                    .child(about),
            );
        }
        out = out.child(line);
    }
    Some(out)
}

fn folder_drop(el: El, s: &State, p: usize, e: &crate::model::Entry, lit: (Color, Color)) -> El {
    folder_drop_at(el, s, p, &s.panes[p].loc, &e.id, e, lit)
}

fn folder_drop_at(
    el: El,
    s: &State,
    p: usize,
    parent_loc: &Location,
    row_id: &str,
    e: &crate::model::Entry,
    lit: (Color, Color),
) -> El {
    if !e.is_dir {
        return el;
    }
    // The folder holding an encrypted folder takes it into the encrypted folder, never beside it.
    let to = crate::encrypted::opened(s, crate::folder_in(parent_loc, e));
    let el = if crate::drop_row_of(s, p, true) == Some(row_id) { el.fill(lit.0).outline(1.5, -1.5, lit.1) } else { el };
    let (drop_to, feedback_to, hover_to, move_to) = (to.clone(), to.clone(), to.clone(), to.clone());
    let (name, id, move_id, own) = (shown(&e.name), row_id.to_string(), row_id.to_string(), std::ffi::OsString::from(&e.name));
    el.on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| {
        let plan = crate::landing_plan(s, Some(&drop_to), files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation());
        crate::dropped_into(s, p, drop_to.clone(), files, plan)
    })
        .accepts_drag(move |s: &State, paths: &[PathBuf]| {
            // Local drops compare full paths (case-aware); Mock drags carry temp placeholders by basename.
            let ours = s.last_drag.as_ref().is_some_and(|(from, dragged)| *from == p && dragged.as_slice() == paths);
            let carried = paths.iter().any(|f| match &to {
                Location::Local(dir) => crate::dnd::path_within(dir, f),
                Location::Mock(_) => ours && f.file_name() == Some(own.as_os_str()),
                _ => false,
            });
            !carried
        })
        .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| crate::folder_drop_feedback(s, Some(&feedback_to), &name, info))
        .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| crate::folder_drop_hover(s, crate::DropRow::List(p, id.clone()), Some(&hover_to), over, tx))
        // Ctrl and Shift change what the drop does, and so whether it's lit.
        .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| crate::folder_drop_hover(s, crate::DropRow::List(p, move_id.clone()), Some(&move_to), true, tx))
}

/// Subtle right-edge `>` button on folder rows/cards/tiles that opens the folder into a
/// side-by-side Miller column without navigating in-place or starting a drag.
fn split_col_button(k: &Kit, p: usize, row_id: String, max_h: f32) -> El {
    let label = t!("actions.open_in_side_column");
    let id_press = row_id.clone();
    let id_dbl = row_id;
    let h = 18.0_f32.min(max_h);
    row()
        .key("split-col")
        .role("button")
        .label(label)
        .help(label)
        .size(18.0, h)
        .center()
        .radius(k.radius.sm)
        .hover(k.alpha(k.c.text_base, 0.08))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            crate::miller::open_side_column_from_unsplit(s, tx, p, &id_press);
            tx.focus(pane_key(p), false);
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            crate::miller::open_side_column_from_unsplit(s, tx, p, &id_dbl);
            tx.focus(pane_key(p), false);
        })
        .child(icon(&icons::CHEVRON, 12.0).color(k.c.icon_faint))
}

fn wire_entry_interactions(el: El, p: usize, id: &str) -> El {
    let (id_press, id_open, id_drag, id_start, id_menu, id_middle) = (id.to_string(), id.to_string(), id.to_string(), id.to_string(), id.to_string(), id.to_string());
    el.on_press(move |s: &mut State, tx: &mut Tx| {
        click(s, p, &id_press, tx.mods());
        tx.focus(pane_key(p), false);
    })
    .on_secondary_press(move |s: &mut State, at: rune::PointerPress, tx: &mut Tx| {
        s.active = p;
        let pane = &mut s.panes[p];
        if !pane.selected.contains(&id_menu) {
            pane.selected = [id_menu.clone()].into();
            pane.anchor = Some(id_menu.clone());
        }
        pane.cursor = Some(id_menu.clone());
        tx.focus(pane_key(p), false);
        actions::open_context_menu(s, p, at);
    })
    .on_double_press(move |s: &mut State| open(s, p, &id_open))
    .on_middle_press(move |s: &mut State, _: &mut Tx| crate::open_behind(s, p, &id_middle))
    .drag_out(move |s: &State| drag_item(s, p, &id_drag))
    .on_drag_start(move |s: &mut State, _| {
        s.active = p;
        let pane = &mut s.panes[p];
        if !pane.selected.contains(&id_start) {
            pane.selected = [id_start.clone()].into();
            pane.anchor = Some(id_start.clone());
            pane.cursor = Some(id_start.clone());
        }
        let paths = paths_for(s, p, &dragged_ids(&s.panes[p], &id_start), false);
        s.last_drag = Some((p, paths));
    })
    .on_drag_end(move |s: &mut State, outcome: DragOutcome, tx: &mut Tx| {
        s.spring_load = None;
        // From here on a drag of the same files comes from another app, which may only copy.
        let dragged = s.last_drag.take();
        // Let go on this app, whose drop came first and took the drag (`dropped_into`): what
        // the files went through is the drop's to say, as its transfer does.
        if dragged.is_none() {
            return;
        }
        s.status = match outcome {
            // Rune tells Escape and a drop nobody took apart where the system does; both read
            // as before, a canceled drag.
            DragOutcome::Cancelled | DragOutcome::Escaped | DragOutcome::NotAccepted => t!("ui.drag_canceled").into(),
            DragOutcome::Copied => t!("ui.drag_ended_copied").into(),
            DragOutcome::Moved | DragOutcome::MovedInferred => t!("common.drag_ended_moved").into(),
            o => tr!("ui.drag_ended_outcome", outcome = format!("{:?}", o)),
        };
        // Explorer moves what it takes (a folder on the same disk, the Recycle Bin) itself, often
        // after the drag ended, and tells the drag nothing moved: whatever the outcome, the files
        // are looked for a while, and this folder read again once one is gone.
        if let Some((from, paths)) = dragged.filter(|(from, _)| *from == p) {
            crate::watch_dragged(s, from, paths, tx);
        }
    })
}

fn highlighted_name(
    s: &State,
    e: &crate::model::Entry,
    words: &[Vec<u8>],
    font: rune::TextStyle,
    text_c: Color,
    accent: Color,
    marker: Color,
) -> El {
    let name = listed_name(s, e);
    let ranges = crate::finder::match_ranges(words, &name);
    if s.settings.search_marker {
        // Experimental: as a highlighter marks them, painted under the glyphs without reshaping
        // the name.
        let marks = ranges.into_iter().map(|r| rune::TextHighlight::new(r, marker));
        text(name).font(font).color(text_c).text_highlights(marks)
    } else {
        let spans: Vec<Span> = ranges.into_iter().map(|r| Span::new(r.start, r.end).color(accent)).collect();
        text(name).font(font).color(text_c).spans(spans)
    }
}

/// Builds the clipboard lookup map `(parent_loc, set_of_entry_ids)` covering both primary `s.clip`
/// and multi-folder `s.clip_extra`.
fn clip_sets(s: &State) -> Vec<(Location, std::collections::HashSet<String>)> {
    let mut out = Vec::new();
    if let Some(c) = &s.clip {
        out.push((c.from.clone(), c.items.iter().map(|it| it.id.clone()).collect()));
    }
    for (loc, items) in &s.clip_extra {
        out.push((loc.clone(), items.iter().map(|it| it.id.clone()).collect()));
    }
    out
}

fn clip_has(sets: &[(Location, std::collections::HashSet<String>)], loc: &Location, id: &str) -> bool {
    sets.iter().any(|(l, ids)| l == loc && ids.contains(id))
}

/// Trailing slot reserved at the extreme right edge of Details rows for the `>` split button
/// (18pt button + 4pt right inset + 4pt left breathing room), matching Windhawk's layout.
const SPLIT_SLOT_W: f32 = 26.0;

#[derive(Clone)]
struct DetailsStyle {
    w: [f32; 4],
    total: f32,
    row_w: f32,
    is_narrow: bool,
    order: [usize; 4],
    row_h: f32,
    icon_sz: f32,
    hover_glides: bool,
    clip_anim: bool,
    zebra: bool,
    kbd_sel_active: bool,
    selected: Color,
    drop_lit: (Color, Color),
    hover: Color,
    zebra_bg: Color,
    ring: Color,
    text_c: Color,
    muted_c: Color,
    accent: Color,
    marker: Color,
    font: rune::TextStyle,
    rename_look: RenameLook,
    words: Rc<Vec<Vec<u8>>>,
    clips: Rc<Vec<(Location, std::collections::HashSet<String>)>>,
    moving_ids: Rc<std::collections::HashSet<String>>,
    show_chevrons: bool,
    side_columns: bool,
    kit: Kit,
}

fn details_split_slot(st: &DetailsStyle, p: usize, row_id: &str, is_sel: bool, stripe: Color, can_split: bool) -> El {
    if !st.side_columns {
        return el();
    }
    if !can_split {
        return el().w(SPLIT_SLOT_W);
    }
    let btn = split_col_button(&st.kit, p, row_id.to_string(), st.row_h);
    let btn_wrap = if st.is_narrow {
        let overlay = if is_sel && !st.kbd_sel_active { st.selected } else { stripe };
        row()
            .size(20.0, 20.0_f32.min(st.row_h))
            .center()
            .radius(st.kit.radius.sm)
            .fill(st.kit.c.bg_base)
            .child(
                row()
                    .w_full()
                    .h_full()
                    .center()
                    .radius(st.kit.radius.sm)
                    .fill(overlay)
                    .child(btn),
            )
    } else {
        btn
    };
    row()
        .key("split-slot")
        .w(SPLIT_SLOT_W)
        .h_full()
        .pr(4.0)
        .justify_end()
        .center_y()
        .sticky_right(0.0)
        .child(btn_wrap)
}

#[allow(clippy::too_many_arguments)]
fn build_details_item_row(
    s: &State,
    st: &DetailsStyle,
    p: usize,
    i: usize,
    row_id: &str,
    parent_loc: &Location,
    e: &crate::model::Entry,
    depth: u16,
    expanded: bool,
    show_spinner: bool,
    expandable: bool,
    ancestor_keys: &[String],
) -> El {
    let pane = &s.panes[p];
    let is_sel = pane.selected.contains(row_id);
    let found = parent_loc.finds();
    let clip_match = s.clip.as_ref().filter(|_| clip_has(&st.clips, parent_loc, &e.id));
    let is_cut = clip_match.is_some_and(|c| c.mode == ClipMode::Cut);
    let is_moving = if depth == 0 {
        st.moving_ids.contains(&e.id)
    } else {
        crate::transfers::is_moving_item(&s.moving, parent_loc, &e.id)
    };
    let is_dimmed = is_cut || is_moving;
    let mut r = row()
        .key(row_key(row_id))
        .role("row")
        .label(shown(&e.name))
        .focus_selected(is_sel)
        .w(st.row_w)
        .h(st.row_h)
        .radius(4.0)
        .center_y();
    let stripe = if st.zebra && i % 2 == 1 { st.zebra_bg } else { Color::TRANSPARENT };
    r = if is_sel && !st.kbd_sel_active {
        r.fill(st.selected)
    } else if st.hover_glides {
        r.fill(stripe)
    } else {
        r.fill(stripe).hover(st.hover)
    };
    let (exp_dy, exp_alpha) = pane.expand.anim.row_transform(i);
    let base_opacity = if is_dimmed {
        0.55
    } else {
        super::expand::hidden_opacity(s.settings.show_hidden, e)
    };
    let final_opacity = (base_opacity * exp_alpha).clamp(0.0, 1.0);
    if final_opacity < 0.999 || pane.expand.anim.is_active() {
        r = r.opacity(final_opacity).opacity_motion(Anim::INSTANT);
    }
    let reorder_dy = if s.row_reorder[p].is_active() {
        s.row_reorder[p].offset_px(row_id, st.row_h)
    } else {
        0.0
    };
    let total_dy = reorder_dy + exp_dy;
    if total_dy.abs() > 0.25 {
        r = r.offset(0.0, total_dy).offset_motion(Anim::INSTANT);
    }
    if s.active == p && !is_sel && pane.cursor.as_deref() == Some(row_id) {
        r = r.outline(1.0, -1.0, st.ring);
    }
    let cell = |ci: usize| row().w(st.w[ci]).h_full().px(8.0).center_y().clip_soft(0.0);
    let muted = |t: String| text(t).font(st.font).color(st.muted_c).truncate().shrink().min_w(0.0);
    let mut ico = entry_icon(s, parent_loc, e, st.icon_sz);
    if st.clip_anim
        && let Some(clip) = clip_match
    {
        let elapsed = (s.now - clip.picked_at).max(0.0);
        let angle = crate::anim::wiggle_radians(st.icon_sz, elapsed, &e.id);
        ico = ico.origin(0.5, 0.5).rotate(angle).rotate_motion(Anim::INSTANT);
    }
    let is_renaming = match (&s.renaming, &s.renaming_key) {
        (Some((rp, _)), Some(rk)) if *rp == p => rk == row_id,
        (Some((rp, item)), None) if *rp == p => item.id == e.id && depth == 0,
        _ => false,
    };
    let can_split = st.side_columns
        && p != crate::layout::PICKER_PANE
        && !is_renaming
        && crate::expand::is_expandable(parent_loc, e);
    let mut cells = Vec::with_capacity(4);
    let mut ico_opt = Some(ico);
    for col_id in st.order {
        let c = match col_id {
            0 => {
                let mut name_cell = cell(0).px(6.0).center_y();
                if depth > 0 {
                    name_cell = name_cell.child(super::expand::indent_guides(&st.kit, p, depth, ancestor_keys, st.row_h));
                }
                if st.show_chevrons {
                    let chev = if expandable {
                        super::expand::chevron_button(s, &st.kit, p, row_id.to_string(), expanded, show_spinner, st.row_h)
                    } else {
                        super::expand::chevron_spacer()
                    };
                    name_cell = name_cell.child(chev).child(el().w(4.0));
                }
                let icon_el = ico_opt.take().unwrap_or_else(|| entry_icon(s, parent_loc, e, st.icon_sz));
                let text_el = if is_renaming {
                    rename_field(s, st.rename_look)
                } else {
                    highlighted_name(s, e, &st.words, st.font, st.text_c, st.accent, st.marker)
                        .truncate()
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                };
                name_cell.child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icon_el)
                        .child(text_el),
                )
            }
            1 => cell(1).justify_end().child(muted(e.size.map(format_size).unwrap_or_default()).align(Align::End)),
            2 => cell(2).child(muted(e.modified.map(format_time).unwrap_or_default())),
            _ => cell(3).child(muted(if found {
                crate::finder::folder_of(e)
            } else if let Some(origin) = &e.drive_origin {
                origin.label.clone()
            } else {
                crate::onedrive::origin_of(parent_loc, e)
                    .or_else(|| crate::box_cloud::origin_of(parent_loc, e))
                    .unwrap_or_else(|| e.kind_label())
            })),
        };
        cells.push(c);
    }
    let interactive_cells = wire_entry_interactions(
        folder_drop_at(row().w(st.total).h_full().center_y().children(cells), s, p, parent_loc, row_id, e, st.drop_lit),
        p,
        row_id,
    );
    r.child(interactive_cells)
        .child(el().grow(1.0).min_w(0.0))
        .child(details_split_slot(st, p, row_id, is_sel, stripe, can_split))
}

pub(super) fn list(s: &State, k: &Kit, p: usize) -> El {
    let pane = &s.panes[p];
    let mode = pane.shown_mode();

    // Orthogonal Miller Columns mounts directly inside `pane_key(p)` whenever side columns are open.
    if pane.is_miller_split() {
        if s.views[p].hover_row.get().is_some() {
            s.views[p].clear_hover();
        }
        return col()
            .key(pane_key(p))
            .focusable(true)
            .no_focus_ring()
            .tab_always(true)
            .label(tr!("ui.pane_number", number = p + 1))
            .w(0.0)
            .grow(1.0)
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| {
                dropped(s, p, files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation())
            })
            .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| crate::drop_feedback(s, p, info))
            .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| pane_drop_hover(s, p, over, tx))
            .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| pane_drop_hover(s, p, true, tx))
            .child(super::miller::columns_view(s, k, p));
    }

    let mut w = s.layout.columns[p];
    let row_h = s.zoom[p].row_height();
    let icon_sz = s.zoom[p].icon_size();
    let use_tree_rows = mode == ViewMode::Details
        && s.settings.expandable_folders
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty();
    if use_tree_rows && pane.expand.max_depth_visible > 0 {
        w[0] = w[0].max(crate::expand::name_col_min_width(icon_sz, pane.expand.max_depth_visible));
    }
    let total: f32 = w.iter().sum();
    let split_slot = if s.settings.side_columns { SPLIT_SLOT_W } else { 0.0 };
    let min_row_w = total + split_slot;
    let vp_w_cur = s.views[p].rect[2].max(0.0);
    let row_w = min_row_w.max(vp_w_cur);
    let is_narrow = vp_w_cur > 0.0 && vp_w_cur < min_row_w;
    let order = s.layout.col_order[p];

    // Details only: the list zoom (Ctrl+wheel, pinch) and the animations of Opções > Animações.
    let hover_glides = s.settings.hover_animated();
    let sel_anim = s.settings.selection_animated();
    let clip_anim = s.settings.clipboard_animated();
    let zebra = s.settings.zebra_stripes;

    let selected = selection_fill(k);
    // A folder a file drag is over, lit as the tree's folders are.
    let drop_lit = (k.alpha(k.c.text_accent, if k.dark { 0.32 } else { 0.22 }), k.c.text_accent);
    let hover = k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.05 });
    let zebra_bg = k.alpha(k.c.text_base, if k.dark { 0.028 } else { 0.024 });
    let ring = k.c.border_focus;
    let kbd_sel_active = sel_anim
        && mode == ViewMode::Details
        && s.kbd_sel[p].is_active()
        && pane.selected.len() == 1
        && if use_tree_rows {
            pane.expand
                .rows
                .get(s.kbd_sel[p].target_row())
                .is_some_and(|r| pane.selected.contains(r.key()))
        } else {
            pane.entries
                .get(s.kbd_sel[p].target_row())
                .is_some_and(|e| pane.selected.contains(&e.id))
        };
    let (text_c, muted_c) = (k.c.text_base, k.c.text_muted);
    let mut font = k.ty.text_small;
    if mode == ViewMode::Details {
        font.size = s.zoom[p].font_size(font.size);
    }
    let tile_font = k.ty.text_xsmall;
    let rename_look = RenameLook { font, ink: text_c, fill: k.c.bg_base, edge: k.c.border_focus, selection: k.selection() };
    // A search's results show what matched each name in the accent colour: a colour-only span,
    // so the name keeps its shape and width. The words are folded once here; each row finds
    // its ranges as it's built, so only the rows on screen pay for them.
    let words = std::rc::Rc::new(searched_words(&pane.loc));
    let accent = k.c.text_accent;
    let marker = k.alpha(k.c.text_accent, 0.28);
    // The items Copiar or Recortar picked up, looked up once here rather than by every row.
    let clips = Rc::new(clip_sets(s));
    let moving_ids: Rc<std::collections::HashSet<String>> = Rc::new(
        crate::transfers::moving_ids_for(&s.moving, &pane.loc),
    );
    let cut_clip = s.clip.as_ref().is_some_and(|c| c.mode == ClipMode::Cut);

    let n = if use_tree_rows { pane.expand.rows.len() } else { pane.entries.len() };
    let show_header = mode == ViewMode::Details;
    let header_h = if show_header { HEADER_H } else { 0.0 };
    let scale = display_scale();
    let bin_notice = crate::onedrive::bin_notice(s, k, p);
    let has_bin_notice = bin_notice.is_some();
    let shows_thumbs = mode.shows_thumbnails()
        && n > 0
        && pane.error.is_none()
        && !has_bin_notice;
    if !shows_thumbs {
        s.thumbs.demand.clear_pane(p);
    }

    // How the items are laid out, for the keyboard and its menu (`lasso::Flow`).
    let flow = &s.views[p].flow;
    let rows = match mode {
        ViewMode::Details => {
            // Rows as tall as the zoom makes them.
            flow.set(crate::lasso::Flow { step: [0.0, row_h], item: [0.0, row_h], ..Default::default() });
            let show_chevrons = s.settings.expandable_folders
                && (use_tree_rows
                    || pane.expand.has_expandable_root
                    || (crate::expand::loc_can_expand(&pane.loc)
                        && pane.entries.iter().any(|e| crate::expand::is_expandable(&pane.loc, e))));
            let style = DetailsStyle {
                w,
                total,
                row_w,
                is_narrow,
                order,
                row_h,
                icon_sz,
                hover_glides,
                clip_anim,
                zebra,
                kbd_sel_active,
                selected,
                drop_lit,
                hover,
                zebra_bg,
                ring,
                text_c,
                muted_c,
                accent,
                marker,
                font,
                rename_look,
                words: words.clone(),
                clips: clips.clone(),
                moving_ids: moving_ids.clone(),
                show_chevrons,
                side_columns: s.settings.side_columns,
                kit: k.clone(),
            };
            let build = move |s: &State, i: usize| -> El {
                let pane = &s.panes[p];
                if use_tree_rows {
                    match &pane.expand.rows[i] {
                        crate::expand::VisibleRow::Item {
                            key,
                            parent_loc,
                            entry,
                            depth,
                            expanded,
                            show_spinner,
                            expandable,
                            ancestor_keys,
                            ..
                        } => build_details_item_row(
                            s,
                            &style,
                            p,
                            i,
                            key,
                            parent_loc,
                            entry,
                            *depth,
                            *expanded,
                            *show_spinner,
                            *expandable,
                            ancestor_keys,
                        ),
                        crate::expand::VisibleRow::Note {
                            parent_key,
                            depth,
                            kind,
                            ancestor_keys,
                            ..
                        } => {
                            let mut nr = super::expand::note_row(
                                s,
                                &style.kit,
                                p,
                                parent_key,
                                *depth,
                                kind,
                                ancestor_keys,
                                style.row_h,
                                style.row_w,
                            );
                            let (dy, alpha) = pane.expand.anim.row_transform(i);
                            if dy.abs() > 0.25 {
                                nr = nr.offset(0.0, dy).offset_motion(Anim::INSTANT);
                            }
                            if pane.expand.anim.is_active() {
                                nr = nr.opacity(alpha).opacity_motion(Anim::INSTANT);
                            }
                            nr
                        }
                    }
                } else {
                    let e = &pane.entries[i];
                    let expandable = style.show_chevrons && crate::expand::is_expandable(&pane.loc, e);
                    build_details_item_row(s, &style, p, i, &e.id, &pane.loc, e, 0, false, false, expandable, &[])
                }
            };
            col()
                .key("rows")
                .w_full()
                .pb(2.0 * row_h)
                .growth(GrowthSpec { spring: rune::Spring::NONE, ..GrowthSpec::default() })
                .virtual_rows(
                    n,
                    row_h,
                    move |s: &State, i| {
                        let id = if use_tree_rows {
                            s.panes[p].expand.rows[i].key()
                        } else {
                            s.panes[p].entries[i].id.as_str()
                        };
                        Cow::Owned(row_key(id))
                    },
                    build,
                )
                .virtual_fill(rune::VirtualFill::Lazy)
                .virtual_rows_version((
                    pane.version,
                    s.moving_version,
                    mode,
                    w.map(f32::to_bits),
                    order,
                    row_h.to_bits(),
                    (is_narrow, row_w.to_bits(), pane.expand.anim.version_key()),
                    (s.settings.show_extensions, s.settings.expandable_folders, s.settings.side_columns),
                    pane.expand.max_depth_visible,
                    s.renaming.as_ref().map(|(rp, e)| (*rp, e.id.clone())),
                    s.renaming_key.clone(),
                    crate::drop_row_of(s, p, true).map(str::to_string),
                ))
        }
        ViewMode::List => {
            let radius = k.radius.sm;
            let list_kit = k.clone();
            let make_item = move |s: &State, i: usize| -> El {
                let pane = &s.panes[p];
                let e = &pane.entries[i];
                let is_sel = pane.selected.contains(&e.id);
                let mut r = row()
                    .key(row_key(&e.id))
                    .role("row")
                    .label(shown(&e.name))
                    .focus_selected(is_sel)
                    .w(LIST_COL_W)
                    .h(ROW_H)
                    .pl(6.0)
                    .pr(3.0)
                    .gap(6.0)
                    .center_y()
                    .radius(radius)
                    .clip_soft(radius);
                r = if is_sel { r.fill(selected) } else { r.hover(hover) };
                if (cut_clip && clip_has(&clips, &pane.loc, &e.id)) || moving_ids.contains(&e.id) {
                    r = r.opacity(0.55);
                }
                if s.active == p && !is_sel && pane.cursor.as_deref() == Some(e.id.as_str()) {
                    r = r.outline(1.0, -1.0, ring);
                }
                let is_renaming = matches!(&s.renaming, Some((rp, item)) if *rp == p && item.id == e.id);
                let can_split = s.settings.side_columns
                    && p != crate::layout::PICKER_PANE
                    && !is_renaming
                    && crate::expand::is_expandable(&pane.loc, e);
                let name_el = if is_renaming {
                    rename_field(s, rename_look)
                } else {
                    highlighted_name(s, e, &words, font, text_c, accent, marker)
                        .truncate()
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                };
                let r = r
                    .child(entry_icon(s, &pane.loc, e, 16.0))
                    .child(name_el)
                    .children(can_split.then(|| split_col_button(&list_kit, p, e.id.clone(), ROW_H)));
                wire_entry_interactions(folder_drop(r, s, p, e, drop_lit), p, &e.id)
            };
            if n <= LIST_HORIZ_MAX {
                // Windows Explorer List view: flows top-to-bottom per column and left-to-right
                // across columns, scrolling horizontally when there are more columns than fit.
                // The height left once the bottom scroll bar comes or goes in this view.
                let vp_h = s.views[p].rect[3];
                let vp_h = if vp_h > 0.0 { (vp_h + crate::scrollbars::height_change(&list_key(p))).max(1.0) } else { vp_h };
                let rows_per_col = if vp_h > 0.0 { list_rows_for(vp_h) } else { s.list_rows[p].max(1) };
                let num_cols = n.div_ceil(rows_per_col);
                flow.set(crate::lasso::Flow {
                    per_line: rows_per_col,
                    rows: false,
                    origin: [4.0, 4.0],
                    step: [LIST_COL_W + LIST_COL_GAP, ROW_H],
                    item: [LIST_COL_W, ROW_H],
                    header: 0.0,
                    line_key: None,
                });
                // Only the columns in sight, and two on each side, are built: the rest are room.
                // Scrolling past them asks for the view again (`on_scroll_offset`).
                let step = LIST_COL_W + LIST_COL_GAP;
                let scroll = s.views[p].scroll.get();
                let built = crate::lasso::column_window(scroll.x, s.views[p].rect[2], 4.0, step, LIST_SPARE_COLS, num_cols);
                s.views[p].columns.set(built);
                let width = 8.0 + num_cols as f32 * step - LIST_COL_GAP;
                let height = 8.0 + rows_per_col as f32 * ROW_H;
                let mut cols_row = el().key("rows-list").w(width).h(height);
                for c in built.0..built.1 {
                    let start = c * rows_per_col;
                    let end = (start + rows_per_col).min(n);
                    let mut column = col().key(format!("lcol-{c}")).absolute(4.0 + c as f32 * step, 4.0).w(LIST_COL_W);
                    for i in start..end {
                        column = column.child(make_item(s, i));
                    }
                    cols_row = cols_row.child(column);
                }
                cols_row
            } else {
                // Very large folders stay virtualized in a 2D wrapped virtual grid.
                let vp_w = s.views[p].rect[2];
                let cols = if vp_w > 0.0 { grid_columns_for(vp_w, LIST_COL_W) } else { s.grid_cols[p].max(1) };
                flow.set(crate::lasso::Flow::for_virtual_grid(
                    cols,
                    [4.0, 4.0],
                    [LIST_COL_W + LIST_COL_GAP, ROW_H],
                    [LIST_COL_W, ROW_H],
                    0.0,
                ));
                col()
                    .key("rows-list-virt")
                    .w_full()
                    .px(4.0)
                    .pt(4.0)
                    .pb(2.0 * ROW_H)
                    .gaps(0.0, LIST_COL_GAP)
                    .growth(GrowthSpec::default())
                    .virtual_grid(
                        n,
                        (LIST_COL_W, ROW_H),
                        move |s: &State, i| Cow::Owned(row_key(&s.panes[p].entries[i].id)),
                        make_item,
                    )
                    .virtual_grid_cols(cols)
                    .virtual_fill(rune::VirtualFill::Lazy)
                    .virtual_rows_version((pane.version, s.moving_version, mode, cols, s.settings.show_extensions, s.settings.side_columns, s.renaming.as_ref().map(|(rp, e)| (*rp, e.id.clone())), crate::drop_row_of(s, p, true).map(str::to_string)))
            }
        }
        // Grid's tiles hold the icon over the name; Cards' the icon left of three lines; Tiles
        // hold Este Computador's drives. All run in rows, as many to a row as fit.
        ViewMode::Grid(_) | ViewMode::Cards(_) | ViewMode::Tiles => {
            let cards = matches!(mode, ViewMode::Cards(_));
            let (tile_w, tile_h, icon_size) = mode.tile_metrics();
            let vp_w = s.views[p].rect[2];
            let cols = if vp_w > 0.0 { grid_columns_for(vp_w, tile_w) } else { s.grid_cols[p].max(1) };
            let thumb_px = crate::thumbnails::scaled_px(mode.thumbnail_px(), scale);
            if shows_thumbs {
                s.thumbs.demand.set_pane_view(p, pane.moves, thumb_px, cols, n);
            }
            // Este Computador's tiles sit under their group's name.
            let head = if mode == ViewMode::Tiles { TILES_HEAD_H } else { 0.0 };
            flow.set(crate::lasso::Flow::for_virtual_grid(
                cols,
                [GRID_PAD, GRID_PAD + head],
                [tile_w + GRID_GAP, tile_h + GRID_GAP],
                [tile_w, tile_h],
                0.0,
            ));
            let radius = k.radius.sm;
            let tile_kit = k.clone();
            let build = move |s: &State, i: usize| -> El {
                let pane = &s.panes[p];
                let e = &pane.entries[i];
                if mode == ViewMode::Tiles {
                    return wire_entry_interactions(folder_drop(disk_tile(s, &tile_kit, p, e), s, p, e, drop_lit), p, &e.id);
                }
                let is_sel = pane.selected.contains(&e.id);
                let tile = if cards { row().pl(10.0).pr(6.0).py(8.0).gap(10.0).center_y() } else { col().padding(6.0).gap(5.0).items_center() };
                let mut tile = tile
                    .key(row_key(&e.id))
                    .role("row")
                    .label(shown(&e.name))
                    .focus_selected(is_sel)
                    .w(tile_w)
                    .h(tile_h)
                    .radius(radius)
                    .clip_soft(radius);
                tile = if is_sel { tile.fill(selected) } else { tile.hover(hover) };
                if (cut_clip && clip_has(&clips, &pane.loc, &e.id)) || moving_ids.contains(&e.id) {
                    tile = tile.opacity(0.55);
                }
                if s.active == p && !is_sel && pane.cursor.as_deref() == Some(e.id.as_str()) {
                    tile = tile.outline(1.0, -1.0, ring);
                }
                let label_el = match &s.renaming {
                    Some((rp, item)) if *rp == p && item.id == e.id => rename_field(s, rename_look),
                    _ => {
                        // A card's name is on one line in the rows' size; a grid tile's wraps
                        // under its icon.
                        let t_el = highlighted_name(s, e, &words, if cards { font } else { tile_font }, text_c, accent, marker);
                        if cards { t_el.truncate().w_full().min_w(0.0) } else { t_el.wrap().align(Align::Center).w_full().min_w(0.0) }
                    }
                };
                let is_renaming = matches!(&s.renaming, Some((rp, item)) if *rp == p && item.id == e.id);
                let can_split = s.settings.side_columns
                    && p != crate::layout::PICKER_PANE
                    && !is_renaming
                    && crate::expand::is_expandable(&pane.loc, e);
                let tile = if cards {
                    // The type, then the size of a file or the date of a folder.
                    let muted = |t: String| text(t).font(tile_font).color(muted_c).truncate().w_full().min_w(0.0);
                    let last = if e.is_dir { e.modified.map(format_time) } else { e.size.map(format_size) };
                    let mut lines = col().w(0.0).grow(1.0).min_w(0.0).gap(1.0).child(label_el).child(muted(e.kind_label()));
                    if let Some(last) = last {
                        lines = lines.child(muted(last));
                    }
                    tile.child(entry_icon(s, &pane.loc, e, icon_size))
                        .child(lines)
                        .children(can_split.then(|| split_col_button(&tile_kit, p, e.id.clone(), tile_h)))
                } else {
                    tile.child(grid_tile_artwork(s, &tile_kit, &pane.loc, e, icon_size, thumb_px, shows_thumbs))
                        .child(col().w_full().grow(1.0).min_h(0.0).clip_soft(0.0).child(label_el))
                        .children(
                            can_split.then(|| {
                                split_col_button(&tile_kit, p, e.id.clone(), 18.0)
                                    .pin(None, Some(4.0), Some(4.0), None)
                            }),
                        )
                };
                wire_entry_interactions(folder_drop(tile, s, p, e, drop_lit), p, &e.id)
            };
            let mut grid = col()
                .key("rows-grid")
                .w_full()
                .px(GRID_PAD)
                .pt(GRID_PAD)
                .pb(2.0 * GRID_PAD)
                .gap(GRID_GAP)
                .growth(GrowthSpec::default())
                .virtual_grid(
                    n,
                    (tile_w, tile_h),
                    move |s: &State, i| Cow::Owned(row_key(&s.panes[p].entries[i].id)),
                    build,
                )
                .virtual_grid_cols(cols)
                .virtual_fill(rune::VirtualFill::Lazy)
                .virtual_rows_version((
                    pane.version,
                    s.moving_version,
                    mode,
                    cols,
                    scale.to_bits(),
                    s.thumbs.version(),
                    s.settings.show_extensions,
                    s.settings.side_columns,
                    s.renaming.as_ref().map(|(rp, e)| (*rp, e.id.clone())),
                    crate::drop_row_of(s, p, true).map(str::to_string),
                ));
            if shows_thumbs {
                grid = grid.on_visible_rows(move |s: &mut State, range| {
                    let count = s.panes[p].entries.len();
                    s.thumbs.demand.set_visible_items(p, s.panes[p].moves, thumb_px, cols, count, range);
                    s.thumbs.sync_panes(&s.panes, s.previews.missing_codecs());
                    s.thumbs.tick()
                });
            }
            if mode == ViewMode::Tiles {
                col().key("drives-view").w_full().child(tiles_head(k, "drives-head", t!("ui.devices_and_drives"))).child(grid).children(cloud_tiles(s, k, p, cols))
            } else {
                grid
            }
        }
    };

    // A size in an error ("larger than 2 GB") keeps its number and unit on one line.
    let notice = |msg: String, color| {
        let sizes = crate::model::size_spans(&msg);
        col().key("notice").w_full().grow(1.0).padding(16.0).child(text(msg).font(k.ty.text_small).color(color).wrap().no_wrap_ranges(sizes))
    };
    let body = if let Some(consent) = bin_notice {
        consent
    } else if let Some(err) = &pane.error {
        notice(err.clone(), k.c.danger.fg)
    } else if pane.loading && n == 0 {
        let searching = actions::shows_results(&pane.loc);
        notice(if searching { t!("ui.searching") } else { t!("common.loading") }.into(), k.c.text_muted)
    } else if let (0, Location::Drive { space: Space::Search(q), path, .. }) = (n, &pane.loc)
        && path.is_empty()
    {
        notice(tr!("ui.nothing_with_text_in_its", text = q.text, place = q.place), k.c.text_faint)
    } else if let (0, Location::DriveSearch(q)) = (n, &pane.loc) {
        notice(tr!("ui.nothing_with_text_in_its_name_in", text = q.text), k.c.text_faint)
    } else if let (0, Location::Found(f)) = (n, &pane.loc) {
        notice(tr!("ui.nothing_with_text_in_its", text = f.text, place = f.place), k.c.text_faint)
    } else if let (0, Location::Server { server, path, find: Some(text) }) = (n, &pane.loc) {
        notice(
            tr!("ui.nothing_with_text_in_its_name_in_place_or_the", text, place = path.last().unwrap_or(&server.name)),
            k.c.text_faint,
        )
    } else if n == 0 && matches!(pane.loc, Location::Drive { space: Space::SharedDrives, .. }) {
        notice(t!("ui.this_account_isnt_a_member").into(), k.c.text_muted)
    } else if let (0, Location::Drive { space, path, .. }) = (n, &pane.loc)
        && path.is_empty()
        && space.view().is_some()
    {
        let msg = match space {
            Space::SharedWithMe => t!("ui.no_one_has_shared_files"),
            Space::Starred => t!("ui.no_starred_items_use_add"),
            Space::Recent => t!("ui.no_recently_opened_files"),
            _ => t!("ui.the_trash_is_empty"),
        };
        notice(msg.into(), k.c.text_faint)
    } else if n == 0 {
        notice(t!("ui.this_folder_is_empty").into(), k.c.text_faint)
    } else {
        rows
    };

    let show_hover_pill = hover_glides && mode == ViewMode::Details && n > 0 && pane.error.is_none() && !has_bin_notice;
    let view = &s.views[p];
    if !show_hover_pill {
        if view.hover_row.get().is_some() {
            view.clear_hover();
        }
    } else if let Some(i) = view.hover_row.get() {
        if i >= n
            || (use_tree_rows
                && !matches!(pane.expand.rows.get(i), Some(crate::expand::VisibleRow::Item { .. })))
        {
            view.clear_hover();
        } else {
            view.hover_rect.set([2.0, HEADER_H + i as f32 * row_h, (row_w - 4.0).max(0.0), row_h]);
        }
    }

    let table = if show_header {
        let col_meta: [(&'static str, &str, SortCol, bool); 4] = [
            ("h-name", t!("common.name"), SortCol::Name, false),
            ("h-size", t!("ui.size"), SortCol::Size, true),
            ("h-mod", crate::onedrive::bin_columns(&pane.loc).or_else(|| crate::box_cloud::bin_columns(&pane.loc)).map_or(t!("ui.date_modified"), |c| c.0), SortCol::Modified, false),
            (
                "h-kind",
                if let Some(c) = crate::onedrive::bin_columns(&pane.loc).or_else(|| crate::box_cloud::bin_columns(&pane.loc)) {
                    c.1
                } else if pane.loc.finds() {
                    t!("common.folder")
                } else if pane.loc.is_drive_search() {
                    t!("ui.location")
                } else {
                    t!("ui.type")
                },
                SortCol::Kind,
                false,
            ),
        ];

        let active_drag = s.col_drag.filter(|d| d.pane == p);
        let mut header_cells = Vec::with_capacity(4);
        for (slot, &col_id) in order.iter().enumerate() {
            let (key, label, c, end) = col_meta[col_id];
            let is_dragged = active_drag.is_some_and(|d| d.col_id == col_id && d.moved);
            let drag_dx = active_drag.filter(|d| d.col_id == col_id && d.moved).map_or(0.0, |d| d.visual_dx);

            let mut h = row()
                .key(key.to_string())
                .w(w[col_id])
                .h_full()
                .px(8.0)
                .gap(4.0)
                .center_y()
                .hover(k.c.hover)
                .cursor(if is_dragged { Cursor::Grabbing } else { Cursor::Pointer })
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    set_sort(s, p, c);
                    if s.row_reorder[p].is_active() {
                        tx.wake_after(std::time::Duration::ZERO);
                    }
                })
                .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        let cur_order = s.layout.col_order[p];
                        let cur_w = s.layout.columns[p];
                        let mut x = 0.0;
                        for &cid in &cur_order {
                            if cid == col_id {
                                break;
                            }
                            x += cur_w[cid];
                        }
                        s.col_drag = Some(crate::anim::ColDrag {
                            pane: p,
                            col_id,
                            original_order: cur_order,
                            start_x: x,
                            visual_dx: 0.0,
                            moved: false,
                        });
                    }
                    Phase::Move => {
                        let Some(drag) = s.col_drag.as_mut().filter(|cd| cd.pane == p && cd.col_id == col_id) else {
                            return;
                        };
                        if !drag.moved && d.dx.abs() < 5.0 {
                            return;
                        }
                        drag.moved = true;
                        let cur_w = s.layout.columns[p];
                        let mut ord = s.layout.col_order[p];
                        let cur_slot = ord.iter().position(|&id| id == col_id).unwrap_or(slot);
                        let dragged_center = drag.start_x + d.dx + cur_w[col_id] * 0.5;
                        let mut acc = 0.0;
                        let mut target_slot = cur_slot;
                        for (idx, &cid) in ord.iter().enumerate() {
                            let cw = cur_w[cid];
                            let mid = acc + cw * 0.5;
                            if idx < cur_slot && dragged_center < mid {
                                target_slot = idx;
                                break;
                            }
                            if idx > cur_slot && dragged_center > mid {
                                target_slot = idx;
                            }
                            acc += cw;
                        }
                        if target_slot != cur_slot {
                            let mut v = ord.to_vec();
                            v.remove(cur_slot);
                            v.insert(target_slot, col_id);
                            ord = [v[0], v[1], v[2], v[3]];
                            s.layout.col_order[p] = ord;
                        }
                        let mut new_slot_x = 0.0;
                        for &cid in &ord {
                            if cid == col_id {
                                break;
                            }
                            new_slot_x += cur_w[cid];
                        }
                        drag.visual_dx = (drag.start_x + d.dx) - new_slot_x;
                    }
                    Phase::Up => {
                        if let Some(drag) = s.col_drag.take() {
                            if d.cancelled() {
                                s.layout.col_order[p] = drag.original_order;
                            } else if drag.moved {
                                s.layout.save();
                            }
                        }
                    }
                })
                .child(text(label.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0))
                .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_weak);

            if pane.sort.0 == c {
                let angle = if pane.sort.1 { -std::f32::consts::FRAC_PI_2 } else { std::f32::consts::FRAC_PI_2 };
                let chev = icon(&icons::CHEVRON, 10.0)
                    .key(format!("sort-chev-{c:?}"))
                    .animated_changes()
                    .motion(rune::Spring::NONE)
                    .transition_motion(Anim::INSTANT, Anim::INSTANT)
                    .color(k.c.text_muted)
                    .origin(0.5, 0.5)
                    .rotate(angle)
                    .rotate_motion(if sel_anim { crate::anim::hover_curve() } else { Anim::INSTANT });
                h = h.child(chev);
            }
            if end {
                h = h.justify_end();
            }
            if is_dragged {
                h = h
                    .raise()
                    .fill(k.c.bg_base)
                    .border(1.0, k.alpha(k.c.text_accent, 0.55))
                    .radius(4.0)
                    .box_shadow(rune::Shadow { y: 2.0, blur: 6.0, color: k.dark_a(0.28), ..Default::default() })
                    .offset(drag_dx, 0.0)
                    .offset_motion(Anim::INSTANT);
            } else if sel_anim && active_drag.is_some() {
                h = h
                    .animated_changes()
                    .motion(rune::Spring::NONE)
                    .frame_motion(crate::anim::ease_out_curve(0.16));
            }
            header_cells.push(h);
        }

        // The grips sit over the header, one at each column's right edge in visual order.
        let mut grip_edge = 0.0_f32;
        let mut grips = Vec::with_capacity(4);
        for &col_id in &order {
            grip_edge += w[col_id];
            grips.push(col_grip(k, p, col_id, grip_edge));
        }
        let header = row()
            .key("header")
            .w_full()
            .h(HEADER_H)
            .fill(k.c.bg_base)
            .sticky_top(0.0)
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
            .children(header_cells)
            .children(grips);
        // Gliding hover highlight pill (80 ms ease-out cubic, matching Explorer GPU mod):
        // sits behind the rows and slides smoothly from row to row without leaving a trail.
        // Where it goes and how much it shows are live values the pointer sets: crossing rows
        // moves it without running the view.
        let hover_pill = show_hover_pill.then(|| {
            let curve = crate::anim::hover_curve();
            let view = &s.views[p];
            el().key("hover-pill")
                .absolute(0.0, 0.0)
                .radius(5.0)
                .fill(hover)
                .live_rect(view.hover_rect.smooth_with(curve))
                .live_opacity(view.hover_alpha.smooth_with(curve))
        });
        // Gliding keyboard selection pill (Cubic Hermite glide on ↑/↓/PageUp/PageDown/Home/End).
        let kbd_sel_pill = kbd_sel_active.then(|| {
            let y = s.kbd_sel[p].presented_row() * row_h;
            el().key("kbd-sel-pill").absolute(0.0, HEADER_H + y).size(row_w, row_h).radius(4.0).fill(selected)
        });
        // One viewport scrolls both ways: sideways when the columns are wider than the pane,
        // header and rows together, and up and down with the header stuck to the top. Its
        // vertical bar sits on the pane's right edge, wherever the columns end.
        col()
            .key("table")
            .w_full()
            .min_w(row_w)
            .children(hover_pill)
            .children(kbd_sel_pill)
            .child(header)
            .child(body)
            .children(lasso_rect(s, k, p))
    } else {
        col().key("table").w_full().child(body).children(lasso_rect(s, k, p))
    };

    let scrolled = s.views[p].scroll.clone();
    // List builds only the columns in sight: scrolled past them, the view runs again. The handler
    // can't change state, so it marks the viewport and wakes `poll`.
    let list_columns = (mode == ViewMode::List && n <= LIST_HORIZ_MAX).then(|| {
        let view = &s.views[p];
        let rows_per_col = view.flow.get().per_line.max(1);
        (view.columns.clone(), view.columns_stale.clone(), n.div_ceil(rows_per_col), s.waker.clone())
    });
    let viewport = col()
        .key(list_key(p))
        .instant_changes()
        .w_full()
        .h_full()
        .scroll_xy()
        .on_scroll_offset(move |at| {
            scrolled.set(at.into());
            if let Some((built, stale, count, waker)) = &list_columns
                && !crate::lasso::columns_cover(built.get(), at.offset[0], at.viewport[0], 4.0, LIST_COL_W + LIST_COL_GAP, *count)
                && !stale.replace(true)
                && let Some(wake) = waker
            {
                wake();
            }
        })
        // Track hovered row for the gliding hover highlight; returns live_only when the row
        // doesn't change so pointer motion inside a row triggers zero view rebuilds.
        .on_pointer_move_local(move |s: &mut State, ev: rune::PointerEvent, tx: &mut Tx| {
            tx.live_only();
            let view = &s.views[p];
            if !s.settings.hover_animated() || s.panes[p].shown_mode() != ViewMode::Details || s.panes[p].error.is_some() {
                if view.hover_row.get().is_some() {
                    view.clear_hover();
                }
                return;
            }
            let scroll = view.scroll.get();
            let content_x = ev.x + scroll.x;
            let content_y = ev.y + scroll.y - HEADER_H;
            let pane = &s.panes[p];
            let expanded = s.settings.expandable_folders
                && pane.expand.has_expanded()
                && !pane.expand.rows.is_empty();
            let mut cols_w = s.layout.columns[p];
            if expanded && pane.expand.max_depth_visible > 0 {
                cols_w[0] = cols_w[0].max(crate::expand::name_col_min_width(s.zoom[p].icon_size(), pane.expand.max_depth_visible));
            }
            let total_w: f32 = cols_w.iter().sum();
            let split_slot = if s.settings.side_columns { SPLIT_SLOT_W } else { 0.0 };
            let row_w = (total_w + split_slot).max(view.rect[2]);
            let rh = s.zoom[p].row_height().max(1.0);
            let row_count = if expanded { pane.expand.rows.len() } else { pane.entries.len() };
            let row = (ev.y >= HEADER_H && content_y >= 0.0 && content_x >= 0.0 && content_x < row_w && s.lasso.is_none())
                .then(|| (content_y / rh).floor() as usize)
                .filter(|&i| {
                    i < row_count
                        && (!expanded
                            || matches!(pane.expand.rows.get(i), Some(crate::expand::VisibleRow::Item { .. })))
                });
            match row {
                Some(i) => {
                    let rect = [2.0, HEADER_H + i as f32 * rh, (row_w - 4.0).max(0.0), rh];
                    if view.hover_row.replace(Some(i)).is_none() {
                        view.hover_rect.snap(rect);
                    } else {
                        view.hover_rect.set(rect);
                    }
                    view.hover_alpha.set(1.0);
                }
                // It fades where it was.
                None => {
                    view.hover_row.set(None);
                    view.hover_alpha.set(0.0);
                }
            }
        })
        .on_hover_change(move |s: &mut State, inside: bool, tx: &mut Tx| {
            tx.live_only();
            if !inside {
                s.views[p].hover_row.set(None);
                s.views[p].hover_alpha.set(0.0);
            }
        })
        // Ctrl + mouse wheel smoothly zooms row height, icons, and text.
        .on_wheel(move |s: &mut State, e: rune::WheelEvent, tx: &mut Tx| {
            // List's columns run sideways and have nothing to scroll up and down: the wheel
            // scrolls them sideways, as in Windows Explorer. Shift's turn and a sideways swipe
            // stay Rune's; a swipe mostly up or down (a trackpad's carries a little sideways
            // too) is ours.
            if s.panes[p].shown_mode() == ViewMode::List && s.panes[p].entries.len() <= LIST_HORIZ_MAX && !(e.mods.ctrl || e.mods.cmd || e.mods.shift) && e.dx.abs() < e.dy.abs() {
                return wheel_sideways(s, p, e, tx);
            }
            // The zoom is Details': the other views keep their sizes.
            if !(e.mods.ctrl || e.mods.cmd) || s.panes[p].shown_mode() != ViewMode::Details {
                return false;
            }
            let delta = if e.dy > 0.0 { 1.0 } else if e.dy < 0.0 { -1.0 } else { 0.0 };
            if delta != 0.0 && s.zoom[p].step_by(delta, s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_after(std::time::Duration::ZERO);
            }
            true
        })
        // Trackpad pinch-to-zoom.
        .on_magnify(move |s: &mut State, e: rune::MagnifyEvent, tx: &mut Tx| {
            if s.panes[p].shown_mode() != ViewMode::Details {
                return false;
            }
            if s.zoom[p].scale_by(1.0 + e.delta, s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_after(std::time::Duration::ZERO);
            }
            true
        })
        // Where the viewport is, for the lasso, and the rows in view below the header, which
        // Page Up and Page Down move by. Only handlers read them, so the view needn't run again.
        .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
            let prev_w = s.views[p].rect[2];
            s.views[p].rect = r;
            let details_resized = s.panes[p].shown_mode() == ViewMode::Details && (prev_w - r[2]).abs() > 0.5;
            if !fit_view(s, p) && !details_resized {
                tx.live_only();
            }
        })
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| crate::lasso::drag(s, p, d, tx))
        .on_secondary_press(move |s: &mut State, at: rune::PointerPress, tx: &mut Tx| {
            s.active = p;
            s.panes[p].selected.clear();
            tx.focus(pane_key(p), false);
            actions::open_context_menu(s, p, at);
        })
        .child(table);
    let key = list_key(p);
    let viewport = s.edges[p].list.on(viewport);
    // How far apart the rows are that scroll up and down, for the thumb's steps
    // (the kit's `ScrollBarStyle::row_pitch`): List's columns scroll sideways until it runs in rows.
    let pitch = match mode {
        ViewMode::Details => s.zoom[p].row_height(),
        ViewMode::List if n > LIST_HORIZ_MAX => ROW_H,
        ViewMode::List => 0.0,
        _ => mode.tile_metrics().1 + GRID_GAP,
    };
    // Behind the list, the header's rule runs on to the right edge: where the columns end short
    // of it, the header doesn't stop at the last one, and the bar's gutter sits under it.
    let header_rest = show_header.then(|| el().key("header-rest").pin(Some(0.0), Some(0.0), Some(0.0), None).h(HEADER_H).border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak));
    col().key(pane_key(p))
        .focusable(true)
        .no_focus_ring()
        .tab_always(true)
        .label(tr!("ui.pane_number", number = p + 1))
        .w(0.0)
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| dropped(s, p, files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation()))
        .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| crate::drop_feedback(s, p, info))
        .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| pane_drop_hover(s, p, over, tx))
        .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| pane_drop_hover(s, p, true, tx))
        .children(header_rest)
        .child(crate::scrollbars::xy_bars(k, &key, viewport, header_h, pitch, s.waker.clone()).w_full().h_full())
}

/// The wheel in List's columns, turned sideways: a notch glides as Rune's own do, a trackpad's
/// points move it at once, each from where the last one headed while the columns are still on
/// the way there (or haven't moved yet this frame). A wheel at an end it can't go past is left to
/// Rune.
fn wheel_sideways(s: &mut State, p: usize, e: rune::WheelEvent, tx: &mut Tx) -> bool {
    let wheel = s.settings.wheel_scroll;
    let view = &mut s.views[p];
    let at = view.scroll.get();
    let now = std::time::Instant::now();
    // Moved by anything else since (another folder, the scroll bar), it starts from there.
    let from = match view.wheel_x {
        Some((set_out, aim, when)) if now.duration_since(when).as_secs_f32() < 0.3 && at.x >= set_out.min(aim) - 0.5 && at.x <= set_out.max(aim) + 0.5 => aim,
        _ => at.x,
    };
    // Windows set to scroll a screen at a time: a notch moves the columns by their own width, as
    // a page down the rows would by their height (Rune's 87.5 %), not by the list's height.
    let dy = if e.page { e.dy.signum() * e.ticks.map_or(1.0, f32::abs) * 0.875 * at.w } else { e.dy };
    // Positive `dy` moves the content down: here it moves it right, back towards the start.
    let to = (from - dy).clamp(0.0, at.max_x);
    if to == from {
        return false;
    }
    view.wheel_x = Some((at.x, to, now));
    // A notch is the hand's, glide or not: the hover leaves a column that moves away and a held
    // press doesn't click after the scroll. With the glide off it lands in the frame it comes.
    if e.notch {
        let spring = if wheel.glides() { wheel.spring() } else { rune::Spring::NONE };
        tx.scroll_to_with_hand(list_key(p), to, 0.0, spring);
    } else {
        tx.scroll_to_instant(list_key(p), to, 0.0);
    }
    tx.live_only();
    true
}
