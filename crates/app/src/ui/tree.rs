use super::*;

// ---------------------------------------------------------------------------------------------
// Location tree

/// A row of a pane's tree: a heading, a note under a node being read, or a node with its arrow
/// (which opens and closes it), icon and name (a click opens the folder; a double click opens
/// or closes the node, as in Explorer). The row the keyboard is on shows a ring while the tree
/// has focus.
fn tree_line(s: &State, k: &Kit, p: usize, line: &crate::tree::Line, places_keys: &[String]) -> El {
    use crate::tree::Line;
    let indent = |depth: usize| 4.0 + depth as f32 * 16.0;
    let animated = s.settings.selection_animated();
    let fade = |e: El| {
        if animated {
            e.transition(rune::Transition::opacity())
                .transition_motion(rune::Curve::tween(0.11, rune::Easing::EASE_OUT), rune::Curve::tween(0.08, rune::Easing::EASE_IN))
        } else {
            e
        }
    };
    let (depth, node, open, empty, on) = match line {
        Line::Section { section, label, count, collapsed, show_customize, primary_customize, divider } => {
            return crate::sidebar::section_header_row(s, k, p, *section, label, *count, *collapsed, *show_customize, *primary_customize, *divider);
        }
        Line::Divider { key } => {
            return fade(
                row()
                    .key(format!("t:{key}"))
                    .w(tree_shown_w(s, p))
                    .sticky_left(0.0)
                    .h(crate::tree::SECTION_DIVIDER_H)
                    .px(10.0)
                    .center_y()
                    .child(el().w_full().h(1.0).fill(k.c.border_weak)),
            );
        }
        Line::Note { depth, text: note, .. } => {
            return fade(
                row()
                    .key(format!("t:{}", line.key()))
                    .w_full()
                    .h(ROW_H)
                    .pl(indent(*depth) + 22.0)
                    .center_y()
                    .child(text(note.clone()).font(k.ty.text_xsmall).color(k.c.text_faint).truncate().shrink().min_w(0.0).help_when_truncated(note.clone())),
            );
        }
        Line::Node { depth, node, open, empty, on, .. } => (*depth, node, *open, *empty, *on),
    };
    let arrow = if node.opens && !empty {
        let n = node.clone();
        let chevron = if s.settings.selection_animated() {
            icon(&icons::CHEVRON, 12.0)
                .color(k.c.icon_faint)
                .origin(0.5, 0.5)
                .rotate(if open { std::f32::consts::FRAC_PI_2 } else { 0.0 })
                .rotate_motion(crate::anim::ui_spring())
        } else {
            icon(if open { &icons::CHEVRON_DOWN } else { &icons::CHEVRON }, 12.0).color(k.c.icon_faint)
        };
        row()
            .key("arrow")
            .size(16.0, 16.0)
            .center()
            .radius(k.radius.sm)
            .hover(k.alpha(k.c.text_base, 0.08))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| crate::tree::toggle(s, p, &n))
            .child(chevron)
    } else {
        el().size(16.0, 16.0)
    };
    let (go, flip, here) = (node.clone(), node.clone(), line.key());
    let (ctx_node, ctx_here) = (node.clone(), here.clone());
    // As in the list, the keyboard's row is outlined only when it isn't the folder shown: that
    // row's fill already says where the keyboard is.
    let keyboard = s.tree.focused[p] && !on && crate::tree::cursor(s, p) == Some(here.as_str());
    // A file drag over the row lands in its folder, lit as a pane is (see `crate::drop_plan`).
    let drop_on = crate::drop_row_of(s, p, false) == Some(here.as_str());
    // Pinned rows only accept drops when their resolved location is editable.
    let drop_target = match &node.id {
        crate::tree::NodeId::Pinned(_) => node.to.clone().filter(actions::editable),
        _ => node.to.clone(),
    };
    let (drop_to, feedback_to, hover_to, move_to, middle_to) = (drop_target.clone(), drop_target.clone(), drop_target.clone(), drop_target, node.to.clone());
    let (name, hover_key, move_key) = (node.label.clone(), here.clone(), here.clone());
    let is_pinned = matches!(node.id, crate::tree::NodeId::Pinned(_));
    let is_missing = match &node.id {
        crate::tree::NodeId::Pinned(id) | crate::tree::NodeId::Recent(id) => s.missing_bookmarks.contains(id),
        _ => false,
    };
    let tooltip = match &node.id {
        crate::tree::NodeId::Pinned(id) => s.bookmarks.pinned_by_id(id).map(|pin| {
            let path = pin.target.display_path();
            if is_missing {
                format!("{path} ({})", t!("actions.bookmark_not_available"))
            } else {
                path
            }
        }),
        crate::tree::NodeId::Recent(id) => s.bookmarks.recent_by_id(id).map(|rec| {
            let path = rec.target.display_path();
            if is_missing {
                format!("{path} ({})", t!("actions.bookmark_not_available"))
            } else {
                path
            }
        }),
        _ => None,
    };
    let mut item = row()
        .key(format!("t:{}", line.key()))
        .role("treeitem")
        .label(node.label.clone())
        .level(depth as u32 + 1)
        .checked(on);
    if let Some(tip) = tooltip {
        item = item.help(tip);
    }
    if on {
        // Screen readers say the folder the pane shows is the current one.
        item = item.current(rune::Current::Location);
    }
    if node.opens && !empty {
        item = item.expanded(open);
    }
    // The ring of the keyboard's row, or of the row a drag is over: as wide as the tree shows and
    // held at its left edge, not the row's width, which a long name anywhere in the tree makes
    // wider than the tree, its right end out of view.
    let ring = if drop_on {
        Some((k.c.text_accent, 1.5))
    } else if keyboard {
        Some((k.c.border_focus, 1.0))
    } else {
        None
    };
    if let Some((color, width)) = ring {
        let shown = tree_shown_w(s, p);
        item = item.radius(k.radius.sm).child(el().key("ring").absolute(0.0, 0.0).w(shown).h(line.height()).sticky_left(0.0).border(width, color).radius(k.radius.sm));
    }
    // The folder shown is lit as a selected row of the list is.
    let fill = if drop_on {
        k.alpha(k.c.text_accent, if k.dark { 0.32 } else { 0.22 })
    } else if on {
        selection_fill(k)
    } else {
        Color::TRANSPARENT
    };
    let row_icon = match &node.id {
        crate::tree::NodeId::Recent(id) => {
            let glyph = s.bookmarks.recent_by_id(id).map_or(&icons::FILE, |rec| {
                let dummy = crate::model::Entry {
                    id: rec.id.clone(),
                    name: rec.name.clone(),
                    is_dir: false,
                    size: rec.size,
                    modified: None,
                    target: None,
                    mime: rec.mime.clone(),
                    md5: None,
                    starred: false,
                    drive_origin: None,
                };
                kind_icon(dummy.kind())
            });
            icon(glyph, 16.0).color(if is_missing { k.c.text_faint } else { k.c.icon_muted })
        }
        crate::tree::NodeId::CloudsGroup | crate::tree::NodeId::RecentGroup => {
            icon(node.fallback, 15.0).color(if matches!(node.id, crate::tree::NodeId::CloudsGroup) { k.c.text_accent } else { k.c.icon_muted })
        }
        _ => shell_icon(s, node.icon.as_ref(), node.fallback, 16.0),
    };
    let allows_drop_handlers = matches!(node.id, crate::tree::NodeId::Network) || drop_to.is_some();
    let (silent_hover_key, silent_move_key) = (hover_key.clone(), move_key.clone());
    let base = item
        .fill(fill)
        .hover(if on { fill } else { k.alpha(k.c.text_base, 0.05) });
    let base = if allows_drop_handlers {
        base.on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| {
            if let Some(to) = &drop_to {
                let plan = crate::landing_plan(s, Some(to), files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation());
                crate::dropped_into(s, p, to.clone(), files, plan);
            }
        })
        .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| crate::folder_drop_feedback(s, feedback_to.as_ref(), &name, info))
        .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| crate::folder_drop_hover(s, crate::DropRow::Tree(p, hover_key.clone()), hover_to.as_ref(), over, tx))
        // Ctrl and Shift change what the drop does, and so whether it's lit.
        .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| crate::folder_drop_hover(s, crate::DropRow::Tree(p, move_key.clone()), move_to.as_ref(), true, tx))
    } else {
        base.on_drop_files(|_: &mut State, _: &[PathBuf], _: &mut Tx| {})
            .drop_feedback(|_: &State, _: &rune::DropInfo<'_>| rune::DropFeedback::none())
            .on_drop_hover(move |s: &mut State, _, _| crate::silent_drop_refuse(s, crate::DropRow::Tree(p, silent_hover_key.clone())))
            .on_drop_move(move |s: &mut State, _: rune::PointerEvent, _| crate::silent_drop_refuse(s, crate::DropRow::Tree(p, silent_move_key.clone())))
    };
    let mid_node_id = go.id.clone();
    let base = base
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            crate::tree::set_cursor(s, p, here.clone());
            match &go.id {
                crate::tree::NodeId::Pinned(id) => actions::open_pinned(s, p, id, tx),
                crate::tree::NodeId::Recent(_) => {}
                _ => match &go.to {
                    Some(to) => navigate(s, p, to.clone()),
                    None => crate::tree::toggle(s, p, &go),
                },
            }
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| match &flip.id {
            crate::tree::NodeId::Recent(id) => actions::open_recent(s, p, id, tx),
            crate::tree::NodeId::Pinned(_) => {}
            _ => crate::tree::toggle(s, p, &flip),
        })
        // A middle click opens the folder in a new tab behind the one in view, as in Explorer.
        .on_middle_press(move |s: &mut State, tx: &mut Tx| {
            if p != crate::layout::PICKER_PANE {
                if let crate::tree::NodeId::Pinned(id) = &mid_node_id {
                    crate::tree::open_pinned_in_new_tab(s, p, id, tx);
                } else if let Some(to) = &middle_to {
                    let to = crate::encrypted::opened(s, to.clone());
                    crate::tabs::open_tab_behind(s, p, to);
                }
            }
        })
        .on_secondary_press(move |s: &mut State, at: rune::PointerPress, _: &mut Tx| {
            s.active = p;
            crate::tree::set_cursor(s, p, ctx_here.clone());
            s.sidebar_section_menu = None;
            s.tree_menu = Some((p, (*ctx_node).clone(), open, empty, at));
        });
    let place_info = crate::sidebar::place_item_key(&node.id).and_then(|key| places_keys.iter().position(|k| k == &key).map(|idx| (key, idx)));
    let active_place_drag = s.place_drag.as_ref().filter(|d| d.pane == p && d.moved);
    let mut base = base;
    if let Some((drag_key, idx)) = &place_info {
        let layout_key = drag_key.clone();
        let drag_key_cb = drag_key.clone();
        let drag_label = node.label.clone();
        let drag_icon = node.icon.clone();
        let drag_fallback = node.fallback;
        let idx = *idx;
        base = base
            .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
                s.sidebar_drag_rects.insert((p, layout_key.clone()), r);
                tx.live_only();
            })
            .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
                crate::sidebar::place_drag_handler(s, p, drag_key_cb.clone(), drag_label.clone(), drag_icon.clone(), drag_fallback, is_pinned, idx, d, tx);
            });
        if active_place_drag.is_some_and(|d| d.key == *drag_key) {
            base = base.opacity(0.0).cursor(Cursor::Grabbing);
        } else if let Some(d) = active_place_drag {
            let slide = crate::sidebar::drag_slide(d.from_index, d.dest_index, idx, ROW_H);
            base = base.offset(0.0, slide).animated_changes().motion(crate::anim::ui_spring());
        }
    }
    let item = base.w_full().h(line.height()).pl(indent(depth)).pr(6.0).gap(4.0).center_y();
    let item = if active_place_drag.is_none() { fade(item) } else { item };
    let is_clouds = matches!(node.id, crate::tree::NodeId::CloudsGroup);
    let is_recent_group = matches!(node.id, crate::tree::NodeId::RecentGroup);
    let has_trailing = is_pinned || is_clouds || (is_recent_group && !open);
    let name = text(node.label.clone()).font(k.ty.text_small).color(if is_missing { k.c.text_faint } else { k.c.text_base });
    let name = if has_trailing { name.truncate().grow(1.0).min_w(0.0) } else { name };
    let inner = row().gap(6.0).center_y().child(row_icon);
    let inner = match tree_meter(s, &node.id) {
        // A disk's free space, or a cloud account's quota, in a bar under its name, as
        // Explorer's Storage rows: the row is taller (`tree::METER_ROW_H`) and the bar one width
        // whatever the name's. A tree too narrow for it shrinks the bar to what it shows past the
        // icon, rather than cutting its end off.
        Some((used, help)) => {
            let room = tree_shown_w(s, p) - (indent(depth) + 16.0 + 4.0 + 16.0 + 6.0) - 6.0;
            let bar = capacity_bar(k, used, 5.0).key("meter").w(room.clamp(TREE_BAR_MIN_W, TREE_BAR_W));
            let label = col().grow(1.0).min_w(0.0).gap(2.0).child(name).child(bar);
            inner.grow(1.0).min_w(0.0).child(if help.is_empty() { label } else { label.help(help) })
        }
        None if has_trailing => inner.grow(1.0).min_w(0.0).child(name),
        None => inner.child(name),
    };
    let inner = if is_pinned {
        inner.child(icon(&icons::M_PIN, 12.0).color(if is_missing { k.c.text_faint } else { k.c.icon_faint }))
    } else if is_clouds {
        let mut row_with_badges = inner;
        if !open {
            let glyphs = crate::sidebar::clouds_preview_icons(s);
            if !glyphs.is_empty() {
                let mut micro = row().gap(2.0).center_y();
                for g in glyphs {
                    micro = micro.child(icon(g, 11.0));
                }
                row_with_badges = row_with_badges.child(micro);
            }
        }
        let count = s.accounts.len() + s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)).count();
        row_with_badges.child(crate::sidebar::compact_count_badge(k, count))
    } else if is_recent_group && !open {
        inner.child(crate::sidebar::compact_count_badge(k, s.bookmarks.displayed_recent().len()))
    } else {
        inner
    };
    if has_trailing {
        let content_w = (tree_shown_w(s, p) - indent(depth) - 6.0).max(40.0);
        let mut hdr = row().w(content_w).gap(4.0).center_y().child(arrow).child(inner);
        if is_clouds {
            hdr = hdr.key(format!("sb-clouds-hdr-{p}"));
        }
        item.child(hdr)
    } else {
        item.child(arrow).child(inner)
    }
}

/// A selected row's fill, in the list and the tree alike.
pub(crate) fn selection_fill(k: &Kit) -> Color {
    k.alpha(k.c.text_accent, if k.dark { 0.26 } else { 0.18 })
}

/// How wide the bar under a tree row's name is, in a tree wide enough for it, and at least.
const TREE_BAR_W: f32 = 124.0;
const TREE_BAR_MIN_W: f32 = 12.0;

/// How wide pane `p`'s tree shows its rows, short of the scroll bar's gutter.
pub(crate) fn tree_shown_w(s: &State, p: usize) -> f32 {
    s.layout.tree[p] - crate::scrollbars::GUTTER - 1.0
}

/// A capacity bar, as Explorer draws a disk's: the share in use over a track as wide as it's
/// given, red once nine tenths are used. `None`: nothing known yet, the track alone.
pub(crate) fn capacity_bar(k: &Kit, used: Option<f32>, height: f32) -> El {
    let track = k.alpha(k.c.text_base, if k.dark { 0.16 } else { 0.12 });
    // A tile's thick bar has round ends and Explorer's own strong blue and red, which a wide
    // bar in the selection's lighter blue looks washed out beside; a tree row's thin one has
    // nearly square ends and the app's accent.
    let tile = height > 6.0;
    let r = if tile { 3.0 } else { 1.0 };
    let mut bar = row().w_full().h(height).radius(r).fill(track);
    // A known empty disk keeps a sliver, apart from one whose space isn't known yet.
    if let Some(used) = used {
        // The kit's danger red is a text colour, too dark for a bar on a light window.
        let full = match (tile, k.dark) {
            (true, true) => rune::oklch(0.70, 0.19, 22.0),
            (false, true) => k.c.danger.fg,
            (_, false) => rune::oklch(0.60, 0.21, 27.0),
        };
        let fill = if used >= 0.9 {
            full
        } else if tile {
            rune::oklch(0.52, 0.15, 255.0)
        } else {
            k.c.text_accent
        };
        // A sliver still shows on a nearly empty disk. The fill rounds its own ends rather than
        // being clipped by the track's: a soft clip blurs the bar's top and bottom edges.
        let end = if used >= 0.99 { r } else { 0.0 };
        bar = bar.child(el().w_frac(used.max(0.02)).h_full().corners([r, end, end, r]).fill(fill));
    }
    bar
}

/// The bar under a tree row's name, and its words on hover: a disk under Unidades, or a cloud
/// account under Contas whose service reports a quota. `None`: no bar. The share used is
/// `None` until it's read, which shows the track alone.
pub(crate) fn tree_meter(s: &State, id: &crate::tree::NodeId) -> Option<(Option<f32>, String)> {
    use crate::tree::NodeId;
    match id {
        NodeId::Disk(d) if s.settings.sidebar.local_drive_bars => Some(match s.disk_space.get(d) {
            Some(sp) => (Some(sp.used()), tr!("common.free_free_of_total", free = format_size(sp.free), total = whole_size(sp.total))),
            None => (None, String::new()),
        }),
        NodeId::Account(email) if s.settings.sidebar.cloud_account_bars => quota_meter(drive_quota(s, email)),
        NodeId::Server(id, path) if path.is_empty() && s.settings.sidebar.cloud_account_bars => {
            let sv = s.servers.list.iter().find(|sv| &sv.id == id && !crate::servers::is_encrypted(sv))?;
            quota_meter(server_quota(s, sv))
        }
        _ => None,
    }
}

/// An account's bar: only where its service reports a limit. An account with none (Telegram,
/// B2, a server, Google without a limit) shows no bar.
fn quota_meter(q: HubQuota) -> Option<(Option<f32>, String)> {
    match q {
        HubQuota::Known { total, free, used_frac, .. } => Some((Some(used_frac), tr!("common.free_free_of_total", free = format_size(free), total = whole_size(total)))),
        HubQuota::Loading => Some((None, String::new())),
        HubQuota::UnlimitedUsed { .. } | HubQuota::Info(_) => None,
    }
}

/// The scroll view of pane `p`'s tree, which `poll` scrolls to the folder shown.
pub(crate) fn tree_key(p: usize) -> String {
    format!("tree-scroll-{p}")
}

/// Estimates the horizontal width needed to show every row in `lines` without clipping, so the
/// tree's horizontal scroll bar appears whenever nested folders or long account names overflow.
fn tree_content_width(lines: &[crate::tree::Line]) -> f32 {
    let mut widest: f32 = 0.0;
    for line in lines {
        let w = match line {
            crate::tree::Line::Section { .. } | crate::tree::Line::Divider { .. } => 0.0,
            crate::tree::Line::Note { depth, text, .. } => {
                4.0 + (*depth as f32) * 16.0 + 22.0 + text.chars().count() as f32 * 7.0 + 16.0
            }
            crate::tree::Line::Node { depth, node, open, .. } => {
                let collapsed_badge_row = matches!(node.id, crate::tree::NodeId::Pinned(_) | crate::tree::NodeId::CloudsGroup)
                    || (matches!(node.id, crate::tree::NodeId::RecentGroup) && !*open);
                if collapsed_badge_row {
                    0.0
                } else {
                    4.0 + (*depth as f32) * 16.0 + 16.0 + 4.0 + 16.0 + 6.0 + node.label.chars().count() as f32 * 8.0 + 20.0
                }
            }
        };
        if w > widest {
            widest = w;
        }
    }
    widest
}

/// The tree beside pane `p` (see [`crate::tree`]), at the width dragged for it.
pub(super) fn tree(s: &State, k: &Kit, p: usize) -> El {
    let tree_bg = k.alpha(k.c.text_base, if k.dark { 0.02 } else { 0.015 });
    col()
        .key(format!("tree-wrap-{p}"))
        .w(s.layout.tree[p])
        .h_full()
        .fill(tree_bg)
        .clip_rounded(0.0)
        // A drag over the tree lands only in its folders (see `tree_line`): off them, over a
        // heading or below the rows, it's refused rather than landing in the pane's folder.
        .on_drop_files(|_: &mut State, _: &[PathBuf], _: &mut Tx| {})
        .drop_feedback(|_: &State, _: &rune::DropInfo<'_>| rune::DropFeedback::none())
        .child(tree_view(s, k, p, |viewport| s.edges[p].tree.on(viewport)))
}

/// Pane `p`'s tree with its scroll bars, filling what holds it:
/// only the rows in view are built, so a node with thousands of folders opens at once. It's one
/// Tab stop that keeps the keyboard itself (its rows come and go as it scrolls), naming the row
/// the keyboard is on for screen readers. `wrap` adds to its scroll view (a pane's drop edges).
pub(crate) fn tree_view(s: &State, k: &Kit, p: usize, wrap: impl FnOnce(El) -> El) -> El {
    let lines = std::rc::Rc::new(crate::tree::lines(s, p));
    // At least as wide as the tree shows (its width less the scroll bar's gutter), so a row's
    // highlight reaches across it whatever the rows' names, and grows only with a name that
    // reaches past it.
    // A point short of it, so no rounding at a fractional scale makes a sideways bar.
    let min_w = tree_content_width(&lines).max(tree_shown_w(s, p));
    let (keys, kit, n) = (lines.clone(), k.clone(), lines.len());
    let places_keys: std::rc::Rc<Vec<String>> = std::rc::Rc::new(
        lines
            .iter()
            .filter_map(|l| match l {
                crate::tree::Line::Node { node, .. } => crate::sidebar::place_item_key(&node.id),
                _ => None,
            })
            .collect(),
    );
    let heights: Vec<f32> = lines.iter().map(crate::tree::Line::height).collect();
    // Screen readers say a folder's place among its siblings ("2 of 3"), not among every row.
    let places = crate::tree::set_positions(&lines);
    let mut missing: Vec<String> = s.missing_bookmarks.iter().cloned().collect();
    missing.sort();
    let animated = s.settings.selection_animated();
    let growth = if animated {
        GrowthSpec { spring: crate::anim::ui_spring(), ..GrowthSpec::default() }
    } else {
        GrowthSpec { spring: rune::Spring::NONE, ..GrowthSpec::default() }
    };
    let mut rows = col()
        .key("tree")
        .w_full()
        .min_w(min_w)
        .pb(6.0)
        .growth(growth)
        .virtual_rows(
            n,
            ROW_H,
            move |_: &State, i| Cow::Owned(format!("t:{}", keys[i].key())),
            move |s: &State, i| {
                let mut row_el = tree_line(s, &kit, p, &lines[i], &places_keys);
                if let Some(d) = s.sidebar_section_drag.as_ref().filter(|d| d.pane == p && d.moved)
                    && d.target_vis_idx >= d.visible_sections.len()
                    && !(d.target_vis_idx == d.from_vis_idx || d.target_vis_idx == d.from_vis_idx + 1)
                    && d.last_section_end_key.as_deref() == Some(lines[i].key().as_str())
                {
                    row_el = row_el.child(crate::sidebar::drop_indicator_line(&kit, 8.0).absolute(0.0, lines[i].height() - 2.0));
                }
                row_el
            },
        )
        // A row with a bar under its name is taller than the others.
        .virtual_row_heights(move |_: &State, i| heights.get(i).copied())
        .virtual_row_set_pos(move |i| places.get(i).copied().flatten())
        .virtual_rows_version((
            s.tree.version,
            s.panes[p].moves,
            s.accounts.len(),
            s.servers.list.len(),
            missing,
            crate::drop_row_of(s, p, false).map(str::to_string),
            s.place_drag.as_ref().filter(|d| d.pane == p && d.moved).map(|d| (d.key.clone(), d.dest_index)),
            s.sidebar_section_drag.as_ref().filter(|d| d.pane == p && d.moved).map(|d| (d.section, d.target_vis_idx)),
            s.sidebar_customize.as_ref().map(|c| c.pane == p),
            s.sidebar_section_menu.as_ref().map(|m| (m.0 == p, m.1)),
            (
                s.settings.sidebar.local_drive_bars,
                s.settings.sidebar.cloud_account_bars,
                s.settings.sidebar.group_cloud_accounts,
            ),
        ));
    if !animated {
        rows = rows.instant_changes();
    } else {
        rows = rows.motion(crate::anim::ui_spring());
    }
    let at = crate::tree::cursor(s, p).map(|c| format!("t:{c}")).unwrap_or_default();
    let key = tree_key(p);
    let mut viewport = col()
        .key(key.clone())
        .role("tree")
        .label(t!("common.folders"))
        .focusable(true)
        // The row the keyboard is on shows focus with its own ring, while the tree has focus
        // however it got it (Tab from the search field, a click). Switching windows keeps it.
        .no_focus_ring()
        .on_focus_change(move |s: &mut State, on, _: &mut Tx| crate::tree::focus(s, p, on))
        .active_descendant(at)
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == rune::Key::Tab && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt {
                match crate::keyboard::tree_tab_action(p, ev.mods.shift) {
                    crate::keyboard::TabAction::Yield => return false,
                    crate::keyboard::TabAction::Focus(target) => {
                        tx.focus(target, true);
                        return true;
                    }
                }
            }
            crate::tree::key(s, p, ev, tx)
        })
        .w_full()
        .h_full()
        .scroll_xy()
        .child(rows);
    if !animated {
        viewport = viewport.instant_changes();
    }
    // The bars sit in gutters of their own, so scrolled folder names clip cleanly before them.
    crate::scrollbars::xy_bars(k, &key, wrap(viewport), 0.0, ROW_H, s.waker.clone()).w_full().h_full()
}
