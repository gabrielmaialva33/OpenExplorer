use super::*;

// ---------------------------------------------------------------------------------------------
// Dialogs

pub(super) fn close(s: &mut State) {
    s.dialog = None;
}

/// Fechar o Open Explorer?, while transfers run (see [`actions::close_requested`]): over any
/// dialog open, which stays as it was.
pub(super) fn quit_question(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if !s.quit_asked {
        return;
    }
    let note = match s.transfers.iter().filter(|t| !t.progress.over()).count() {
        1 => t!("ui.a_transfer_is_still_in").to_string(),
        n => tn!("ui.transfers_running_close", n, number = ui_count(n)),
    };
    let keep = Button::new(t!("ui.keep_transferring")).variant(ButtonVariant::Neutral).on_press(actions::keep_running).build(k).default_button().cursor(Cursor::Pointer);
    let go = danger_button_tx(k, "quit-anyway", t!("ui.close_anyway"), actions::quit_anyway);
    small_alert_dialog(k, "quit", t!("ui.close_open_explorer"), &note, &icons::DOWNLOAD, k.c.warning.fg, Vec::new(), el(), vec![keep, go], 420.0, actions::keep_running, layer);
}

/// Confirmation dialog for `@openexplorer.move(paths, to)`, showing the destination folder,
/// summary count, and up to four source subfolders with file counts (Option B).
fn plugin_move_dialog(k: &Kit, prompt: &crate::plugins::MovePrompt, layer: &mut Vec<El>) {
    let count = prompt.file_count;
    let folder = prompt
        .dst
        .file_name()
        .map(|n| shown(&n.to_string_lossy()))
        .unwrap_or_else(|| prompt.dst.display().to_string());
    let title = tn!("plugins.move_confirm_title", count, number = ui_count(count), folder = folder.clone());
    let note = tn!(
        "plugins.move_confirm_note",
        count,
        plugin = prompt.plugin_name,
        number = ui_count(count),
        folder = folder
    );
    let mut extra = Vec::new();
    if !prompt.folders.is_empty() {
        let mut card = opt_card(k, "plugin-move-folders");
        for (i, (name, n)) in prompt.folders.iter().take(4).enumerate() {
            if i > 0 {
                card = card.child(opt_divider(k));
            }
            card = card.child(
                row()
                    .w_full()
                    .h(30.0)
                    .px(12.0)
                    .gap(8.0)
                    .center_y()
                    .child(icon(&icons::FOLDER, 14.0))
                    .child(
                        text(shown(name))
                            .font(k.ty.text_xsmall)
                            .color(k.c.text_base)
                            .truncate()
                            .grow(1.0)
                            .w(0.0)
                            .min_w(0.0),
                    )
                    .child(
                        text(tn!("plugins.folder_file_count", *n, number = ui_count(*n)))
                            .font(k.ty.text_xsmall)
                            .color(k.c.text_muted),
                    ),
            );
        }
        if prompt.folders.len() > 4 {
            let more = prompt.folders.len() - 4;
            card = card.child(opt_divider(k)).child(
                row()
                    .w_full()
                    .h(28.0)
                    .px(12.0)
                    .center_y()
                    .child(
                        text(tn!("plugins.and_more_folders", more, number = ui_count(more)))
                            .font(k.ty.text_xsmall)
                            .color(k.c.text_muted),
                    ),
            );
        }
        extra.push(card);
    }
    let cancel = Button::new(t!("common.cancel"))
        .variant(ButtonVariant::Neutral)
        .on_press(actions::cancel_plugin_move)
        .build(k)
        .cursor(Cursor::Pointer)
        .key("plugin-move-cancel");
    let confirm = Button::new(t!("common.move"))
        .variant(ButtonVariant::Submit)
        .on_press(actions::confirm_plugin_move)
        .build(k)
        .default_button()
        .cursor(Cursor::Pointer)
        .key("plugin-move-confirm");
    small_alert_dialog(
        k,
        "plugin-move",
        &title,
        &note,
        &icons::M_PLUGIN,
        k.c.text_accent,
        extra,
        el(),
        vec![cancel, confirm],
        420.0,
        actions::cancel_plugin_move,
        layer,
    );
}

fn plugin_transfer_items_card(k: &Kit, items: &[crate::plugins::TransferItem]) -> El {
    let mut items_card = opt_card(k, "plugin-transfer-items").child(
        row()
            .w_full()
            .px(12.0)
            .py(6.0)
            .center_y()
            .child(text(t!("plugins.transfer_items_label")).font(k.ty.caption()).color(k.c.text_muted)),
    );
    for item in items.iter().take(4) {
        let glyph = if item.is_dir { &icons::FOLDER } else { &icons::FILE };
        let label_col = if let Some(new_name) = &item.rename_to {
            col()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .gap(1.0)
                .child(text(shown(&item.original_name)).font(k.ty.caption()).color(k.c.text_muted).truncate().w_full().min_w(0.0))
                .child(
                    text(format!("→ {}", shown(new_name)))
                        .font(k.ty.text_xsmall_medium)
                        .color(k.c.text_base)
                        .truncate()
                        .w_full()
                        .min_w(0.0),
                )
        } else {
            col().grow(1.0).w(0.0).min_w(0.0).child(
                text(shown(&item.original_name))
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_base)
                    .truncate()
                    .w_full()
                    .min_w(0.0),
            )
        };
        items_card = items_card.child(opt_divider(k)).child(
            row()
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .child(icon(glyph, 14.0).color(k.c.icon_muted))
                .child(label_col),
        );
    }
    if items.len() > 4 {
        let more = items.len() - 4;
        items_card = items_card.child(opt_divider(k)).child(
            row()
                .w_full()
                .h(28.0)
                .px(12.0)
                .center_y()
                .child(
                    text(tn!("plugins.transfer_and_more", more, number = ui_count(more)))
                        .font(k.ty.text_xsmall)
                        .color(k.c.text_muted),
                ),
        );
    }
    items_card
}

/// Card listing multiple destination folders and item counts for a batch plugin transfer.
fn plugin_transfer_batches_card(k: &Kit, groups: &[crate::plugins::TransferGroup]) -> El {
    let mut card = opt_card(k, "plugin-transfer-batches").child(
        row()
            .w_full()
            .px(12.0)
            .py(8.0)
            .center_y()
            .child(
                text(tr!(
                    "plugins.transfer_destinations_label",
                    number = ui_count(groups.len())
                ))
                .font(k.ty.caption())
                .color(k.c.text_muted),
            ),
    );
    for g in groups.iter().take(5) {
        let title_col = if !g.subfolders.is_empty() {
            col()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(g.subfolders.join(" › "))
                        .font(k.ty.text_xsmall_medium)
                        .color(k.c.text_base)
                        .truncate()
                        .w_full()
                        .min_w(0.0),
                )
                .child(
                    text(g.destination_label.clone())
                        .font(k.ty.caption())
                        .color(k.c.text_muted)
                        .truncate()
                        .w_full()
                        .min_w(0.0),
                )
        } else {
            col().grow(1.0).w(0.0).min_w(0.0).child(
                text(g.destination_label.clone())
                    .font(k.ty.text_xsmall_medium)
                    .color(k.c.text_base)
                    .truncate()
                    .w_full()
                    .min_w(0.0),
            )
        };
        card = card.child(opt_divider(k)).child(
            row()
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .child(icon(&icons::FOLDER, 13.0).color(k.c.text_accent))
                .child(title_col)
                .child(
                    text(tn!(
                        "plugins.transfer_group_count",
                        g.items.len(),
                        number = ui_count(g.items.len())
                    ))
                    .font(k.ty.caption())
                    .color(k.c.text_muted),
                ),
        );
    }
    if groups.len() > 5 {
        let more = groups.len() - 5;
        card = card.child(opt_divider(k)).child(
            row().w_full().h(28.0).px(12.0).center_y().child(
                text(tn!(
                    "plugins.transfer_and_more_destinations",
                    more,
                    number = ui_count(more)
                ))
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted),
            ),
        );
    }
    card
}

/// Confirmation dialog for `@openexplorer.transfer(req)`, showing either one destination folder
/// with up to four items or multiple destination folders with item counts for a batch request.
fn plugin_transfer_dialog(k: &Kit, prompt: &crate::plugins::TransferPrompt, layer: &mut Vec<El>) {
    let count = prompt.total_items();
    let title = if prompt.remove_local {
        tn!("plugins.transfer_confirm_title_move", count, number = ui_count(count))
    } else {
        tn!("plugins.transfer_confirm_title_copy", count, number = ui_count(count))
    };
    let note = if prompt.remove_local {
        tn!("plugins.transfer_confirm_note_move", count, plugin = prompt.plugin_name, number = ui_count(count))
    } else {
        tn!("plugins.transfer_confirm_note_copy", count, plugin = prompt.plugin_name, number = ui_count(count))
    };

    let (extra, width) = if prompt.groups.len() > 1 {
        (vec![plugin_transfer_batches_card(k, &prompt.groups)], 480.0)
    } else if let Some(group) = prompt.groups.first() {
        let mut dest_card = opt_card(k, "plugin-transfer-dest").child(
            col()
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(2.0)
                .child(text(t!("plugins.transfer_dest_label")).font(k.ty.caption()).color(k.c.text_muted))
                .child(
                    text(group.destination_label.clone())
                        .font(k.ty.text_xsmall_medium)
                        .color(k.c.text_base)
                        .wrap()
                        .w_full()
                        .min_w(0.0),
                ),
        );
        if !group.subfolders.is_empty() {
            let chain = group.subfolders.join(" › ");
            dest_card = dest_card.child(opt_divider(k)).child(
                col()
                    .w_full()
                    .px(12.0)
                    .py(9.0)
                    .gap(2.0)
                    .child(text(t!("plugins.transfer_subfolders_label")).font(k.ty.caption()).color(k.c.text_muted))
                    .child(
                        row()
                            .w_full()
                            .gap(6.0)
                            .center_y()
                            .child(icon(&icons::FOLDER, 13.0).color(k.c.text_accent))
                            .child(
                                text(chain)
                                    .font(k.ty.text_xsmall_medium)
                                    .color(k.c.text_base)
                                    .wrap()
                                    .grow(1.0)
                                    .w(0.0)
                                    .min_w(0.0),
                            ),
                    ),
            );
        }
        let items_card = plugin_transfer_items_card(k, &group.items);
        (vec![dest_card, items_card], 440.0)
    } else {
        (Vec::new(), 440.0)
    };

    let cancel = Button::new(t!("common.cancel"))
        .variant(ButtonVariant::Neutral)
        .on_press(actions::cancel_plugin_transfer)
        .build(k)
        .cursor(Cursor::Pointer)
        .key("plugin-transfer-cancel");
    let confirm_label = if prompt.remove_local { t!("common.move") } else { t!("transfers.upload") };
    let confirm = Button::new(confirm_label)
        .variant(ButtonVariant::Submit)
        .on_press(actions::confirm_plugin_transfer)
        .build(k)
        .default_button()
        .cursor(Cursor::Pointer)
        .key("plugin-transfer-confirm");
    small_dialog(
        k,
        "plugin-transfer",
        &title,
        &note,
        &icons::UPLOAD,
        k.c.text_accent,
        extra,
        el(),
        vec![cancel, confirm],
        width,
        actions::cancel_plugin_transfer,
        layer,
    );
}

/// A small dialog in the app's look backed by [`rune_kit::Dialog`]: a round badge (`glyph` on a
/// tint of `ink`) by the title and its note, `extra` under them, and a tinted footer band with
/// `lead` at the bottom left and `buttons` at the bottom right.
#[allow(clippy::too_many_arguments)]
pub(crate) fn small_dialog(k: &Kit, key: &str, title: &str, note: &str, glyph: &'static Icon, ink: Color, extra: Vec<El>, lead: El, buttons: Vec<El>, width: f32, on_close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    small_dialog_inner(k, key, title, note, glyph, ink, extra, lead, buttons, width, false, on_close, layer);
}

/// Alert variant of [`small_dialog`] backed by [`rune_kit::Dialog::alert`] (`role="alertdialog"`,
/// outside clicks ignored so urgent confirmations require an explicit button or Escape).
#[allow(clippy::too_many_arguments)]
pub(crate) fn small_alert_dialog(k: &Kit, key: &str, title: &str, note: &str, glyph: &'static Icon, ink: Color, extra: Vec<El>, lead: El, buttons: Vec<El>, width: f32, on_close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    small_dialog_inner(k, key, title, note, glyph, ink, extra, lead, buttons, width, true, on_close, layer);
}

#[allow(clippy::too_many_arguments)]
fn small_dialog_inner(k: &Kit, key: &str, title: &str, note: &str, glyph: &'static Icon, ink: Color, extra: Vec<El>, lead: El, buttons: Vec<El>, width: f32, alert: bool, on_close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    let badge = row()
        .size(28.0, 28.0)
        .center()
        .radius(14.0)
        .fill(k.alpha(ink, if k.dark { 0.18 } else { 0.10 }))
        .child(icon(glyph, 14.0).color(ink));
    let mut words = col().grow(1.0).w(0.0).min_w(0.0).gap(3.0).child(text(title.to_string()).font(k.ty.text_small_medium).color(k.c.text_base).wrap().w_full().min_w(0.0));
    if !note.is_empty() {
        words = words.child(text(note.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0));
    }
    let body = col()
        .key("content")
        .w_full()
        .px(18.0)
        .pt(18.0)
        .pb(16.0)
        .gap(12.0)
        .child(row().w_full().gap(12.0).child(badge).child(words))
        .children(extra);
    let foot = row()
        .key("actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(lead))
        .children(buttons);
    let d = if alert { rune_kit::Dialog::alert(key, title) } else { rune_kit::Dialog::new(key, title) };
    d.open(true)
        .header(false)
        .fit()
        .width(width)
        .on_close(on_close)
        .child(body)
        .footer(foot)
        .footer_fill(opt_nav_fill(k))
        .build(k, layer);
}

/// Excluir, Excluir permanentemente, Esvaziar lixeira: a red trash by the title and what will
/// happen, the items in a card, Cancelar and the red button. `enter_acts`: Enter presses the red
/// button (the Recycle Bin's, which can be undone); else Enter cancels.
#[allow(clippy::too_many_arguments)]
fn confirm_delete(k: &Kit, key: &str, title: &str, note: &str, items: Option<El>, act: &'static str, on_act: fn(&mut State), enter_acts: bool, layer: &mut Vec<El>) {
    let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer).key("cancel");
    let go = danger_button(k, "confirm", act, on_act);
    let (cancel, go) = if enter_acts { (cancel, go.default_button()) } else { (cancel.default_button(), go) };
    small_alert_dialog(k, key, title, note, &icons::M_DELETE, k.c.danger.fg, items.into_iter().collect(), el(), vec![cancel, go], 380.0, close, layer);
}

/// `window`: the window's width and height once known. `backdrop`: Windows shows Mica behind
/// the main window now. `backdrop_supported`: Rune reports the chosen Windows backdrop supported.
pub(crate) fn dialog(s: &State, k: &Kit, window: Option<[f32; 2]>, backdrop: bool, backdrop_supported: bool, layer: &mut Vec<El>) {
    let window_h = window.map(|w| w[1]);
    let Some(d) = &s.dialog else { return };
    match d {
        Dialog::Delete { loc, items, .. } => {
            render_delete_dialog(s, k, std::slice::from_ref(&(loc.clone(), items.clone())), layer);
        }
        Dialog::DeleteMulti { groups, .. } => {
            render_delete_dialog(s, k, groups, layer);
        }
        Dialog::Purge { loc, items, .. } => {
            render_purge_dialog(s, k, std::slice::from_ref(&(loc.clone(), items.clone())), layer);
        }
        Dialog::PurgeMulti { groups } => {
            render_purge_dialog(s, k, groups, layer);
        }
        Dialog::EmptyTrash { email } if email.starts_with("mega:") => {
            let note = tr!("ui.mega_empty_bin_note", account = email.trim_start_matches("mega:"));
            confirm_delete(k, "empty-trash", t!("ui.empty_the_mega_rubbish_bin"), &note, None, t!("common.empty_trash"), actions::empty_trash, false, layer);
        }
        Dialog::EmptyTrash { email } if email.starts_with("onedrive:") => {
            let who = s.servers.list.iter().find(|sv| sv.id == *email).map_or(email.as_str(), |sv| sv.name.as_str());
            let note = tr!("ui.everything_the_onedrive_recycle_bin", who);
            confirm_delete(k, "empty-trash", t!("ui.empty_the_onedrive_recycle_bin"), &note, None, t!("common.empty_trash"), actions::empty_trash, false, layer);
        }
        Dialog::EmptyTrash { email } if email.starts_with("box:") => {
            let note = tr!("ui.box_empty_trash_note", account = email.trim_start_matches("box:"));
            confirm_delete(k, "empty-trash", t!("ui.empty_the_box_trash"), &note, None, t!("common.empty_trash"), actions::empty_trash, false, layer);
        }
        Dialog::EmptyTrash { email } => {
            let note = tr!("ui.everything_in_the_my_drive", email);
            confirm_delete(k, "empty-trash", t!("ui.empty_trash"), &note, None, t!("common.empty_trash"), actions::empty_trash, false, layer);
        }
        Dialog::RemoveAccount { target, provider, who } => {
            let title = tr!("ui.remove_provider_account", provider);
            let mut note = if who.is_empty() {
                tr!("ui.this_account_provider_will_be", provider)
            } else {
                tr!("ui.the_account_who_provider_will", who, provider)
            };
            // The encrypted folders kept on it go with it.
            if let actions::AccountTarget::Server(id) = target
                && let Some(more) = crate::encrypted::forgotten_with(s, id)
            {
                note = format!("{note} {more}");
            }
            let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer).key("cancel");
            let go = danger_button(k, "confirm", t!("ui.remove_account"), actions::confirm_remove_account).default_button();
            small_alert_dialog(k, "remove-account", &title, &note, &icons::TAB_ACCOUNTS, k.c.icon_muted, Vec::new(), el(), vec![cancel, go], 400.0, close, layer);
        }
        Dialog::NewFolder { error, loc, pane, .. } | Dialog::NewFile { error, loc, pane, .. } | Dialog::Rename { error, loc, pane, .. } => {
            let target_pane = *pane;
            let is_rename = matches!(d, Dialog::Rename { .. });
            let is_new_file = matches!(d, Dialog::NewFile { .. });
            let display_error = match d {
                Dialog::NewFile { pane, loc, error } => error.clone().or_else(|| {
                    let raw = &s.name_edit.text;
                    if raw.trim().is_empty() {
                        None
                    } else {
                        actions::new_file_problem(s, *pane, loc, raw)
                    }
                }),
                _ => error.clone(),
            };
            // Rune's own field, so it can take the dialog's first focus (`autofocus`); Enter
            // confirms.
            let field = name_limit(rune::text_input(&s.name_edit, k.ty.ui_compact), loc)
                .single_line()
                .key("name-input")
                .label(t!("common.name"))
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .color(k.c.text_base)
                .caret(k.c.text_base, k.selection())
                .on_edit(|s: &mut State| {
                    if let Some(Dialog::NewFile { error, .. }) = &mut s.dialog {
                        *error = None;
                    }
                    &mut s.name_edit
                })
                .on_submit(move |s: &mut State, tx: &mut Tx| {
                    actions::submit_name(s);
                    if s.dialog.is_none() {
                        tx.focus(crate::pane_key(target_pane), false);
                    }
                })
                .autofocus();
            let input = row()
                .key("name")
                .w_full()
                .h(30.0)
                .px(10.0)
                .center_y()
                .radius(7.0)
                .fill(if k.dark { k.alpha(k.c.text_base, 0.06) } else { k.c.bg_base })
                .border(1.0, if display_error.is_some() { k.c.danger.fg } else { k.alpha(k.c.text_base, if k.dark { 0.12 } else { 0.14 }) })
                .child(field);
            let mut extra = vec![input];
            if let Some(e) = &display_error {
                extra.push(text(e.clone()).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
            }
            let act_label = if is_rename { t!("common.rename") } else { t!("ui.create") };
            let modal_title = if is_rename { t!("common.rename") } else if is_new_file { t!("common.new_file") } else { t!("common.new_folder") };
            let note = if is_new_file { t!("actions.new_file_hint") } else { "" };
            let glyph = if is_rename { &icons::M_RENAME } else if is_new_file { &icons::M_FILE_PLUS } else { &icons::M_NEW_FOLDER };
            let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer);
            let act = Button::new(act_label)
                .variant(ButtonVariant::Submit)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    actions::submit_name(s);
                    if s.dialog.is_none() {
                        tx.focus(crate::pane_key(target_pane), false);
                    }
                })
                .build(k)
                .default_button()
                .cursor(Cursor::Pointer);
            small_dialog(k, "name", modal_title, note, glyph, k.c.text_accent, extra, el(), vec![cancel, act], 400.0, close, layer);
        }
        Dialog::NewEncrypted(c) => crate::encrypted::create_dialog(k, c, layer),
        Dialog::Unlock(u) => crate::encrypted::unlock_dialog(k, u, layer),
        Dialog::Properties(p) => props_dialog(s, k, p, layer),
        Dialog::Options(opt) => options_dialog(s, k, opt, window, backdrop, backdrop_supported, layer),
        Dialog::Conflict(prompt) => conflict_dialog(k, prompt, layer),
        Dialog::Edited(e) => edited_dialog(k, e, layer),
        Dialog::PluginMove(prompt) => plugin_move_dialog(k, prompt, layer),
        Dialog::PluginTransfer(prompt) => plugin_transfer_dialog(k, prompt, layer),
        Dialog::Share(sh) => crate::sharing::share_dialog(s, k, sh, layer),
        Dialog::MakePublic(m) => crate::sharing::public_dialog(k, m, layer),
        Dialog::MegaLink(m) => crate::mega::link_dialog(k, m, layer),
        Dialog::DropboxLink(m) => crate::dropbox::link_dialog(k, m, layer),
        Dialog::DropboxDeleted(v) => crate::dropbox::deleted_dialog(k, v, layer),
        Dialog::BoxLink(m) => crate::box_cloud::link_dialog(k, m, layer),
        Dialog::OneDriveLink(m) => crate::onedrive::link_dialog(k, m, layer),
        Dialog::B2Unfinished(d) => crate::b2::unfinished_dialog(k, d, layer),
        Dialog::SeafileUnlock(d) => crate::seafile::unlock_dialog(k, d, layer),
        Dialog::SyncOptions(o) => crate::sync_ui::options_dialog(s, k, o, window_h, layer),
        Dialog::SyncFilter(f) => crate::sync_ui::filter_dialog(s, k, f, window_h, layer),
        Dialog::SyncSave(d) => crate::sync_ui::save_dialog(s, k, d, layer),
        Dialog::Update => update_dialog(s, k, layer),
    }
}

fn update_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    use crate::updater::{DownloadState, Offer};

    let Some(rel) = &s.updater.release else { return };
    const WIDTH: f32 = 420.0;
    let title = tr!("ui.new_version_v_version", version = rel.version);
    let note = tr!("ui.youre_on_v_version", version = crate::updater::VERSION);
    let mut extra: Vec<El> = Vec::new();

    if !rel.notes.is_empty() {
        let notes = rune_kit::Markdown::new(rel.notes.clone())
            .style(release_notes_style(k))
            .selectable(true)
            .autolink_code(true)
            .wrap_anywhere(true)
            // The English notes come from the release's body on GitHub, which the signature
            // doesn't cover: only web links open, never a file or another app's scheme.
            .on_link_tx(|_: &mut State, url: &str, tx: &mut Tx| {
                if crate::preview_text::web_link(url) {
                    let _ = tx.open_url(url);
                }
            })
            .build(k);
        extra.push(opt_surface(k, col().key("update-notes").w_full().max_h(240.0).scroll(ScrollSpec { stick_bottom: false }).px(14.0).py(12.0)).child(notes.w_full().min_w(0.0)));
    }

    let mut primary: Option<El> = None;
    match &s.updater.download {
        DownloadState::Downloading { received, total } => {
            let checking = *total > 0 && received >= total;
            let status_label = if checking {
                t!("ui.checking_download")
            } else {
                t!("ui.downloading_update")
            };
            let frac = if *total > 0 { (*received as f32 / *total as f32).clamp(0.0, 1.0) } else { 0.0 };
            // The dialog less its margins: as wide as the track.
            let track_w = WIDTH - 36.0;
            let track = row()
                .w_full()
                .h(5.0)
                .radius(2.5)
                .fill(k.alpha(k.c.text_base, if k.dark { 0.14 } else { 0.10 }))
                .child(el().w(frac * track_w).h(5.0).radius(2.5).fill(k.c.text_accent));
            let mut line = row().w_full().center_y().child(text(status_label).font(k.ty.text_xsmall_medium).color(k.c.text_base).grow(1.0));
            if *total > 0 {
                let rec_mb = format!("{:.1}", *received as f64 / 1_000_000.0);
                let tot_mb = format!("{:.1}", *total as f64 / 1_000_000.0);
                line = line.child(text(tr!("ui.rec_mb_of_tot_mb_mb", rec_mb, tot_mb)).font(k.ty.text_xsmall).color(k.c.text_muted));
            }
            extra.push(col().w_full().gap(6.0).child(line).child(track));
        }
        DownloadState::Ready(_) => {
            let mut ready = col().w_full().gap(2.0).child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(icon(k.glyph.check_small, 14.0).color(k.c.success.fg))
                    .child(text(t!("ui.ready_to_install")).font(k.ty.text_xsmall_medium).color(k.c.text_base)),
            );
            if s.updater.offer(s.settings.auto_update) == Some(Offer::Automatic) {
                ready = ready.child(
                    text(t!("ui.if_you_dont_restart_now"))
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted)
                    .wrap()
                    .w_full()
                    .min_w(0.0),
                );
            }
            extra.push(ready);
            primary = Some(Button::new(t!("ui.restart_to_update")).variant(ButtonVariant::Submit).on_press(actions::install_update).build(k).cursor(Cursor::Pointer).key("update-restart").default_button());
        }
        DownloadState::Installing => {
            extra.push(text(t!("ui.preparing_to_restart")).font(k.ty.text_xsmall).color(k.c.text_muted));
        }
        DownloadState::Idle | DownloadState::Failed(_) => {
            if let DownloadState::Failed(err) = &s.updater.download {
                extra.push(text(err.clone()).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
            }
            match &s.updater.support {
                Ok(_) => {
                    let label = if matches!(s.updater.download, DownloadState::Failed(_)) {
                        t!("ui.retry_download")
                    } else {
                        t!("ui.download_update")
                    };
                    primary = Some(Button::new(label).variant(ButtonVariant::Submit).on_press(actions::download_update).build(k).cursor(Cursor::Pointer).key("update-download").default_button());
                }
                Err(reason) => {
                    extra.push(text(reason.clone()).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0));
                    let gh_url = rel.url.clone();
                    primary = Some(
                        Button::new(t!("ui.download_from_github"))
                            .variant(ButtonVariant::Submit)
                            .on_press(move |_: &mut State, tx: &mut Tx| {
                                let _ = tx.open_url(&gh_url);
                            })
                            .build(k)
                            .cursor(Cursor::Pointer)
                            .key("update-open-github"),
                    );
                }
            }
        }
    }

    // Notas da versão, a link in the accent at the bottom left.
    let notes_url = rel.url.clone();
    let notes_link = row()
        .key("update-release-notes")
        .role("link")
        .label(t!("ui.release_notes"))
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .gap(5.0)
        .center_y()
        .radius(4.0)
        .cursor(Cursor::Pointer)
        .on_press(move |_: &mut State, tx: &mut Tx| {
            let _ = tx.open_url(&notes_url);
        })
        .child(text(t!("ui.release_notes")).font(k.ty.text_xsmall_medium).color(k.c.text_accent))
        .child(icon(&icons::EXTERNAL_LINK, 12.0).color(k.c.text_accent));
    let mut buttons = vec![Button::new(t!("common.close")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer).key("update-close")];
    buttons.extend(primary);
    small_dialog(k, "update", &title, &note, &icons::DOWNLOAD, k.c.text_accent, extra, notes_link, buttons, WIDTH, close, layer);
}

/// How the release notes (Markdown) look in the update window: the dialog's 13-point text,
/// headings only bolder, and the gaps and list indent of a small box, not of a page.
fn release_notes_style(k: &Kit) -> rune_kit::MarkdownStyle {
    let body = k.ty.text_small.lh(19.0);
    let heading = rune::TextStyle { weight: 600.0, ..body };
    let mut style = rune_kit::MarkdownStyle::from_kit(k).body_font(body).paragraph_margin(0.0, 8.0).list(16.0, 3.0);
    for level in 1..=3 {
        style = style.heading_font(level, heading).heading_margin(level, 14.0, 6.0);
    }
    style
}

/// A certificate's fingerprint, which has no spaces to wrap at, as two halves on two lines.
pub(super) fn fingerprint_lines(fp: &str) -> String {
    let groups: Vec<&str> = fp.split(':').collect();
    let half = groups.len().div_ceil(2);
    format!("{}\n{}", groups[..half].join(":"), groups[half..].join(":"))
}


/// An option of a dialog that asks what to do: its icon in a tile, what it does over the file it
/// keeps, an arrow.
fn choice_row(k: &Kit, key: &'static str, glyph: &'static Icon, title: &str, detail: El, pick: impl Fn(&mut State) + 'static) -> El {
    k.interactive(
        row()
            .key(key)
            .role("button")
            .label(title.to_string())
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(12.0)
            .center_y()
            .hover(k.alpha(k.c.text_base, if k.dark { 0.05 } else { 0.035 }))
            .cursor(Cursor::Pointer),
    )
    .on_press(pick)
    .child(row().size(30.0, 30.0).center().radius(8.0).fill(opt_page_color(k)).child(icon(glyph, 15.0).color(k.c.icon_muted)))
    .child(col().grow(1.0).w(0.0).min_w(0.0).gap(2.0).child(text(title.to_string()).font(k.ty.text_small_medium).color(k.c.text_base).wrap().w_full().min_w(0.0)).child(detail))
    .child(icon(&icons::CHEVRON, 14.0).color(k.c.icon_faint))
}

fn choice_detail(k: &Kit, words: String) -> El {
    text(words).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0)
}

/// Abrir on a file whose copy on this computer was edited.
fn edited_dialog(k: &Kit, e: &crate::opened::Edited, layer: &mut Vec<El>) {
    use crate::opened::{self, Choice};
    let title = t!("opened.open_file");
    let name = shown(&e.item.name);
    let file = row()
        .key("lead")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(icon(kind_icon(conflict::kind_of(&e.item.name, false, e.item.mime.as_deref())), 16.0))
        .child(text(name.clone()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().grow(1.0).w(0.0).min_w(0.0).help_when_truncated(name));
    let facts = |size: Option<u64>, modified: Option<std::time::SystemTime>| {
        let facts: Vec<String> = size.map(format_size_exact).into_iter().chain(modified.map(format_time_secs)).collect();
        choice_detail(k, facts.join(" · ")).w_full()
    };
    let place = tr!("opened.replaces_the_file_in_place", place = opened::folder_text(&e.loc, &e.item));
    let replaces = col()
        .w_full()
        .gap(1.0)
        .child(choice_detail(k, place.clone()).w_full().help_when_truncated(place))
        .child(facts(e.item.size, e.item.modified));
    let options = opt_card(k, "options")
        .child(choice_row(k, "edited-open", &icons::EXTERNAL_LINK, t!("opened.open_the_edited_copy"), facts(e.here.size, e.here.modified), |s| opened::answer(s, Choice::Open)))
        .child(opt_divider(k))
        .child(choice_row(k, "edited-upload", &icons::UPLOAD, t!("opened.upload_the_edited_copy"), replaces, |s| opened::answer(s, Choice::Upload)))
        .child(opt_divider(k))
        .child(choice_row(k, "edited-download", &icons::DOWNLOAD, t!("opened.download_again"), choice_detail(k, t!("opened.the_edit_will_be_lost").into()).w_full(), |s| opened::answer(s, Choice::Download)));
    let content = col()
        .w_full()
        .px(20.0)
        .pt(6.0)
        .pb(18.0)
        .gap(10.0)
        .child(file)
        .child(text(t!("opened.this_copy_was_edited")).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0))
        .children(e.original_changed.then(|| warn_strip(k, "original-changed", t!("opened.the_original_changed_too"))))
        .child(options);
    let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer).key("cancel");
    let foot = dialog_foot(el(), vec![cancel], k);
    page_dialog(k, "edited", title, 540.0, dialog_head(k, title, close), content, foot, close, layer);
}

/// Unified Air Explorer-style destination conflict prompt, styled in OpenExplorer's Rune Kit
/// card aesthetic. Clicking any option card resolves the item (or batch); Cancel aborts the batch.
fn conflict_dialog(k: &Kit, prompt: &conflict::Prompt, layer: &mut Vec<El>) {
    let modal_title = match prompt.op {
        transfers::Op::Copy => t!("ui.copy_file"),
        transfers::Op::Move => t!("ui.move_file"),
        transfers::Op::Download => t!("ui.download_file"),
        transfers::Op::Upload => t!("ui.upload_file"),
    };
    let (replace_title, skip_title) = match prompt.op {
        transfers::Op::Copy => (t!("ui.copy_and_replace"), t!("ui.dont_copy")),
        transfers::Op::Move => (t!("ui.move_and_replace"), t!("ui.dont_move")),
        transfers::Op::Download => (t!("ui.download_and_replace"), t!("ui.dont_download")),
        transfers::Op::Upload => (t!("ui.upload_and_replace"), t!("ui.dont_upload")),
    };

    let (keep_title, newer_title) = match prompt.op {
        transfers::Op::Copy => (t!("ui.copy_and_keep_both"), t!("ui.copy_only_newer_ones")),
        transfers::Op::Move => (t!("ui.move_and_keep_both"), t!("ui.move_only_newer_ones")),
        transfers::Op::Download => (t!("ui.download_and_keep_both"), t!("ui.download_only_newer_ones")),
        transfers::Op::Upload => (t!("ui.upload_and_keep_both"), t!("ui.upload_only_newer_ones")),
    };
    let lead = if prompt.src.is_dir || prompt.dst.is_dir {
        t!("ui.this_folder_already_has_an_item")
    } else {
        t!("ui.this_folder_already_has_a_file")
    };
    let name = shown(&prompt.src.name);
    let file = row()
        .key("lead")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(icon(kind_icon(prompt.src.kind), 16.0))
        .child(text(name.clone()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().grow(1.0).w(0.0).min_w(0.0).help_when_truncated(name));

    let cancel = |s: &mut State| actions::answer_conflict(s, None);
    let option = |key, glyph, title: &str, choice: Choice, detail: El| choice_row(k, key, glyph, title, detail, move |s: &mut State| actions::answer_conflict(s, Some(choice)));
    let small = |words: String| choice_detail(k, words);
    // Where the file is, its size and date, and whether it is the newer one.
    let about = |info: &conflict::FileInfo, newer: bool| {
        let mut facts: Vec<String> = Vec::new();
        if let Some(size) = info.size {
            facts.push(format_size_exact(size));
        }
        if let Some(modified) = info.modified {
            facts.push(format_time_secs(modified));
        }
        let mut line = row().w_full().gap(8.0).center_y().child(small(facts.join(" · ")).shrink());
        if newer {
            line = line.child(rune_kit::Badge::new(t!("ui.newer")).variant(rune_kit::BadgeVariant::Accent).build(k));
        }
        let mut block = col().w_full().gap(1.0);
        if !info.place.is_empty() {
            block = block.child(small(info.place.clone()).w_full().help_when_truncated(info.place.clone()));
        }
        block.child(line)
    };
    let src_newer = conflict::is_newer(prompt.src.modified, prompt.dst.modified);
    let dst_newer = conflict::is_newer(prompt.dst.modified, prompt.src.modified);
    let options = opt_card(k, "options")
        .child(option("conflict-replace", &icons::REFRESH, replace_title, Choice::Replace, about(&prompt.src, src_newer)))
        .child(opt_divider(k))
        .child(option("conflict-skip", &icons::FILE_CHECK, skip_title, Choice::Skip, about(&prompt.dst, dst_newer)))
        .child(opt_divider(k))
        .child(option("conflict-keep-both", &icons::M_COPY, keep_title, Choice::KeepBoth, small(tr!("ui.the_new_one_becomes_shown", shown = shown(&prompt.renamed))).w_full().help_when_truncated(shown(&prompt.renamed))))
        .child(opt_divider(k))
        .child(option(
            "conflict-replace-newer",
            &icons::CLOCK,
            newer_title,
            Choice::ReplaceNewer,
            small(t!("ui.replaces_only_when_the_origins_is").into()).w_full(),
        ));

    let lead_el = if prompt.may_have_more {
        row()
            .key("conflict-all")
            .gap(8.0)
            .center_y()
            .cursor(Cursor::Pointer)
            .on_press(actions::toggle_conflict_all)
            .child(opt_switch(k, "sw-conflict-all".into(), t!("ui.do_the_same_for_the_other"), prompt.apply_all, actions::toggle_conflict_all))
            .child(text(t!("ui.do_the_same_for_the_other")).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0))
    } else {
        el()
    };
    let content = col()
        .w_full()
        .px(20.0)
        .pt(6.0)
        .pb(18.0)
        .gap(10.0)
        .child(file)
        .child(text(lead).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0))
        .child(options);
    let mut buttons = Vec::new();
    if prompt.can_compare() {
        buttons.push(
            Button::new(t!("compare.compare"))
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut State| crate::compare::open_from_conflict(s))
                .build(k)
                .cursor(Cursor::Pointer)
                .key("conflict-compare"),
        );
    }
    buttons.push(
        Button::new(t!("common.cancel"))
            .variant(ButtonVariant::Neutral)
            .on_press(cancel)
            .build(k)
            .cursor(Cursor::Pointer)
            .key("conflict-cancel"),
    );
    let foot = dialog_foot(lead_el, buttons, k);
    alert_page_dialog(k, "conflict", modal_title, 540.0, dialog_head(k, modal_title, cancel), content, foot, cancel, layer);
}

fn render_delete_dialog(s: &State, k: &Kit, groups: &[(Location, Vec<crate::model::Entry>)], layer: &mut Vec<El>) {
    let flat: Vec<(&Location, &crate::model::Entry)> = groups
        .iter()
        .flat_map(|(loc, items)| items.iter().map(move |e| (loc, e)))
        .collect();
    let title = match flat.as_slice() {
        [(_, one)] => tr!("ui.delete_shown", shown = shown(&one.name)),
        many => tn!("ui.delete_items", many.len(), number = ui_count(many.len())),
    };
    let where_to: Cow<str> = if let Some(note) = groups.iter().find_map(|(loc, _)| crate::accounts::delete_note(s, loc)) {
        note
    } else if groups.first().is_some_and(|(loc, _)| loc.is_local()) {
        t!("ui.the_items_go_to_the").into()
    } else {
        t!("ui.the_items_go_to_the_google_drive").into()
    };
    // The explanation goes in the body, where it wraps; the dialog's own description
    // line doesn't, and would run under the close button.
    confirm_delete(k, "delete", &title, &where_to, Some(item_list_pairs(s, k, &flat)), t!("common.delete"), actions::delete, true, layer);
}

fn render_purge_dialog(s: &State, k: &Kit, groups: &[(Location, Vec<crate::model::Entry>)], layer: &mut Vec<El>) {
    let flat: Vec<(&Location, &crate::model::Entry)> = groups
        .iter()
        .flat_map(|(loc, items)| items.iter().map(move |e| (loc, e)))
        .collect();
    let title = match flat.as_slice() {
        [(_, one)] => tr!("ui.permanently_delete_shown", shown = shown(&one.name)),
        many => tn!("ui.delete_items_for_good", many.len(), number = ui_count(many.len())),
    };
    let any_remote = flat.iter().filter_map(|(loc, e)| loc.local_path(e)).any(|path| crate::network::is_remote(&path));
    let any_local = groups.iter().any(|(loc, _)| loc.is_local());
    let note: Cow<str> = if let Some(note) = groups.iter().find_map(|(loc, _)| crate::accounts::purge_note(loc)) {
        note.into()
    } else if any_local && !any_remote && s.settings.skip_recycle_bin {
        t!("ui.permanent_deletion_is_on_in").into()
    } else if any_local {
        t!("ui.theres_no_recycle_bin_here").into()
    } else if let Some(name) = groups.iter().find_map(|(loc, _)| match loc {
        Location::Server { server, .. } => Some(server.name.as_str()),
        _ => None,
    }) {
        tr!("ui.servers_have_no_trash_the", name = name).into()
    } else {
        t!("ui.the_items_will_be_deleted").into()
    };
    confirm_delete(k, "purge", &title, &note, Some(item_list_pairs(s, k, &flat)), t!("ui.delete_permanently"), actions::purge, false, layer);
}

/// The first few items a dialog acts on, in a card, one to a row with its size, and "e mais
/// N itens" for the rest.
fn item_list_pairs(s: &State, k: &Kit, items: &[(&Location, &crate::model::Entry)]) -> El {
    let mut list = opt_card(k, "items");
    for (i, (loc, e)) in items.iter().take(4).enumerate() {
        if i > 0 {
            list = list.child(opt_divider(k));
        }
        let mut line = row()
            .w_full()
            .h(30.0)
            .px(12.0)
            .gap(8.0)
            .center_y()
            .child(entry_icon(s, loc, e, 14.0))
            .child(text(shown(&e.name)).font(k.ty.text_xsmall).color(k.c.text_base).truncate().grow(1.0).w(0.0).min_w(0.0));
        if let (false, Some(size)) = (e.is_dir, e.size) {
            line = line.child(text(format_size(size)).font(k.ty.text_xsmall).color(k.c.text_muted));
        }
        list = list.child(line);
    }
    if items.len() > 4 {
        list = list.child(opt_divider(k)).child(
            row().w_full().h(28.0).px(12.0).center_y().child(text(tr!("ui.and_number_more_items", number = ui_count(items.len() - 4))).font(k.ty.text_xsmall).color(k.c.text_muted)),
        );
    }
    list
}

/// A name field for an item of `loc`, kept to the longest name the place takes: on Windows' own
/// disks 255 UTF-16 units, as Windows counts them (an emoji takes two), so typing stops there and
/// a paste is cut to fit. Clouds and servers keep their own limits, which their answers report;
/// Linux and macOS count bytes, not characters, so they keep the check the system does.
pub(crate) fn name_limit(field: El, loc: &Location) -> El {
    if cfg!(windows) && loc.is_local() { field.input_budget(rune::InputBudget::utf16(WINDOWS_NAME_MAX)) } else { field }
}

/// The UTF-16 units a file or folder name holds on Windows' own disks.
const WINDOWS_NAME_MAX: usize = 255;

/// The colours and font of the in-place rename field, copied out of the kit so the row builder
/// can hold them.
#[derive(Clone, Copy)]
pub(super) struct RenameLook {
    pub(super) font: rune::TextStyle,
    pub(super) ink: Color,
    pub(super) fill: Color,
    pub(super) edge: Color,
    pub(super) selection: Color,
}

/// The name field of an item renamed in place. It's a light modal: focus stays in it, a click
/// anywhere else renames (as leaving the field does in Explorer), Enter renames, Esc cancels.
pub(super) fn rename_field(s: &State, look: RenameLook) -> El {
    let field = rune::text_input(&s.name_edit, look.font);
    let field = match &s.renaming {
        Some((p, _)) => name_limit(field, &s.panes[*p].loc),
        None => field,
    };
    let field = field
        .single_line()
        .key("rename-input")
        .label(t!("ui.new_name"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .color(look.ink)
        .caret(look.ink, look.selection)
        .on_edit(|s: &mut State| &mut s.name_edit)
        .on_submit(|s: &mut State, tx: &mut Tx| {
            let pane = s.renaming.as_ref().map(|(p, _)| *p);
            actions::commit_rename(s);
            if s.renaming.is_none()
                && let Some(p) = pane
            {
                tx.focus(crate::pane_key(p), false);
            }
        })
        // A field's own key hook runs before Esc dismisses the modal around it.
        .on_input_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == rune::Key::Escape {
                let pane = s.renaming.as_ref().map(|(p, _)| *p);
                actions::cancel_rename(s);
                if let Some(p) = pane {
                    tx.focus(crate::pane_key(p), false);
                }
                true
            } else {
                false
            }
        })
        .autofocus();
    row()
        .key("rename")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(20.0)
        .px(3.0)
        .center_y()
        .fill(look.fill)
        .border(1.0, look.edge)
        .child(field)
        // A click outside dismisses the modal: that renames. (Esc never gets here: the field
        // cancels first.)
        .modal(true, actions::commit_rename)
}


// ---------------------------------------------------------------------------------------------
// Properties

/// A label and its value, the value selectable so it can be copied.
fn prop_row(k: &Kit, label: &str, value: El) -> El {
    row()
        .w_full()
        .min_h(34.0)
        .px(14.0)
        .py(8.0)
        .gap(12.0)
        .items_start()
        .child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_muted).w(120.0))
        .child(row().w(0.0).grow(1.0).min_w(0.0).child(value))
}

fn prop_text(k: &Kit, label: &str, value: impl Into<String>) -> El {
    prop_row(k, label, text(value.into()).font(k.ty.text_small).color(k.c.text_base).selectable(true).wrap_anywhere().w_full().min_w(0.0))
}

/// Propriedades' rows in cards: `push` adds a row to the card being filled, `split` closes it
/// and starts the next, `loose` puts something between the cards.
#[derive(Default)]
struct PropCards {
    done: Vec<El>,
    rows: Vec<El>,
}

impl PropCards {
    fn push(&mut self, row: El) {
        self.rows.push(row);
    }

    fn split(&mut self, k: &Kit) {
        if self.rows.is_empty() {
            return;
        }
        let mut card = opt_surface(k, col().w_full());
        for (i, r) in std::mem::take(&mut self.rows).into_iter().enumerate() {
            if i > 0 {
                card = card.child(opt_divider(k));
            }
            card = card.child(r);
        }
        self.done.push(card);
    }

    fn loose(&mut self, el: El) {
        self.done.push(el);
    }

    fn finish(mut self, k: &Kit) -> Vec<El> {
        self.split(k);
        self.done
    }
}

/// The Propriedades tabs, Geral first.
fn prop_tab(k: &Kit, label: &str, tab: actions::PropTab, on: bool) -> El {
    let on_fill = if k.dark { k.alpha(k.c.text_base, 0.12) } else { k.c.bg_base };
    let mut b = row()
        .key(format!("tab-{tab:?}"))
        .role("tab")
        .label(label.to_string())
        .checked(on)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .h(26.0)
        .px(12.0)
        .center_y()
        .radius(7.0)
        .instant_changes()
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .cursor(Cursor::Pointer)
        .fill(if on { on_fill } else { Color::TRANSPARENT })
        .hover_fill(if on { on_fill } else { k.alpha(k.c.text_base, 0.05) })
        .on_press(move |s: &mut State| actions::props_tab(s, tab));
    if on {
        b = b.border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 }));
    }
    b.child(text(label.to_string()).font(if on { k.ty.text_small_medium } else { k.ty.text_small }).color(if on { k.c.text_base } else { k.c.text_muted }))
}

/// Where an item is, in words: the folder's full path on disk, or its place in Drive.
fn place_of(p: &actions::Props) -> String {
    match (&p.loc, p.single()) {
        (loc @ (Location::Local(_) | Location::Found(_)), Some(e)) => loc.local_path(e).map(|p| p.display().to_string()).unwrap_or_default(),
        (Location::Local(dir), None) => dir.display().to_string(),
        (Location::Found(f), None) => tr!("ui.results_for_text_in_place", text = f.text, place = f.place),
        (loc @ Location::Server { server, path, .. }, single) => match single {
            Some(e) => format!("{}{}", server.address(), crate::servers::path_of(loc, e).unwrap_or_default()),
            None => format!("{}{}", server.address(), server.path(path)),
        },
        (Location::DriveSearch(_), Some(e)) => match &e.drive_origin {
            Some(o) => format!("{}/{}/{}", o.email, o.label, shown(&e.name)),
            None => shown(&e.name),
        },
        (Location::DriveSearch(q), None) => tr!("ui.results_for_text_in_all", text = q.text),
        (loc, single) => {
            let mut parts: Vec<String> = crumbs(loc).into_iter().skip(1).map(|c| c.label).collect();
            if let Some(e) = single {
                parts.push(shown(&e.name));
            }
            parts.join("/")
        }
    }
}

/// Renders the media metadata card inside Properties › Details for a single local media file.
fn push_media_props(k: &Kit, cards: &mut PropCards, p: &actions::Props) {
    if p.media_loading {
        cards.split(k);
        cards.push(prop_row(k, t!("ui.media"), text(t!("common.loading").to_string()).font(k.ty.text_small).color(k.c.text_muted)));
        return;
    }
    let Some(m) = &p.media else { return };
    let mut rows: Vec<(&'static str, String)> = Vec::with_capacity(7);
    if let Some(dur) = m.format_duration() {
        rows.push((t!("ui.media_duration"), dur));
    }
    if let Some(res) = m.format_resolution() {
        rows.push((t!("ui.media_resolution"), res));
    }
    if let Some(fps) = m.format_fps() {
        rows.push((t!("ui.media_frame_rate"), fps));
    }
    if let Some(vc) = &m.video_codec {
        rows.push((t!("ui.media_video_codec"), vc.clone()));
    }
    if let Some(ac) = &m.audio_codec {
        rows.push((t!("ui.media_audio_codec"), ac.clone()));
    }
    if let Some(af) = m.format_audio_format() {
        rows.push((t!("ui.media_audio_format"), af));
    }
    if m.gamut == Some(rune::ColorGamut::DisplayP3) {
        rows.push((t!("ui.media_color_gamut"), "Display P3".into()));
    }
    if rows.is_empty() {
        return;
    }
    cards.split(k);
    for (label, value) in rows {
        cards.push(prop_text(k, label, value));
    }
}

fn props_dialog(s: &State, k: &Kit, p: &actions::Props, layer: &mut Vec<El>) {
    use actions::PropTab;
    let loc = &p.loc;
    let drive = match loc {
        Location::Drive { email, .. } => Some(email.clone()),
        Location::DriveSearch(_) => p.single().and_then(|e| e.drive_origin.as_deref().map(|o| o.email.clone())),
        _ => None,
    };
    let details = match &p.details {
        Some(Ok(d)) => Some(d),
        _ => None,
    };
    let when = |t: Option<std::time::SystemTime>| t.map(format_long).unwrap_or_else(|| "—".into());
    let muted = |t: &str| text(t.to_string()).font(k.ty.text_small).color(k.c.text_muted);

    // Header: the item's icon and its name, which renames on OK.
    let (glyph, title) = match p.single() {
        Some(e) => (entry_icon(s, loc, e, 40.0), shown(&e.name)),
        None if p.items.iter().all(|e| e.is_dir) => (shell_icon(s, Some(&IconKey::Folder), &icons::FOLDER, 40.0), tn!("ui.item_count", p.items.len(), number = ui_count(p.items.len()))),
        None => (icon(&icons::FILE, 40.0), tn!("ui.item_count", p.items.len(), number = ui_count(p.items.len()))),
    };
    let editable_name = p.renamable();
    let name: El = if editable_name {
        rune::text_input(&s.name_edit, k.ty.text_small)
            .single_line()
            .key("prop-name")
            .label(t!("common.name"))
            .w_full()
            .min_w(0.0)
            .color(k.c.text_base)
            .caret(k.c.text_base, k.selection())
            .on_edit(|s: &mut State| &mut s.name_edit)
            .on_submit(|s: &mut State, _: &mut Tx| actions::props_ok(s))
    } else {
        text(title.clone()).font(k.ty.text_small_medium).color(k.c.text_base).selectable(true).truncate().min_w(0.0)
    };
    // An editable name sits in a field; one that can't change (several items, a shared drive)
    // is plain text, so it doesn't look like it takes typing.
    let name_box = row().w(0.0).grow(1.0).min_w(0.0).h(30.0).center_y();
    let name_box = if editable_name {
        name_box.px(10.0).radius(7.0).fill(if k.dark { k.alpha(k.c.text_base, 0.06) } else { k.c.bg_base }).border(1.0, k.alpha(k.c.text_base, if k.dark { 0.12 } else { 0.14 }))
    } else {
        name_box
    };
    let header = row()
        .key("prop-head")
        .w_full()
        .gap(14.0)
        .center_y()
        .child(glyph)
        .child(name_box.child(name));

    let mut tabs = row().key("prop-tabs").padding(3.0).gap(2.0).center_y().radius(9.0).fill(k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.05 })).child(prop_tab(k, t!("common.general"), PropTab::General, p.tab == PropTab::General)).child(prop_tab(
        k,
        t!("common.details"),
        PropTab::Details,
        p.tab == PropTab::Details,
    ));
    if p.has_versions() {
        tabs = tabs.child(prop_tab(k, t!("common.version_history"), PropTab::Versions, p.tab == PropTab::Versions));
    }

    // A floor on the height, so switching tabs doesn't make the dialog jump.
    let mut body = col().key("prop-body").w_full().min_h(360.0).pt(4.0).gap(12.0);
    let mut cards = PropCards::default();
    match p.tab {
        PropTab::General => {
            body = body.child(header);
            // What it is and where it lives.
            cards.push(prop_text(k, t!("ui.type"), p.kind.clone()));
            if p.local.is_some() && p.single().is_some_and(|e| matches!(e.kind(), crate::model::Kind::Video | crate::model::Kind::Audio)) {
                if p.media_loading {
                    cards.push(prop_row(k, t!("ui.media"), muted(t!("common.loading"))));
                } else if let Some(summary) = p.media.as_ref().and_then(crate::media_probe::MediaMetadata::properties_summary) {
                    cards.push(prop_text(k, t!("ui.media"), summary));
                }
            }
            if let Some(desc) = details.and_then(|d| d.description.clone()) {
                cards.push(prop_text(k, t!("ui.description"), desc));
            }
            cards.push(prop_text(k, t!("ui.location"), if drive.is_some() { "Google Drive" } else { t!("ui.this_pc") }));
            if let Some(email) = &drive {
                cards.push(prop_text(k, t!("ui.account"), email.clone()));
            }
            cards.split(k);
            // Where and how big.
            cards.push(prop_text(k, t!("ui.path"), place_of(p)));
            let size: El = if let Some(err) = &p.totals_error {
                text(err.clone()).font(k.ty.text_small).color(k.c.danger.fg).selectable(true).wrap().w_full().min_w(0.0)
            } else {
                let label = match (p.single(), &p.totals, p.totals_running) {
                    (_, Some(t), true) => tr!("ui.size_calculating", size = format_bytes(t.bytes)),
                    (_, Some(t), false) => format_bytes(t.bytes),
                    (_, None, true) => t!("ui.calculating").into(),
                    // A file, or a server folder whose size came with the listing (OneDrive's).
                    (Some(e), None, false) if !e.is_dir || e.size.is_some() => e.size.map(format_bytes).unwrap_or_else(|| "—".into()),
                    // Files and pre-sized server folders (OneDrive) sum directly; unmeasured folders/shortcuts show "—".
                    (None, None, false) if p.items.iter().all(|e| !e.is_dir || e.size.is_some()) => format_bytes(p.listed_bytes),
                    _ => "—".into(),
                };
                text(label).font(k.ty.text_small).color(k.c.text_base).selectable(true).wrap_anywhere().w_full().min_w(0.0)
            };
            cards.push(prop_row(k, t!("ui.size"), size));
            if let Some(totals) = &p.totals
                && (p.items.len() > 1 || p.items.iter().any(|e| e.is_dir))
            {
                let files = tn!("ui.file_count", totals.files, number = thousands(totals.files as usize));
                let dirs = tn!("ui.folder_count", totals.dirs, number = thousands(totals.dirs as usize));
                cards.push(prop_text(k, t!("ui.contains"), format!("{files}, {dirs}")));
            }
            if let Some(e) = p.single() {
                cards.split(k);
                // When, and the content's fingerprint.
                let created = p.local.as_ref().and_then(|l| l.created).or_else(|| details.and_then(|d| d.created));
                cards.push(prop_text(k, t!("ui.created"), when(created)));
                cards.push(prop_text(k, t!("ui.modified"), when(e.modified)));
                if let Some(l) = &p.local {
                    cards.push(prop_text(k, t!("ui.accessed"), when(l.accessed)));
                } else if let Some(v) = details.and_then(|d| d.viewed) {
                    cards.push(prop_text(k, t!("ui.opened_by_you"), format_long(v)));
                }
                if !e.is_dir {
                    let mono = |h: &String| text(h.clone()).font(k.ty.mono).color(k.c.text_base).selectable(true);
                    // Drive keeps each file's MD5 and sends it with the listing: nothing to work
                    // out. A local file's is read from disk on request.
                    let drive_md5 = e.md5.as_ref().or_else(|| details.and_then(|d| d.md5.as_ref()));
                    let google_format = e.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps."));
                    let hash: El = match (&p.local, &p.md5) {
                        (_, Some(Ok(h))) => mono(h),
                        (_, Some(Err(err))) => text(err.clone()).font(k.ty.text_small).color(k.c.danger.fg),
                        (Some(_), None) if p.md5_running => muted(t!("ui.calculating")),
                        (Some(_), None) => Button::new(t!("ui.calculate")).variant(ButtonVariant::Neutral).on_press(actions::props_md5).build(k).cursor(Cursor::Pointer).key("md5"),
                        (None, None) => match drive_md5 {
                            Some(h) => mono(h),
                            None if google_format => muted(t!("ui.google_format_no_binary_file")),
                            None if details.is_none() && p.details.is_none() && matches!(p.loc, Location::Drive { .. }) => muted(t!("common.loading")),
                            None => muted("—"),
                        },
                    };
                    cards.push(prop_row(k, "Hash (MD5)", hash));
                }
            }
        }
        PropTab::Details => {
            match (p.single(), &p.local, drive.is_some()) {
                (Some(e), Some(l), _) => {
                    let attrs = if l.attributes.is_empty() { t!("ui.none").to_string() } else { l.attributes.join(", ") };
                    cards.push(prop_text(k, t!("ui.attributes"), attrs));
                    let ext = e.name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty() && !e.is_dir).map(|(_, x)| format!(".{x}")).unwrap_or_else(|| "—".into());
                    cards.push(prop_text(k, t!("common.extension"), ext));
                    cards.push(prop_text(k, t!("ui.full_path"), l.path.display().to_string()));
                    push_media_props(k, &mut cards, p);
                }
                (Some(e), None, true) => {
                    cards.push(prop_text(k, "ID", e.id.clone()));
                    match &p.details {
                        Some(Ok(d)) => {
                            let or_dash = |v: &Option<String>| v.clone().unwrap_or_else(|| "—".into());
                            cards.push(prop_text(k, t!("ui.mime_type"), or_dash(&d.mime)));
                            cards.push(prop_text(k, t!("common.owner"), or_dash(&d.owner)));
                            cards.push(prop_text(k, t!("ui.modified_by"), or_dash(&d.modified_by)));
                            cards.push(prop_text(k, t!("ui.shared"), if d.shared { t!("ui.yes") } else { t!("ui.no") }));
                            let me = drive.as_deref().unwrap_or_default();
                            cards.push(match &p.sharing {
                                Some(Ok(sh)) => prop_text(k, t!("common.sharing"), sh.summary(me)),
                                Some(Err(err)) => prop_row(k, t!("common.sharing"), muted(err)),
                                None => prop_row(k, t!("common.sharing"), muted(t!("common.loading"))),
                            });
                            if let Some(by) = &d.shared_by {
                                cards.push(prop_text(k, t!("ui.shared_by"), by.clone()));
                            }
                            cards.push(prop_text(k, t!("common.starred"), if d.starred { t!("ui.yes") } else { t!("ui.no") }));
                            if let Some(url) = d.link.clone() {
                                cards.split(k);
                                cards.loose(
                                    row().w_full().justify_end().child(
                                        Button::new(t!("ui.open_in_google_drive"))
                                            .variant(ButtonVariant::Neutral)
                                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                                if let Err(e) = tx.open_url(&url) {
                                                    crate::fail(s, tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)));
                                                }
                                            })
                                            .build(k).cursor(Cursor::Pointer),
                                    ),
                                );
                            }
                        }
                        Some(Err(err)) => cards.push(prop_text(k, t!("common.details"), err.clone())),
                        None => cards.push(prop_row(k, t!("common.details"), muted(t!("common.loading")))),
                    }
                }
                _ => {
                    // Several items: their names.
                    let mut names = col().w_full().gap(4.0);
                    for e in p.items.iter().take(20) {
                        names = names.child(row().gap(6.0).center_y().child(entry_icon(s, loc, e, 16.0)).child(text(shown(&e.name)).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0)));
                    }
                    if p.items.len() > 20 {
                        names = names.child(muted(&tr!("ui.and_number_more", number = ui_count(p.items.len() - 20))));
                    }
                    cards.push(prop_row(k, t!("ui.items"), names));
                }
            }
        }
        PropTab::Versions => match &p.revisions {
            None => body = body.child(muted(t!("common.loading"))),
            Some(Err(err)) => body = body.child(text(err.clone()).font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full()),
            Some(Ok(list)) if list.is_empty() => body = body.child(muted(t!("ui.no_versions_kept"))),
            Some(Ok(list)) => {
                let head = |label: &str, w: f32| text(label.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).w(w);
                cards.push(
                    row()
                        .w_full()
                        .px(14.0)
                        .py(8.0)
                        .child(head(t!("common.date"), 150.0))
                        .child(head(t!("ui.size"), 90.0))
                        .child(head(t!("ui.by"), 150.0)),
                );
                let mut rows = col().w_full();
                // Newest first, as the Drive website lists them.
                for r in list.iter().rev() {
                    let date = r.modified.map(format_time).unwrap_or_else(|| "—".into());
                    let mut by = r.by.clone().unwrap_or_else(|| "—".into());
                    if r.keep_forever {
                        by.push_str(t!("ui.kept_forever"));
                    }
                    rows = rows.child(
                        row()
                            .w_full()
                            .h(28.0)
                            .px(14.0)
                            .center_y()
                            .child(text(date).font(k.ty.text_small).color(k.c.text_base).w(150.0))
                            .child(text(r.size.map(format_size).unwrap_or_else(|| "—".into())).font(k.ty.text_small).color(k.c.text_muted).w(90.0))
                            .child(text(by).font(k.ty.text_small).color(k.c.text_muted).truncate().w(0.0).grow(1.0).min_w(0.0)),
                    );
                }
                cards.push(col().key("versions").w_full().max_h(260.0).scroll(ScrollSpec { stick_bottom: false }).child(rows));
            }
        },
    }

    let body = cards.finish(k).into_iter().fold(body, |b, e| b.child(e));
    let foot = dialog_foot(
        el(),
        vec![
            Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(actions::close_properties).build(k).cursor(Cursor::Pointer),
            Button::new("OK").variant(ButtonVariant::Submit).on_press(actions::props_ok).build(k).default_button().cursor(Cursor::Pointer),
        ],
        k,
    );
    let content = col().w_full().px(20.0).pt(6.0).pb(18.0).gap(12.0).child(row().w_full().child(tabs)).child(body);
    let heading = tr!("ui.properties_title", title);
    page_dialog(k, "props", &heading, 540.0, dialog_head(k, t!("common.properties"), actions::close_properties), content, foot, actions::close_properties, layer);
}
