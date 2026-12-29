use super::*;

/// The line around pane `p` and its tabs: the accent while a drop would land there, a hint of
/// it on the active pane.
pub(super) fn pane_border(s: &State, k: &Kit, p: usize) -> Color {
    if !s.tabs[p].is_picker() && s.panes[p].drop_over {
        k.c.text_accent
    } else if s.active == p {
        // Just a hint of the accent: the active pane shouldn't shout.
        k.alpha(k.c.border_focus, 0.3)
    } else {
        k.c.border_weak
    }
}

/// The panes whose tabs sit in the title bar in file explorer mode: the top row's.
pub(super) fn title_panes(s: &State) -> &'static [usize] {
    match s.settings.pane_layout {
        crate::settings::PaneLayout::One => &[0],
        _ => &[0, 1],
    }
}

/// Whether pane `p`'s tabs are drawn in the title bar rather than over the pane.
fn tabs_in_title(s: &State, p: usize) -> bool {
    s.settings.explorer_mode && title_panes(s).contains(&p)
}

pub(crate) fn pane(s: &State, k: &Kit, p: usize, backdrop: bool, layer: &mut Vec<El>) -> El {
    let pane = &s.panes[p];
    let is_picker = s.tabs[p].is_picker();
    let drop_over = !is_picker && pane.drop_over;
    let border = pane_border(s, k, p);
    // Under Mica the card lets it through, and with it the folder tree and the status bar; the
    // bars on top, the file list and the "+" picker keep the pane's own background.
    let card_fill = if drop_over {
        k.alpha(k.c.text_accent, 0.06)
    } else if backdrop {
        Color::TRANSPARENT
    } else {
        k.c.bg_base
    };
    // Over a drop, those parts carry the card's highlight, which they cover.
    let solid_fill = if drop_over { k.c.bg_base.mix(k.c.text_accent, 0.06) } else { k.c.bg_base };
    let solid = |e: El| if backdrop { e.fill(solid_fill) } else { e };
    // On a side where the card meets the window's edge, that edge is its line: the card draws
    // none there, and its corners on that side are square, as the window rounds its own.
    let (right, bottom, left) = window_edges(s, p);
    let line = |at_edge: bool| if at_edge { 0.0 } else { 1.0 };
    let round = |at_edge: bool| if at_edge { 0.0 } else { k.radius.sm };

    let mut card = col()
        .key(format!("pane-card-{p}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .corners([0.0, 0.0, round(right || bottom), round(left || bottom)])
        .fill(card_fill)
        .border_sides(if drop_over { [2.0, 2.0, 2.0, 2.0] } else { [0.0, line(right), line(bottom), line(left)] }, border)
        .clip_rounded(0.0)
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| key(s, p, ev, tx))
        .on_press(move |s: &mut State| s.active = p)
        // A press anywhere in the pane under its tabs gives F2 back to its files.
        .on_any_press(move |s: &mut State, _, at: rune::PointerEvent, _: &mut Tx| {
            let inside = at.x >= 0.0 && at.y >= 0.0 && at.x <= at.w && at.y <= at.h;
            if inside && s.tab_armed.is_some_and(|(q, _)| q == p) {
                s.tab_armed = None;
            }
        })
        // The mouse's side buttons go back and forward in the tab's history; over the "+"
        // picker they do nothing, rather than reach the other pane.
        .on_button(move |s: &mut State, button, _: &mut Tx| crate::side_button(s, p, button))
        // While the folder loads (or a search runs), the arrow with the busy circle, as in
        // Explorer: the pane still takes clicks. Buttons and fields keep their own pointers.
        .cursor(if !is_picker && pane.loading { Cursor::Progress } else { Cursor::Default });

    if is_picker {
        card = card.child(solid(
            col()
                .key(pane_key(p))
                .focusable(true)
                .tab_always(true)
                .label(tr!("ui.pane_number", number = p + 1))
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(new_tab_picker(s, k, p, layer)),
        ));
    } else {
        card = card
            // The drag left the pane, its tree's folders included, or dropped.
            .on_drop_hover_within(move |s: &mut State, over, _: &mut Tx| {
                if !over {
                    crate::autoscroll::left(&mut s.autoscroll, p);
                    #[cfg(windows)]
                    crate::dragwheel::stop();
                }
            })
            // Held near the top or bottom of the list or the tree, the drag scrolls it, also
            // over the tree's folders, which take the drop themselves.
            .on_drop_move_within(move |s: &mut State, at: rune::PointerEvent, tx: &mut Tx| {
                // The wheel scrolls the list or tree under the drag too (Windows sends it to the
                // program the drag came from otherwise).
                #[cfg(windows)]
                if let Some(waker) = &s.waker {
                    crate::dragwheel::start(&s.outbox, waker);
                }
                crate::autoscroll::moved(&mut s.autoscroll, p, (at.window_x, at.window_y), tx.clock(), tx)
            })
            .child(solid(navbar(s, k, p, layer)))
            .child(solid(pane_actions(s, k, p, layer)))
            .child(solid(search_bar(s, k, p)))
            .child({
                let mut body = row().key("body").instant_changes().w_full().grow(1.0).min_h(0.0);
                if s.show_tree[p] {
                    body = body
                        .child(tree(s, k, p))
                        .child(
                            splitter(k, "tree-split", 5.0, Split::Right, move |s: &mut State| &mut s.layout.tree[p], layout::TREE_W, clamp_tree)
                                .child(el().w(1.0).h_full().fill(k.c.border_weak)),
                        );
                }
                let view_el = if p != layout::PICKER_PANE
                    && s.panes[p].has_active_plugin_view()
                    && let Some((pi, ci, _)) = s.panes[p].plugin_view
                    && let Location::Local(ref dir) = s.panes[p].loc
                {
                    col()
                        .key(pane_key(p))
                        .focusable(true)
                        .tab_always(true)
                        .label(tr!("ui.pane_number", number = p + 1))
                        .w(0.0)
                        .grow(1.0)
                        .h_full()
                        .min_w(0.0)
                        .min_h(0.0)
                        .on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| dropped(s, p, files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation()))
                        .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| crate::drop_feedback(s, p, info))
                        .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| pane_drop_hover(s, p, over, tx))
                        .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| pane_drop_hover(s, p, true, tx))
                        .on_press(move |s: &mut State| s.active = p)
                        .on_secondary_press(move |s: &mut State, at: rune::PointerPress, tx: &mut Tx| {
                            s.active = p;
                            s.panes[p].selected.clear();
                            tx.focus(pane_key(p), false);
                            s.menu = Some((p, at));
                        })
                        .child(s.plugins.render_pane_view(p, pi, ci, dir, s.panes[p].version, k.dark))
                } else {
                    list(s, k, p)
                };
                body.child(solid(view_el))
            })
            .child(statusbar(s, k, p));
    }

    let wrap = col()
        .key(format!("pane-wrap-{p}"))
        .w(0.0)
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        // Where a drag of Drive or server items is let go, tabs included, except those file
        // explorer mode puts in the title bar (see `drive_drag_ended`). Only that handler reads it, so the view needn't run again.
        .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
            s.pane_rects[p] = r;
            tx.live_only();
        });
    // Procurar pasta's pane has one folder, no tabs: its card closes over its top.
    if p == layout::PICKER_PANE {
        return wrap.child(card.border_sides([1.0, 1.0, 1.0, 1.0], border).corners([k.radius.sm; 4]));
    }
    if tabs_in_title(s, p) {
        return wrap.child(card);
    }
    wrap.child(tab_strip(s, k, p, border, None)).child(card)
}

/// Which of the window's edges pane `p` of Explorar runs to, as (right, bottom, left). The
/// bottom row reaches the bottom edge unless the transfer queue is open below it. Procurar
/// pasta's pane meets none.
pub(crate) fn window_edges(s: &State, p: usize) -> (bool, bool, bool) {
    use crate::settings::PaneLayout;
    if p == layout::PICKER_PANE {
        return (false, false, false);
    }
    let bottom_row = match s.settings.pane_layout {
        PaneLayout::One | PaneLayout::Two => true,
        PaneLayout::Four => p >= 2,
    };
    let (right, left) = match s.settings.pane_layout {
        PaneLayout::One => (true, true),
        PaneLayout::Two | PaneLayout::Four => (!p.is_multiple_of(2), p.is_multiple_of(2)),
    };
    (right, bottom_row && s.transfers.is_empty(), left)
}

/// A file drag came over (`over`) or left pane `p`'s folder: lit only where the drop would do
/// something; where it can't, the status bar says why.
pub(super) fn pane_drop_hover(s: &mut State, p: usize, over: bool, tx: &Tx) {
    let paths = tx.drag_paths().unwrap_or_default();
    let plan = over.then(|| crate::drop_plan(s, p, paths, tx.drag_mods(), tx.drag_operations()));
    s.panes[p].drop_over = plan.is_some_and(|plan| !matches!(plan, crate::DropPlan::Refuse(_)));
    crate::drop_note(s, plan);
}

/// How wide the view popover is, and its sides.
const VIEW_POPOVER_W: f32 = 404.0;
const VIEW_POPOVER_PAD: f32 = 12.0;
/// The diameter of the knob of a Regular `rune_kit::Slider`: its centre runs from half of it in
/// from the left end to half of it in from the right, which is where the stops' icons sit.
const SLIDER_KNOB: f32 = 18.0;

/// Pane `p`'s columns and page (what Page Up and Page Down move by) for its layout in its
/// viewport, `s.views[p].rect`: when the viewport changes, and when the layout or its size does.
/// True when the list has to be laid out again.
pub(crate) fn fit_view(s: &mut State, p: usize) -> bool {
    let r = s.views[p].rect;
    if r[2] > 0.0 {
        s.panes[p].miller.viewport_w = r[2];
    }
    if s.panes[p].is_miller_split() {
        let rh = s.zoom[p].row_height().max(1.0);
        s.page_rows[p] = ((r[3] - 12.0) / rh).floor().max(1.0) as usize;
        return false;
    }
    let mode = s.panes[p].shown_mode();
    if mode.is_tiled() {
        let (tile_w, tile_h, _) = mode.tile_metrics();
        let new_cols = grid_columns_for(r[2], tile_w);
        let visible_rows = (r[3] / (tile_h + GRID_GAP)).floor().max(1.0) as usize;
        s.page_rows[p] = (visible_rows * new_cols).max(1);
        let changed = s.grid_cols[p] != new_cols;
        s.grid_cols[p] = new_cols;
        changed
    } else if mode == ViewMode::List {
        let new_rows = list_rows_for(r[3]);
        let new_cols = grid_columns_for(r[2], LIST_COL_W);
        // A page: a column's items, or past LIST_HORIZ_MAX, where the items run in rows,
        // the rows in view.
        s.page_rows[p] = if s.panes[p].entries.len() > LIST_HORIZ_MAX { new_rows * new_cols } else { new_rows };
        let n = s.panes[p].entries.len();
        let shown = n <= LIST_HORIZ_MAX
            && !crate::lasso::columns_cover(s.views[p].columns.get(), s.views[p].scroll.get().x, r[2], 4.0, LIST_COL_W + LIST_COL_GAP, n.div_ceil(new_rows.max(1)));
        let needs_relayout = s.list_rows[p] != new_rows || shown || (n > LIST_HORIZ_MAX && s.grid_cols[p] != new_cols);
        s.list_rows[p] = new_rows;
        if s.panes[p].entries.len() > LIST_HORIZ_MAX {
            s.grid_cols[p] = new_cols;
        }
        needs_relayout
    } else {
        let rh = s.zoom[p].row_height().max(1.0);
        s.page_rows[p] = ((r[3] - HEADER_H) / rh).floor().max(1.0) as usize;
        false
    }
}

/// Pane `p`'s view popover, hanging from its view button: the layout (Details, List, Cards, Grid) as a
/// row of tiles, the size of that layout on a slider of five stops (not in List, which has no
/// sizes), and switches for what the panes show.
fn view_popover(s: &State, k: &Kit, p: usize) -> El {
    let mode = s.panes[p].view_mode;
    let inner = VIEW_POPOVER_W - 2.0 * VIEW_POPOVER_PAD;
    let title = |words: &str| text(words.to_string()).font(k.ty.text_small_medium).color(k.c.text_base);
    let line = || el().w_full().h(1.0).fill(k.c.border_weak);

    // Cards and Grid picked from another layout open at their middle size; picked again they
    // keep their own.
    let cards = if matches!(mode, ViewMode::Cards(_)) { mode } else { ViewMode::Cards(ViewMode::GRID_DEFAULT) };
    let grid = if mode.is_grid() { mode } else { ViewMode::Grid(ViewMode::GRID_DEFAULT) };
    let mut tiles = row().w_full().gap(6.0);
    for (name, choice) in [
        ("Details", ViewMode::Details),
        ("List", ViewMode::List),
        ("Cards", cards),
        ("Grid", grid),
    ] {
        let chosen = std::mem::discriminant(&mode) == std::mem::discriminant(&choice);
        let pick = move |s: &mut State| crate::set_view_mode(s, p, choice);
        tiles = tiles.child(choice_tile(k, format!("vm-tile-{p}-{name}"), choice.icon(), choice.label(), chosen, pick));
    }
    let mut body = col()
        .key(format!("view-popover-{p}"))
        .w(VIEW_POPOVER_W)
        .padding(VIEW_POPOVER_PAD)
        .gap(12.0)
        // A press between its controls stays in it, not on the scrim under it that closes it.
        .on_press(|_: &mut State| {})
        // Esc with its slider, a tile or a switch focused: the window's own Esc doesn't hear the
        // keys of the layer above it. The keys go back to the pane.
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key != rune::Key::Escape {
                return false;
            }
            s.view_mode_menu = None;
            tx.focus(pane_key(p), false);
            true
        })
        .child(col().w_full().gap(8.0).child(title(t!("ui.view_layout"))).child(tiles));

    if mode != ViewMode::List {
        let stop = match mode.stop() {
            Some(i) => usize::from(i),
            None => crate::anim::details_stop(s.zoom[p].target),
        }
        .min(ViewMode::GRID_STOPS - 1);
        let words = [
            t!("ui.view_size_extra_small"),
            t!("ui.view_size_small"),
            t!("ui.view_size_medium"),
            t!("ui.view_size_large"),
            t!("ui.view_size_extra_large"),
        ];
        let slider = rune_kit::Slider::new(format!("vm-size-{p}"), stop as f32)
            .range(0.0..=(ViewMode::GRID_STOPS - 1) as f32)
            .step(1.0)
            .width(inner)
            .label(t!("ui.size"))
            .hide_label()
            .value_text(words[stop])
            .on_change_tx(move |s: &mut State, v: f32, done, tx: &mut Tx| crate::set_view_size(s, p, v.round().max(0.0) as usize, done, tx))
            .build(k);
        // Each stop's icon centred under it: the row runs from the knob's centre at one end to its
        // centre at the other, less half an icon.
        let mut marks = row().w(inner).px(SLIDER_KNOB / 2.0 - 7.0).justify_between().a11y_hidden();
        for (i, glyph) in icons::VM_SIZE_STOPS.iter().enumerate() {
            marks = marks.child(icon(glyph, 14.0).color(if i == stop { k.c.text_accent } else { k.c.icon_muted }));
        }
        body = body.child(line()).child(col().w_full().gap(8.0).child(title(t!("ui.size"))).child(col().w_full().gap(4.0).child(slider).child(marks)));
    }

    // A switch row: its words left and the switch right, a press anywhere on it flips it.
    let switch_row = |key: &str, words: &'static str, on: bool, toggle: fn(&mut State)| {
        row()
            .key(format!("vm-{key}-{p}"))
            .w_full()
            .py(2.0)
            .gap(12.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .on_press(toggle)
            .child(text(words).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).grow(1.0))
            .child(opt_switch(k, format!("sw-vm-{key}-{p}"), words, on, toggle))
    };
    let switch_row_tx = |key: &str, words: &'static str, on: bool, toggle: fn(&mut State, &mut Tx)| {
        row()
            .key(format!("vm-{key}-{p}"))
            .w_full()
            .py(2.0)
            .gap(12.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .on_press(toggle)
            .child(text(words).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).grow(1.0))
            .child(primitives::opt_switch_tx(k, format!("sw-vm-{key}-{p}"), words, on, toggle))
    };
    let switches = col()
        .w_full()
        .gap(6.0)
        .child(switch_row("hidden", t!("ui.view_hidden_items"), s.settings.show_hidden, toggle_show_hidden))
        .child(switch_row("extensions", t!("ui.view_file_extensions"), s.settings.show_extensions, toggle_show_extensions))
        .child(switch_row("adaptive", t!("ui.view_adaptive_layout"), s.settings.adaptive_layout, toggle_adaptive_layout))
        .child(switch_row("expandable", t!("ui.view_expandable_folders"), s.settings.expandable_folders, crate::pane::toggle_expandable_folders))
        .child(switch_row_tx("side-columns", t!("ui.view_side_columns"), s.settings.side_columns, crate::pane::toggle_side_columns));
    body = body.child(line()).child(switches);
    popup_surface(k, body)
}

/// The name a pane's list draws for `e`: as shown, less a file's extension while File extensions
/// is off ("report" for "report.pdf"). Folders, and a name its extension is all of (".gitignore"),
/// keep it whole. Only where the lists draw a name: a row's accessible label, the rename field,
/// the address bar, the tree, dialogs and the transfers keep the whole name.
pub(crate) fn listed_name(s: &State, e: &crate::model::Entry) -> String {
    let name = shown(&e.name);
    // Google's own documents have no extension: "Notes v1.2" is all name.
    let google = e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps"));
    if s.settings.show_extensions || e.is_dir || google || e.ext_raw().is_none() {
        return name;
    }
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name,
    }
}

/// A tile of a row of big choices (the view popover's layouts): an icon over its name, a faint
/// grey at rest and a step stronger under the pointer, the accent of a Submit button with white
/// words when it's the one chosen. The tiles of a row share its width.
pub(crate) fn choice_tile(k: &Kit, key: String, glyph: &'static rune::Icon, words: &str, chosen: bool, pick: impl Fn(&mut State) + 'static) -> El {
    let (fill, ink) = if chosen { (k.c.bg_icon_button_contrast, k.c.submit_fg) } else { (k.alpha(k.c.text_base, 0.05), k.c.text_base) };
    let mut tile = col()
        .key(key)
        .role("button")
        .label(words.to_string())
        .checked(chosen)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .w(0.0)
        .grow(1.0)
        .h(64.0)
        .px(4.0)
        .gap(6.0)
        .center()
        .radius(7.0)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .on_press(pick)
        .child(icon(glyph, 20.0).color(ink))
        .child(text(words.to_string()).font(k.ty.text_xsmall).color(ink).truncate().min_w(0.0));
    if !chosen {
        tile = tile.hover(k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.09 })).press(k.alpha(k.c.text_base, 0.14));
    }
    tile
}

/// Action strip directly beneath the navigation bar: tree toggle, `+ New ▾`, compact file
/// quick actions (Cut, Copy, Paste, Rename, Delete), `Sort ▾`, and `View options ▾`.
fn pane_actions(s: &State, k: &Kit, p: usize, layer: &mut Vec<El>) -> El {
    let cur_mode = s.panes[p].shown_mode();
    let loc = &s.panes[p].loc;
    // Este Computador always shows tiles: the view & sort buttons show dimmed.
    let fixed = *loc == Location::Computer;
    let picker = p == layout::PICKER_PANE;
    let pane_w = s.pane_rects[p][2];
    let compact_sort = pane_w > 0.0 && pane_w < 430.0;
    let hide_quick_actions = pane_w > 0.0 && pane_w < 340.0;

    let menu_open = s.view_mode_menu == Some(p) && !fixed;
    let anchor = format!("view-mode-{p}");
    let help = t!("ui.view_options");

    let pill_bg = |open: bool| {
        if open {
            k.c.hover
        } else if k.dark {
            k.alpha(k.c.white, 0.04)
        } else {
            k.alpha(k.c.black, 0.03)
        }
    };
    let mut view_button = row()
        .key(anchor.clone())
        .role("button")
        .label(help)
        .help(help)
        .expanded(menu_open)
        .h(24.0)
        .pl(5.0)
        .pr(4.0)
        .gap(3.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(pill_bg(menu_open))
        .border(1.0, k.c.border_weak)
        .hover(k.c.hover)
        .press(k.c.pressed)
        .cursor(if fixed { Cursor::Default } else { Cursor::Pointer })
        .disabled(fixed)
        .on_press(move |s: &mut State| {
            if s.panes[p].loc == Location::Computer {
                return;
            }
            let next = if s.view_mode_menu == Some(p) { None } else { Some(p) };
            s.active = p;
            close_menus(s);
            s.view_mode_menu = next;
        })
        .child(icon(cur_mode.icon(), 15.0).color(if fixed { k.c.text_faint } else { k.c.text_base }))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(if fixed { k.c.text_faint } else { k.c.icon_muted }));
    if !fixed {
        view_button = view_button.focusable(true).tab_always(true).press_on_return().focus_ring(2.0, 1.0, k.c.border_focus);
    }

    if menu_open {
        layer.push(rune_kit::scrim("view-mode-scrim", |s: &mut State| s.view_mode_menu = None));
        layer.push(rune_kit::popover::anchored(k, view_popover(s, k, p), &anchor, rune_kit::Placement::BottomEnd, 4.0));
    }

    let sort_open = s.pane_sort_menu == Some(p) && !fixed;
    let sort_label = t!("ui.sort");
    let mut sort_trigger = row()
        .key(format!("pane-sort-btn-{p}"))
        .role("button")
        .label(sort_label)
        .help(sort_label)
        .expanded(sort_open)
        .h(24.0)
        .pl(6.0)
        .pr(5.0)
        .gap(4.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(pill_bg(sort_open))
        .border(1.0, k.c.border_weak)
        .cursor(if fixed { Cursor::Default } else { Cursor::Pointer })
        .disabled(fixed)
        .child(icon(&icons::M_SORT, 13.0).color(if fixed { k.c.text_faint } else { k.c.text_base }));
    if !compact_sort {
        sort_trigger = sort_trigger.child(text(sort_label).font(k.ty.text_xsmall).color(if fixed { k.c.text_faint } else { k.c.text_base }));
    }
    sort_trigger = sort_trigger.child(icon(&icons::CHEVRON_DOWN, 10.0).color(if fixed { k.c.text_faint } else { k.c.icon_muted }));
    if !fixed {
        sort_trigger = sort_trigger.hover(k.c.hover).press(k.c.pressed).on_press(move |s: &mut State| {
            let next = if s.pane_sort_menu == Some(p) { None } else { Some(p) };
            s.active = p;
            close_menus(s);
            s.pane_sort_menu = next;
        });
    }
    let sort_menu = push_normalized_entries(
        spaced(
            rune_kit::Menu::new(format!("pane-sort-{p}"))
                .trigger(sort_trigger)
                .placement(rune_kit::Placement::BottomEnd)
                .gutter(4.0)
                .min_width(180.0)
                .open(sort_open)
                .on_close(move |s: &mut State| {
                    if s.pane_sort_menu == Some(p) {
                        s.pane_sort_menu = None;
                    }
                }),
        ),
        sort_menu_entries(s, p, |s| s.pane_sort_menu = None),
    )
    .build(&menu_kit(k), layer);

    let tree_on = s.show_tree[p];
    let tree_help = if tree_on {
        t!("ui.hide_tree")
    } else {
        t!("ui.show_tree")
    };
    let tree_bg = if tree_on {
        k.alpha(k.c.text_accent, if k.dark { 0.22 } else { 0.14 })
    } else {
        Color::TRANSPARENT
    };
    let tree_hover = if tree_on {
        k.alpha(k.c.text_accent, if k.dark { 0.30 } else { 0.20 })
    } else {
        k.c.hover
    };
    let tree_btn = row()
        .key(format!("toggle-tree-{p}"))
        .role("button")
        .label(tree_help.to_string())
        .help(tree_help.to_string())
        .checked(tree_on)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .size(28.0, 24.0)
        .center()
        .radius(k.radius.sm)
        .fill(tree_bg)
        .hover(tree_hover)
        .press(k.c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| {
            s.active = p;
            s.show_tree[p] = !s.show_tree[p];
            if !s.show_tree[p] {
                if s.sidebar_customize.as_ref().is_some_and(|c| c.pane == p) {
                    s.sidebar_customize = None;
                    s.section_drag = None;
                }
                if s.sidebar_section_menu.as_ref().is_some_and(|(pane, _, _)| *pane == p) {
                    s.sidebar_section_menu = None;
                }
                if s.place_drag.as_ref().is_some_and(|d| d.pane == p) {
                    s.place_drag = None;
                }
                if s.sidebar_section_drag.as_ref().is_some_and(|d| d.pane == p) {
                    s.sidebar_section_drag = None;
                }
            }
        })
        .child(icon(&icons::TOGGLE_TREE, 15.0).color(if tree_on { k.c.text_base } else { k.c.icon_muted }));

    let vsep = || el().size(1.0, 14.0).fill(k.c.border_weak);
    let can_new = actions::editable(loc);

    if picker {
        let new_help = t!("common.new_folder");
        let mut new_btn = row()
            .key(format!("pane-new-folder-{p}"))
            .role("button")
            .label(new_help.to_string())
            .help(new_help.to_string())
            .help_keys(["Ctrl", "Shift", "N"])
            .size(28.0, 24.0)
            .center()
            .radius(k.radius.sm)
            .child(icon(&icons::M_NEW_FOLDER, 15.0).color(if can_new { k.c.icon_base } else { k.c.icon_faint }));
        if can_new {
            new_btn = new_btn
                .focusable(true)
                .tab_always(true)
                .press_on_return()
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .hover(k.c.hover)
                .press(k.c.pressed)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.active = p;
                    actions::ask_new_folder(s, p, tx);
                });
        }
        return row()
            .key(format!("pane-actions-{p}"))
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
            .child(tree_btn)
            .child(new_btn)
            .child(el().grow(1.0))
            .child(sort_menu)
            .child(view_button);
    }

    let new_open = s.pane_new_menu == Some(p) && can_new;
    let new_label = t!("ui.new");
    let mut new_trigger = row()
        .key(format!("pane-new-btn-{p}"))
        .role("button")
        .label(new_label)
        .help(new_label)
        .expanded(new_open)
        .disabled(!can_new)
        .h(24.0)
        .pl(6.0)
        .pr(5.0)
        .gap(4.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(pill_bg(new_open))
        .border(1.0, k.c.border_weak)
        .cursor(if can_new { Cursor::Pointer } else { Cursor::Default })
        .child(icon(&icons::M_NEW_PLUS, 14.0).color(if can_new { k.c.text_accent } else { k.c.icon_faint }))
        .child(text(new_label).font(k.ty.text_xsmall).color(if can_new { k.c.text_base } else { k.c.text_faint }))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(if can_new { k.c.icon_muted } else { k.c.icon_faint }));
    if can_new {
        new_trigger = new_trigger.hover(k.c.hover).press(k.c.pressed).on_press(move |s: &mut State| {
            let next = if s.pane_new_menu == Some(p) { None } else { Some(p) };
            s.active = p;
            close_menus(s);
            s.pane_new_menu = next;
        });
    }
    let new_menu = push_normalized_entries(
        spaced(
            rune_kit::Menu::new(format!("pane-new-{p}"))
                .trigger(new_trigger)
                .placement(rune_kit::Placement::BottomStart)
                .gutter(4.0)
                .min_width(220.0)
                .open(new_open)
                .on_close(move |s: &mut State| {
                    if s.pane_new_menu == Some(p) {
                        s.pane_new_menu = None;
                    }
                }),
        ),
        new_menu_entries(s, p, |s| s.pane_new_menu = None),
    )
    .build(&menu_kit(k), layer);

    let sel_count = s.panes[p].selected.len();
    let has_sel = sel_count > 0;
    let changeable = actions::items_editable(loc);
    let can_cut = has_sel && actions::cuttable(loc);
    let can_copy = has_sel && changeable;
    let can_paste = actions::can_paste(s, p);
    let can_rename = has_sel && changeable;
    let can_delete = has_sel && changeable;
    let rename_label = if sel_count > 1 { t!("ui.batch_rename") } else { t!("common.rename") };

    let cmd_btn = |key: String, glyph: &'static Icon, help: &str, keys: &[&'static str], enabled: bool, on_press: fn(&mut State, usize, &mut Tx)| {
        let mut b = row()
            .key(key)
            .role("button")
            .label(help.to_string())
            .help(help.to_string())
            .help_keys(keys.iter().copied())
            .disabled(!enabled)
            .size(26.0, 24.0)
            .center()
            .radius(k.radius.sm)
            .child(icon(glyph, 14.0).color(if enabled { k.c.icon_base } else { k.c.icon_faint }));
        if enabled {
            b = b.hover(k.c.hover).press(k.c.pressed).cursor(Cursor::Pointer).on_press(move |s: &mut State, tx: &mut Tx| {
                s.active = p;
                on_press(s, p, tx);
            });
        }
        b
    };

    let mut bar = row()
        .key(format!("pane-actions-{p}"))
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
        .child(tree_btn)
        .child(vsep())
        .child(new_menu);

    if !hide_quick_actions {
        bar = bar
            .child(vsep())
            .child(
                row()
                    .key(format!("pane-quick-actions-{p}"))
                    .gap(2.0)
                    .center_y()
                    .child(cmd_btn(
                        format!("pane-cut-{p}"),
                        &icons::M_CUT,
                        t!("ui.cut"),
                        &["Ctrl", "X"],
                        can_cut,
                        |s, p, _| actions::pick_up(s, p, ClipMode::Cut),
                    ))
                    .child(cmd_btn(
                        format!("pane-copy-{p}"),
                        &icons::M_COPY,
                        t!("common.copy"),
                        &["Ctrl", "C"],
                        can_copy,
                        |s, p, _| actions::pick_up(s, p, ClipMode::Copy),
                    ))
                    .child(cmd_btn(
                        format!("pane-paste-{p}"),
                        &icons::M_PASTE,
                        t!("ui.paste"),
                        &["Ctrl", "V"],
                        can_paste,
                        |s, p, _| actions::paste(s, p),
                    ))
                    .child(cmd_btn(
                        format!("pane-rename-{p}"),
                        &icons::M_RENAME,
                        rename_label,
                        &["F2"],
                        can_rename,
                        actions::ask_rename,
                    ))
                    .child(cmd_btn(
                        format!("pane-delete-{p}"),
                        &icons::M_DELETE,
                        t!("common.delete"),
                        &["Del"],
                        can_delete,
                        |s, p, _| actions::ask_delete(s, p),
                    )),
            );
    }

    bar.child(el().grow(1.0)).child(sort_menu).child(view_button)
}

/// A square icon button for the navigation bar.
fn nav_button<F: Fn(&mut State, &mut Tx) + 'static>(k: &Kit, key: impl Into<String>, glyph: &'static Icon, help: &str, keys: &[&'static str], enabled: bool, f: F) -> El {
    let mut b = row()
        .key(key.into())
        .role("button")
        .label(help.to_string())
        .size(26.0, 26.0)
        .center()
        .radius(k.radius.sm)
        .help(help.to_string())
        .help_keys(keys.iter().copied())
        .child(icon(glyph, 16.0).color(if enabled { k.c.icon_base } else { k.c.icon_faint }));
    if enabled {
        b = b
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .hover(k.c.hover)
            .press(k.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(f);
    }
    b
}

/// The path bar: each step of the path a link back to it, or, while editing, a field with the
/// address (see [`actions::edit_address`]). Its empty part edits on a click; a right click
/// offers copying and pasting the address, and while editing, the field's own Recortar, Copiar
/// and Colar ([`address_field_context`]).
fn path_bar(s: &State, k: &Kit, p: usize) -> El {
    let bar = row().grow(1.0).min_w(0.0).h(26.0).px(4.0).center_y().radius(k.radius.sm).border(1.0, k.c.border_weak);
    if let Some(edit) = &s.address[p] {
        let field = rune::text_input(edit, k.ty.text_small)
            .single_line()
            .key(address_key(p))
            .label(t!("ui.address"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .px(3.0)
            .color(k.c.text_base)
            .caret(k.c.text_base, k.selection())
            // Only reached while the field shows; one closed meanwhile comes back empty and
            // unfocused, which `poll` closes again.
            .on_edit(move |s: &mut State| s.address[p].get_or_insert_with(|| rune::TextEdit::new("")))
            .on_submit(move |s: &mut State, tx: &mut Tx| {
                let typed = s.address[p].as_ref().map(|a| a.text.clone()).unwrap_or_default();
                if actions::go_to_address(s, p, &typed) {
                    tx.focus(pane_key(p), false);
                }
            })
            .on_input_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                if ev.key != rune::Key::Escape {
                    // ↑ and ↓: addresses reached before.
                    return crate::history::address_key(s, p, ev);
                }
                s.address[p] = None;
                tx.focus(pane_key(p), false);
                true
            })
            // Its right-click menu is the app's own (see `address_field_context`), in place of
            // the one the system draws for a field.
            .on_secondary_press(move |s: &mut State, at: rune::PointerPress, _: &mut Tx| s.address_field_menu = Some((p, at)));
        return bar.key("address").border(1.0, k.c.border_strong).child(field);
    }
    let mut path = bar.key("crumbs").clip_soft(8.0).on_secondary_press(move |s: &mut State, at: rune::PointerPress, _: &mut Tx| s.address_menu = Some((p, at)));
    let crumb_loc = if s.panes[p].is_miller_split() {
        s.panes[p].miller.breadcrumb_loc(&s.panes[p].loc).clone()
    } else {
        s.panes[p].loc.clone()
    };
    let steps = crumbs(&crumb_loc);
    let last = steps.len().saturating_sub(1);
    let lock = crate::encrypted::lock_step(&crumb_loc);
    // The steps before the folder shown keep their names and, when the bar is short, are cut
    // from the left, as in Explorer: the nearest folders stay in sight. The folder shown keeps
    // its name up to a width. Squeezing every step alike left a deep path (macOS' /var/folders/…)
    // in a narrow bar without a letter, the folder shown too.
    let mut before = row().key("crumbs-before").min_w(0.0).shrink().justify_end().center_y().clip_soft(8.0);
    for (i, c) in steps.into_iter().enumerate() {
        let to = c.to;
        let step = row().key(format!("crumb-{p}-{i}")).role("link").label(c.label.clone());
        // The last step is the folder shown, which screen readers say is the current one.
        let step = if i == last { step.current(rune::Current::Location).max_w(160.0) } else { step };
        let step = step
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .h(22.0)
            .px(5.0)
            .center_y()
            .radius(k.radius.sm)
            .hover(k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                if s.panes[p].is_miller_split() && crate::miller::focus_breadcrumb(s, tx, p, &to) {
                    return;
                }
                navigate(s, p, to.clone());
            })
                // An encrypted folder's step, by a padlock.
                .children((lock == Some(i)).then(|| row().pr(4.0).child(icon(k.glyph.lock, 12.0).color(k.c.icon_muted))))
                .child(
                    text(c.label.clone())
                        .font(k.ty.text_small)
                        .color(if i == last { k.c.text_base } else { k.c.text_muted })
                        .truncate()
                        .shrink()
                        .min_w(0.0)
                        .help_when_truncated(c.label),
                );
        if i < last {
            before = before.child(step).child(icon(&icons::CHEVRON, 12.0).color(k.c.icon_faint));
        } else {
            path = path.child(std::mem::replace(&mut before, row())).child(step);
        }
    }
    // The bar's empty part, after the last step: a click there edits the address.
    path.child(
        el().key(format!("address-edit-{p}"))
            .role("button")
            .label(t!("ui.address"))
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .grow(1.0)
            .h_full()
            .min_w(16.0)
            .cursor(Cursor::Text)
            .on_press(move |s: &mut State| actions::edit_address(s, p)),
    )
}

pub(crate) fn address_key(p: usize) -> String {
    format!("address-input-{p}")
}

fn navbar(s: &State, k: &Kit, p: usize, layer: &mut Vec<El>) -> El {
    let pane = &s.panes[p];
    row()
        .key("nav")
        .w_full()
        .h(36.0)
        .px(6.0)
        .gap(2.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
        .child(nav_button(k, format!("back-{p}"), &icons::BACK, t!("common.back"), &["Alt", "←"], !pane.back.is_empty(), move |s: &mut State, _| go_back(s, p)))
        .child(nav_button(k, format!("forward-{p}"), &icons::FORWARD, t!("common.forward"), &["Alt", "→"], !pane.forward.is_empty(), move |s: &mut State, _| go_forward(s, p)))
        .child(nav_button(k, format!("up-{p}"), &icons::UP, t!("ui.up"), &["Alt", "↑"], can_go_up(s, &pane.loc), move |s: &mut State, _| go_up(s, p)))
        .child(path_bar(s, k, p).mx(4.0))
        .child(search_box(s, k, p, layer))
        .child(nav_button(k, format!("reload-{p}"), &icons::REFRESH, t!("common.refresh"), &["Ctrl", "R"], true, move |s: &mut State, tx: &mut Tx| crate::refresh_with_scroll(s, p, tx)))
}

fn scope_menu_item(
    k: &Kit,
    key: String,
    glyph: &'static Icon,
    label: String,
    sub: Option<String>,
    selected: bool,
    on_pick: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut text_col = col().grow(1.0).min_w(0.0).child(
        text(label.clone())
            .font(if selected { k.ty.text_small_medium } else { k.ty.text_small })
            .color(k.c.text_base)
            .truncate()
            .shrink()
            .min_w(0.0),
    );
    if let Some(sub) = sub {
        text_col = text_col.child(text(sub).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0));
    }
    row()
        .key(key)
        .role("menuitem")
        .label(label)
        .checked(selected)
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.sm)
        .fill(if selected { k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.10 }) } else { Color::TRANSPARENT })
        .hover(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(on_pick)
        .child(icon(glyph, 15.0).color(if selected { k.c.text_accent } else { k.c.icon_muted }))
        .child(text_col)
}

/// The search field of a pane: Enter searches where the pane is (or the chosen Google Drive
/// scope), Esc empties it; Ctrl+F reaches it from the list. While it holds words or the pane
/// shows results, a × empties it and leaves the results, the field keeping the keys.
fn search_box(s: &State, k: &Kit, p: usize, layer: &mut Vec<El>) -> El {
    use crate::model::DriveSearchScope;
    use openexplorer_gdrive::search::Within;
    let loc = &s.panes[p].loc;
    let is_drive = matches!(loc, Location::Drive { .. } | Location::DriveSearch(_));
    let (here_scope, place) = match loc {
        Location::Local(dir) => (None, crate::finder::place_of(dir)),
        Location::Found(f) => (None, f.place.clone()),
        Location::Computer => (None, t!("common.whole_computer").to_string()),
        Location::Server { server, path, .. } => (None, path.last().unwrap_or(&server.name).clone()),
        Location::DriveSearch(_) => (None, t!("ui.all_accounts").to_string()),
        _ => match actions::search_scope(loc) {
            Some((within, place)) => (Some(within), place),
            None => return el().key("search"),
        },
    };
    let effective_scope = match (loc, s.search_scope[p]) {
        (Location::DriveSearch(_), _) => DriveSearchScope::AllAccounts,
        (_, DriveSearchScope::AllAccounts) if s.accounts.len() >= 2 => DriveSearchScope::AllAccounts,
        (_, DriveSearchScope::AllAccounts) => DriveSearchScope::Account,
        (_, other) => other,
    };
    let placeholder = if !is_drive {
        tr!("ui.search_place", place)
    } else {
        match effective_scope {
            DriveSearchScope::AllAccounts => t!("ui.search_all_accounts").to_string(),
            DriveSearchScope::Account => t!("ui.search_entire_account").to_string(),
            DriveSearchScope::Here => tr!("ui.search_place", place),
        }
    };
    let field = rune::text_input(&s.search[p], k.ty.text_small)
        .single_line()
        .key(search_key(p))
        .label(t!("common.search_placeholder"))
        .placeholder(placeholder, k.c.text_faint)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(k.c.text_base)
        .caret(k.c.text_base, k.selection())
        .on_edit(move |s: &mut State| &mut s.search[p])
        .on_submit(move |s: &mut State, _: &mut Tx| actions::search(s, p))
        .on_input_key(move |s: &mut State, ev: &KeyEvent, _: &mut Tx| {
            // Over Drive's results, or a folder opened from them, a step out of the search too,
            // as the computer's and a server's results go once their search-as-you-type sees the
            // field emptied.
            if ev.key == rune::Key::Escape && s.panes[p].loc.in_drive_search() {
                actions::clear_search(s, p);
                true
            } else if ev.key == rune::Key::Escape && !s.search[p].text.is_empty() {
                s.search[p] = rune::TextEdit::new("");
                s.history.search[p].reset();
                true
            } else {
                // ↑ and ↓: words searched for before.
                crate::history::search_key(s, p, ev)
            }
        });
    // Also in a folder opened from Drive's results, which it takes back to them.
    let clear = (!s.search[p].text.is_empty() || actions::shows_results(loc) || loc.in_drive_search()).then(|| {
        row()
            .key(format!("search-clear-{p}"))
            .role("button")
            .label(t!("ui.clear_search"))
            .help(t!("ui.clear_search"))
            .focusable(true)
            .tab_always(true)
            .press_on_return()
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .size(18.0, 18.0)
            .center()
            .radius(k.radius.sm)
            .hover(k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                actions::clear_search(s, p);
                tx.focus(search_key(p), false);
            })
            .child(icon(k.glyph.close, 11.0).color(k.c.icon_muted))
    });
    if !is_drive {
        return row()
            .key("search")
            .w(210.0)
            .h(26.0)
            .px(7.0)
            .gap(5.0)
            .mr(4.0)
            .center_y()
            .radius(k.radius.sm)
            .border(1.0, k.c.border_weak)
            .child(icon(&icons::SEARCH, 14.0).color(k.c.icon_faint))
            .child(field)
            .children(clear);
    }

    let (scope_icon, scope_label, scope_help): (&'static Icon, &str, String) = match effective_scope {
        DriveSearchScope::AllAccounts => (
            &icons::TAB_ACCOUNTS,
            t!("ui.search_scope_all"),
            tn!("ui.search_all_accounts_count", s.accounts.len()),
        ),
        DriveSearchScope::Account => (
            &icons::PROVIDER_GDRIVE,
            t!("ui.search_scope_account"),
            t!("ui.search_entire_account_my_drive").to_string(),
        ),
        DriveSearchScope::Here => match &here_scope {
            Some(Within::Everything) | None => (
                &icons::PROVIDER_GDRIVE,
                t!("ui.search_scope_account"),
                t!("ui.search_entire_account_my_drive").to_string(),
            ),
            Some(Within::SharedDrive(_)) => (
                &icons::FOLDER,
                t!("ui.drive"),
                tr!("ui.search_only_in_shared_drive", place),
            ),
            Some(Within::Folder { .. }) => (
                &icons::FOLDER,
                t!("common.folder"),
                tr!("ui.search_only_in_folder_place", place),
            ),
            Some(Within::MyDrive) => (
                &icons::FOLDER,
                t!("common.my_drive"),
                t!("ui.search_only_in_my_drive").to_string(),
            ),
        },
    };
    let scope_open = s.search_scope_menu == Some(p);
    let scope_anchor = format!("search-scope-{p}");
    let scope_bg = if scope_open {
        k.c.hover
    } else if k.dark {
        k.alpha(k.c.white, 0.04)
    } else {
        k.alpha(k.c.black, 0.03)
    };
    let scope_btn = row()
        .key(scope_anchor.clone())
        .role("button")
        .label(scope_label)
        .help(scope_help)
        .focusable(true)
        .tab_always(true)
        .press_on_return()
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .h_full()
        .px(7.0)
        .gap(4.0)
        .center_y()
        .corners([k.radius.sm, 0.0, 0.0, k.radius.sm])
        .fill(scope_bg)
        .hover(k.c.hover)
        .press(k.c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| {
            let next = if s.search_scope_menu == Some(p) { None } else { Some(p) };
            s.active = p;
            close_menus(s);
            s.search_scope_menu = next;
        })
        .child(icon(scope_icon, 13.0).color(k.c.text_base))
        .child(text(scope_label).font(k.ty.text_xsmall).color(k.c.text_base))
        .child(icon(&icons::CHEVRON_DOWN, 10.0).color(k.c.icon_muted));

    if scope_open {
        layer.push(rune_kit::scrim("search-scope-scrim", |s: &mut State| s.search_scope_menu = None));
        let mut menu = col().key(format!("search-scope-menu-{p}")).w(260.0).padding(4.0).gap(2.0);
        match loc {
            Location::Drive { email, .. } => {
                let has_narrow = here_scope.as_ref().is_some_and(|w| *w != Within::Everything);
                if has_narrow {
                    menu = menu.child(scope_menu_item(
                        k,
                        format!("scope-here-{p}"),
                        &icons::FOLDER,
                        tr!("ui.only_in_place", place),
                        None,
                        effective_scope == DriveSearchScope::Here,
                        move |s: &mut State, tx: &mut Tx| actions::set_search_scope(s, p, DriveSearchScope::Here, tx),
                    ));
                }
                let account_selected = effective_scope == DriveSearchScope::Account || (!has_narrow && effective_scope == DriveSearchScope::Here);
                menu = menu.child(scope_menu_item(
                    k,
                    format!("scope-account-{p}"),
                    &icons::PROVIDER_GDRIVE,
                    t!("ui.all_of_this_account").to_string(),
                    Some(email.clone()),
                    account_selected,
                    move |s: &mut State, tx: &mut Tx| actions::set_search_scope(s, p, DriveSearchScope::Account, tx),
                ));
                if s.accounts.len() >= 2 {
                    menu = menu.child(el().w_full().h(1.0).my(3.0).fill(k.c.border_weak));
                    menu = menu.child(scope_menu_item(
                        k,
                        format!("scope-all-{p}"),
                        &icons::TAB_ACCOUNTS,
                        tr!("ui.all_accounts_accounts_count", accounts_count = s.accounts.len()),
                        Some(t!("ui.my_drive_and_shared_drives").to_string()),
                        effective_scope == DriveSearchScope::AllAccounts,
                        move |s: &mut State, tx: &mut Tx| actions::set_search_scope(s, p, DriveSearchScope::AllAccounts, tx),
                    ));
                }
            }
            Location::DriveSearch(_) => {
                menu = menu.child(scope_menu_item(
                    k,
                    format!("scope-all-{p}"),
                    &icons::TAB_ACCOUNTS,
                    tr!("ui.all_accounts_accounts_count", accounts_count = s.accounts.len()),
                    None,
                    true,
                    |s: &mut State, _| s.search_scope_menu = None,
                ));
                if !s.accounts.is_empty() {
                    menu = menu.child(el().w_full().h(1.0).my(3.0).fill(k.c.border_weak));
                    for (idx, acc) in s.accounts.iter().enumerate() {
                        let email = acc.email.clone();
                        let label = email.clone();
                        menu = menu.child(scope_menu_item(
                            k,
                            format!("scope-acc-{p}-{idx}"),
                            &icons::PROVIDER_GDRIVE,
                            label,
                            Some(t!("ui.all_of_this_account").to_string()),
                            false,
                            move |s: &mut State, tx: &mut Tx| actions::search_in_account(s, p, email.clone(), tx),
                        ));
                    }
                }
            }
            _ => {}
        }
        layer.push(rune_kit::popover::anchored(k, dropdown_surface(k, menu), &scope_anchor, rune_kit::Placement::BottomStart, 4.0));
    }

    row()
        .key("search")
        .w(290.0)
        .h(26.0)
        .mr(4.0)
        .center_y()
        .radius(k.radius.sm)
        .border(1.0, k.c.border_weak)
        .child(scope_btn)
        .child(el().w(1.0).h(14.0).fill(k.c.border_weak))
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .px(7.0)
                .gap(5.0)
                .center_y()
                .child(icon(&icons::SEARCH, 14.0).color(k.c.icon_faint))
                .child(field)
                .children(clear),
        )
}

pub(crate) fn search_key(p: usize) -> String {
    format!("search-input-{p}")
}

/// Under the path bar of a search of the computer: what was searched where, how many were found,
/// whether the index is still reading a disk, and ways to widen the search or install the
/// service it needs.
fn found_bar(s: &State, k: &Kit, p: usize, f: &crate::model::Found) -> El {
    use crate::finder::Service;
    let pane = &s.panes[p];
    let info = s.found[p].as_ref();
    let mut said = tr!("common.text_in_place", text = f.text, place = f.place);
    let n = pane.entries.len();
    match info {
        // In WSL or on the network (no index): results come in as folders are read.
        None if pane.loading && n > 0 => said.push_str(&tr!("ui.status_searching_so_far", results = results(n))),
        None if !pane.loading && pane.error.is_none() => said.push_str(&format!(" · {}", results(n))),
        _ if pane.loading => said.push_str(t!("ui.status_searching")),
        Some(i) if i.service != Service::Running => said.push_str(t!("ui.without_the_service")),
        Some(i) if i.total > i.shown => said.push_str(&tn!("ui.showing_results", i.total, shown = ui_count(i.shown), number = ui_count(i.total))),
        Some(i) => said.push_str(&format!(" · {}", results(i.total))),
        None => {}
    }
    if let Some(i) = info
        && !i.indexing.is_empty()
    {
        said.push_str(&tr!("ui.reading_volumes_results_incomplete", volumes = i.indexing.join(", ")));
    }
    let link = |key: &'static str, label: String, act: fn(&mut State, usize)| {
        text(label).key(key).role("link").font(k.ty.text_xsmall).color(k.c.text_accent).cursor(Cursor::Pointer).on_press(move |s: &mut State| act(s, p))
    };
    let mut bar = row()
        .key("search-bar")
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
        .child(text(said).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0))
        .child(el().grow(1.0));
    // There's no search service for macOS.
    if !cfg!(target_os = "macos") && info.is_some_and(|i| i.service != Service::Running) {
        let label = if s.installing_finder { t!("ui.installing") } else { t!("ui.install_the_search_service") };
        bar = bar.child(link("install-finder", label.into(), |s, _| actions::install_finder(s)));
    }
    if f.within.is_some() {
        bar = bar.child(link("search-everywhere", t!("ui.search_the_whole_computer").into(), actions::search_everywhere));
    }
    bar
}

/// Under the path bar of a search's results: what was searched where, and a way to widen it.
fn search_bar(s: &State, k: &Kit, p: usize) -> El {
    if let Location::Found(f) = &s.panes[p].loc {
        return found_bar(s, k, p, f);
    }
    if let Location::Server { server, path, find: Some(words) } = &s.panes[p].loc {
        let text_ = words;
        let pane = &s.panes[p];
        let n = pane.entries.len();
        let results = results(n);
        let place = path.last().unwrap_or(&server.name);
        let said = match (pane.loading, n) {
            (true, 0) => tr!("ui.text_in_place_searching", text = text_, place),
            (true, _) => tr!("ui.text_in_place_searching_results", text = text_, place, results),
            _ => tr!("ui.text_in_place_and_the", text = text_, place, results),
        };
        return row()
            .key("search-bar")
            .w_full()
            .h(28.0)
            .px(10.0)
            .center_y()
            .fill(k.c.bg_base)
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
            .child(text(said).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0));
    }
    if let Location::DriveSearch(q) = &s.panes[p].loc {
        let pane = &s.panes[p];
        let n = pane.entries.len();
        let found = match (pane.loading, n) {
            (true, 0) => t!("ui.searching").to_string(),
            (true, _) => tr!("ui.searching_results_so_far", results = results(n)),
            _ => results(n),
        };
        let mut said = tr!("ui.text_in_all_accounts_accounts", text = q.text, accounts_count = s.accounts.len(), found);
        let mut bar = row()
            .key("search-bar")
            .w_full()
            .h(28.0)
            .px(10.0)
            .gap(10.0)
            .center_y()
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
            .child(text(said.clone()).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0));
        if !s.drive_search_warnings[p].is_empty() {
            let failed_emails = s.drive_search_warnings[p].iter().map(|(e, _)| e.as_str()).collect::<Vec<_>>().join(", ");
            let details = s.drive_search_warnings[p].iter().map(|(e, err)| format!("{e}: {err}")).collect::<Vec<_>>().join("\n");
            said = tr!("ui.failed_on_failed_emails", failed_emails);
            bar = bar
                .child(el().grow(1.0))
                .child(text(said).font(k.ty.text_xsmall).color(k.c.danger.fg).help(details).truncate().shrink().min_w(0.0));
        }
        return bar;
    }
    let Location::Drive { space: Space::Search(q), path, .. } = &s.panes[p].loc else { return el().key("search-bar") };
    if !path.is_empty() {
        return el().key("search-bar");
    }
    let pane = &s.panes[p];
    let n = pane.entries.len();
    let found = match (pane.loading, n) {
        (true, 0) => t!("ui.searching").to_string(),
        (true, _) => tr!("ui.searching_results_so_far", results = results(n)),
        _ => results(n),
    };
    let mut bar = row()
        .key("search-bar")
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
        .child(text(tr!("ui.text_in_place_found", text = q.text, place = q.place, found)).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0))
        .child(el().grow(1.0));
    if q.within != openexplorer_gdrive::search::Within::Everything {
        bar = bar.child(
            text(t!("ui.search_all_of_this_account"))
                .key("search-everywhere")
                .role("link")
                .font(k.ty.text_xsmall)
                .color(k.c.text_accent)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State| actions::search_everywhere(s, p)),
        );
    }
    if s.accounts.len() >= 2 {
        bar = bar.child(
            text(t!("ui.search_all_accounts"))
                .key("search-all-accounts")
                .role("link")
                .font(k.ty.text_xsmall)
                .color(k.c.text_accent)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State| actions::search_all_accounts(s, p)),
        );
    }
    bar
}

fn can_go_up(s: &State, loc: &Location) -> bool {
    match loc {
        // A disk's top goes up to Este Computador.
        Location::Local(dir) => crate::network::parent(dir).is_some() || crate::mounts::is_disk_root(dir, &s.local_drives),
        Location::Computer | Location::Found(_) | Location::DriveSearch(_) => false,
        Location::Mock(segs) => !segs.is_empty(),
        Location::Drive { space, path, .. } => !path.is_empty() || matches!(space, Space::Shared { .. }),
        Location::Server { path, find, .. } => !path.is_empty() || find.is_some() || crate::encrypted::up(loc).is_some(),
    }
}
