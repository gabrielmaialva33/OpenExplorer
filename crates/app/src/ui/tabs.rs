use super::*;

// ---------------------------------------------------------------------------------------------
// Pane & Tabs

/// The tab strip sitting above pane `p`: one tab per open source (showing its icon, name,
/// and close button) followed by the "+" tab that opens the new-tab / account picker.
/// The active tab merges seamlessly into the pane body below (no bottom line); inactive tabs
/// and the inactive "+" button draw only the continuous top border of the pane and highlight
/// on hover.
pub(super) fn tab_strip(s: &State, k: &Kit, p: usize, pane_border: Color, title: Option<TitleSlot>) -> El {
    let tabs = &s.tabs[p];
    let hover_bg = if k.dark { k.alpha(k.c.white, 0.065) } else { k.alpha(k.c.black, 0.055) };
    let top_corners = [6.0, 6.0, 0.0, 0.0];
    // An open tab first in a pane against the window's left edge leaves its left line and
    // corner to that edge, as the card below does.
    let at_left = window_edges(s, p).2;
    let open_look = |first: bool| {
        let edge = first && at_left;
        ([if edge { 0.0 } else { 6.0 }, 6.0, 0.0, 0.0], [1.0, 1.0, 0.0, if edge { 0.0 } else { 1.0 }])
    };
    let height = title.as_ref().map_or(30.0, |t| t.height);
    // The first strip in the title bar with no room for the window's buttons (macOS full screen,
    // or another system): nothing on the leading side for a dragged tab to keep clear of.
    let no_lead = title.as_ref().is_some_and(|t| t.first && t.lead <= 0.0);

    let mut strip = row()
        .key(format!("pane-tabs-{p}"))
        .w_full()
        .h(height)
        .items_end()
        .min_w(0.0)
        // Where this strip is, for a tab dragged over it. Only a drag reads it.
        .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
            s.strip_rects[p] = r;
            if no_lead {
                s.title_clear[0] = [0.0; 4];
            }
            tx.live_only();
        });
    // In the title bar, clear of the window's own controls on the leading side (macOS), the
    // pane's top line running under them.
    if let Some(t) = title.as_ref().filter(|t| t.lead > 0.0) {
        strip = strip.child(el().w(t.lead).h(height).border_sides([0.0, 0.0, 1.0, 0.0], pane_border).on_layout_tx(
            // The window's buttons on this side, which a dragged tab keeps clear of.
            |s: &mut State, r: [f32; 4], tx: &mut Tx| {
                s.title_clear[0] = r;
                tx.live_only();
            },
        ));
    }

    let drag = s.tab_drag.as_ref().filter(|d| d.moved);
    // Where a tab dragged from another pane would land in this strip: a line where the room
    // made for it begins. The line rides on the tab that slid aside (or "+"), set back by the
    // slide, so it stays in view when a narrow strip cuts off what slid past its end.
    let landing = drag.filter(|d| d.from != p).and_then(|d| d.to).filter(|&(q, _)| q == p).map(|(_, at)| at);
    let room = drag.map_or(0.0, |d| d.room(p));
    let mark = || el().key(format!("tab-mark-{p}")).absolute(-1.0 - room, 4.0).size(2.0, 22.0).radius(1.0).fill(k.c.text_accent);

    for (idx, slot) in tabs.items.iter().enumerate() {
        let id = slot.id;
        let is_active = tabs.active == Some(idx);
        let loc = tabs.location_of(&s.panes[p], idx);
        let (icon_key, glyph, folder) = crate::tabs::tab_header(s, loc);
        let label = slot.name.clone().unwrap_or_else(|| folder.clone());

        let fg = if is_active { k.c.text_base } else { k.c.text_muted };
        let renaming = s.tab_rename.as_ref().filter(|(q, i, _)| *q == p && *i == id).map(|(_, _, edit)| edit);
        let name: El = match renaming {
            Some(edit) => tab_name_field(k, p, edit),
            None => text(label.clone()).font(k.ty.text_small).color(fg).truncate().max_w(160.0).min_w(0.0),
        };

        let mut select_area = row()
            .key(format!("tab-sel-{p}-{id}"))
            .role("tab")
            .label(label.clone())
            .checked(is_active)
            .h_full()
            .pl(10.0)
            .pr(4.0)
            .gap(6.0)
            .center_y()
            .cursor(if drag.is_some_and(|d| d.from == p && d.id == id) { Cursor::Grabbing } else { Cursor::Pointer })
            // Tabs take no focus: the pane holds the keys (Ctrl+T, Ctrl+W, F5…), so it gets it.
            .on_press(move |s: &mut State, tx: &mut Tx| {
                crate::select_tab_with_scroll(s, p, idx, tx);
                s.tab_armed = Some((p, id));
                tx.focus(pane_key(p), false);
            })
            .on_secondary_press(move |s: &mut State, at: rune::PointerPress, tx: &mut Tx| {
                close_menus(s);
                s.tab_armed = Some((p, id));
                s.tab_menu = Some((p, id, at));
                tx.focus(pane_key(p), false);
            })
            // Dragged along the strip it changes place; over another pane's strip it goes there.
            .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| tab_drag(s, p, id, d, tx))
            .child(shell_icon(s, icon_key.as_ref(), glyph, 15.0))
            .child(name);
        // A tab with a name of its own tells the folder it shows.
        if slot.name.is_some() {
            select_area = select_area.help(folder);
        }

        let close_btn = row()
            .key(format!("tab-close-{p}-{id}"))
            .role("button")
            .label(t!("ui.close_tab"))
            .help(t!("ui.close_tab"))
            .help_keys(["Ctrl", "W"])
            .size(18.0, 18.0)
            .mr(5.0)
            .center()
            .radius(k.radius.sm)
            .hover(if k.dark { k.alpha(k.c.white, 0.12) } else { k.alpha(k.c.black, 0.09) })
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                crate::close_tab_with_scroll(s, p, idx, tx);
                tx.focus(pane_key(p), false);
            })
            .child(icon(k.glyph.close, 10.0).color(if is_active { k.c.icon_muted } else { k.c.icon_faint }));

        let mut tab = if is_active {
            let (corners, sides) = open_look(idx == 0);
            row()
                .key(format!("tab-{p}-{id}"))
                .h(30.0)
                .center_y()
                .corners(corners)
                .fill(k.c.bg_base)
                .border_sides(sides, pane_border)
                .child(select_area)
                .child(close_btn)
        } else {
            row()
                .key(format!("tab-{p}-{id}"))
                .h(30.0)
                .center_y()
                .corners(top_corners)
                .fill(Color::TRANSPARENT)
                .hover(hover_bg)
                .border_sides([0.0, 0.0, 1.0, 0.0], pane_border)
                .child(select_area)
                .child(close_btn)
        };
        // A middle click closes the tab, as in Explorer and browsers.
        tab = tab
            .on_middle_press(move |s: &mut State, tx: &mut Tx| crate::close_tab_with_scroll(s, p, idx, tx))
            // Where the tab is, for a tab dragged over this strip. Only a drag reads it.
            .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
                s.tab_rects.insert((p, id), r);
                tx.live_only();
            });
        match drag {
            // The tab dragged leaves its place empty: a copy of it follows the pointer above the
            // whole window (`tab_ghost`), which no strip cuts off.
            Some(d) if d.from == p && d.id == id => tab = tab.opacity(0.0),
            // The others slide aside to make room where it would land.
            Some(d) => tab = tab.offset(d.slide(tabs, p, id), 0.0).animated_changes().motion(crate::anim::ui_spring()),
            None => {}
        }
        if landing == Some(idx) {
            tab = tab.child(mark());
        }

        strip = strip.child(tab);
    }

    // The "+" tab button at the end of the strip: transparent (no box/border) when inactive,
    // highlighting only on hover; merges into the pane body when active.
    let picker_on = tabs.is_picker();
    let plus = if picker_on {
        row()
            .key(format!("tab-plus-{p}"))
            .role("tab")
            .label(t!("ui.new_tab"))
            .help(t!("ui.open_new_tab"))
            .help_keys(["Ctrl", "T"])
            .checked(true)
            .w(48.0)
            .h(30.0)
            .center()
            .corners(open_look(tabs.items.is_empty()).0)
            .fill(k.c.bg_base)
            .border_sides(open_look(tabs.items.is_empty()).1, pane_border)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                crate::new_tab_with_scroll(s, p, tx);
                tx.focus(pane_key(p), false);
            })
            .child(icon(&icons::PLUS, 13.0).color(k.c.text_base))
    } else {
        row()
            .key(format!("tab-plus-{p}"))
            .role("tab")
            .label(t!("ui.new_tab"))
            .help(t!("ui.open_new_tab"))
            .help_keys(["Ctrl", "T"])
            .checked(false)
            .w(36.0)
            .h(30.0)
            .center()
            .corners(top_corners)
            .fill(Color::TRANSPARENT)
            .hover(hover_bg)
            .border_sides([0.0, 0.0, 1.0, 0.0], pane_border)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                crate::new_tab_with_scroll(s, p, tx);
                tx.focus(pane_key(p), false);
            })
            .child(icon(&icons::PLUS, 13.0).color(k.c.icon_muted))
    };

    // Continues the pane's top border cleanly to the right edge. Over the pane, a click there
    // makes the pane the active one and gives it the keys, so Ctrl+T and Ctrl+W act on its
    // tabs; in the title bar it moves the window instead, which a press of its own would stop.
    let trailing = el()
        .key(format!("tab-trail-{p}"))
        .grow(1.0)
        .h(height)
        .border_sides([0.0, 0.0, 1.0, 0.0], pane_border);
    let trailing = if title.is_some() {
        trailing
    } else {
        trailing.on_press(move |s: &mut State, tx: &mut Tx| {
            s.active = p;
            tx.focus(pane_key(p), false);
        })
    };

    // Where "+" is, for a tab dragged from another pane: the strip's free room starts after it.
    let plus = plus.on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
        s.plus_rects[p] = r;
        tx.live_only();
    });
    let plus = if landing.is_some_and(|at| at >= tabs.items.len()) { plus.child(mark()) } else { plus };
    // "+" makes room too, a tab dragged from another pane landing anywhere in this strip.
    // While a tab is dragged it glides as the tabs do, back too when the tab leaves the strip.
    let plus = match drag {
        Some(_) => plus.offset(if landing.is_some() { room } else { 0.0 }, 0.0).animated_changes().motion(crate::anim::ui_spring()),
        None => plus,
    };
    strip.child(plus).child(trailing)
}

/// The tab being dragged, drawn above the whole window where `TabDrag::ghost` puts it: a strip
/// clips its own tabs (in the title bar, at the window's buttons), so the tab itself stays in
/// its place, unseen, and this copy of it follows the pointer anywhere. It takes no input: the
/// drag stays with the tab pressed.
pub(super) fn tab_ghost(s: &State, k: &Kit) -> Option<El> {
    let d = s.tab_drag.as_ref().filter(|d| d.moved)?;
    let [x, y, w, h] = d.ghost()?;
    let tabs = &s.tabs[d.from];
    let idx = tabs.index_of(d.id)?;
    let (icon_key, glyph, folder) = crate::tabs::tab_header(s, tabs.location_of(&s.panes[d.from], idx));
    let label = tabs.items[idx].name.clone().unwrap_or(folder);
    Some(
        row()
            .key("tab-ghost")
            .absolute(x, y)
            .size(w, h)
            .center_y()
            .fill(k.c.bg_base)
            .border(1.0, k.alpha(k.c.text_accent, 0.55))
            .corners([6.0; 4])
            .box_shadow(rune::Shadow { y: 2.0, blur: 6.0, color: k.dark_a(0.28), ..Default::default() })
            .inert()
            // Laid out as the tab is (`tab_strip`): its name, then its close button.
            .child(
                row()
                    .h_full()
                    .pl(10.0)
                    .pr(4.0)
                    .gap(6.0)
                    .center_y()
                    .min_w(0.0)
                    .child(shell_icon(s, icon_key.as_ref(), glyph, 15.0))
                    .child(text(label).font(k.ty.text_small).color(k.c.text_base).truncate().max_w(160.0).min_w(0.0)),
            )
            .child(row().size(18.0, 18.0).mr(5.0).center().child(icon(k.glyph.close, 10.0).color(k.c.icon_muted))),
    )
}

/// Closes every menu, for one about to open.
pub(crate) fn close_menus(s: &mut State) {
    crate::tabs::close_picker_filter(s);
    actions::close_context_menu(s);
    s.tree_menu = None;
    s.sidebar_section_menu = None;
    s.address_menu = None;
    s.tab_menu = None;
    s.view_mode_menu = None;
    s.pane_new_menu = None;
    s.pane_sort_menu = None;
    s.search_scope_menu = None;
    s.view_menu_open = false;
    s.more_menu_open = false;
}

/// A tab dragged by `d`: past the click's slop it comes into view and follows the pointer; let
/// go over a strip it moves there (a copy with Ctrl held over another pane's); Esc, or a let go
/// anywhere else, leaves it where it was. Never a drag of files: nothing leaves the window.
fn tab_drag(s: &mut State, p: usize, id: u64, d: &Drag, tx: &mut Tx) {
    match d.phase {
        Phase::Down => {
            s.tab_drag = Some(crate::tabs::TabDrag {
                from: p,
                id,
                dx: 0.0,
                dy: 0.0,
                moved: false,
                to: None,
                rects: s.tab_rects.clone(),
                strips: s.strip_rects,
                pluses: s.plus_rects,
                keep_clear: if s.settings.explorer_mode { s.title_clear } else { [[0.0; 4]; 2] },
            });
        }
        Phase::Move => {
            let shown = s.settings.pane_layout.count();
            let Some(drag) = s.tab_drag.as_mut().filter(|t| t.from == p && t.id == id) else { return };
            if !drag.moved && d.dx.abs() < 5.0 && d.dy.abs() < 5.0 {
                return;
            }
            let first = !drag.moved;
            drag.moved = true;
            drag.dx = d.dx;
            drag.dy = d.dy;
            drag.to = drag.landing(&s.tabs, shown);
            if first {
                s.tab_menu = None;
                s.tab_armed = Some((p, id));
                if let Some(idx) = s.tabs[p].index_of(id) {
                    crate::select_tab_with_scroll(s, p, idx, tx);
                }
            }
        }
        Phase::Up => {
            let Some(drag) = s.tab_drag.take() else { return };
            if d.cancelled() || !drag.moved {
                return;
            }
            let to = drag.to.map_or(p, |(q, _)| q);
            crate::drop_tab_with_scroll(s, drag, tx.mods().ctrl, tx);
            if s.tab_armed.is_some_and(|(q, _)| q == p) && to != p {
                s.tab_armed = None;
            }
            tx.focus(pane_key(to), false);
        }
    }
}

/// The field a tab's name is typed in (Rename tab): Enter or a press outside keeps the name,
/// Esc leaves the tab as it was. An empty name gives the tab back its folder's.
fn tab_name_field(k: &Kit, p: usize, edit: &rune::TextEdit) -> El {
    let field = rune::text_input(edit, k.ty.text_small)
        .single_line()
        .key(format!("tab-name-{p}"))
        .label(t!("ui.tab_name"))
        .w(140.0)
        .color(k.c.text_base)
        .caret(k.c.text_base, k.alpha(k.c.text_accent, 0.3))
        // Gone (the field shows no more), the edit lands in a field no one shows.
        .on_edit(|s: &mut State| match &mut s.tab_rename {
            Some(r) => &mut r.2,
            None => &mut s.name_edit,
        })
        .on_submit(move |s: &mut State, tx: &mut Tx| {
            crate::tabs::commit_rename(s);
            tx.focus(pane_key(p), false);
        })
        .on_input_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == rune::Key::Escape {
                s.tab_rename = None;
                tx.focus(pane_key(p), false);
                true
            } else {
                false
            }
        })
        .autofocus();
    row()
        .key(format!("tab-name-box-{p}"))
        .h(20.0)
        .px(4.0)
        .center_y()
        .radius(5.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_focus)
        .child(field)
        .modal(true, crate::tabs::commit_rename)
}

/// What a tab strip in the title bar needs (file explorer mode): the bar's height and the room
/// the window's controls take before it.
pub(super) struct TitleSlot {
    pub(super) height: f32,
    pub(super) lead: f32,
    /// The strip at the window's leading edge, where `lead` is.
    pub(super) first: bool,
}

pub(super) fn open_folders_in_tabs(p: usize, tx: &mut Tx) {
    let opts = rune::FileDialogOptions {
        title: t!("tabs.open_folders").into(),
        ..Default::default()
    }
    .checkbox(crate::batch_rename::CB_INCLUDE_SUBFOLDERS, t!("dialog.include_subfolders"), false);
    tx.show_file_dialog(rune::FileDialogRequest::open_folders(opts), move |s: &mut State, res, _| {
        let choice = match res {
            Ok(Some(choice)) => choice,
            Ok(None) => return,
            Err(err) => {
                crate::fail(s, tr!("common.couldnt_open_local_error", local = t!("common.folders"), error = err));
                return;
            }
        };
        let include_subfolders = choice.is_checked(crate::batch_rename::CB_INCLUDE_SUBFOLDERS);
        let mut folders: Vec<PathBuf> = Vec::new();
        for path in choice.paths {
            if !path.is_dir() {
                continue;
            }
            if !folders.contains(&path) {
                folders.push(path.clone());
            }
            if include_subfolders
                && let Ok(rd) = std::fs::read_dir(&path)
            {
                let mut subs: Vec<PathBuf> = rd
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|sub| sub.is_dir())
                    .collect();
                subs.sort();
                for sub in subs {
                    if !folders.contains(&sub) {
                        folders.push(sub);
                    }
                }
            }
        }
        for dir in folders {
            crate::tabs::open_new_tab(s, p, Location::Local(dir));
        }
    });
}

/// The "+" new-tab view inside pane `p`: provider filter, search box, "Registrar conta",
/// local quick folders (Este Computador, Documentos, Imagens), and the list of connected
/// cloud accounts & servers.
pub(super) fn new_tab_picker(s: &State, k: &Kit, p: usize, layer: &mut Vec<El>) -> El {
    use crate::servers::Provider;

    let picker = &s.tabs[p].picker;
    let all_cards = hub_cards(s);
    let active_filter = picker.filter.filter(|&prov| all_cards.iter().any(|c| c.provider == prov));
    let query = picker.search.text.as_str();
    let q_lower = query.trim().to_lowercase();

    // 1. Top row: Provider filter dropdown ("Todos ▾") + Search box ("Pesquisar").
    let anchor_key = format!("tab-picker-filter-{p}");
    let filter_label = match active_filter {
        None => t!("common.filter_all"),
        Some(Provider::GoogleDrive) => "GoogleDrive",
        Some(prov) => prov.label(),
    };
    let filter_glyph: El = match active_filter {
        None => icon(&icons::GLOBE, 15.0).color(k.c.icon_muted),
        Some(prov) => icon(prov.icon(), 16.0),
    };

    let filter_btn = k
        .interactive(
            row()
                .key(anchor_key.clone())
                .role("button")
                .label(filter_label.to_string())
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .w(148.0)
                .h(30.0)
                .px(9.0)
                .gap(7.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(k.c.bg_base)
                .border(1.0, if picker.filter_open { k.c.border_focus } else { k.c.border_weak })
                .hover(k.c.hover)
                .cursor(Cursor::Pointer)
                .child(filter_glyph)
                .child(text(filter_label.to_string()).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).grow(1.0))
                .child(icon(&icons::CHEVRON_DOWN, 12.0).color(k.c.icon_muted)),
        )
        .on_press(move |s: &mut State| {
            let next = !s.tabs[p].picker.filter_open;
            crate::tabs::close_picker_filter(s);
            s.tabs[p].picker.filter_open = next;
        });

    if picker.filter_open {
        layer.push(rune_kit::scrim("tab-picker-filter-scrim", crate::tabs::close_picker_filter));
        let mut menu = col().key(format!("tab-picker-filter-menu-{p}")).w(196.0).padding(4.0).gap(2.0);

        let make_opt = |opt_key: String, label: &str, glyph: El, count: usize, selected: bool, pick: Option<Provider>| -> El {
            row()
                .key(opt_key)
                .role("menuitem")
                .label(label.to_string())
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(if selected { k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.10 }) } else { Color::TRANSPARENT })
                .hover(k.c.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State| {
                    s.tabs[p].picker.filter = pick;
                    s.tabs[p].picker.filter_open = false;
                })
                .child(glyph)
                .child(text(label.to_string()).font(if selected { k.ty.text_small_medium } else { k.ty.text_small }).color(k.c.text_base).truncate().min_w(0.0).grow(1.0))
                .child(text(count.to_string()).font(k.ty.caption()).color(k.c.text_faint))
        };

        menu = menu.child(make_opt(
            format!("tp-opt-all-{p}"),
            t!("common.filter_all"),
            icon(&icons::GLOBE, 15.0).color(k.c.icon_muted),
            all_cards.len(),
            active_filter.is_none(),
            None,
        ));

        for prov in Provider::all() {
            let count = all_cards.iter().filter(|c| c.provider == prov).count();
            if count == 0 {
                continue;
            }
            let lbl = match prov {
                Provider::GoogleDrive => "GoogleDrive",
                _ => prov.label(),
            };
            menu = menu.child(make_opt(
                format!("tp-opt-{p}-{prov:?}"),
                lbl,
                icon(prov.icon(), 16.0),
                count,
                active_filter == Some(prov),
                Some(prov),
            ));
        }

        layer.push(rune_kit::popover::anchored(k, dropdown_surface(k, menu), &anchor_key, rune_kit::Placement::BottomStart, 4.0));
    }

    let search_trailing: El = if !picker.search.text.is_empty() {
        row()
            .key(format!("tp-search-clear-{p}"))
            .role("button")
            .label(t!("ui.clear_search"))
            .preserve_focus_on_press(true)
            .size(20.0, 20.0)
            .center()
            .radius(k.radius.sm)
            .hover(k.c.hover)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| {
                s.tabs[p].picker.search = rune::TextEdit::new("");
                s.tabs[p].picker.search.focused = true;
            })
            .child(icon(k.glyph.close, 11.0).color(k.c.icon_muted))
    } else {
        icon(&icons::SEARCH, 13.0).color(k.c.icon_muted)
    };

    let search_input = rune_kit::TextInput::new(&picker.search)
        .width(Some(190.0))
        .label(t!("ui.search_accounts"))
        .placeholder(t!("common.search_placeholder"))
        .trailing(search_trailing)
        .on_edit(move |s: &mut State| &mut s.tabs[p].picker.search)
        .build(k)
        .key(format!("tp-search-{p}"));

    let top_row = row()
        .key(format!("tp-top-{p}"))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(filter_btn)
        .child(search_input);

    // 2. "Registrar conta" action link (opens the same Add Account window).
    let register_row = row()
        .key(format!("tp-register-{p}"))
        .role("button")
        .label(t!("ui.register_account"))
        .h(30.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.sm)
        .hover(k.alpha(k.c.text_accent, if k.dark { 0.14 } else { 0.08 }))
        .press(k.alpha(k.c.text_accent, if k.dark { 0.22 } else { 0.14 }))
        .cursor(Cursor::Pointer)
        .on_press(crate::servers::ask_add)
        .child(icon(&icons::PERSON_PLUS, 16.0).color(k.c.text_accent))
        .child(text(t!("ui.register_account")).font(k.ty.text_small_medium).color(k.c.text_accent));

    // 3. Quick local places row: Este Computador, Documentos, Imagens.
    let mut quick_row = row().key(format!("tp-quick-{p}")).w_full().gap(6.0).center_y();
    let mut has_quick = false;
    let matches_local = |label: &str| q_lower.is_empty() || label.to_lowercase().contains(&q_lower);
    fn quick_btn<F: Fn(&mut State, &mut Tx) + 'static>(k: &Kit, btn_key: String, label: String, glyph: El, on_press: F) -> El {
        row()
            .key(btn_key)
            .role("button")
            .label(label.clone())
            .h(30.0)
            .px(8.0)
            .gap(7.0)
            .center_y()
            .radius(k.radius.sm)
            .hover(k.c.hover)
            .press(k.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(on_press)
            .child(glyph)
            .child(text(label).font(k.ty.text_small).color(k.c.text_base))
    }

    let pc_label = t!("common.this_pc");
    if active_filter.is_none() && matches_local(pc_label) {
        has_quick = true;
        let pc_loc = crate::tabs::computer_location(s);
        quick_row = quick_row.child(quick_btn(
            k,
            format!("tp-quick-pc-{p}"),
            pc_label.to_string(),
            shell_icon(s, Some(&IconKey::Computer), &icons::COMPUTER, 16.0),
            move |s, _| crate::tabs::open_new_tab(s, p, pc_loc.clone()),
        ));
    }

    if active_filter.is_none()
        && let Some((doc_path, doc_name)) = &s.places.documents
        && matches_local(doc_name)
    {
        has_quick = true;
        let loc = Location::Local(doc_path.clone());
        quick_row = quick_row.child(quick_btn(
            k,
            format!("tp-quick-docs-{p}"),
            doc_name.clone(),
            shell_icon(s, Some(&IconKey::Path(doc_path.clone())), &icons::DOC, 16.0),
            move |s, _| crate::tabs::open_new_tab(s, p, loc.clone()),
        ));
    }

    if active_filter.is_none()
        && let Some((pic_path, pic_name)) = &s.places.pictures
        && matches_local(pic_name)
    {
        has_quick = true;
        let loc = Location::Local(pic_path.clone());
        quick_row = quick_row.child(quick_btn(
            k,
            format!("tp-quick-pics-{p}"),
            pic_name.clone(),
            shell_icon(s, Some(&IconKey::Path(pic_path.clone())), &icons::IMAGE, 16.0),
            move |s, _| crate::tabs::open_new_tab(s, p, loc.clone()),
        ));
    }

    let open_folders_label = t!("tabs.open_folders");
    if active_filter.is_none() && matches_local(open_folders_label) {
        has_quick = true;
        quick_row = quick_row.child(quick_btn(
            k,
            format!("tp-quick-folders-{p}"),
            open_folders_label.to_string(),
            icon(&icons::FOLDER, 16.0).color(k.c.icon_base),
            move |_, tx| open_folders_in_tabs(p, tx),
        ));
    }

    // 4. Collapsible "Contas" section with count badge & edit/manage icon.
    let visible_cards: Vec<&HubCard> = all_cards
        .iter()
        .filter(|c| active_filter.is_none_or(|prov| c.provider == prov))
        .filter(|c| c.matches_search(query))
        .collect();

    let pill_bg = k.alpha(k.c.text_base, if k.dark { 0.11 } else { 0.07 });
    let accounts_toggle = row()
        .key(format!("tp-accounts-toggle-{p}"))
        .role("button")
        .label(t!("common.accounts"))
        .h(26.0)
        .px(4.0)
        .gap(6.0)
        .center_y()
        .radius(k.radius.sm)
        .hover(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| {
            s.tabs[p].picker.accounts_open = !s.tabs[p].picker.accounts_open;
        })
        .child(icon(if picker.accounts_open { &icons::CHEVRON_DOWN } else { &icons::CHEVRON }, 12.0).color(k.c.icon_muted))
        .child(text(t!("common.accounts")).font(k.ty.text_small_medium).color(k.c.text_muted))
        .child(
            row()
                .h(17.0)
                .px(6.0)
                .center()
                .radius(8.5)
                .fill(pill_bg)
                .child(text(visible_cards.len().to_string()).font(k.ty.caption()).color(k.c.text_muted)),
        );

    let manage_btn = row()
        .key(format!("tp-accounts-manage-{p}"))
        .role("button")
        .label(t!("ui.manage_accounts"))
        .help(t!("ui.manage_connected_accounts"))
        .size(24.0, 24.0)
        .center()
        .radius(k.radius.sm)
        .hover(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut State| crate::set_main_tab(s, MainTab::Accounts))
        .child(icon(&icons::M_RENAME, 13.0).color(k.c.icon_muted));

    let accounts_header = row()
        .key(format!("tp-accounts-head-{p}"))
        .w_full()
        .gap(4.0)
        .center_y()
        .child(accounts_toggle)
        .child(manage_btn);

    let mut content = col()
        .key(format!("tp-body-{p}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .padding(14.0)
        .gap(10.0)
        .child(top_row)
        .child(register_row);

    if has_quick {
        content = content.child(quick_row);
    }

    content = content.child(accounts_header);

    if picker.accounts_open {
        let mut accounts_list = col()
            .key(format!("tp-accounts-list-{p}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .pl(4.0)
            .gap(2.0)
            .scroll(ScrollSpec { stick_bottom: false });

        if visible_cards.is_empty() {
            let msg = if all_cards.is_empty() {
                t!("ui.no_accounts_connected_click_register")
            } else {
                t!("ui.no_accounts_found")
            };
            accounts_list = accounts_list.child(
                row()
                    .px(8.0)
                    .py(10.0)
                    .child(text(msg).font(k.ty.text_small).color(k.c.text_faint)),
            );
        } else {
            for c in visible_cards {
                let loc = c.open_loc.clone();
                let mut item = row()
                    .key(format!("tp-acc-{p}-{}", c.key))
                    .role("button")
                    .label(format!("{} {}", c.drive_name, c.email_or_addr))
                    .w_full()
                    .h(34.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .radius(k.radius.sm)
                    .hover(k.c.hover)
                    .press(k.c.pressed)
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| crate::tabs::open_new_tab(s, p, loc.clone()))
                    .child(icon(c.provider.icon(), 18.0))
                    .child(text(c.drive_name.clone()).font(k.ty.text_small).color(k.c.text_muted));

                if let Some(user_name) = &c.user_name {
                    item = item.child(text(user_name.clone()).font(k.ty.text_small_medium).color(k.c.text_base));
                }

                item = item.child(
                    text(c.email_or_addr.clone())
                        .font(k.ty.text_small)
                        .color(k.c.text_muted)
                        .truncate()
                        .min_w(0.0)
                        .grow(1.0),
                );

                accounts_list = accounts_list.child(item);
            }
        }

        content = content.child(accounts_list);
    }

    content
}
