use super::*;

thread_local! {
    /// Right-click menus closed by a press outside them (or Escape) so far: part of each one's
    /// key. One count per UI thread, so the windows of one app share it and tests running side
    /// by side don't change each other's open menus.
    static MENUS_DISMISSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A right-click menu opened at `at`, which `close` closes. Keyed by that point and by how many
/// were dismissed before it, a right-click while one is open, or still fading out, opens a new
/// menu where it lands while the last fades where it was, even on the same spot. Keyed alike,
/// Rune would bring the fading one back: in again on the same spot, sliding across to another.
pub(crate) fn menu_at(key: &str, anchor: El, at: rune::PointerPress, close: impl Fn(&mut State, &mut Tx) + 'static) -> rune_kit::Menu {
    let key = format!("{key}-{}-{}-{}", MENUS_DISMISSED.get(), at.x.round(), at.y.round());
    context_menu(key, anchor, Some(at)).on_close_tx(move |s: &mut State, tx: &mut Tx| {
        MENUS_DISMISSED.set(MENUS_DISMISSED.get() + 1);
        close(s, tx);
    })
}

/// A menu spaced and edged as the app's pop-ups: 5 points around its rows and on each side of
/// a separator, and a faint line around it.
pub(crate) fn spaced(menu: rune_kit::Menu) -> rune_kit::Menu {
    menu.padding(5.0).separator_spacing(5.0, 5.0).inner_border(1.0)
}

/// The kit a right-click menu is built with: drawn as [`popup_surface`] (white in the light, a
/// step lighter than the page in the dark, rounder corners, a faint line), its rows rounded
/// and its separators as faint.
pub(crate) fn menu_kit(k: &Kit) -> Kit {
    let mut m = k.clone();
    m.radius.md = 12.0;
    m.metrics.popup_row = Some(rune_kit::PopupRowMetrics { height: 28.0, radius: 7.0, selected_fill: None });
    m.c.layer_01 = popup_fill(k);
    // The border is this at half strength: as faint as the pop-ups' line.
    m.c.std_border = if k.dark { rune::oklch(0.42, 0.0, 0.0) } else { rune::oklch(0.84, 0.0, 0.0) };
    m.c.border_muted = k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 });
    m
}

/// Linux: the menu Rune asks a window to draw (a text field's Recortar, Copiar, Colar), as the
/// system draws none there. `clear` drops the window's request once it is answered.
pub(super) fn fallback_menu(request: &rune::PopupMenuRequest, clear: fn(&mut State), k: &Kit, layer: &mut Vec<El>) {
    spaced(rune_kit::Menu::from_popup_menu("popup-fallback", request, move |s: &mut State, picked, tx: &mut Tx| {
        clear(s);
        tx.resolve_popup_menu(picked);
    }))
    .label(t!("ui.context_menu"))
    .build(&menu_kit(k), layer);
}

/// The queue's right-click menu: on a row, or on the list as a whole.
pub(super) fn transfer_context(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let anchor = el().key("queue-menu-anchor").size(0.0, 0.0);
    let Some((row, at)) = s.transfer_menu.clone() else { return anchor };
    let item = |label: &str, enabled: bool, f: Box<dyn Fn(&mut State)>| {
        MenuItem::new(label).disabled(!enabled).on_select_tx(move |s: &mut State, _: &mut Tx| {
            s.transfer_menu = None;
            f(s);
        })
    };
    let mut menu = spaced(menu_at("queue-menu", anchor, at, |s, _| s.transfer_menu = None)).min_width(200.0);
    if let Some(row) = row {
        let (over, cancelled, paused, other, pause_ref) = (row.over(), row.cancelled(), row.is_paused(), row.clone(), row.clone());
        if !over && !cancelled {
            let (label, is_resume) = if paused { (t!("transfers.resume"), true) } else { (t!("transfers.pause"), false) };
            menu = menu.item(item(
                label,
                true,
                Box::new(move |s| {
                    if is_resume {
                        actions::resume_transfer(s, &pause_ref);
                    } else {
                        actions::pause_transfer(s, &pause_ref);
                    }
                }),
            ));
        }
        menu = menu
            .item(item(
                t!("common.cancel"),
                !over,
                Box::new(move |s| {
                    actions::cancel_transfer(&row);
                    crate::power::sync_keep_awake(s);
                }),
            ))
            .item(item(t!("ui.remove_from_list"), over, Box::new(move |s| actions::remove_transfer(s, &other))))
            .separator();
    }
    let any_pausable = s.transfers.iter().any(|t| !t.progress.over() && !t.progress.cancelled() && !t.progress.is_paused());
    let any_resumable = s.transfers.iter().any(|t| !t.progress.over() && !t.progress.cancelled() && t.progress.is_paused());
    let (any_live, any_over) = (s.transfers.iter().any(|t| !t.progress.over()), s.transfers.iter().any(|t| t.progress.over()));
    menu.item(item(t!("ui.pause_all"), any_pausable, Box::new(actions::pause_all_transfers)))
        .item(item(t!("ui.resume_all"), any_resumable, Box::new(actions::resume_all_transfers)))
        .item(item(t!("ui.cancel_all"), any_live, Box::new(actions::cancel_all_transfers)))
        .item(item(t!("ui.clear_finished"), any_over, Box::new(actions::clear_transfers)))
        .build(&menu_kit(k), layer)
}

/// The path bar's right-click menu: copy the address (or the Drive link), paste one and go
/// there, or edit it.
pub(crate) fn address_context(s: &State, k: &Kit, picker: bool, layer: &mut Vec<El>) -> El {
    let anchor = el().key("address-menu-anchor").size(0.0, 0.0);
    let Some((p, at)) = s.address_menu.filter(|m| (m.0 == layout::PICKER_PANE) == picker) else { return anchor };
    let item = |label: &str, glyph: &'static Icon, keys: &str, f: fn(&mut State, usize, &mut Tx)| {
        MenuItem::new(label).icon(glyph).shortcut(keys).on_select_tx(move |s: &mut State, tx: &mut Tx| {
            s.address_menu = None;
            f(s, p, tx);
        })
    };
    let mut menu = spaced(menu_at("address-menu", anchor, at, |s, _| s.address_menu = None)).min_width(220.0).item(item(t!("ui.copy_address"), &icons::M_COPY, "", actions::copy_address));
    if crate::address::drive_link(&s.panes[p].loc).is_some() {
        menu = menu.item(item(t!("ui.copy_drive_link"), &icons::M_LINK, "", actions::copy_drive_link));
    }
    menu.item(item(t!("ui.paste_and_go"), &icons::M_PASTE, "", actions::paste_and_go))
        .separator()
        .item(item(t!("ui.edit_address"), &icons::M_RENAME, "Ctrl+L", |s, p, _| actions::edit_address(s, p)))
        .build(&menu_kit(k), layer)
}

/// A tab's right-click menu, as Explorer's and Files': new, duplicate, rename, move, open in
/// another window, close and reopen tabs. Each acts on the tab right-clicked, not the one in
/// view.
pub(crate) fn tab_context(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    use crate::tabs::Others;
    let anchor = el().key("tab-menu-anchor").size(0.0, 0.0);
    let Some((p, id, at)) = s.tab_menu else { return anchor };
    let Some(idx) = s.tabs[p].index_of(id) else { return anchor };
    let n = s.tabs[p].items.len();
    let item = |label: &str, glyph: &'static Icon, keys: &str, enabled: bool, f: fn(&mut State, usize, usize, &mut Tx)| {
        MenuItem::new(label).icon(glyph).shortcut(keys).disabled(!enabled).on_select_tx(move |s: &mut State, tx: &mut Tx| {
            s.tab_menu = None;
            if let Some(idx) = s.tabs[p].index_of(id) {
                f(s, p, idx, tx);
            }
            if s.tab_rename.is_none() {
                tx.focus(pane_key(p), false);
            }
        })
    };
    // The other pane, in two side by side: with four, which is "the other" isn't clear (a drag
    // takes a tab to any of them).
    let other = (s.settings.pane_layout == crate::settings::PaneLayout::Two).then_some(1 - p);
    let local = matches!(s.tabs[p].location_of(&s.panes[p], idx), Location::Local(_));
    let mut menu = spaced(menu_at("tab-menu", anchor, at, |s, _| s.tab_menu = None))
        .min_width(250.0)
        .item(item(t!("ui.new_tab"), &icons::PLUS, "Ctrl+T", true, |s, p, _, tx| crate::new_tab_with_scroll(s, p, tx)))
        .item(item(t!("ui.duplicate_tab"), &icons::M_COPY, "", true, |s, p, i, _| crate::tabs::duplicate_tab(s, p, i)))
        .item(item(t!("ui.rename_tab"), &icons::M_RENAME, "F2", true, |s, p, i, _| {
            let id = s.tabs[p].items[i].id;
            crate::tabs::start_rename(s, p, id);
        }));
    if s.tabs[p].items[idx].name.is_some() {
        menu = menu.item(item(t!("ui.use_the_folder_name"), &icons::M_CLEAR_NAME, "", true, |s, p, i, _| crate::tabs::rename_tab(s, p, i, "")));
    }
    menu = menu.separator();
    if let Some(q) = other {
        menu = menu.item(
            MenuItem::new(t!("ui.move_to_the_other_pane")).icon(&icons::SYNC_SWAP).on_select_tx(move |s: &mut State, tx: &mut Tx| {
                s.tab_menu = None;
                if let Some(idx) = s.tabs[p].index_of(id) {
                    let at = s.tabs[q].items.len();
                    crate::move_tab_to_pane_with_scroll(s, p, idx, q, at, tx);
                    tx.focus(pane_key(q), false);
                }
            }),
        );
    }
    menu.item(item(t!("ui.open_in_new_window"), &icons::M_NEW_WINDOW, "", local, |s, p, i, _| {
        let loc = s.tabs[p].location_of(&s.panes[p], i).clone();
        crate::open_window_on(s, &loc);
    }))
    .separator()
    .item(item(t!("ui.close_tab"), &icons::M_CLOSE, "Ctrl+W", true, crate::close_tab_with_scroll))
    .item(item(t!("ui.close_other_tabs"), &icons::M_CLOSE_OTHERS, "", n > 1, |s, p, i, _| crate::tabs::close_others(s, p, i, Others::All)))
    .item(item(t!("ui.close_tabs_to_the_left"), &icons::M_CLOSE_LEFT, "", idx > 0, |s, p, i, _| crate::tabs::close_others(s, p, i, Others::Left)))
    .item(item(t!("ui.close_tabs_to_the_right"), &icons::M_CLOSE_RIGHT, "", idx + 1 < n, |s, p, i, _| crate::tabs::close_others(s, p, i, Others::Right)))
    .separator()
    .item(item(t!("ui.reopen_closed_tab"), &icons::M_RESTORE, "Ctrl+Shift+T", !s.closed_tabs.is_empty(), |s, p, _, _| crate::tabs::reopen_closed(s, p)))
    .build(&menu_kit(k), layer)
}

/// The address field's right-click menu while it is edited: Recortar, Copiar, Colar, Colar e ir
/// and Selecionar tudo, drawn as the app's other menus rather than by the system. The field
/// keeps what was typed while it shows (see `bring_into_view`) and gets the keyboard back after.
/// Drawn by the window of its pane, as [`address_context`].
pub(crate) fn address_field_context(s: &State, k: &Kit, picker: bool, layer: &mut Vec<El>) -> El {
    let anchor = el().key("address-field-menu-anchor").size(0.0, 0.0);
    let Some((p, at)) = s.address_field_menu.filter(|m| (m.0 == layout::PICKER_PANE) == picker) else { return anchor };
    let Some(edit) = &s.address[p] else { return anchor };
    let selected = !edit.selected().is_empty();
    let item = |label: &str, glyph: &'static Icon, keys: &str, enabled: bool, f: fn(&mut State, usize, &mut Tx)| {
        MenuItem::new(label).icon(glyph).shortcut(keys).disabled(!enabled).on_select_tx(move |s: &mut State, tx: &mut Tx| {
            s.address_field_menu = None;
            tx.focus(address_key(p), false);
            f(s, p, tx);
        })
    };
    spaced(menu_at("address-field-menu", anchor, at, move |s, tx| {
        s.address_field_menu = None;
        tx.focus(address_key(p), false);
    }))
        .min_width(220.0)
        .item(item(t!("ui.cut"), &icons::M_CUT, "Ctrl+X", selected, |s, p, tx| {
            if let Some(edit) = s.address[p].as_mut() {
                tx.copy(edit.selected().to_string());
                edit.insert("");
            }
        }))
        .item(item(t!("common.copy"), &icons::M_COPY, "Ctrl+C", selected, |s, p, tx| {
            if let Some(edit) = &s.address[p] {
                tx.copy(edit.selected().to_string());
            }
        }))
        .item(item(t!("ui.paste"), &icons::M_PASTE, "Ctrl+V", true, |_, p, tx| {
            tx.read_clipboard(move |s: &mut State, content: &rune::ClipboardContent, _: &mut Tx| {
                if let Some(edit) = s.address[p].as_mut() {
                    edit.paste(&content.text().replace(['\r', '\n'], ""));
                }
            });
        }))
        .item(item(t!("ui.paste_and_go"), &icons::M_PASTE, "", true, actions::paste_and_go))
        .separator()
        .item(item(t!("ui.select_all"), &icons::M_SELECT_ALL, "Ctrl+A", !edit.text.is_empty(), |s, p, _| {
            if let Some(edit) = s.address[p].as_mut() {
                edit.set_selection(0, edit.text.len());
            }
        }))
        .build(&menu_kit(k), layer)
}

/// The right-click menu of a node in the navigation tree: Expandir/Recolher, Recortar,
/// Copiar, Colar, Excluir, Renomear, Nova pasta, and Propriedades. Drawn by the window of its
/// pane: Procurar pasta's (`picker`) for its own, the main window's for the others. Each item
/// starts from an [`Act`] (see there before adding one).
pub(crate) fn tree_context(s: &State, k: &Kit, picker: bool, layer: &mut Vec<El>) -> El {
    let anchor = el().key("tree-menu-anchor").size(0.0, 0.0);
    if let Some((p, section, at)) = s.sidebar_section_menu.filter(|m| (m.0 == layout::PICKER_PANE) == picker) {
        return crate::sidebar::section_context_menu(s, k, p, section, at, layer);
    }
    let Some((p, node, open, empty, at)) = s.tree_menu.clone().filter(|m| (m.0 == layout::PICKER_PANE) == picker) else { return anchor };

    let act_item = |act: Act| MenuItem::new(act.label());
    let toggle = if open { Act::Collapse } else { Act::Expand };
    let can_expand = node.opens && !empty;
    let n_toggle = node.clone();
    let expand_item = act_item(toggle).disabled(!can_expand).on_select(move |s: &mut State| {
        s.tree_menu = None;
        crate::tree::toggle(s, p, &n_toggle);
    });
    let path_text = crate::tree::node_path_text(s, &node);
    let make_copy_path_item = |copy_val: Option<String>| {
        act_item(Act::CopyPath).icon(&icons::M_COPY_PATH).shortcut("Ctrl+Shift+C").disabled(copy_val.is_none()).on_select_tx(move |s: &mut State, tx: &mut Tx| {
            s.tree_menu = None;
            if let Some(path) = copy_val.clone() {
                actions::copy_and_say(s, tx, path, tn!("actions.copied_paths", 1));
            }
        })
    };
    let make_props_item = |props_pe: Option<(Location, crate::model::Entry)>, shortcut: &str| {
        let mut item = act_item(Act::Properties).key("tree-menu-properties").icon(&icons::M_PROPERTIES);
        if !shortcut.is_empty() {
            item = item.shortcut(shortcut);
        }
        item.disabled(props_pe.is_none()).on_select(move |s: &mut State| {
            s.tree_menu = None;
            if let Some((par, item)) = props_pe.clone() {
                actions::properties_of(s, p, par, vec![item]);
            }
        })
    };
    let append_local_os_items = |mut menu: rune_kit::Menu, loc: &Option<Location>| {
        if let Some(Location::Local(dir)) = loc
            && !crate::network::is_server(dir)
        {
            let term_dir = dir.clone();
            let rev_dir = dir.clone();
            menu = menu
                .separator()
                .item(act_item(Act::OpenInTerminal).icon(&icons::M_TERMINAL).on_select(move |s: &mut State| {
                    s.tree_menu = None;
                    if let Err(e) = crate::ops::open_in_terminal(&term_dir) {
                        s.status = e;
                    }
                }))
                .item(act_item(Act::RevealInOs).icon(&icons::M_REVEAL).on_select(move |s: &mut State| {
                    s.tree_menu = None;
                    if let Err(e) = crate::ops::open_folder_in_os(&rev_dir) {
                        s.status = e;
                    }
                }));
        }
        menu
    };

    match &node.id {
        crate::tree::NodeId::CloudsGroup => {
            return spaced(menu_at("tree-menu", anchor, at, |s, _| s.tree_menu = None))
                .min_width(210.0)
                .item(expand_item)
                .separator()
                .item(act_item(Act::CustomizeSidebar).icon(&icons::M_SLIDERS).on_select(move |s: &mut State| {
                    close_menus(s);
                    crate::sidebar::open_customize(s, p);
                }))
                .build(&menu_kit(k), layer);
        }
        crate::tree::NodeId::RecentGroup => {
            let clear_item = act_item(Act::ClearRecentFiles).icon(&icons::M_EMPTY_TRASH).on_select(|s: &mut State| {
                s.tree_menu = None;
                actions::clear_recent_files(s);
            });
            return spaced(context_menu("tree-menu", anchor, Some(at)))
                .min_width(220.0)
                .item(expand_item)
                .separator()
                .item(clear_item)
                .on_close(|s: &mut State| s.tree_menu = None)
                .build(&menu_kit(k), layer);
        }
        crate::tree::NodeId::Recent(rec_id) => {
            let id_open = rec_id.clone();
            let id_folder = rec_id.clone();
            let id_remove = rec_id.clone();
            let mut menu = spaced(context_menu("tree-menu", anchor, Some(at)))
                .min_width(230.0)
                .item(act_item(Act::Open).icon(&icons::M_OPEN).on_select_tx(move |s: &mut State, tx: &mut Tx| {
                    s.tree_menu = None;
                    actions::open_recent(s, p, &id_open, tx);
                }))
                .item(act_item(Act::ShowInFolder).icon(&icons::M_SHOW_IN_FOLDER).on_select(move |s: &mut State| {
                    s.tree_menu = None;
                    actions::open_recent_containing_folder(s, p, &id_folder);
                }))
                .item(make_copy_path_item(path_text))
                .separator()
                .item(act_item(Act::RemoveRecentFile).icon(&icons::M_DELETE).on_select(move |s: &mut State| {
                    s.tree_menu = None;
                    actions::remove_recent_file(s, &id_remove);
                }))
                .item(act_item(Act::ClearRecentFiles).icon(&icons::M_EMPTY_TRASH).on_select(|s: &mut State| {
                    s.tree_menu = None;
                    actions::clear_recent_files(s);
                }));
            menu = menu.on_close(|s: &mut State| s.tree_menu = None);
            return menu.build(&menu_kit(k), layer);
        }
        crate::tree::NodeId::Pinned(pin_id) => {
            let id_open = pin_id.clone();
            let id_unpin = pin_id.clone();
            let loc = node.to.clone();
            let parent_entry = loc.as_ref().and_then(actions::parent_and_entry);
            let mut menu = spaced(context_menu("tree-menu", anchor, Some(at)))
                .min_width(230.0)
                .item(act_item(Act::Open).icon(&icons::M_OPEN).on_select_tx(move |s: &mut State, tx: &mut Tx| {
                    s.tree_menu = None;
                    actions::open_pinned(s, p, &id_open, tx);
                }));
            if !picker {
                let id_tab = pin_id.clone();
                menu = menu.item(act_item(Act::OpenInNewTab).icon(&icons::M_NEW_TAB).on_select_tx(move |s: &mut State, tx: &mut Tx| {
                    s.tree_menu = None;
                    crate::tree::open_pinned_in_new_tab(s, p, &id_tab, tx);
                }));
            }
            menu = menu
                .separator()
                .item(act_item(Act::UnpinFolder).icon(&icons::M_PIN_OFF).on_select(move |s: &mut State| {
                    s.tree_menu = None;
                    actions::unpin_folder(s, &id_unpin);
                }))
                .item(make_copy_path_item(path_text));
            menu = append_local_os_items(menu, &loc);
            menu = menu.separator().item(make_props_item(parent_entry, ""));
            return menu.on_close(|s: &mut State| s.tree_menu = None).build(&menu_kit(k), layer);
        }
        _ => {}
    }

    let loc = node.to.clone();
    let parent_entry = loc.as_ref().and_then(actions::parent_and_entry);
    // Windows' own folders for the user (the desktop, Documentos…) are copied, not moved,
    // deleted or renamed from here, as in Explorer's tree.
    let special = matches!(&loc, Some(Location::Local(path)) if s.places.is_special(path));
    let can_copy = parent_entry.as_ref().is_some_and(|(par, _)| actions::items_editable(par));
    let can_change = can_copy && !special;
    let can_cut = can_change && parent_entry.as_ref().is_some_and(|(par, _)| actions::editable(par));
    let can_paste = loc.as_ref().is_some_and(|to| actions::can_paste_to(s, to));
    let can_delete = can_change;
    let can_rename = can_change;
    let can_new_folder = loc.as_ref().is_some_and(actions::editable);
    let can_new_file = loc.as_ref().is_some_and(actions::can_new_file);

    let cut_pe = parent_entry.clone();
    let cut_item = act_item(Act::Cut).icon(&icons::M_CUT).shortcut("Ctrl+X").disabled(!can_cut).on_select(move |s: &mut State| {
        s.tree_menu = None;
        if let Some((par, item)) = cut_pe.clone() {
            actions::pick_up_item(s, par, item, ClipMode::Cut);
        }
    });

    let copy_pe = parent_entry.clone();
    let copy_item = act_item(Act::Copy).icon(&icons::M_COPY).shortcut("Ctrl+C").disabled(!can_copy).on_select(move |s: &mut State| {
        s.tree_menu = None;
        if let Some((par, item)) = copy_pe.clone() {
            actions::pick_up_item(s, par, item, ClipMode::Copy);
        }
    });

    let paste_loc = loc.clone();
    let paste_item = act_item(Act::Paste).icon(&icons::M_PASTE).shortcut("Ctrl+V").disabled(!can_paste).on_select(move |s: &mut State| {
        s.tree_menu = None;
        if let Some(to) = paste_loc.clone() {
            actions::paste_into(s, to);
        }
    });

    let copy_path_item = make_copy_path_item(path_text);

    let del_pe = parent_entry.clone();
    let del_item = act_item(Act::Delete).icon(&icons::M_DELETE).shortcut("Del").disabled(!can_delete).danger(true).on_select(move |s: &mut State| {
        s.tree_menu = None;
        if let Some((par, item)) = del_pe.clone() {
            actions::ask_delete_item(s, p, par, item);
        }
    });

    let ren_pe = parent_entry.clone();
    let ren_item = act_item(Act::Rename).icon(&icons::M_RENAME).shortcut("F2").disabled(!can_rename).on_select(move |s: &mut State| {
        s.tree_menu = None;
        if let Some((par, item)) = ren_pe.clone() {
            actions::ask_rename_item(s, p, par, item);
        }
    });

    let nf_loc = loc.clone();
    let new_folder_item = act_item(Act::NewFolder).key("tree-menu-new-folder").icon(&icons::M_NEW_FOLDER).shortcut("Ctrl+Shift+N").disabled(!can_new_folder).on_select_tx(move |s: &mut State, tx: &mut Tx| {
        s.tree_menu = None;
        if let Some(to) = nf_loc.clone() {
            actions::ask_new_folder_in(s, p, to, tx);
        }
    });

    // Nova pasta criptografada, where one can be kept.
    let crypt_item = loc.clone().filter(crate::encrypted::offered).map(|to| {
        act_item(Act::NewEncryptedFolder).key("tree-menu-new-encrypted").icon(&icons::M_FOLDER_LOCK).on_select(move |s: &mut State| {
            s.tree_menu = None;
            crate::encrypted::ask_create(s, p, to.clone());
        })
    });

    // A cloud account: whether it shows among Este Computador's Clouds.
    let drives_item = crate::tree::account_key(s, &node.id).map(|key| {
        act_item(Act::ShowInDrives).key("tree-menu-show-in-drives").checked(s.drives_shown.shows(&key)).on_select(move |s: &mut State| {
            s.tree_menu = None;
            s.drives_shown.flip(&key);
        })
    });

    let nfile_loc = loc.clone();
    let new_file_item = act_item(Act::NewFile).icon(&icons::M_FILE_PLUS).shortcut("Ctrl+Alt+N").disabled(!can_new_file).on_select(move |s: &mut State| {
        s.tree_menu = None;
        if let Some(to) = nfile_loc.clone() {
            actions::ask_new_file_in(s, p, to);
        }
    });

    let props_item = make_props_item(parent_entry, "Alt+Enter");

    let mut menu = spaced(menu_at("tree-menu", anchor, at, |s, _| s.tree_menu = None))
        .min_width(240.0)
        .item(expand_item);
    if !picker && let Some(tab_loc) = loc.clone() {
        menu = menu.item(act_item(Act::OpenInNewTab).icon(&icons::M_NEW_TAB).on_select(move |s: &mut State| {
            s.tree_menu = None;
            crate::tabs::open_new_tab(s, p, tab_loc.clone());
        }));
    }
    if let Some(pin_loc) = loc.as_ref().filter(|to| actions::can_pin_location(to)).cloned() {
        let pinned = actions::is_location_pinned(s, &pin_loc);
        let pin_item = if pinned {
            act_item(Act::UnpinFolder).icon(&icons::M_PIN_OFF).on_select(move |s: &mut State| {
                s.tree_menu = None;
                actions::unpin_location(s, &pin_loc);
            })
        } else {
            act_item(Act::PinFolder).icon(&icons::M_PIN).on_select(move |s: &mut State| {
                s.tree_menu = None;
                actions::pin_folder(s, &pin_loc);
            })
        };
        menu = menu.item(pin_item);
    }
    menu = menu
        .separator()
        .item(cut_item)
        .item(copy_item)
        .item(paste_item)
        .item(copy_path_item)
        .separator()
        .item(del_item)
        .item(ren_item)
        .separator()
        .item(new_folder_item);
    if !picker {
        menu = menu.item(new_file_item);
    }
    if let Some(crypt_item) = crypt_item {
        menu = menu.item(crypt_item);
    }
    if !picker {
        menu = append_local_os_items(menu, &loc);
    }
    if let Some(drives_item) = drives_item {
        menu = menu.separator().item(drives_item);
    }
    menu.separator()
        .item(props_item)
        .build(&menu_kit(k), layer)
}

// ---------------------------------------------------------------------------------------------
// Context menu

/// Strips leading, trailing, and consecutive `MenuEntry::Separator` entries so dynamic menu
/// toggles never leave orphan dividers behind.
pub(crate) fn normalize_entries(entries: Vec<MenuEntry>) -> Vec<MenuEntry> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if matches!(entry, MenuEntry::Separator)
            && (out.is_empty() || matches!(out.last(), Some(MenuEntry::Separator)))
        {
            continue;
        }
        out.push(entry);
    }
    while matches!(out.last(), Some(MenuEntry::Separator)) {
        out.pop();
    }
    out
}

pub(super) fn push_normalized_entries(mut menu: rune_kit::Menu, entries: Vec<MenuEntry>) -> rune_kit::Menu {
    for entry in normalize_entries(entries) {
        menu = match entry {
            MenuEntry::Item(item) => menu.item(*item),
            MenuEntry::Separator => menu.separator(),
            MenuEntry::Label(label) => menu.group_label(label),
            MenuEntry::Custom(el) => menu.custom(el),
        };
    }
    menu
}

/// Shared `New` menu entries used by both the pane command bar (`+ New ▾`) and the right-click
/// context menu (`New ›`).
pub(super) fn new_menu_entries(s: &State, p: usize, close: fn(&mut State)) -> Vec<MenuEntry> {
    new_menu_entries_in(s, p, s.panes[p].loc.clone(), close)
}

/// [`new_menu_entries`] creating items inside `target` (the pane's active folder/Miller column, or
/// a right-clicked folder).
fn new_menu_entries_in(s: &State, p: usize, target: Location, close: fn(&mut State)) -> Vec<MenuEntry> {
    let locked = crate::encrypted::is_locked(&target);
    let editable = !locked && actions::editable(&target);
    let can_new_file = !locked && actions::can_new_file(&target);
    let is_local_non_server = matches!(&target, Location::Local(dir) if !crate::network::is_server(dir));
    let mut entries = Vec::new();
    let nf_target = target.clone();
    entries.push(MenuEntry::item(
        MenuItem::new(t!("shell_new.folder"))
            .key("new-folder")
            .icon(&icons::M_NEW_FOLDER)
            .shortcut("Ctrl+Shift+N")
            .disabled(!editable)
            .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                close(s);
                if s.panes[p].loc == nf_target {
                    actions::ask_new_folder(s, p, tx);
                } else {
                    actions::ask_new_folder_in(s, p, nf_target.clone(), tx);
                }
            }),
    ));
    if crate::encrypted::offered(&target) {
        let enc_target = target.clone();
        entries.push(MenuEntry::item(
            MenuItem::new(Act::NewEncryptedFolder.label())
                .key("new-encrypted")
                .icon(&icons::M_FOLDER_LOCK)
                .on_select(move |s: &mut State| {
                    close(s);
                    crate::encrypted::ask_create(s, p, enc_target.clone());
                }),
        ));
    }
    entries.push(MenuEntry::Separator);
    let templates: Vec<crate::shell_new::NewTemplate> = if is_local_non_server {
        if s.shell_new_templates.is_empty() {
            vec![crate::shell_new::fallback_text_template(t!("shell_new.text_document"))]
        } else {
            s.shell_new_templates.clone()
        }
    } else {
        vec![
            s.shell_new_templates
                .iter()
                .find(|t| t.ext.eq_ignore_ascii_case("txt"))
                .cloned()
                .unwrap_or_else(|| crate::shell_new::fallback_text_template(t!("shell_new.text_document"))),
        ]
    };
    for tpl in templates {
        let mut mi = MenuItem::new(tpl.label.clone())
            .key(format!("new-tpl-{}", tpl.id))
            .disabled(!can_new_file);
        if !tpl.ext.is_empty()
            && let Some(img) = s
                .icons
                .get_sized(&IconKey::Ext(tpl.ext.clone()), 16.0, text_zoom())
                .filter(|i| i.is_ready() && i.error().is_none())
        {
            mi = mi.lead(row().size(14.0, 14.0).center().child(el().size(14.0, 14.0).pixels(img.pixels())));
        } else {
            mi = mi.icon(&icons::M_FILE_PLUS);
        }
        let tpl_for_cb = tpl.clone();
        let tpl_target = target.clone();
        mi = mi.on_select(move |s: &mut State| {
            close(s);
            if s.panes[p].loc == tpl_target {
                actions::create_from_template(s, p, tpl_for_cb.clone());
            } else {
                actions::create_from_template_in(s, p, tpl_target.clone(), tpl_for_cb.clone());
            }
        });
        entries.push(MenuEntry::item(mi));
    }
    entries.push(MenuEntry::Separator);
    let file_target = target;
    entries.push(MenuEntry::item(
        MenuItem::new(t!("shell_new.blank_file"))
            .key("new-blank-file")
            .icon(&icons::M_FILE_PLUS)
            .disabled(!can_new_file)
            .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                close(s);
                if s.panes[p].loc == file_target {
                    actions::ask_new_file(s, p, tx);
                } else {
                    actions::ask_new_file_in(s, p, file_target.clone());
                }
            }),
    ));
    normalize_entries(entries)
}

/// Shared `Sort by` entries used by both the pane command bar (`Sort ▾`) and the right-click
/// context menu (`Sort by ›`).
pub(super) fn sort_menu_entries(s: &State, p: usize, close: fn(&mut State)) -> Vec<MenuEntry> {
    let (cur_col, cur_asc) = s.panes[p].sort;
    let cols = [
        (SortCol::Name, "sort-name", t!("common.name")),
        (SortCol::Size, "sort-size", t!("ui.size")),
        (SortCol::Modified, "sort-modified", t!("ui.date_modified")),
        (SortCol::Kind, "sort-type", t!("ui.type")),
    ];
    let mut entries = Vec::with_capacity(7);
    for (col, key, label) in cols {
        entries.push(MenuEntry::item(
            MenuItem::new(label)
                .key(key)
                .checked(cur_col == col)
                .on_select(move |s: &mut State| {
                    close(s);
                    let asc = s.panes[p].sort.1;
                    set_sort_exact(s, p, col, asc);
                }),
        ));
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::item(
        MenuItem::new(t!("ui.sort_ascending"))
            .key("sort-asc")
            .checked(cur_asc)
            .on_select(move |s: &mut State| {
                close(s);
                let col = s.panes[p].sort.0;
                set_sort_exact(s, p, col, true);
            }),
    ));
    entries.push(MenuEntry::item(
        MenuItem::new(t!("ui.sort_descending"))
            .key("sort-desc")
            .checked(!cur_asc)
            .on_select(move |s: &mut State| {
                close(s);
                let col = s.panes[p].sort.0;
                set_sort_exact(s, p, col, false);
            }),
    ));
    entries
}

fn quick_bar_btn(
    k: &Kit,
    key: &'static str,
    glyph: &'static Icon,
    act: Act,
    keys: &'static [&'static str],
    enabled: bool,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let danger = act == Act::Delete;
    let label = act.label();
    let fg = if !enabled {
        k.c.icon_faint
    } else if danger {
        k.c.danger.fg
    } else {
        k.c.icon_base
    };
    let mut b = row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .help_keys(keys.iter().copied())
        .disabled(!enabled)
        .grow(1.0)
        .h(30.0)
        .center()
        .radius(6.0)
        .child(icon(glyph, 15.0).color(fg));
    if enabled {
        let hover = if danger {
            k.alpha(k.c.danger.fg, if k.dark { 0.16 } else { 0.10 })
        } else {
            k.c.hover
        };
        b = b.hover(hover).press(k.c.pressed).cursor(Cursor::Pointer).on_press(on_press);
    }
    b
}

/// The right-click menu of the pane it was opened in: on the selection, or on the folder
/// when opened over empty space. Each item starts from an [`Act`] (see there before adding one).
pub(crate) fn context(s: &State, k: &Kit, picker: bool, layer: &mut Vec<El>) -> El {
    let anchor = el().key("menu-anchor").size(0.0, 0.0);
    let Some((p, at)) = s.menu.filter(|m| (m.0 == layout::PICKER_PANE) == picker) else { return anchor };
    let groups = actions::selected_groups(s, p);
    let keyed = actions::selected_with_keys(s, p);
    let sel: Vec<crate::model::Entry> = groups.iter().flat_map(|(_, items)| items.iter().cloned()).collect();
    let n = sel.len();
    let loc = if groups.len() == 1 { &groups[0].0 } else { &s.panes[p].loc };
    let single_entry = (n == 1).then(|| &sel[0]);
    let single_dir = single_entry.is_some_and(|e| e.is_dir);
    let editable = actions::editable(loc);
    let item = |act: Act, glyph: &'static Icon, keys: &str, enabled: bool, f: fn(&mut State, usize, &mut Tx)| {
        MenuItem::new(act.label()).icon(glyph).shortcut(keys).disabled(!enabled).on_select_tx(move |s: &mut State, tx: &mut Tx| {
            actions::close_context_menu(s);
            f(s, p, tx);
        })
    };
    let mut menu = spaced(menu_at("menu", anchor, at, |s, _| actions::close_context_menu(s))).min_width(250.0);
    // Lixeira (and trashed subfolders inside MEGA/OneDrive bins): what can come back, or go for good.
    if actions::in_any_trash(loc) {
        let top_trash = actions::in_trash(loc);
        let can_purge = n > 0 && (top_trash || crate::accounts::Account::at(loc).is_some());
        let can_copy_path = !matches!(loc, Location::Computer | Location::DriveSearch(_));
        // Wide enough for "Excluir permanentemente" and its key.
        menu = menu.min_width(270.0);
        if n > 0 {
            menu = menu
                .item(item(Act::Open, &icons::M_OPEN, "Enter", n == 1, actions::open))
                .separator();
            if top_trash {
                menu = menu.item(item(Act::Restore, &icons::M_RESTORE, "", true, |s, p, _| actions::restore(s, p)));
            }
            if can_purge {
                menu = menu.item(item(Act::DeletePermanently, &icons::M_DELETE, "Del", true, |s, p, _| actions::ask_purge(s, p)).danger(true));
            }
            menu = menu
                .item(item(Act::CopyPath, &icons::M_COPY_PATH, "Ctrl+Shift+C", can_copy_path, actions::copy_path))
                .separator()
                .item(item(Act::Properties, &icons::M_PROPERTIES, "Alt+Enter", true, |s, p, _| actions::properties(s, p)));
            if top_trash {
                menu = menu.separator().item(item(Act::EmptyTrash, &icons::M_EMPTY_TRASH, "", true, |s, p, _| actions::ask_empty_trash(s, p)).danger(true));
            }
        } else if top_trash {
            menu = menu.item(item(Act::EmptyTrash, &icons::M_EMPTY_TRASH, "", true, |s, p, _| actions::ask_empty_trash(s, p)).danger(true));
        } else {
            menu = menu.item(item(Act::CopyPath, &icons::M_COPY_PATH, "Ctrl+Shift+C", can_copy_path, actions::copy_path));
            let folder_pe = actions::parent_and_entry(loc);
            let has_props = folder_pe.is_some();
            menu = menu.separator().item(
                MenuItem::new(Act::Properties.label())
                    .icon(&icons::M_PROPERTIES)
                    .shortcut("Alt+Enter")
                    .disabled(!has_props)
                    .on_select(move |s: &mut State| {
                        actions::close_context_menu(s);
                        if let Some((par, entry)) = folder_pe.clone() {
                            actions::properties_of(s, p, par, vec![entry]);
                        }
                    }),
            );
        }
        return menu.build(&menu_kit(k), layer);
    }

    let cfg = &s.settings.context_menu;
    let changeable = if n == 0 {
        actions::items_editable(loc)
    } else {
        groups.iter().all(|(l, _)| actions::items_editable(l))
    };
    let can_copy_path = !matches!(loc, Location::Computer | Location::DriveSearch(_));
    let is_local_non_server = matches!(loc, Location::Local(dir) if !crate::network::is_server(dir));
    let is_local_or_found = is_local_non_server || matches!(loc, Location::Found(_));
    let has_entries = !s.panes[p].entries.is_empty()
        || (s.panes[p].shown_mode() == crate::model::ViewMode::Details
            && s.panes[p].expand.has_expanded()
            && !s.panes[p].expand.rows.is_empty());
    let pin_toggle_item = |target_loc: Location| {
        if actions::is_location_pinned(s, &target_loc) {
            MenuItem::new(Act::UnpinFolder.label()).icon(&icons::M_PIN_OFF).on_select(move |s: &mut State| {
                actions::close_context_menu(s);
                actions::unpin_location(s, &target_loc);
            })
        } else {
            MenuItem::new(Act::PinFolder.label()).icon(&icons::M_PIN).on_select(move |s: &mut State| {
                actions::close_context_menu(s);
                actions::pin_folder(s, &target_loc);
            })
        }
    };

    let mut entries: Vec<MenuEntry> = Vec::new();
    if n > 0 {
        let single_dir_target = single_entry
            .filter(|e| e.is_dir)
            .map(|e| crate::encrypted::opened(s, crate::folder_in(loc, e)));
        let locked_dir_target = single_dir_target.as_ref().is_some_and(crate::encrypted::is_locked);
        let can_paste_on_item = !locked_dir_target
            && single_dir_target.as_ref().is_some_and(|target| actions::can_paste_to(s, target));
        let cut_ok = groups.iter().all(|(l, _)| actions::cuttable(l));

        if cfg.style == crate::settings::ContextMenuStyle::Compact {
            let paste_target = single_dir_target.clone();
            let bar = row()
                .key("ctx-quick-bar")
                .w_full()
                .px(2.0)
                .py(2.0)
                .gap(2.0)
                .center_y()
                .child(quick_bar_btn(k, "ctx-qa-cut", &icons::M_CUT, Act::Cut, &["Ctrl", "X"], cut_ok, move |s, _| {
                    actions::close_context_menu(s);
                    actions::pick_up(s, p, ClipMode::Cut);
                }))
                .child(quick_bar_btn(k, "ctx-qa-copy", &icons::M_COPY, Act::Copy, &["Ctrl", "C"], changeable, move |s, _| {
                    actions::close_context_menu(s);
                    actions::pick_up(s, p, ClipMode::Copy);
                }))
                .child(quick_bar_btn(k, "ctx-qa-paste", &icons::M_PASTE, Act::Paste, &["Ctrl", "V"], can_paste_on_item, move |s, _| {
                    actions::close_context_menu(s);
                    if let Some(target) = paste_target.clone() {
                        actions::paste_into(s, target);
                    }
                }))
                .child(quick_bar_btn(k, "ctx-qa-rename", &icons::M_RENAME, Act::Rename, &["F2"], n == 1 && changeable, move |s, tx| {
                    actions::close_context_menu(s);
                    actions::ask_rename(s, p, tx);
                }))
                .child(quick_bar_btn(k, "ctx-qa-delete", &icons::M_DELETE, Act::Delete, &["Del"], changeable, move |s, _| {
                    actions::close_context_menu(s);
                    actions::ask_delete(s, p);
                }));
            entries.push(MenuEntry::Custom(bar));
            entries.push(MenuEntry::Separator);
        }

        // Primary open & navigation actions
        if n == 1 {
            entries.push(MenuEntry::item(item(Act::Open, &icons::M_OPEN, "Enter", true, |s, p, tx| {
                if let [(parent_loc, items)] = actions::selected_groups(s, p).as_slice()
                    && let [one] = items.as_slice()
                    && !one.is_dir
                {
                    actions::record_recent_entry(s, parent_loc, one);
                }
                actions::open(s, p, tx);
            })));
            if !s.panes[p].is_miller_split()
                && s.panes[p].shown_mode() == crate::model::ViewMode::Details
                && s.settings.expandable_folders
                && let [(row_key, parent_loc, entry)] = keyed.as_slice()
                && crate::expand::is_expandable(parent_loc, entry)
            {
                let expanded = s.panes[p].expand.expanded.contains(row_key);
                let toggle_item = if expanded {
                    item(Act::Collapse, &icons::CHEVRON_DOWN, "", true, |s, p, _| actions::collapse_selected(s, p))
                } else {
                    item(Act::Expand, &icons::CHEVRON, "", true, actions::expand_selected)
                };
                entries.push(MenuEntry::item(toggle_item));
            }
            if s.settings.side_columns
                && !picker
                && let [(_, parent_loc, entry)] = keyed.as_slice()
                && crate::expand::is_expandable(parent_loc, entry)
            {
                entries.push(MenuEntry::item(item(
                    Act::OpenInSideColumn,
                    &icons::VM_COLUMNS,
                    "Alt+→",
                    true,
                    |s, p, tx| {
                        crate::miller::open_focused_in_side_column(s, tx, p);
                    },
                )));
            }
            if !picker && loc.is_local() {
                let can_open_with = crate::open_with::validate_local_files(loc, &sel).is_ok();
                entries.push(MenuEntry::item(item(Act::OpenWith, &icons::M_OPEN, "", can_open_with, actions::open_with)));
            }
            if !picker && single_dir && cfg.show_open_in_new_tab {
                entries.push(MenuEntry::item(item(Act::OpenInNewTab, &icons::M_NEW_TAB, "", true, |s, p, _| actions::open_in_new_tab(s, p))));
            }
            if actions::shows_results(loc) {
                entries.push(MenuEntry::item(item(Act::ShowInFolder, &icons::M_SHOW_IN_FOLDER, "", true, actions::show_in_folder)));
            }
            if crate::encrypted::open_as_target(s, p).is_some() {
                entries.push(MenuEntry::item(item(Act::OpenAsEncryptedFolder, &icons::M_FOLDER_LOCK, "", true, crate::encrypted::ask_open_as)));
            }
            if cfg.show_pin
                && let Some(target_loc) = single_dir_target.clone()
                && actions::can_pin_location(&target_loc)
            {
                entries.push(MenuEntry::item(pin_toggle_item(target_loc)));
            }
        } else if cfg.style == crate::settings::ContextMenuStyle::Compact {
            entries.push(MenuEntry::item(item(Act::BatchRename, &icons::M_RENAME, "F2", changeable, actions::ask_rename)));
        }

        // Classic mode: full text rows for Cut / Copy / Paste / Rename / Delete
        if cfg.style == crate::settings::ContextMenuStyle::Classic {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(item(Act::Cut, &icons::M_CUT, "Ctrl+X", cut_ok, |s, p, _| actions::pick_up(s, p, ClipMode::Cut))));
            entries.push(MenuEntry::item(item(Act::Copy, &icons::M_COPY, "Ctrl+C", changeable, |s, p, _| actions::pick_up(s, p, ClipMode::Copy))));
            if can_paste_on_item
                && let Some(target) = single_dir_target.clone()
            {
                entries.push(MenuEntry::item(
                    MenuItem::new(Act::Paste.label())
                        .icon(&icons::M_PASTE)
                        .shortcut("Ctrl+V")
                        .on_select(move |s: &mut State| {
                            actions::close_context_menu(s);
                            actions::paste_into(s, target.clone());
                        }),
                ));
            }
            let rename = if n > 1 { Act::BatchRename } else { Act::Rename };
            entries.push(MenuEntry::item(item(rename, &icons::M_RENAME, "F2", changeable, actions::ask_rename)));
            entries.push(MenuEntry::item(item(Act::Delete, &icons::M_DELETE, "Del", changeable, |s, p, _| actions::ask_delete(s, p)).danger(true)));
        }

        // File actions (Duplicate, Copy path, Compare, Star)
        let show_compare = cfg.show_compare && crate::compare::resolve_from_panes(s, p).is_ok();
        let show_star = changeable && matches!(loc, Location::Drive { .. } | Location::DriveSearch(_));
        if cfg.show_duplicate || cfg.show_copy_path || show_compare || show_star {
            entries.push(MenuEntry::Separator);
            if cfg.show_duplicate {
                entries.push(MenuEntry::item(item(Act::Duplicate, &icons::M_DUPLICATE, "Ctrl+Shift+D", editable && changeable, |s, p, _| actions::duplicate(s, p))));
            }
            if cfg.show_copy_path {
                entries.push(MenuEntry::item(item(Act::CopyPath, &icons::M_COPY_PATH, "Ctrl+Shift+C", true, actions::copy_path)));
            }
            if show_compare {
                entries.push(MenuEntry::item(item(Act::Compare, &icons::SYNC_COMPARE, "", true, |s, p, _| actions::compare(s, p))));
            }
            if show_star {
                let star = if actions::stars_to_add(s, p) { Act::AddStar } else { Act::RemoveStar };
                entries.push(MenuEntry::item(item(star, &icons::M_STAR, "", true, |s, p, _| actions::star(s, p))));
            }
        }

        // Archives (local non-server only, gated by cfg.show_archives)
        if cfg.show_archives {
            let show_extract = single_entry.filter(|e| {
                is_local_non_server && !e.is_dir && crate::archive::is_archive(&e.name)
            });
            let is_single_zip = n == 1 && crate::archive::is_zip(&sel[0].name);
            let show_compress =
                is_local_non_server && editable && !is_single_zip && actions::can_compress_selected(loc, &sel);
            if show_extract.is_some() || show_compress {
                entries.push(MenuEntry::Separator);
                if let Some(entry) = show_extract {
                    let can_extract =
                        actions::can_extract_selected(loc, &sel) && s.menu_extract_disabled_reason.is_none();
                    let reason = (!can_extract)
                        .then(|| {
                            s.menu_extract_disabled_reason
                                .clone()
                                .or_else(|| actions::why_not_extract(loc, &sel))
                        })
                        .flatten();
                    let mut extract_here = item(Act::ExtractHere, &icons::M_EXTRACT, "", can_extract, |s, p, _| actions::extract_here(s, p));
                    let stem = actions::truncate_label(&actions::extract_folder_name(entry), 28);
                    let mut extract_to = MenuItem::new(tr!("actions.extract_to_folder", name = &stem))
                        .icon(&icons::M_EXTRACT)
                        .disabled(!can_extract)
                        .on_select(move |s: &mut State| {
                            actions::close_context_menu(s);
                            actions::extract_to_folder(s, p);
                        });
                    if let Some(why) = reason {
                        extract_here = extract_here.description(why.clone());
                        extract_to = extract_to.description(why);
                    }
                    entries.push(MenuEntry::item(
                        MenuItem::new(t!("actions.extract"))
                            .key("ctx-extract")
                            .icon(&icons::M_EXTRACT)
                            .submenu(
                                vec![MenuEntry::item(extract_here), MenuEntry::item(extract_to)],
                                s.menu_sub == Some(ContextSub::Extract),
                            )
                            .on_submenu(|s: &mut State, open| {
                                if open {
                                    s.menu_sub = Some(ContextSub::Extract);
                                } else if s.menu_sub == Some(ContextSub::Extract) {
                                    s.menu_sub = None;
                                }
                            }),
                    ));
                }
                if show_compress {
                    entries.push(MenuEntry::item(item(Act::CompressToZip, &icons::M_COMPRESS, "", true, |s, p, _| actions::compress_to_zip(s, p))));
                }
            }
        }

        // Sharing, for one Drive item.
        if n == 1 && editable && matches!(loc, Location::Drive { .. }) {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(item(Act::CopyLink, &icons::M_LINK, "", true, crate::sharing::copy_link)));
            entries.push(MenuEntry::item(item(Act::Share, &icons::M_SHARE, "", true, crate::sharing::ask_share)));
        }
        // Public or sharing links, for one item of a cloud account that makes them.
        if n == 1
            && changeable
            && let Some((copy, remove)) = crate::accounts::links(loc)
        {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(item(Act::CopyLink, &icons::M_LINK, "", true, copy)));
            entries.push(MenuEntry::item(item(Act::RemoveLink, &icons::M_LINK, "", true, remove)));
        }
        // Every version of a B2 item, for good.
        if changeable && crate::b2::at(loc).is_some() {
            entries.push(MenuEntry::item(item(Act::DeleteEveryVersion, &icons::M_DELETE, "", true, crate::b2::ask_purge).danger(true)));
        }
        // A B2 bucket's large uploads that stopped midway.
        if crate::b2::menu_bucket(s, p).is_some() {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(item(Act::UnfinishedUploads, &icons::M_PROPERTIES, "", true, crate::b2::ask_unfinished)));
        }
        // What was deleted from a Dropbox folder, to bring back.
        if crate::dropbox::shows_folder(s, p) {
            entries.push(MenuEntry::item(item(Act::DeletedItems, &icons::M_RESTORE, "", true, crate::dropbox::show_deleted)));
        }
        // OS native share sheet for local files (hidden where the platform lacks support).
        if actions::can_native_share_groups(&groups, picker, actions::native_share_supported()) {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(
                MenuItem::new(Act::ShareFile.label())
                    .key("ctx-native-share")
                    .icon(&icons::M_SHARE)
                    .on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        actions::close_context_menu(s);
                        actions::share_local_files(s, p, at.into(), tx);
                    }),
            ));
        }

        // Secondary actions grouped under `More actions ›` (or flat if only 1 visible)
        let show_term = n == 1 && single_dir && is_local_non_server && cfg.show_terminal;
        let show_rev = n == 1 && is_local_or_found && cfg.show_reveal;
        let show_new_on_item = cfg.show_new_on_items && !locked_dir_target;
        let other_secondary_count = usize::from(show_term)
            + usize::from(show_rev)
            + if cfg.show_selection_tools { 2 } else { 0 }
            + usize::from(cfg.show_refresh);
        let nested_new = show_new_on_item && other_secondary_count > 0;
        let mut secondary: Vec<MenuEntry> = Vec::new();
        if show_new_on_item {
            let sub_id = if nested_new { ContextSub::MoreNew } else { ContextSub::New };
            let new_target = single_dir_target.clone().unwrap_or_else(|| loc.clone());
            let new_entries = new_menu_entries_in(s, p, new_target, actions::close_context_menu);
            secondary.push(MenuEntry::item(
                MenuItem::new(t!("ui.new"))
                    .key("ctx-new")
                    .icon(&icons::M_NEW_PLUS)
                    .submenu(new_entries, s.menu_sub == Some(sub_id))
                    .on_submenu(move |s: &mut State, open| {
                        if open {
                            s.menu_sub = Some(sub_id);
                        } else if s.menu_sub == Some(sub_id) {
                            s.menu_sub = nested_new.then_some(ContextSub::More);
                        }
                    }),
            ));
        }
        if show_term {
            secondary.push(MenuEntry::item(item(Act::OpenInTerminal, &icons::M_TERMINAL, "", true, |s, p, _| actions::open_in_terminal(s, p))));
        }
        if show_rev {
            secondary.push(MenuEntry::item(item(Act::RevealInOs, &icons::M_REVEAL, "", true, |s, p, _| actions::reveal_in_os(s, p))));
        }
        if cfg.show_selection_tools {
            secondary.push(MenuEntry::Separator);
            secondary.push(MenuEntry::item(item(Act::SelectAll, &icons::M_SELECT_ALL, "Ctrl+A", has_entries, |s, p, _| actions::select_all(s, p))));
            secondary.push(MenuEntry::item(item(Act::InvertSelection, &icons::M_INVERT_SEL, "", has_entries, |s, p, _| actions::invert_selection(s, p))));
        }
        if cfg.show_refresh {
            secondary.push(MenuEntry::item(item(Act::Refresh, &icons::M_REFRESH, "F5", true, |s, p, _| actions::refresh(s, p))));
        }
        let secondary = normalize_entries(secondary);
        if secondary.len() == 1 {
            entries.push(MenuEntry::Separator);
            entries.extend(secondary);
        } else if secondary.len() > 1 {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(
                MenuItem::new(t!("ui.more_actions"))
                    .key("ctx-more")
                    .icon(&icons::M_MORE)
                    .submenu(secondary, matches!(s.menu_sub, Some(ContextSub::More | ContextSub::MoreNew)))
                    .on_submenu(|s: &mut State, open| {
                        if open {
                            if s.menu_sub != Some(ContextSub::MoreNew) {
                                s.menu_sub = Some(ContextSub::More);
                            }
                        } else if matches!(s.menu_sub, Some(ContextSub::More | ContextSub::MoreNew)) {
                            s.menu_sub = None;
                        }
                    }),
            ));
        }

        if cfg.show_properties {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(item(Act::Properties, &icons::M_PROPERTIES, "Alt+Enter", true, |s, p, _| actions::properties(s, p))));
        }
    } else {
        // Empty-space context menu (no Cut / Copy / Rename / Delete)
        entries.push(MenuEntry::item(item(Act::Paste, &icons::M_PASTE, "Ctrl+V", actions::can_paste(s, p), |s, p, _| actions::paste(s, p))));
        if cfg.show_new {
            let new_entries = new_menu_entries(s, p, actions::close_context_menu);
            entries.push(MenuEntry::item(
                MenuItem::new(t!("ui.new"))
                    .key("ctx-new")
                    .icon(&icons::M_NEW_PLUS)
                    .submenu(new_entries, s.menu_sub == Some(ContextSub::New))
                    .on_submenu(|s: &mut State, open| {
                        if open {
                            s.menu_sub = Some(ContextSub::New);
                        } else if s.menu_sub == Some(ContextSub::New) {
                            s.menu_sub = None;
                        }
                    }),
            ));
        }

        let show_sort = cfg.show_sort && *loc != Location::Computer;
        if show_sort || cfg.show_refresh {
            entries.push(MenuEntry::Separator);
            if show_sort {
                let sort_entries = sort_menu_entries(s, p, actions::close_context_menu);
                entries.push(MenuEntry::item(
                    MenuItem::new(t!("ui.sort_by"))
                        .key("ctx-sort")
                        .icon(&icons::M_SORT)
                        .submenu(sort_entries, s.menu_sub == Some(ContextSub::Sort))
                        .on_submenu(|s: &mut State, open| {
                            if open {
                                s.menu_sub = Some(ContextSub::Sort);
                            } else if s.menu_sub == Some(ContextSub::Sort) {
                                s.menu_sub = None;
                            }
                        }),
                ));
            }
            if cfg.show_refresh {
                entries.push(MenuEntry::item(item(Act::Refresh, &icons::M_REFRESH, "F5", true, |s, p, _| actions::refresh(s, p))));
            }
        }

        let can_pin = cfg.show_pin && actions::can_pin_location(loc);
        let has_b2 = crate::b2::menu_bucket(s, p).is_some();
        let has_dbx = crate::dropbox::shows_folder(s, p);
        if can_pin || cfg.show_copy_path || has_b2 || has_dbx {
            entries.push(MenuEntry::Separator);
            if can_pin {
                entries.push(MenuEntry::item(pin_toggle_item(loc.clone())));
            }
            if cfg.show_copy_path {
                entries.push(MenuEntry::item(item(Act::CopyPath, &icons::M_COPY_PATH, "Ctrl+Shift+C", can_copy_path, actions::copy_path)));
            }
            if has_b2 {
                entries.push(MenuEntry::item(item(Act::UnfinishedUploads, &icons::M_PROPERTIES, "", true, crate::b2::ask_unfinished)));
            }
            if has_dbx {
                entries.push(MenuEntry::item(item(Act::DeletedItems, &icons::M_RESTORE, "", true, crate::dropbox::show_deleted)));
            }
        }

        if cfg.show_selection_tools {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(item(Act::SelectAll, &icons::M_SELECT_ALL, "Ctrl+A", has_entries, |s, p, _| actions::select_all(s, p))));
            entries.push(MenuEntry::item(item(Act::InvertSelection, &icons::M_INVERT_SEL, "", has_entries, |s, p, _| actions::invert_selection(s, p))));
        }

        if is_local_non_server && (cfg.show_terminal || cfg.show_reveal) {
            entries.push(MenuEntry::Separator);
            if cfg.show_terminal {
                entries.push(MenuEntry::item(item(Act::OpenInTerminal, &icons::M_TERMINAL, "", true, |s, p, _| actions::open_in_terminal(s, p))));
            }
            if cfg.show_reveal {
                entries.push(MenuEntry::item(item(Act::RevealInOs, &icons::M_REVEAL, "", true, |s, p, _| actions::reveal_in_os(s, p))));
            }
        }

        if cfg.show_properties {
            let folder_pe = actions::parent_and_entry(loc);
            let has_props = folder_pe.is_some();
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::item(
                MenuItem::new(Act::Properties.label())
                    .icon(&icons::M_PROPERTIES)
                    .shortcut("Alt+Enter")
                    .disabled(!has_props)
                    .on_select(move |s: &mut State| {
                        actions::close_context_menu(s);
                        if let Some((par, entry)) = folder_pe.clone() {
                            actions::properties_of(s, p, par, vec![entry]);
                        }
                    }),
            ));
        }
    }

    if !picker
        && matches!(s.panes[p].loc, Location::Local(_))
        && !s.plugins.is_empty()
    {
        use crate::plugins::CommandScope;
        let mut added_sep = false;
        for (pi, plugin) in s.plugins.iter().enumerate() {
            if !plugin.enabled() {
                continue;
            }
            let plugin_id = plugin.id.clone();
            let plugin_name = plugin.name().to_string();
            let cmds = plugin.commands();
            for (ci, cmd) in cmds.iter().enumerate() {
                let has_view = cmd.view.is_some();
                let has_run = cmd.run.is_some();
                let show_view = has_view && n == 0;
                let show_run = has_run
                    && ((n == 0 && matches!(cmd.scope, CommandScope::Folder | CommandScope::Any))
                        || (n > 0 && matches!(cmd.scope, CommandScope::Selection | CommandScope::Any)));
                if !show_view && !show_run {
                    continue;
                }
                if !added_sep {
                    entries.push(MenuEntry::Separator);
                    added_sep = true;
                }
                let pid = plugin_id.clone();
                let cid = cmd.id.clone();
                let item = MenuItem::new(cmd.label.clone()).icon(&icons::M_PLUGIN).shortcut(plugin_name.clone());
                let item = if show_view {
                    let active = s.panes[p].plugin_view == Some((pi, ci, s.panes[p].moves));
                    item.checked(active).on_select_tx(move |s: &mut State, _tx: &mut Tx| {
                        actions::close_context_menu(s);
                        let Some((cur_pi, cur_ci)) = s.plugins.find_command(&pid, &cid) else {
                            return;
                        };
                        let cur = Some((cur_pi, cur_ci, s.panes[p].moves));
                        let next_view = if s.panes[p].plugin_view == cur {
                            None
                        } else {
                            Some((pid.as_str(), cid.as_str()))
                        };
                        if next_view.is_some() {
                            s.panes[p].plugin_view = cur;
                        } else {
                            s.panes[p].plugin_view = None;
                        }
                        if let Location::Local(dir) = s.panes[p].loc.clone() {
                            s.plugins.remember_folder_view(&dir, next_view);
                            s.plugins.sync_folder_view(&dir, &mut s.panes, &mut s.tabs);
                        }
                        crate::sync_plugin_roots(s);
                    })
                } else {
                    item.on_select_tx(move |s: &mut State, tx: &mut Tx| {
                        actions::close_context_menu(s);
                        let Some((cur_pi, cur_ci)) = s.plugins.find_command(&pid, &cid) else {
                            return;
                        };
                        let selection: Vec<PathBuf> = actions::selected_groups(s, p)
                            .iter()
                            .flat_map(|(parent_loc, items)| {
                                items.iter().filter_map(|e| parent_loc.local_path(e))
                            })
                            .collect();
                        if let Location::Local(dir) = s.panes[p].loc.clone()
                            && let Err(err) = s.plugins.run_command(cur_pi, cur_ci, &dir, &selection, Some(tx))
                        {
                            s.status = err;
                        }
                    })
                };
                entries.push(MenuEntry::item(item));
            }
        }
    }

    if !picker {
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::item(
            MenuItem::new(Act::CustomizeMenu.label())
                .key("ctx-customize")
                .icon(&icons::M_SLIDERS)
                .on_select(|s: &mut State| {
                    actions::close_context_menu(s);
                    actions::open_options_tab(s, crate::settings::OptionsTab::ContextMenu);
                }),
        ));
    }

    menu = push_normalized_entries(menu, entries);
    menu.build(&menu_kit(k), layer)
}
