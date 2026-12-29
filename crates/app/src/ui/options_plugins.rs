use super::*;

pub(super) fn plugin_permissions_dialog(
    k: &Kit,
    pd: &crate::plugin_catalog::PermissionsDialog,
    installing: bool,
    window_h: Option<f32>,
    layer: &mut Vec<El>,
) {
    use crate::plugin_catalog::PermissionsTarget;
    use rune_kit::ScrollBar as _;

    let close_perm = |s: &mut State| {
        if let Some(Dialog::Options(opt)) = &mut s.dialog {
            opt.plugins.perm_dialog = None;
        }
    };
    fn perm_row(
        k: &Kit,
        key: String,
        glyph: &'static Icon,
        title: String,
        desc: String,
        (pending, on): (bool, bool),
        toggle: impl Fn(&mut State) + Clone + 'static,
    ) -> El {
        let icon_box = row()
            .size(30.0, 30.0)
            .center()
            .radius(7.0)
            .fill(if k.dark { k.alpha(k.c.text_base, 0.06) } else { k.c.bg_base })
            .border(1.0, k.c.border_weak)
            .child(icon(glyph, 14.0).color(k.c.icon_muted));
        let mut title_line = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(opt_row_title(k, &title));
        if pending {
            let (_, amber_fill, amber_ink) = tone(k, Tone::Orange);
            title_line = title_line.child(
                row()
                    .h(19.0)
                    .px(7.0)
                    .center()
                    .radius(10.0)
                    .fill(amber_fill)
                    .child(
                        text(t!("plugins.perm_pending_badge"))
                            .font(rune::TextStyle { weight: 500.0, ..k.ty.caption() })
                            .color(amber_ink),
                    ),
            );
        }
        let words = col()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .gap(2.0)
            .child(title_line)
            .child(text(desc).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0));
        row()
            .key(format!("perm-row-{key}"))
            .w_full()
            .px(14.0)
            .py(11.0)
            .gap(11.0)
            .center_y()
            .hover(k.alpha(k.c.text_base, 0.025))
            .cursor(Cursor::Pointer)
            .on_press(toggle.clone())
            .child(icon_box)
            .child(words)
            .child(opt_switch(k, format!("sw-perm-{key}"), &title, on, toggle))
    }

    let mut rows: Vec<El> = Vec::new();
    if pd.declared.read_files {
        rows.push(perm_row(
            k,
            "read-files".into(),
            &icons::OPT_LOGS,
            t!("plugins.perm_read_title").into(),
            t!("plugins.perm_read_desc").into(),
            (pd.initially_pending.read_files, pd.draft.read_files),
            |s: &mut State| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog
                    && let Some(d) = &mut opt.plugins.perm_dialog
                {
                    d.draft.read_files = !d.draft.read_files;
                }
            },
        ));
    }
    if pd.declared.open_files {
        rows.push(perm_row(
            k,
            "open-files".into(),
            &icons::EXTERNAL_LINK,
            t!("plugins.perm_open_title").into(),
            t!("plugins.perm_open_desc").into(),
            (pd.initially_pending.open_files, pd.draft.open_files),
            |s: &mut State| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog
                    && let Some(d) = &mut opt.plugins.perm_dialog
                {
                    d.draft.open_files = !d.draft.open_files;
                }
            },
        ));
    }
    if pd.declared.write_remote {
        rows.push(perm_row(
            k,
            "write-remote".into(),
            &icons::UPLOAD,
            t!("plugins.perm_write_remote_title").into(),
            t!("plugins.perm_write_remote_desc").into(),
            (pd.initially_pending.write_remote, pd.draft.write_remote),
            |s: &mut State| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog
                    && let Some(d) = &mut opt.plugins.perm_dialog
                {
                    d.draft.write_remote = !d.draft.write_remote;
                }
            },
        ));
    }
    for host in &pd.declared.network {
        let host_toggle = host.clone();
        rows.push(perm_row(
            k,
            format!("net-{host}"),
            &icons::GLOBE,
            tr!("plugins.perm_network_title", host = host.as_str()),
            t!("plugins.perm_network_desc").into(),
            (pd.initially_pending.is_network_allowed(host), pd.draft.is_network_allowed(host)),
            move |s: &mut State| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog
                    && let Some(d) = &mut opt.plugins.perm_dialog
                {
                    if let Some(pos) = d.draft.network.iter().position(|h| h == &host_toggle) {
                        d.draft.network.remove(pos);
                    } else {
                        d.draft.network.push(host_toggle.clone());
                    }
                }
            },
        ));
    }

    let mut list_col = col().w_full();
    for (i, item) in rows.into_iter().enumerate() {
        if i > 0 {
            list_col = list_col.child(opt_divider(k));
        }
        list_col = list_col.child(item);
    }
    let card = opt_card(k, "plugin-perm-card").child(
        col()
            .w_full()
            .max_h(window_h.map_or(340.0, |h| (h - 240.0).clamp(140.0, 340.0)))
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(list_col)
            .scroll_bar_styled(bar_style(k)),
    );

    let intro = if pd.is_install() {
        t!("plugins.perm_intro_install")
    } else {
        t!("plugins.perm_intro")
    };
    let content = col()
        .w_full()
        .px(20.0)
        .pt(8.0)
        .pb(16.0)
        .gap(12.0)
        .child(text(intro).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0))
        .child(card);

    let revoke_btn = Button::new(t!("plugins.perm_revoke_all"))
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut State| {
            if let Some(Dialog::Options(opt)) = &mut s.dialog
                && let Some(d) = &mut opt.plugins.perm_dialog
            {
                d.draft = Default::default();
            }
        })
        .build(k)
        .cursor(Cursor::Pointer)
        .key("plugin-perm-revoke-all");
    let cancel_btn = Button::new(t!("common.cancel"))
        .variant(ButtonVariant::Neutral)
        .on_press(close_perm)
        .build(k)
        .cursor(Cursor::Pointer);
    let save_label = if pd.is_install() {
        t!("plugins.perm_install")
    } else {
        t!("plugins.perm_save")
    };
    let save_btn = Button::new(save_label)
        .variant(ButtonVariant::Submit)
        .disabled(installing)
        .on_press(|s: &mut State| {
            let busy = match &s.dialog {
                Some(Dialog::Options(opt)) => opt.plugins.perm_dialog.as_ref().is_some_and(|pd| {
                    matches!(
                        &pd.target,
                        PermissionsTarget::CatalogInstall { entry } if s.plugin_catalog.installing.contains(&entry.id)
                    )
                }),
                _ => true,
            };
            if busy {
                return;
            }
            let taken = match &mut s.dialog {
                Some(Dialog::Options(opt)) => opt.plugins.perm_dialog.take(),
                _ => None,
            };
            let Some(pd) = taken else { return };
            match pd.target {
                PermissionsTarget::Installed { id } => {
                    s.plugins.set_permissions(&id, pd.draft);
                }
                PermissionsTarget::CatalogInstall { entry } => {
                    crate::plugin_catalog::install(s, *entry, Some(pd.draft));
                }
            }
        })
        .build(k)
        .cursor(Cursor::Pointer)
        .default_button()
        .key("plugin-perm-save");

    let title = tr!("plugins.perm_title", name = pd.name.as_str());
    let foot = dialog_foot(revoke_btn, vec![cancel_btn, save_btn], k);
    page_dialog(
        k,
        "plugin-permissions",
        &title,
        500.0,
        dialog_head(k, &title, close_perm),
        content,
        foot,
        close_perm,
        layer,
    );
}

fn save_plugin_settings_dialog(s: &mut State) {
    let payload = match &s.dialog {
        Some(Dialog::Options(opt)) => opt.plugins.settings_dialog.as_ref().map(|sd| {
            let mut vals = std::collections::BTreeMap::new();
            for (def, ed) in sd.defs.iter().zip(sd.edits.iter()) {
                vals.insert(def.id.clone(), ed.text.trim().to_string());
            }
            (sd.plugin_id.clone(), vals)
        }),
        _ => None,
    };
    let Some((id, vals)) = payload else { return };
    match s.plugins.set_plugin_settings(&id, vals) {
        Ok(()) => {
            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                opt.plugins.settings_dialog = None;
            }
        }
        Err(err) => {
            if let Some(Dialog::Options(opt)) = &mut s.dialog
                && let Some(sd) = &mut opt.plugins.settings_dialog
            {
                sd.error = Some(err);
            }
        }
    }
}

pub(super) fn plugin_settings_dialog(
    k: &Kit,
    sd: &crate::plugin_catalog::SettingsDialog,
    window_h: Option<f32>,
    layer: &mut Vec<El>,
) {
    use rune_kit::ScrollBar as _;

    let close_cfg = |s: &mut State| {
        if let Some(Dialog::Options(opt)) = &mut s.dialog {
            opt.plugins.settings_dialog = None;
        }
    };
    let mut rows_col = col().w_full();
    for (idx, def) in sd.defs.iter().enumerate() {
        if idx > 0 {
            rows_col = rows_col.child(opt_divider(k));
        }
        let filled = sd
            .edits
            .get(idx)
            .is_some_and(|e| !e.text.trim().is_empty());
        let mut head = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(opt_row_title(k, &def.label));
        if filled {
            let (_, green_fill, green_ink) = tone(k, Tone::Green);
            head = head.child(
                row()
                    .h(19.0)
                    .px(7.0)
                    .center()
                    .radius(10.0)
                    .fill(green_fill)
                    .child(
                        text(t!("plugins.settings_configured"))
                            .font(rune::TextStyle { weight: 500.0, ..k.ty.caption() })
                            .color(green_ink),
                    ),
            );
        }
        let mut input = rune_kit::TextInput::new(&sd.edits[idx])
            .width(None)
            .label(def.label.clone())
            .placeholder(if def.secret {
                t!("plugins.settings_secret_placeholder")
            } else {
                t!("plugins.settings_placeholder")
            })
            .on_edit_opt(move |s: &mut State| match &mut s.dialog {
                Some(Dialog::Options(opt)) => opt
                    .plugins
                    .settings_dialog
                    .as_mut()
                    .and_then(|d| d.edits.get_mut(idx)),
                _ => None,
            })
            .on_submit(|s: &mut State, _: &mut Tx| save_plugin_settings_dialog(s));
        if def.secret {
            let revealed = sd.revealed.get(idx).copied().unwrap_or(false);
            let eye = eye_toggle(k, format!("cfg-eye-{}", def.id), revealed, move |s: &mut State| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog
                    && let Some(d) = &mut opt.plugins.settings_dialog
                    && let Some(r) = d.revealed.get_mut(idx)
                {
                    *r = !*r;
                }
            });
            input = input.secure().revealed(revealed).trailing(eye);
        }
        let mut row_col = col()
            .key(format!("cfg-row-{}", def.id))
            .w_full()
            .px(14.0)
            .py(12.0)
            .gap(6.0)
            .child(head);
        if !def.description.is_empty() {
            row_col = row_col.child(
                text(def.description.clone())
                    .font(k.ty.text_xsmall)
                    .color(k.c.text_muted)
                    .wrap()
                    .w_full()
                    .min_w(0.0),
            );
        }
        row_col = row_col.child(input.build(k));
        rows_col = rows_col.child(row_col);
    }

    let card = opt_card(k, "plugin-settings-card").child(
        col()
            .w_full()
            .max_h(window_h.map_or(340.0, |h| (h - 240.0).clamp(140.0, 340.0)))
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(rows_col)
            .scroll_bar_styled(bar_style(k)),
    );
    let mut content = col()
        .w_full()
        .px(20.0)
        .pt(8.0)
        .pb(16.0)
        .gap(12.0)
        .child(text(t!("plugins.settings_intro")).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0))
        .child(card);
    if let Some(err) = &sd.error {
        content = content.child(
            text(err.clone())
                .font(k.ty.caption())
                .color(k.c.danger.fg)
                .wrap()
                .w_full()
                .min_w(0.0),
        );
    }

    let clear_btn = Button::new(t!("plugins.settings_clear"))
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut State| {
            if let Some(Dialog::Options(opt)) = &mut s.dialog
                && let Some(d) = &mut opt.plugins.settings_dialog
            {
                for (def, ed) in d.defs.iter().zip(d.edits.iter_mut()) {
                    let cleared = rune::TextEdit::new("");
                    *ed = if def.secret { cleared.secure() } else { cleared };
                }
                d.error = None;
            }
        })
        .build(k)
        .cursor(Cursor::Pointer)
        .key("plugin-settings-clear");
    let cancel_btn = Button::new(t!("common.cancel"))
        .variant(ButtonVariant::Neutral)
        .on_press(close_cfg)
        .build(k)
        .cursor(Cursor::Pointer);
    let save_btn = Button::new(t!("common.save"))
        .variant(ButtonVariant::Submit)
        .on_press(save_plugin_settings_dialog)
        .build(k)
        .cursor(Cursor::Pointer)
        .default_button()
        .key("plugin-settings-save");

    let title = tr!("plugins.settings_title", name = sd.name.as_str());
    let foot = dialog_foot(clear_btn, vec![cancel_btn, save_btn], k);
    page_dialog(
        k,
        "plugin-settings",
        &title,
        500.0,
        dialog_head(k, &title, close_cfg),
        content,
        foot,
        close_cfg,
        layer,
    );
}


fn plugin_status_pill(k: &Kit, t: Tone, label: &'static str, h: f32, px: f32) -> El {
    let (_, fill, ink) = tone(k, t);
    row()
        .h(h)
        .px(px)
        .center()
        .radius(10.0)
        .fill(fill)
        .child(text(label).font(rune::TextStyle { weight: 500.0, ..k.ty.caption() }).color(ink))
}

/// Opções › Plugins (Opção B): local Installed manager (enable/disable, reload, open folder,
/// inline-confirmed remove) and on-demand community Catalog with search and category filter.
pub(super) fn plugins_page(s: &State, k: &Kit, opt: &crate::settings::OptionsView, menus: &mut Vec<El>) -> El {
    use crate::plugin_catalog::{CatalogFilter, CatalogState, SubTab};

    let page = &opt.plugins;
    let is_catalog = page.subtab == SubTab::Catalog;
    let loading_catalog = matches!(s.plugin_catalog.state, CatalogState::Loading);
    let action_btn = if is_catalog {
        Button::new(t!("plugins.refresh_catalog"))
            .icon(&icons::REFRESH)
            .variant(ButtonVariant::Neutral)
            .disabled(loading_catalog)
            .on_press(|s: &mut State| crate::plugin_catalog::fetch(s, true))
            .build(k)
            .cursor(if loading_catalog { Cursor::Default } else { Cursor::Pointer })
            .key("plugins-refresh-catalog")
    } else {
        let installing_any = !s.plugin_catalog.installing.is_empty();
        Button::new(t!("plugins.reload"))
            .icon(&icons::REFRESH)
            .variant(ButtonVariant::Neutral)
            .disabled(installing_any)
            .on_press(|s: &mut State| {
                if !s.plugin_catalog.installing.is_empty() {
                    return;
                }
                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                    opt.plugins.confirm_remove = None;
                    opt.plugins.perm_dialog = None;
                    opt.plugins.settings_dialog = None;
                }
                let snap = s.plugins.view_snapshot();
                s.plugins.reload();
                s.plugins.reconcile_views(Some(&snap), &mut s.panes, &mut s.tabs);
                crate::sync_plugin_roots(s);
                s.status = t!("plugins.reloaded_notice").into();
            })
            .build(k)
            .cursor(if installing_any { Cursor::Default } else { Cursor::Pointer })
            .key("plugins-reload")
    };
    let open_folder = Button::new(t!("ui.open_folder"))
        .variant(ButtonVariant::Neutral)
        .on_press(|s: &mut State| {
            let dir = s.plugins.dir();
            if let Err(e) = std::fs::create_dir_all(&dir).map_err(|err| err.to_string()).and_then(|()| crate::ops::open(&dir)) {
                crate::fail(s, e);
            }
        })
        .build(k)
        .cursor(Cursor::Pointer)
        .key("plugins-open-folder");

    let head = row()
        .key("plugins-head")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(opt_title(k, t!("plugins.tab_label")))
        .child(el().grow(1.0))
        .child(action_btn)
        .child(open_folder);

    let subtab_btn = |key: &'static str, label: &'static str, count: Option<usize>, active: bool, target: SubTab| {
        let mut r = row()
            .key(key)
            .role("tab")
            .label(label.to_string())
            .checked(active)
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .h(26.0)
            .px(12.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                    opt.plugins.subtab = target;
                    opt.plugins.confirm_remove = None;
                    opt.plugins.perm_dialog = None;
                    opt.plugins.settings_dialog = None;
                    opt.menu = None;
                }
                if target == SubTab::Catalog {
                    crate::plugin_catalog::fetch(s, false);
                }
            })
            .child(
                text(label.to_string())
                    .font(if active { k.ty.text_xsmall_medium } else { k.ty.text_xsmall })
                    .color(if active { k.c.text_base } else { k.c.text_muted }),
            );
        if active {
            r = r
                .fill(k.c.layer_01)
                .box_shadow(rune::Shadow { y: 1.0, blur: 2.0, color: k.dark_a(0.12), ..Default::default() });
        } else {
            r = r.hover(k.alpha(k.c.text_base, 0.04));
        }
        if let Some(n) = count {
            r = r.child(
                row()
                    .h(16.0)
                    .px(5.0)
                    .center()
                    .radius(8.0)
                    .fill(k.alpha(k.c.text_base, 0.07))
                    .child(text(ui_count(n)).font(k.ty.caption()).color(k.c.text_muted)),
            );
        }
        r
    };

    let catalog_count = match &s.plugin_catalog.state {
        CatalogState::Ready(cat) => Some(cat.plugins.len()),
        _ => None,
    };
    let subtabs = row()
        .key("opt-plugins-subtabs")
        .padding(3.0)
        .gap(4.0)
        .radius(8.0)
        .fill(k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.05 }))
        .child(subtab_btn("plugins-subtab-installed", t!("plugins.installed_tab"), Some(s.plugins.len()), !is_catalog, SubTab::Installed))
        .child(subtab_btn("plugins-subtab-catalog", t!("plugins.catalog_tab"), catalog_count, is_catalog, SubTab::Catalog));

    let mut out = col()
        .key("page-plugins")
        .w_full()
        .gap(16.0)
        .child(head)
        .child(row().w_full().child(subtabs));

    if !is_catalog {
        if s.plugins.is_empty() {
            let empty = opt_card(k, "card-plugins-empty").child(
                col()
                    .w_full()
                    .px(20.0)
                    .py(28.0)
                    .gap(12.0)
                    .center()
                    .child(text(t!("plugins.no_plugins_installed")).font(k.ty.text_small).color(k.c.text_muted))
                    .child(
                        Button::new(t!("plugins.browse_catalog"))
                            .variant(ButtonVariant::Neutral)
                            .on_press(|s: &mut State| {
                                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                    opt.plugins.subtab = SubTab::Catalog;
                                    opt.plugins.perm_dialog = None;
                                    opt.plugins.settings_dialog = None;
                                    opt.menu = None;
                                }
                                crate::plugin_catalog::fetch(s, false);
                            })
                            .build(k)
                            .cursor(Cursor::Pointer)
                            .key("plugins-empty-browse"),
                    ),
            );
            return out.child(empty).child(
                text(t!("plugins.sandbox_note")).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0),
            );
        }

        let mut card = opt_card(k, "card-plugins-installed");
        for (i, plugin) in s.plugins.iter().enumerate() {
            if i > 0 {
                card = card.child(opt_divider(k));
            }
            let id = plugin.id.clone();
            let name = plugin.name().to_string();
            let version = plugin.version();
            let desc = plugin.description();
            let err = plugin.error();
            let enabled = plugin.enabled();
            let declared = plugin.declared_permissions();
            let pending = plugin.pending_permissions();
            let busy = s.plugin_catalog.installing.contains(&id);
            let confirming = !busy && page.confirm_remove.as_deref() == Some(id.as_str());

            let mut title_line = row()
                .w_full()
                .gap(7.0)
                .center_y()
                .child(opt_row_title(k, &name));
            if let Some(v) = version {
                title_line = title_line.child(text(format!("v{v}")).font(k.ty.text_xsmall).color(k.c.text_muted));
            }
            if err.is_some() {
                title_line = title_line.child(plugin_status_pill(k, Tone::Red, t!("plugins.error_badge"), 20.0, 9.0));
            } else if pending.count() > 0 {
                title_line = title_line.child(plugin_status_pill(k, Tone::Orange, t!("plugins.perm_pending_badge"), 19.0, 8.0));
            }
            let mut words = col().grow(1.0).w(0.0).min_w(0.0).gap(2.0).child(title_line);
            if let Some(msg) = err {
                words = words.child(text(msg).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap_anywhere().w_full().min_w(0.0));
            } else if let Some(d) = desc {
                words = words.child(text(d).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0));
            }

            let right: El = if busy {
                Button::new(t!("plugins.installing"))
                    .variant(ButtonVariant::Neutral)
                    .disabled(true)
                    .build(k)
                    .key(format!("installing-plugin-{id}"))
            } else if confirming {
                let id_rm = id.clone();
                row()
                    .gap(6.0)
                    .center_y()
                    .child(
                        Button::new(t!("common.cancel"))
                            .variant(ButtonVariant::Neutral)
                            .on_press(|s: &mut State| {
                                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                    opt.plugins.confirm_remove = None;
                                }
                            })
                            .build(k)
                            .cursor(Cursor::Pointer)
                            .key(format!("rm-cancel-{id}")),
                    )
                    .child(
                        Button::new(t!("plugins.remove"))
                            .variant(ButtonVariant::Danger)
                            .on_press(move |s: &mut State| {
                                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                    opt.plugins.confirm_remove = None;
                                    opt.plugins.perm_dialog = None;
                                    opt.plugins.settings_dialog = None;
                                }
                                let snap = s.plugins.view_snapshot();
                                match s.plugins.uninstall(&id_rm) {
                                    Ok(removed_name) => {
                                        s.plugins.reconcile_views(Some(&snap), &mut s.panes, &mut s.tabs);
                                        crate::sync_plugin_roots(s);
                                        s.status = tr!("plugins.removed_notice", name = removed_name);
                                    }
                                    Err(e) => crate::fail(s, e),
                                }
                            })
                            .build(k)
                            .cursor(Cursor::Pointer)
                            .key(format!("rm-confirm-{id}")),
                    )
            } else {
                let id_toggle = id.clone();
                let id_ask = id.clone();
            let mut ctrls = row().gap(8.0).center_y();
            let has_settings = !plugin.settings_defs().is_empty();
            if has_settings {
                let id_cfg = id.clone();
                ctrls = ctrls.child(
                    Button::new(t!("plugins.settings_btn"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(move |s: &mut State| {
                            let Some(p) = s.plugins.iter().find(|p| p.id == id_cfg) else { return };
                            let sdefs = p.settings_defs();
                            let svals = p.settings_values();
                            let name_cfg = p.name().to_string();
                            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                opt.menu = None;
                                opt.plugins.confirm_remove = None;
                                opt.plugins.perm_dialog = None;
                                opt.plugins.settings_dialog = Some(crate::plugin_catalog::SettingsDialog::open(
                                    id_cfg.clone(),
                                    name_cfg,
                                    sdefs,
                                    &svals,
                                ));
                            }
                        })
                        .build(k)
                        .cursor(Cursor::Pointer)
                        .key(format!("cfg-plugin-{id}")),
                );
            }
            if !declared.is_empty() {
                let id_perm = id.clone();
                let label = tr!("plugins.perm_btn_count", count = ui_count(declared.count()));
                ctrls = ctrls.child(
                    Button::new(&label)
                        .variant(ButtonVariant::Neutral)
                        .on_press(move |s: &mut State| {
                            let Some(p) = s.plugins.iter().find(|p| p.id == id_perm) else { return };
                            let dec_perm = p.declared_permissions();
                            let gr_perm = p.granted_permissions();
                            let name_perm = p.name().to_string();
                            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                opt.menu = None;
                                opt.plugins.confirm_remove = None;
                                opt.plugins.settings_dialog = None;
                                opt.plugins.perm_dialog = Some(crate::plugin_catalog::PermissionsDialog::for_installed(
                                    id_perm.clone(),
                                    name_perm,
                                    dec_perm,
                                    gr_perm,
                                ));
                            }
                        })
                        .build(k)
                        .cursor(Cursor::Pointer)
                        .key(format!("perm-plugin-{id}")),
                );
            }
                ctrls
                    .child(opt_switch(k, format!("sw-plugin-{id}"), &name, enabled, move |s: &mut State| {
                        let next = !enabled;
                        if let Err(e) = s.plugins.set_enabled(&id_toggle, next) {
                            crate::fail(s, e);
                        } else {
                            s.plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
                            crate::sync_plugin_roots(s);
                        }
                    }))
                    .child(crate::rules_ui::icon_btn(
                        k,
                        format!("rm-plugin-{id}"),
                        &icons::M_DELETE,
                        t!("plugins.remove"),
                        true,
                        false,
                        move |s: &mut State| {
                            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                opt.plugins.confirm_remove = Some(id_ask.clone());
                            }
                        },
                    ))
            };

            card = card.child(
                row()
                    .key(format!("opt-plugin-{id}"))
                    .w_full()
                    .px(16.0)
                    .py(11.0)
                    .gap(12.0)
                    .center_y()
                    .child(words)
                    .child(right),
            );
        }

        return out.child(card).child(
            text(t!("plugins.sandbox_note")).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0).px(2.0),
        );
    }

    // Catalog sub-tab: search input + filter dropdown + downloadable catalog entries.
    let mut search_input = rune_kit::TextInput::new(&page.search)
        .width(None)
        .height(28.0)
        .label(t!("plugins.search_catalog"))
        .leading_icon(&icons::SEARCH)
        .placeholder(t!("plugins.search_catalog"))
        .on_edit(|s: &mut State| match &mut s.dialog {
            Some(Dialog::Options(opt)) => &mut opt.plugins.search,
            _ => &mut s.name_edit,
        });
    if !page.search.text.is_empty() {
        search_input = search_input.clear_button().on_action(|s: &mut State, _: &mut Tx| {
            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                opt.plugins.search = rune::TextEdit::new("");
                opt.plugins.search.focused = true;
            }
        });
    }
    let filter_choices: Vec<OptChoice> = CatalogFilter::ALL
        .iter()
        .map(|&f| {
            OptChoice::new(format!("pf-{f:?}"), f.label(), page.filter == f, move |s: &mut State, _: &mut Tx| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                    opt.plugins.filter = f;
                }
            })
        })
        .collect();
    let filter_drop = opt_dropdown(
        k,
        "plugins-filter",
        page.filter.label(),
        opt.menu == Some("plugins-filter"),
        filter_choices,
        menus,
    );
    out = out.child(
        row()
            .key("plugins-catalog-filters")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(row().grow(1.0).w(0.0).min_w(0.0).child(search_input.build(k)))
            .child(filter_drop),
    );

    let mut site_url: Option<String> = None;
    match &s.plugin_catalog.state {
        CatalogState::Idle | CatalogState::Loading => {
            out = out.child(
                opt_card(k, "card-plugins-loading").child(
                    row()
                        .w_full()
                        .px(16.0)
                        .py(28.0)
                        .center()
                        .child(text(t!("plugins.loading_catalog")).font(k.ty.text_small).color(k.c.text_muted)),
                ),
            );
        }
        CatalogState::Failed(err) => {
            out = out.child(
                opt_card(k, "card-plugins-error").child(
                    col()
                        .w_full()
                        .px(16.0)
                        .py(20.0)
                        .gap(10.0)
                        .center()
                        .child(text(err.clone()).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap_anywhere().w_full().min_w(0.0).align(Align::Center))
                        .child(
                            Button::new(t!("plugins.try_again"))
                                .variant(ButtonVariant::Neutral)
                                .on_press(|s: &mut State| crate::plugin_catalog::fetch(s, true))
                                .build(k)
                                .cursor(Cursor::Pointer)
                                .key("plugins-retry-catalog"),
                        ),
                ),
            );
        }
        CatalogState::Ready(cat) => {
            site_url = cat.site_url.clone();
            let q = fold(page.search.text.trim());
            let matched: Vec<&crate::plugin_catalog::CatalogPlugin> = cat
                .plugins
                .iter()
                .filter(|entry| {
                    if !entry.matches_filter(page.filter) {
                        return false;
                    }
                    if q.is_empty() {
                        return true;
                    }
                    [entry.name.as_str(), entry.localized_description(), entry.author.as_str(), entry.id.as_str()]
                        .into_iter()
                        .any(|term| fold(term).contains(&q))
                })
                .collect();

            if matched.is_empty() {
                out = out.child(
                    opt_card(k, "card-plugins-catalog-empty").child(
                        row()
                            .w_full()
                            .px(16.0)
                            .py(24.0)
                            .center()
                            .child(text(t!("plugins.catalog_empty_match")).font(k.ty.text_small).color(k.c.text_muted)),
                    ),
                );
            } else {
                let mut card = opt_card(k, "card-plugins-catalog");
                for (i, entry) in matched.iter().enumerate() {
                    if i > 0 {
                        card = card.child(opt_divider(k));
                    }
                    let origin = if entry.official { t!("plugins.official") } else { t!("plugins.community") };
                    let mut meta_parts = vec![format!("v{}", entry.version), origin.to_string()];
                    if !entry.official && !entry.author.trim().is_empty() {
                        meta_parts.push(entry.author.clone());
                    }
                    if let Some(kind_lbl) = entry.kind.label() {
                        meta_parts.push(kind_lbl.to_string());
                    }
                    if entry.size_bytes > 0 {
                        meta_parts.push(format_size(entry.size_bytes));
                    }
                    let meta_str = meta_parts.join(" · ");
                    let words = col()
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            row()
                                .w_full()
                                .gap(7.0)
                                .center_y()
                                .child(opt_row_title(k, &entry.name))
                                .child(text(meta_str).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0)),
                        )
                        .child(
                            text(entry.localized_description().to_string())
                                .font(k.ty.text_xsmall)
                                .color(k.c.text_muted)
                                .wrap()
                                .w_full()
                                .min_w(0.0),
                        );

                    let installing = s.plugin_catalog.installing.contains(&entry.id);
                    let installed = s.plugins.is_installed(&entry.id);
                    let installed_ver = s.plugins.installed_version(&entry.id);
                    let action: El = if installing {
                        Button::new(t!("plugins.installing"))
                            .variant(ButtonVariant::Neutral)
                            .disabled(true)
                            .build(k)
                            .key(format!("cat-install-{}", entry.id))
                    } else if installed && installed_ver.as_deref() == Some(entry.version.as_str()) {
                        plugin_status_pill(k, Tone::Green, t!("plugins.installed_badge"), 20.0, 9.0)
                            .key(format!("cat-installed-{}", entry.id))
                    } else {
                        let label = if installed { t!("plugins.update") } else { t!("plugins.install") };
                        let entry_owned = (*entry).clone();
                        let existing_plugin = s.plugins.iter().find(|p| p.id == entry.id);
                        let existing_declared = existing_plugin
                            .map(crate::plugins::Plugin::declared_permissions)
                            .unwrap_or_default();
                        let existing_granted = existing_plugin
                            .map(crate::plugins::Plugin::granted_permissions)
                            .unwrap_or_default();
                        let needs_prompt = !entry.permissions.is_empty()
                            && (!installed || !entry.permissions.pending_against(&existing_declared).is_empty());
                        Button::new(label)
                            .variant(ButtonVariant::Neutral)
                            .on_press(move |s: &mut State| {
                                if needs_prompt {
                                    if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                        opt.menu = None;
                                        opt.plugins.confirm_remove = None;
                                        opt.plugins.perm_dialog = Some(crate::plugin_catalog::PermissionsDialog::for_catalog(
                                            entry_owned.clone(),
                                            installed,
                                            existing_declared.clone(),
                                            existing_granted.clone(),
                                        ));
                                    }
                                } else {
                                    crate::plugin_catalog::install(s, entry_owned.clone(), None);
                                }
                            })
                            .build(k)
                            .cursor(Cursor::Pointer)
                            .key(format!("cat-install-{}", entry.id))
                    };

                    card = card.child(
                        row()
                            .key(format!("cat-plugin-{}", entry.id))
                            .w_full()
                            .px(16.0)
                            .py(11.0)
                            .gap(12.0)
                            .center_y()
                            .child(words)
                            .child(action),
                    );
                }
                out = out.child(card);
            }
        }
    }

    if let Some((who, err)) = &s.plugin_catalog.last_install_error {
        out = out.child(
            row()
                .key("plugins-install-error")
                .role("alert")
                .w_full()
                .px(14.0)
                .py(10.0)
                .radius(10.0)
                .fill(k.alpha(k.c.danger.fg, if k.dark { 0.10 } else { 0.06 }))
                .child(text(format!("{who}: {err}")).font(k.ty.caption()).color(k.c.danger.fg).wrap_anywhere().w_full().min_w(0.0)),
        );
    }

    let mut foot_note = row()
        .w_full()
        .px(2.0)
        .gap(12.0)
        .center_y()
        .child(text(t!("plugins.on_demand_note")).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().grow(1.0).w(0.0).min_w(0.0));
    if let Some(url) = site_url {
        foot_note = foot_note.child(
            row()
                .key("plugins-community-site")
                .role("link")
                .label(t!("plugins.community_site"))
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .gap(5.0)
                .center_y()
                .radius(4.0)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if let Err(e) = tx.open_url(&url) {
                        crate::fail(s, tr!("common.couldnt_open_the_browser_error", error = format!("{e:?}")));
                    }
                })
                .child(text(t!("plugins.community_site")).font(k.ty.text_xsmall_medium).color(k.c.text_accent))
                .child(icon(&icons::EXTERNAL_LINK, 12.0).color(k.c.text_accent)),
        );
    }
    out.child(foot_note)
}
