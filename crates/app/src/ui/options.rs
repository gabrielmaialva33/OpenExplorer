use super::*;

// ---------------------------------------------------------------------------------------------
// Opções

/// The text of Transferências' Uploads simultâneos field, while Opções is open.
fn uploads_text(s: &mut State) -> Option<&mut rune::TextEdit> {
    match &mut s.dialog {
        Some(Dialog::Options(opt)) => Some(&mut opt.uploads),
        _ => None,
    }
}

/// The text of Transferências' Downloads simultâneos field, while Opções is open.
fn downloads_text(s: &mut State) -> Option<&mut rune::TextEdit> {
    match &mut s.dialog {
        Some(Dialog::Options(opt)) => Some(&mut opt.downloads),
        _ => None,
    }
}

fn change_settings(s: &mut State, f: impl FnOnce(&mut crate::settings::Settings)) {
    f(&mut s.settings);
    s.upload_slots.set_limit(usize::from(s.settings.uploads));
    s.download_slots.set_limit(usize::from(s.settings.downloads));
    s.settings.save();
}

fn reload_hidden_views(s: &mut State) {
    crate::tree::refresh_hidden(s);
    let mut dummy_tx = Tx::default();
    for p in 0..layout::MAX_PANES {
        s.panes[p].expand.clear_cache();
        s.panes[p].miller.clear_cache();
        for slot in &mut s.tabs[p].items {
            if let Some(pane) = &mut slot.pane {
                pane.expand.clear_cache();
                pane.miller.clear_cache();
            }
        }
        let reloaded = matches!(s.panes[p].loc, Location::Local(_) | Location::Server { .. } | Location::Found(_));
        if reloaded {
            load(s, p);
        }
        if s.panes[p].expand.has_expanded() {
            crate::expand::reload_all_expanded(s, &mut dummy_tx, p);
        }
        if s.panes[p].is_miller_split() {
            crate::miller::reload_all_cols(s, &mut dummy_tx, p, reloaded);
        }
    }
    if let Some(w) = &s.waker {
        w();
    }
}

pub(super) fn toggle_show_hidden(s: &mut State) {
    change_settings(s, |c| c.show_hidden = !c.show_hidden);
    reload_hidden_views(s);
}

/// File extensions on or off: the lists draw their names again, nothing is read again.
pub(super) fn toggle_show_extensions(s: &mut State) {
    change_settings(s, |c| c.show_extensions = !c.show_extensions);
}

/// Adaptive layout on or off. Turned on, the folders in view take their layouts at once; off,
/// each pane keeps the layout it has.
pub(super) fn toggle_adaptive_layout(s: &mut State) {
    change_settings(s, |c| c.adaptive_layout = !c.adaptive_layout);
    if s.settings.adaptive_layout {
        crate::adapt_shown(s);
    }
}

fn toggle_clear_completed(s: &mut State) {
    change_settings(s, |c| c.clear_completed = !c.clear_completed);
    if s.settings.clear_completed {
        s.transfers.retain(|t| !matches!(t.progress.stage(), Stage::Done | Stage::Skipped));
    }
}

fn reset_settings(s: &mut State, tx: &mut Tx) {
    let (was_hidden, had_mica) = (s.settings.show_hidden, s.settings.mica);
    // Abrir com o sistema goes back off, for the system too.
    if crate::settings::login_shown(s) || s.settings.open_at_login {
        crate::settings::set_open_at_login(s, false);
    }
    // Where the window was isn't an option: it stays.
    s.settings = crate::settings::Settings { window: s.settings.window, ..Default::default() };
    // The limits on transfers at once go back too, for those running now as well.
    s.upload_slots.set_limit(usize::from(s.settings.uploads));
    s.download_slots.set_limit(usize::from(s.settings.downloads));
    // The window stays transparent until it opens again: the material's tint follows the
    // theme back.
    if had_mica || s.acrylic {
        tx.set_color_scheme(s.settings.theme.color_scheme());
    }
    s.settings.save();
    s.settings.language.apply();
    crate::tray::refresh_menu(s);
    let (sans, mono) = s.settings.font.families();
    tx.set_font_families(sans, mono);
    tx.set_font_smoothing(s.settings.text_render.smoothing());
    s.settings.wheel_scroll.apply(tx);
    if was_hidden != s.settings.show_hidden {
        reload_hidden_views(s);
    }
    if s.settings.clear_completed {
        s.transfers.retain(|t| !matches!(t.progress.stage(), Stage::Done | Stage::Skipped));
    }
    if let Some(Dialog::Options(opt)) = &mut s.dialog {
        opt.show_counts(&s.settings);
    }
    s.status = t!("ui.options_restored_to_their_defaults").into();
}

fn set_options_tab(s: &mut State, tab: crate::settings::OptionsTab) {
    let mut fetch_catalog = false;
    if let Some(Dialog::Options(opt)) = &mut s.dialog {
        opt.tab = tab;
        opt.menu = None;
        opt.plugins.confirm_remove = None;
        opt.plugins.perm_dialog = None;
        opt.plugins.settings_dialog = None;
        if tab == crate::settings::OptionsTab::Logs {
            opt.refresh_logs();
        }
        if tab == crate::settings::OptionsTab::Plugins
            && opt.plugins.subtab == crate::plugin_catalog::SubTab::Catalog
        {
            fetch_catalog = true;
        }
    }
    if tab == crate::settings::OptionsTab::Cache {
        crate::caches::measure(s);
    }
    if fetch_catalog {
        crate::plugin_catalog::fetch(s, false);
    }
}

/// The Opções dialog's width and height: 62 % and 80 % of the window's (1190 × 864 in a
/// 1920 × 1080 window), never under 840 × 608 points unless the window is smaller than that.
/// The dialog doesn't scroll as a whole, so its height never passes the window's, keeping the
/// footer's Concluído in view; [`bare_modal`] narrows it the same way. `window` is the window's
/// size once known; the layer around the dialog pads 16 points (the `rune_kit::Dialog` border is
/// paint-only). It has
/// no header: its sections' panel runs from top to bottom, as in the reference.
fn options_size(window: Option<[f32; 2]>) -> [f32; 2] {
    let Some([w, h]) = window else { return [840.0, 608.0] };
    [(w * 0.62).max(840.0), (h * 0.8).max(608.0).min(h - 2.0 * 16.0).max(240.0)]
}


/// `rows` without a line between groups at either end or right after another.
fn normalize_mini(rows: Vec<MiniRow>) -> Vec<MiniRow> {
    let mut lines: Vec<MiniRow> = Vec::with_capacity(rows.len());
    for r in rows {
        if matches!(r, MiniRow::Sep) && (lines.is_empty() || matches!(lines.last(), Some(MiniRow::Sep))) {
            continue;
        }
        lines.push(r);
    }
    while matches!(lines.last(), Some(MiniRow::Sep)) {
        lines.pop();
    }
    lines
}

/// What [`mini_menu`] draws of `rows`, by id: `bar` for the icon bar, `|` for a line.
#[cfg(test)]
pub(crate) fn mini_rows_normalized(rows: Vec<MiniRow>) -> Vec<&'static str> {
    normalize_mini(rows)
        .into_iter()
        .map(|r| match r {
            MiniRow::Bar => "bar",
            MiniRow::Sep => "|",
            MiniRow::Item { id, .. } => id,
        })
        .collect()
}

/// A line of a drawn miniature of the right-click menu (Opções › Menu de contexto).
pub(crate) enum MiniRow {
    /// The Compact style's bar of Recortar, Copiar, Colar, Renomear and Excluir.
    Bar,
    Sep,
    Item { id: &'static str, glyph: &'static rune::Icon, label: &'static str, keys: &'static str, sub: bool, danger: bool },
}

impl MiniRow {
    fn item(id: &'static str, glyph: &'static rune::Icon, label: &'static str, keys: &'static str) -> MiniRow {
        MiniRow::Item { id, glyph, label, keys, sub: false, danger: false }
    }

    /// An item opening a submenu: a chevron at its right instead of keys.
    fn sub(id: &'static str, glyph: &'static rune::Icon, label: &'static str) -> MiniRow {
        MiniRow::Item { id, glyph, label, keys: "", sub: true, danger: false }
    }

    fn danger(id: &'static str, glyph: &'static rune::Icon, label: &'static str, keys: &'static str) -> MiniRow {
        MiniRow::Item { id, glyph, label, keys, sub: false, danger: true }
    }
}

/// A miniature of the right-click menu, drawn as the real one is (white in the light, a faint
/// line, a soft shadow, Lucide icons, keys in grey) at a smaller size. Its lines are keyed
/// `{key}-{id}` (the bar `{key}-bar`); a line between groups never doubles or ends it.
fn mini_menu(k: &Kit, key: &str, rows: Vec<MiniRow>) -> El {
    let mut menu = col()
        .key(key.to_string())
        .w_full()
        .px(4.0)
        .py(4.0)
        .radius(9.0)
        .fill(popup_fill(k))
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 }))
        .box_shadow(rune::Shadow { y: 3.0, blur: 10.0, color: k.dark_a(if k.dark { 0.35 } else { 0.10 }), ..Default::default() });
    for line in normalize_mini(rows) {
        menu = menu.child(match line {
            MiniRow::Bar => {
                let cell = |glyph: &'static rune::Icon, ink: Color| row().grow(1.0).w(0.0).h(20.0).center().child(icon(glyph, 12.0).color(ink));
                row()
                    .key(format!("{key}-bar"))
                    .w_full()
                    .h(24.0)
                    .px(2.0)
                    .center_y()
                    .radius(6.0)
                    .fill(k.alpha(k.c.text_accent, if k.dark { 0.16 } else { 0.08 }))
                    .border(1.0, k.alpha(k.c.text_accent, if k.dark { 0.28 } else { 0.18 }))
                    .child(cell(&icons::M_CUT, k.c.icon_base))
                    .child(cell(&icons::M_COPY, k.c.icon_base))
                    .child(cell(&icons::M_PASTE, k.c.icon_base))
                    .child(cell(&icons::M_RENAME, k.c.icon_base))
                    .child(cell(&icons::M_DELETE, k.c.danger.fg))
            }
            MiniRow::Sep => row().w_full().px(4.0).py(3.0).child(el().w_full().h(1.0).fill(k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.07 }))),
            MiniRow::Item { id, glyph, label, keys, sub, danger } => {
                let ink = if danger { k.c.danger.fg } else { k.c.text_base };
                let mut item = row()
                    .key(format!("{key}-{id}"))
                    .w_full()
                    .h(20.0)
                    .px(6.0)
                    .gap(7.0)
                    .center_y()
                    .child(icon(glyph, 12.0).color(if danger { k.c.danger.fg } else { k.c.icon_muted }))
                    .child(text(label.to_string()).font(k.ty.text_xsmall).color(ink).truncate().grow(1.0).w(0.0).min_w(0.0));
                if sub {
                    item = item.child(icon(&icons::CHEVRON, 10.0).color(k.c.icon_muted));
                } else if !keys.is_empty() {
                    item = item.child(text(keys.to_string()).font(k.ty.caption()).color(k.c.text_muted));
                }
                item
            }
        });
    }
    menu
}

/// The miniature [`mini_menu`] of the menu over a file as `cm` sets it, as the real one in
/// [`context`] builds it for one file (an archive) on this PC.
pub(crate) fn ctx_preview_file(cm: &crate::settings::ContextMenuConfig) -> Vec<MiniRow> {
    use crate::settings::ContextMenuStyle;
    let mut rows = Vec::new();
    if cm.style == ContextMenuStyle::Compact {
        rows.extend([MiniRow::Bar, MiniRow::Sep]);
    }
    rows.push(MiniRow::item("open", &icons::M_OPEN, Act::Open.label(), "Enter"));
    if cm.style == ContextMenuStyle::Classic {
        rows.extend([
            MiniRow::Sep,
            MiniRow::item("cut", &icons::M_CUT, Act::Cut.label(), "Ctrl+X"),
            MiniRow::item("copy", &icons::M_COPY, Act::Copy.label(), "Ctrl+C"),
            MiniRow::item("rename", &icons::M_RENAME, Act::Rename.label(), "F2"),
            MiniRow::danger("delete", &icons::M_DELETE, Act::Delete.label(), "Del"),
        ]);
    }
    rows.push(MiniRow::Sep);
    if cm.show_duplicate {
        rows.push(MiniRow::item("duplicate", &icons::M_DUPLICATE, Act::Duplicate.label(), "Ctrl+Shift+D"));
    }
    if cm.show_copy_path {
        rows.push(MiniRow::item("copy-path", &icons::M_COPY_PATH, Act::CopyPath.label(), "Ctrl+Shift+C"));
    }
    if cm.show_compare {
        rows.push(MiniRow::item("compare", &icons::SYNC_COMPARE, Act::Compare.label(), ""));
    }
    rows.push(MiniRow::Sep);
    if cm.show_archives {
        rows.push(MiniRow::sub("extract", &icons::M_EXTRACT, t!("actions.extract")));
    }
    // Over a file, Mais ações holds Novo, Mostrar no gerenciador, the selection's two and
    // Atualizar; one alone shows in the menu itself.
    let more = usize::from(cm.show_new_on_items) + usize::from(cm.show_reveal) + 2 * usize::from(cm.show_selection_tools) + usize::from(cm.show_refresh);
    rows.push(MiniRow::Sep);
    if more > 1 {
        rows.push(MiniRow::sub("more", &icons::M_MORE, t!("ui.more_actions")));
    } else if cm.show_new_on_items {
        rows.push(MiniRow::sub("new", &icons::M_NEW_PLUS, t!("ui.new")));
    } else if cm.show_reveal {
        rows.push(MiniRow::item("reveal", &icons::M_REVEAL, Act::RevealInOs.label(), ""));
    } else if cm.show_refresh {
        rows.push(MiniRow::item("refresh", &icons::M_REFRESH, Act::Refresh.label(), "F5"));
    }
    if cm.show_properties {
        rows.extend([MiniRow::Sep, MiniRow::item("properties", &icons::M_PROPERTIES, Act::Properties.label(), "Alt+Enter")]);
    }
    rows
}

/// The miniature [`mini_menu`] of the menu over a local folder's empty space as `cm` sets it,
/// as the real one in [`context`] builds it.
pub(crate) fn ctx_preview_empty(cm: &crate::settings::ContextMenuConfig) -> Vec<MiniRow> {
    let mut rows = vec![MiniRow::item("paste", &icons::M_PASTE, Act::Paste.label(), "Ctrl+V")];
    if cm.show_new {
        rows.push(MiniRow::sub("new", &icons::M_NEW_PLUS, t!("ui.new")));
    }
    rows.push(MiniRow::Sep);
    if cm.show_sort {
        rows.push(MiniRow::sub("sort", &icons::M_SORT, t!("ui.sort_by")));
    }
    if cm.show_refresh {
        rows.push(MiniRow::item("refresh", &icons::M_REFRESH, Act::Refresh.label(), "F5"));
    }
    rows.push(MiniRow::Sep);
    if cm.show_pin {
        rows.push(MiniRow::item("pin", &icons::M_PIN, Act::PinFolder.label(), ""));
    }
    if cm.show_copy_path {
        rows.push(MiniRow::item("copy-path", &icons::M_COPY_PATH, Act::CopyPath.label(), "Ctrl+Shift+C"));
    }
    rows.push(MiniRow::Sep);
    if cm.show_selection_tools {
        rows.push(MiniRow::item("select-all", &icons::M_SELECT_ALL, Act::SelectAll.label(), "Ctrl+A"));
        rows.push(MiniRow::item("invert", &icons::M_INVERT_SEL, Act::InvertSelection.label(), ""));
    }
    rows.push(MiniRow::Sep);
    if cm.show_terminal {
        rows.push(MiniRow::item("terminal", &icons::M_TERMINAL, Act::OpenInTerminal.label(), ""));
    }
    if cm.show_reveal {
        rows.push(MiniRow::item("reveal", &icons::M_REVEAL, Act::RevealInOs.label(), ""));
    }
    if cm.show_properties {
        rows.extend([MiniRow::Sep, MiniRow::item("properties", &icons::M_PROPERTIES, Act::Properties.label(), "Alt+Enter")]);
    }
    rows
}

/// A card of Opções › Menu de contexto choosing the menu's style: a miniature of the menu in
/// that style in a well, its name and what sets it apart; the chosen one in the accent's line
/// and tint, with a check. Keyed `opt-ctx-style-{style:?}`.
fn ctx_style_card(k: &Kit, style: crate::settings::ContextMenuStyle, chosen: bool) -> El {
    use crate::settings::ContextMenuStyle;
    let (title, about, rows) = match style {
        ContextMenuStyle::Compact => (
            t!("ui.ctx_card_compact"),
            t!("ui.ctx_card_compact_desc"),
            vec![
                MiniRow::Bar,
                MiniRow::Sep,
                MiniRow::item("open", &icons::M_OPEN, Act::Open.label(), ""),
                MiniRow::sub("extract", &icons::M_EXTRACT, t!("actions.extract")),
                MiniRow::sub("more", &icons::M_MORE, t!("ui.more_actions")),
                MiniRow::Sep,
                MiniRow::item("properties", &icons::M_PROPERTIES, Act::Properties.label(), ""),
            ],
        ),
        ContextMenuStyle::Classic => (
            t!("ui.ctx_card_classic"),
            t!("ui.ctx_card_classic_desc"),
            vec![
                MiniRow::item("open", &icons::M_OPEN, Act::Open.label(), ""),
                MiniRow::Sep,
                MiniRow::item("cut", &icons::M_CUT, Act::Cut.label(), "Ctrl+X"),
                MiniRow::item("copy", &icons::M_COPY, Act::Copy.label(), "Ctrl+C"),
                MiniRow::item("rename", &icons::M_RENAME, Act::Rename.label(), "F2"),
                MiniRow::danger("delete", &icons::M_DELETE, Act::Delete.label(), "Del"),
            ],
        ),
    };
    let key = format!("opt-ctx-style-{style:?}");
    let well = col()
        .w_full()
        .h(150.0)
        .px(16.0)
        .pt(14.0)
        .radius(7.0)
        .clip_rounded(7.0)
        .fill(opt_page_color(k))
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.05 }))
        .child(mini_menu(k, &format!("{key}-mini"), rows));
    let mut name = row().w_full().gap(6.0).center_y().child(text(title.to_string()).font(k.ty.text_small_medium).color(k.c.text_base).truncate().grow(1.0).w(0.0).min_w(0.0));
    if chosen {
        name = name.child(icon(&icons::M_CHECK_CIRCLE, 15.0).color(k.c.text_accent));
    }
    let mut card = col()
        .key(key)
        .role("button")
        .label(title.to_string())
        .checked(chosen)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .w(0.0)
        .grow(1.0)
        .px(10.0)
        .pt(10.0)
        .pb(12.0)
        .gap(10.0)
        .radius(10.0)
        .fill(if chosen { k.alpha(k.c.text_accent, if k.dark { 0.12 } else { 0.06 }) } else { k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.04 }) })
        .border(if chosen { 1.5 } else { 1.0 }, if chosen { k.c.text_accent } else { k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.07 }) })
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| change_settings(s, |c| c.context_menu.style = style))
        .child(well)
        .child(col().w_full().px(4.0).gap(2.0).child(name).child(text(about.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().w_full().min_w(0.0)));
    if !chosen {
        card = card.hover(k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.07 }));
    }
    card
}

/// Opens the Opções menu hanging from the field `key`, or closes it if it is the one open.
fn toggle_opt_menu(s: &mut State, key: &'static str) {
    if let Some(Dialog::Options(opt)) = &mut s.dialog {
        opt.menu = if opt.menu == Some(key) { None } else { Some(key) };
    }
}

/// Closes the Opções menu open, if any.
fn close_opt_menu(s: &mut State) {
    if let Some(Dialog::Options(opt)) = &mut s.dialog {
        opt.menu = None;
    }
}


/// An Opções menu's choices among a few: [`Dropdown::new`] the menu's own, as an Opções page
/// keeps them (one open at a time, by its key).
pub(super) fn opt_dropdown(k: &Kit, key: &'static str, title: &str, open: bool, choices: Vec<OptChoice>, menus: &mut Vec<El>) -> El {
    Dropdown::new(key, title, open, choices, move |s| toggle_opt_menu(s, key), close_opt_menu).build(k, menus)
}


/// The interface's language as a list, which holds any number of them: Automatic, then each
/// language the app has, in its own words.
fn language_pick(current: crate::settings::Language, open: bool, window_h: Option<f32>, k: &Kit, layer: &mut Vec<El>) -> El {
    use crate::settings::Language;
    fn set_open(s: &mut State, open: impl FnOnce(bool) -> bool) {
        if let Some(Dialog::Options(opt)) = &mut s.dialog {
            opt.language_open = open(opt.language_open);
        }
    }
    let labels: Vec<&str> = Language::all().map(Language::label).collect();
    crate::sync_ui::Pick::new("language", &labels)
        .label(t!("ui.language"))
        .width(220.0)
        // Room above or below the field in a short window too.
        .max_height(window_h.map_or(330.0, |h| (h * 0.4).clamp(150.0, 330.0)))
        .appearance(rune_kit::SelectAppearance::Field)
        .current(Some(current.label()))
        .open(open)
        .on_toggle(|s: &mut State| set_open(s, |open| !open))
        .on_close(|s: &mut State| set_open(s, |_| false))
        .on_choose(|s: &mut State, label, _| {
            set_open(s, |_| false);
            if let Some(l) = Language::all().find(|l| l.label() == label) {
                change_settings(s, |c| c.language = l);
                l.apply();
                crate::tray::refresh_menu(s);
            }
        })
        .build(k, layer)
}

fn opt_custom_path(s: &mut State) -> &mut rune::TextEdit {
    match &mut s.dialog {
        Some(Dialog::Options(opt)) => &mut opt.custom_extractor_path,
        _ => &mut s.name_edit,
    }
}

fn opt_custom_here_args(s: &mut State) -> &mut rune::TextEdit {
    match &mut s.dialog {
        Some(Dialog::Options(opt)) => &mut opt.custom_extractor_here_args,
        _ => &mut s.name_edit,
    }
}

fn opt_custom_folder_args(s: &mut State) -> &mut rune::TextEdit {
    match &mut s.dialog {
        Some(Dialog::Options(opt)) => &mut opt.custom_extractor_folder_args,
        _ => &mut s.name_edit,
    }
}

pub(super) fn options_dialog(s: &State, k: &Kit, opt: &crate::settings::OptionsView, window: Option<[f32; 2]>, backdrop: bool, backdrop_supported: bool, layer: &mut Vec<El>) {
    let window_h = window.map(|w| w[1]);
    let [width, height] = options_size(window);
    use crate::settings::{ArchiveExtractor, OptionsTab, Settings, TextFont, TextRender, Theme, at_once};
    let st = &s.settings;

    // Down the left, as the reference's: Voltar, Pesquisar opções, the sections it finds, and
    // Restaurar padrões under them.
    let found = found_tabs(&opt.search.text);
    let mut sections = col().key("opt-sections").w_full().gap(2.0);
    if found.is_empty() {
        sections = sections.child(
            row().w_full().px(10.0).py(8.0).child(text(t!("ui.no_option_found")).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0)),
        );
    }
    for tab in found {
        let on = opt.tab == tab;
        let mut item = opt_nav_item(k, format!("opt-tab-{tab:?}"), tab.label(), Some(tab.icon()), on)
            .role("tab")
            .label(tab.label())
            .checked(on)
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            // The page shows at once, as a rule's settings do in the rule editor.
            .on_press(move |s: &mut State, tx: &mut Tx| {
                tx.instant();
                set_options_tab(s, tab);
            });
        if tab == OptionsTab::Logs && !opt.log_lines.is_empty() {
            item = item.child(
                row()
                    .h(16.0)
                    .px(5.0)
                    .center()
                    .radius(8.0)
                    .fill(k.alpha(k.c.text_base, 0.08))
                    .child(text(opt.log_lines.len().to_string()).font(k.ty.caption()).color(k.c.text_muted)),
            );
        }
        sections = sections.child(item);
    }
    // The panel takes the whole column, top to bottom and edge to edge.
    let back = row()
        .key("opt-back")
        .role("button")
        .label(t!("common.back"))
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .radius(k.radius.md)
        .instant_changes()
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .cursor(Cursor::Pointer)
        .hover_fill(k.alpha(k.c.text_base, 0.05))
        .on_press(close)
        .child(icon(&icons::BACK, 16.0).color(k.c.icon_muted))
        .child(text(t!("common.back")).font(k.ty.text_small).color(k.c.text_muted));
    let mut search = rune_kit::TextInput::new(&opt.search)
        .plain()
        .width(None)
        .height(28.0)
        .label(t!("ui.search_options"))
        .leading_icon(&icons::SEARCH)
        .placeholder(t!("ui.search_options"))
        .on_edit(|s: &mut State| match &mut s.dialog {
            Some(Dialog::Options(opt)) => &mut opt.search,
            _ => &mut s.name_edit,
        })
        // The page shown is always one the search finds.
        .on_change(|s: &mut State, _: &mut Tx| {
            let Some(Dialog::Options(opt)) = &s.dialog else { return };
            let found = found_tabs(&opt.search.text);
            if let Some(&first) = found.first()
                && !found.contains(&opt.tab)
            {
                set_options_tab(s, first);
            }
        });
    if !opt.search.text.is_empty() {
        search = search.clear_button().on_action(|s: &mut State, _: &mut Tx| {
            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                opt.search = rune::TextEdit::new("");
                opt.search.focused = true;
            }
        });
    }
    let search = row()
        .key("opt-search")
        .w_full()
        .h(30.0)
        .pl(2.0)
        .center_y()
        .radius(k.radius.md)
        .fill(rune::oklch(if k.dark { 0.2002 } else { 0.9491 }, 0.0, 0.0))
        .border(1.0, rune::oklch(if k.dark { 0.2645 } else { 0.8234 }, 0.0, 0.0))
        .child(search.build(k));
    let mut nav = col()
        .key("opt-sidebar")
        .w(220.0)
        .h_full()
        .px(6.0)
        .pt(10.0)
        .pb(8.0)
        .gap(2.0)
        .fill(opt_nav_fill(k))
        .border_sides([0.0, 1.0, 0.0, 0.0], opt_line(k))
        .child(back)
        .child(col().w_full().px(2.0).pt(4.0).pb(10.0).child(search))
        .child(sections);

    let modified = *st != Settings::default();
    nav = nav.child(el().grow(1.0)).child(
        Button::new(t!("ui.restore_defaults"))
            .variant(ButtonVariant::Neutral)
            .disabled(!modified)
            .on_press(reset_settings)
            .build(k).cursor(Cursor::Pointer)
            .key("reset-options"),
    );

    // The cards and rows the pages are made of.
    let card_box = |key: &'static str| opt_card(k, key);
    let divider = || opt_divider(k);
    let switch_row = |key: &'static str, title: &str, desc: &str, badge: Option<(&str, rune_kit::BadgeVariant)>, on: bool, toggle: fn(&mut State)| {
        opt_switch_row(k, key, title, desc, badge, on, toggle)
    };
    let control_row = |key: &'static str, title: &str, desc: &str, control: El| opt_control_row(k, key, title, desc, control);

    // The menus open over the page; the dialog draws them over itself.
    let mut menus: Vec<El> = Vec::new();
    let menu_open = |key: &str| opt.menu == Some(key);
    // The language list goes over the dialog, so after it.
    let language = language_pick(st.language, opt.language_open, window_h, k, &mut menus);

    // Right tab content.
    let page: El = match opt.tab {
        OptionsTab::General => {
            let themes = Theme::ALL
                .iter()
                .map(|&th| {
                    OptChoice::new(format!("th-{th:?}"), th.label(), st.theme == th, move |s: &mut State, tx: &mut Tx| {
                        change_settings(s, |c| c.theme = th);
                        if s.settings.mica || s.acrylic {
                            tx.set_color_scheme(th.color_scheme());
                        }
                    })
                })
                .collect();
            let theme_title = t!("ui.app_theme");
            let theme_menu = opt_dropdown(k, "theme", theme_title, menu_open("theme"), themes, &mut menus);
            let fonts = TextFont::ALL
                .iter()
                .map(|&f| {
                    OptChoice::new(format!("font-{f:?}"), f.label(), st.font == f, move |s: &mut State, tx: &mut Tx| {
                        change_settings(s, |c| c.font = f);
                        let (sans, mono) = f.families();
                        tx.set_font_families(sans, mono);
                    })
                })
                .collect();
            let font_title = t!("ui.interface_font");
            let font_menu = opt_dropdown(k, "font", font_title, menu_open("font"), fonts, &mut menus);

            let font_desc = if cfg!(windows) {
                t!("ui.uses_windows_own_font_segoe")
            } else if cfg!(target_os = "macos") {
                t!("ui.uses_macoss_own_font_san")
            } else {
                t!("ui.uses_the_systems_own_font")
            };

            let appearance = card_box("card-theme")
                .child(control_row(
                    "row-theme",
                    theme_title,
                    t!("ui.choose_how_the_windows_look"),
                    theme_menu,
                ))
                .child(divider())
                .child(control_row("row-font", font_title, font_desc, font_menu))
                .child(divider())
                .child(control_row("row-language", t!("ui.language"), t!("ui.automatic_follows_the_systems_language"), language));

            // Ao iniciar e fechar: opening at login, and the tray. The tray rows show on Windows
            // only (see `tray::close_to_tray`): only the first row elsewhere.
            let login_desc = if s.login_item_error {
                t!("ui.couldnt_change_it_the_system")
            } else if s.login_item == Some(rune::LoginItemStatus::RequiresApproval) {
                t!("ui.turned_off_in_the_systems")
            } else {
                t!("ui.open_explorer_opens_by_itself")
            };
            let mut startup_card = card_box("card-startup").child(switch_row(
                "opt-open-at-login",
                t!("ui.open_with_the_system"),
                login_desc,
                None,
                crate::settings::login_shown(s),
                |s| {
                    let on = !crate::settings::login_shown(s);
                    crate::settings::set_open_at_login(s, on);
                },
            ));
            // The tray rows on Windows only (see `tray::close_to_tray`).
            if cfg!(windows) {
                startup_card = startup_card
                    .child(divider())
                    .child(switch_row(
                        "opt-start-in-tray",
                        t!("ui.open_minimized_in_the_tray"),
                        t!("ui.only_when_it_opens_with"),
                        None,
                        st.start_in_tray,
                        |s| change_settings(s, |c| c.start_in_tray = !c.start_in_tray),
                    ))
                    .child(divider())
                    .child(switch_row(
                        "opt-close-to-tray",
                        t!("ui.closing_the_window_keeps_the"),
                        t!("ui.the_tray_icon_brings_the"),
                        None,
                        st.close_to_tray,
                        |s| change_settings(s, |c| c.close_to_tray = !c.close_to_tray),
                    ));
            }

            let purge_badge = st.skip_recycle_bin.then_some((t!("ui.permanent"), rune_kit::BadgeVariant::Accent));
            let auto_tool = crate::archive::auto_detected_label(&opt.detected_extractors);
            let mut ext_choices = vec![OptChoice::new(
                "ext-Auto".into(),
                tr!("settings.extractor_auto", tool = auto_tool),
                st.archive_extractor == ArchiveExtractor::Auto,
                |s: &mut State, _: &mut Tx| change_settings(s, |c| c.archive_extractor = ArchiveExtractor::Auto),
            )];
            for kind in ArchiveExtractor::KNOWN_TOOLS {
                if opt.detected_extractors.iter().any(|d| d.kind == kind) || st.archive_extractor == kind {
                    ext_choices.push(OptChoice::new(
                        format!("ext-{kind:?}"),
                        kind.display_name(),
                        st.archive_extractor == kind,
                        move |s: &mut State, _: &mut Tx| change_settings(s, |c| c.archive_extractor = kind),
                    ));
                }
            }
            ext_choices.push(OptChoice::new(
                "ext-System".into(),
                ArchiveExtractor::System.display_name(),
                st.archive_extractor == ArchiveExtractor::System,
                |s: &mut State, _: &mut Tx| change_settings(s, |c| c.archive_extractor = ArchiveExtractor::System),
            ));
            ext_choices.push(OptChoice::new(
                "ext-Custom".into(),
                ArchiveExtractor::Custom.display_name(),
                st.archive_extractor == ArchiveExtractor::Custom,
                |s: &mut State, _: &mut Tx| change_settings(s, |c| c.archive_extractor = ArchiveExtractor::Custom),
            ));
            let ext_title = t!("ui.archive_extractor");
            let ext_menu = opt_dropdown(k, "archive-extractor", ext_title, menu_open("archive-extractor"), ext_choices, &mut menus);
            let mut files_card = card_box("card-files")
                .child(switch_row(
                    "opt-hidden",
                    t!("ui.show_hidden_files"),
                    t!("ui.shows_hidden_system_files_and"),
                    None,
                    st.show_hidden,
                    toggle_show_hidden,
                ))
                .child(divider())
                .child(switch_row(
                    "opt-skip-trash",
                    t!("ui.dont_move_local_files_to"),
                    t!("ui.deletes_items_on_this_pc"),
                    purge_badge,
                    st.skip_recycle_bin,
                    |s| change_settings(s, |c| c.skip_recycle_bin = !c.skip_recycle_bin),
                ))
                .child(divider())
                .child(opt_icon_control_row(k, "row-archive-extractor", &icons::M_EXTRACT, ext_title, t!("ui.archive_extractor_desc"), ext_menu));
            if st.archive_extractor == ArchiveExtractor::Custom {
                let path_input = rune_kit::TextInput::new(&opt.custom_extractor_path)
                    .width(None)
                    .label(t!("ui.custom_extractor_path"))
                    .placeholder(t!("ui.custom_extractor_path_hint"))
                    .on_edit(opt_custom_path)
                    .on_change(|s: &mut State, _: &mut Tx| {
                        let v = opt_custom_path(s).text.clone();
                        change_settings(s, |c| c.custom_extractor_path = v);
                    })
                    .build(k);
                let browse_btn = Button::new(t!("ui.browse"))
                    .variant(ButtonVariant::Neutral)
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        let dir = {
                            let raw = s.settings.custom_extractor_path.trim().trim_matches('"');
                            if raw.is_empty() {
                                None
                            } else {
                                Path::new(raw).parent().filter(|p| p.is_dir()).map(Path::to_path_buf)
                            }
                        };
                        let mut options = rune::FileDialogOptions {
                            title: t!("ui.custom_extractor_browse_title").into(),
                            directory: dir,
                            ..Default::default()
                        };
                        if cfg!(windows) {
                            options = options.filter(t!("ui.executables_filter"), &["exe", "bat", "cmd"]);
                        }
                        tx.open_file(options, |s: &mut State, res, _| {
                            let Ok(Some(path)) = res else { return };
                            let value = path.display().to_string();
                            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                opt.custom_extractor_path = rune::TextEdit::new(value.clone());
                            }
                            change_settings(s, |c| c.custom_extractor_path = value);
                        });
                    })
                    .build(k)
                    .cursor(Cursor::Pointer)
                    .key("opt-custom-ext-browse");
                let path_control = row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(row().grow(1.0).w(0.0).min_w(0.0).child(path_input))
                    .child(browse_btn);
                let here_input = rune_kit::TextInput::new(&opt.custom_extractor_here_args)
                    .width(None)
                    .label(t!("ui.custom_extractor_here_args"))
                    .placeholder(r#"--extract-here "{archive}""#)
                    .on_edit(opt_custom_here_args)
                    .on_change(|s: &mut State, _: &mut Tx| {
                        let v = opt_custom_here_args(s).text.clone();
                        change_settings(s, |c| c.custom_extractor_here_args = v);
                    })
                    .build(k);
                let folder_input = rune_kit::TextInput::new(&opt.custom_extractor_folder_args)
                    .width(None)
                    .label(t!("ui.custom_extractor_folder_args"))
                    .placeholder(r#"x "{archive}" -o "{dest}""#)
                    .on_edit(opt_custom_folder_args)
                    .on_change(|s: &mut State, _: &mut Tx| {
                        let v = opt_custom_folder_args(s).text.clone();
                        change_settings(s, |c| c.custom_extractor_folder_args = v);
                    })
                    .build(k);
                let custom_row = |key: &'static str, label: &str, control: El| {
                    row()
                        .key(key)
                        .w_full()
                        .px(16.0)
                        .py(8.0)
                        .gap(12.0)
                        .center_y()
                        .child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_base).wrap().w(170.0).shrink().min_w(0.0))
                        .child(row().grow(1.0).w(0.0).min_w(0.0).child(control))
                };
                files_card = files_card
                    .child(divider())
                    .child(custom_row("row-custom-ext-path", t!("ui.custom_extractor_path"), path_control));
                if !st.custom_extractor_path.trim().is_empty() {
                    let exists = crate::archive::check_extract_available(st, &opt.detected_extractors).is_ok();
                    let (glyph, ink, msg) = if exists {
                        (&icons::M_CHECK_CIRCLE, tone(k, Tone::Green).0, t!("ui.custom_extractor_found"))
                    } else {
                        (&icons::M_ALERT_CIRCLE, k.c.danger.fg, t!("ui.custom_extractor_not_found"))
                    };
                    files_card = files_card.child(
                        row()
                            .key("row-custom-ext-status")
                            .w_full()
                            .pl(198.0)
                            .pr(16.0)
                            .pb(6.0)
                            .gap(6.0)
                            .center_y()
                            .child(icon(glyph, 13.0).color(ink))
                            .child(text(msg).font(k.ty.text_xsmall).color(ink).wrap().grow(1.0).min_w(0.0)),
                    );
                }
                files_card = files_card
                    .child(custom_row("row-custom-ext-here", t!("ui.custom_extractor_here_args"), here_input))
                    .child(custom_row("row-custom-ext-folder", t!("ui.custom_extractor_folder_args"), folder_input))
                    .child(
                        row()
                            .w_full()
                            .px(16.0)
                            .pb(10.0)
                            .child(
                                text(t!("ui.custom_extractor_args_hint"))
                                    .font(k.ty.text_xsmall)
                                    .color(k.c.text_muted)
                                    .wrap()
                                    .w_full()
                                    .min_w(0.0),
                            ),
                    );
            }

            let update_desc = if s.updater.checking {
                t!("ui.checking_github_for_new_versions").to_string()
            } else if let Some(rel) = &s.updater.release {
                if s.updater.is_ready() {
                    tr!("ui.version_version_downloaded_and_ready", version = rel.version)
                } else {
                    tr!("ui.new_version_version_available", version = rel.version)
                }
            } else if let Some(err) = &s.updater.check_error {
                err.clone()
            } else if s.updater.checked_once {
                t!("ui.youre_already_on_the_latest").to_string()
            } else {
                t!("ui.checks_official_releases_on_github").to_string()
            };
            let update_btn = if s.updater.release.is_some() {
                Button::new(if s.updater.is_ready() {
                    t!("ui.restart_to_update")
                } else {
                    t!("ui.view_update")
                })
                .variant(ButtonVariant::Submit)
                .on_press(actions::open_update_dialog)
                .build(k)
                .cursor(Cursor::Pointer)
                .key("opt-open-update")
            } else {
                Button::new(if s.updater.checking {
                    t!("ui.checking")
                } else {
                    t!("ui.check_for_updates")
                })
                .variant(ButtonVariant::Neutral)
                .disabled(s.updater.checking)
                .on_press(|s: &mut State| actions::check_updates(s, true))
                .build(k)
                .cursor(Cursor::Pointer)
                .key("opt-check-updates")
            };
            let version_title = tr!("ui.open_explorer_v_version", version = crate::updater::VERSION);
            let updates_card = card_box("card-updates")
                .child(switch_row(
                    "opt-auto-update",
                    t!("ui.update_automatically"),
                    t!("ui.downloads_new_versions_in_the"),
                    None,
                    st.auto_update,
                    |s| change_settings(s, |c| c.auto_update = !c.auto_update),
                ))
                .child(divider())
                .child(control_row("row-update-check", &version_title, &update_desc, update_btn));
            let licenses_btn = Button::new(t!("ui.view_licenses")).variant(ButtonVariant::Neutral).on_press(crate::licenses::open).build(k).cursor(Cursor::Pointer).key(crate::licenses::BUTTON);
            let about_card = card_box("card-about").child(control_row("row-licenses", t!("ui.third_party_licenses"), t!("ui.the_open_source_libraries_open"), licenses_btn));

            opt_page(k, "page-general", t!("common.general"))
                .child(opt_group(k, Some(t!("ui.appearance")), appearance, None))
                .child(opt_group(k, Some(t!("ui.on_start_and_close")), startup_card, None))
                .child(opt_group(k, Some(t!("ui.files")), files_card, None))
                .child(opt_group(k, Some(t!("ui.updates")), updates_card, None))
                .child(opt_group(k, Some(t!("ui.about")), about_card, None))
        }
        OptionsTab::ContextMenu => {
            use crate::settings::{ContextMenuConfig, ContextMenuStyle};
            let cm = &st.context_menu;
            let reset_btn = Button::new(t!("ui.ctx_reset_btn"))
                .variant(ButtonVariant::Neutral)
                .disabled(cm.is_default())
                .on_press(|s: &mut State| change_settings(s, |c| c.context_menu = ContextMenuConfig::default()))
                .build(k)
                .cursor(Cursor::Pointer)
                .key("opt-ctx-reset");
            // The style as two cards side by side, each showing the menu it gives.
            let mut styles = row().key("opt-ctx-styles").role("group").label(t!("ui.ctx_style")).w_full().gap(12.0);
            for style in ContextMenuStyle::ALL {
                styles = styles.child(ctx_style_card(k, style, cm.style == style));
            }
            // The menu over a file and over empty space as the style and the switches below
            // make it, drawn again at each change.
            let preview_side = |key: &str, label: &str, rows: Vec<MiniRow>| {
                col()
                    .w(0.0)
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(8.0)
                    .child(row().w_full().px(2.0).child(text(label.to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_muted).truncate().w_full().min_w(0.0)))
                    .child(mini_menu(k, key, rows))
            };
            let preview_card = opt_surface(k, row().key("card-ctx-preview").w_full().px(16.0).pt(12.0).pb(16.0).gap(16.0))
                .child(preview_side("ctx-pv-file", t!("ui.ctx_preview_file"), ctx_preview_file(cm)))
                .child(preview_side("ctx-pv-empty", t!("ui.ctx_preview_empty"), ctx_preview_empty(cm)));

            let on_items = t!("ui.ctx_scope_items");
            let on_empty = t!("ui.ctx_scope_empty");
            let both = t!("ui.ctx_scope_both");
            type CtxToggle = (&'static str, &'static Icon, &'static str, &'static str, &'static str, fn(&mut ContextMenuConfig) -> &mut bool);
            let ctx_card = |card_key: &'static str, rows: &[CtxToggle]| {
                let mut card = card_box(card_key);
                for (i, &(key, glyph, title, scope, desc, field)) in rows.iter().enumerate() {
                    if i > 0 {
                        card = card.child(opt_icon_divider(k));
                    }
                    let mut cm_copy = *cm;
                    let on = *field(&mut cm_copy);
                    card = card.child(opt_icon_switch_row(k, key, glyph, title, scope, desc, on, move |s| {
                        change_settings(s, |c| {
                            let flag = field(&mut c.context_menu);
                            *flag = !*flag;
                        });
                    }));
                }
                card
            };
            let creation_card = ctx_card("card-ctx-creation", &[
                ("opt-ctx-new", &icons::M_NEW_PLUS, t!("ui.ctx_new"), on_empty, t!("ui.ctx_new_desc"), |c| &mut c.show_new),
                ("opt-ctx-new-items", &icons::M_NEW_PLUS, t!("ui.ctx_new_on_items"), on_items, t!("ui.ctx_new_on_items_desc"), |c| &mut c.show_new_on_items),
                ("opt-ctx-new-tab", &icons::M_NEW_TAB, t!("ui.ctx_open_in_new_tab"), t!("ui.ctx_scope_folders"), t!("ui.ctx_open_in_new_tab_desc"), |c| &mut c.show_open_in_new_tab),
                ("opt-ctx-pin", &icons::M_PIN, t!("ui.ctx_pin"), both, t!("ui.ctx_pin_desc"), |c| &mut c.show_pin),
            ]);
            let files_card = ctx_card("card-ctx-files", &[
                ("opt-ctx-duplicate", &icons::M_DUPLICATE, t!("ui.ctx_duplicate"), on_items, t!("ui.ctx_duplicate_desc"), |c| &mut c.show_duplicate),
                ("opt-ctx-copy-path", &icons::M_COPY_PATH, t!("ui.ctx_copy_path"), both, t!("ui.ctx_copy_path_desc"), |c| &mut c.show_copy_path),
                ("opt-ctx-compare", &icons::SYNC_COMPARE, t!("ui.ctx_compare"), on_items, t!("ui.ctx_compare_desc"), |c| &mut c.show_compare),
                ("opt-ctx-archives", &icons::M_EXTRACT, t!("ui.ctx_archives"), t!("ui.ctx_scope_archives"), t!("ui.ctx_archives_desc"), |c| &mut c.show_archives),
            ]);
            let system_card = ctx_card("card-ctx-system", &[
                ("opt-ctx-sort", &icons::M_SORT, t!("ui.ctx_sort"), on_empty, t!("ui.ctx_sort_desc"), |c| &mut c.show_sort),
                ("opt-ctx-refresh", &icons::M_REFRESH, t!("ui.ctx_refresh"), both, t!("ui.ctx_refresh_desc"), |c| &mut c.show_refresh),
                ("opt-ctx-sel-tools", &icons::M_SELECT_ALL, t!("ui.ctx_selection_tools"), both, t!("ui.ctx_selection_tools_desc"), |c| &mut c.show_selection_tools),
                ("opt-ctx-terminal", &icons::M_TERMINAL, t!("ui.ctx_terminal"), both, t!("ui.ctx_terminal_desc"), |c| &mut c.show_terminal),
                ("opt-ctx-reveal", &icons::M_REVEAL, t!("ui.ctx_reveal"), both, t!("ui.ctx_reveal_desc"), |c| &mut c.show_reveal),
                ("opt-ctx-properties", &icons::M_PROPERTIES, t!("ui.ctx_properties"), both, t!("ui.ctx_properties_desc"), |c| &mut c.show_properties),
            ]);

            opt_page(k, "page-context-menu", t!("settings.context_menu"))
                .child(opt_icon_group(k, &icons::M_SLIDERS, t!("ui.ctx_group_layout"), Some(reset_btn), styles))
                .child(opt_icon_group(k, k.glyph.eye, t!("ui.ctx_group_preview"), None, preview_card))
                .child(opt_icon_group(k, &icons::M_NEW_PLUS, t!("ui.ctx_group_creation_nav"), None, creation_card))
                .child(opt_icon_group(k, &icons::M_COMPRESS, t!("ui.ctx_group_file_actions"), None, files_card))
                .child(opt_icon_group(k, &icons::M_TERMINAL, t!("ui.ctx_group_system_pane"), None, system_card))
        }
        OptionsTab::Animations => {
            let master_badge = Some(if st.animations {
                (t!("ui.on"), rune_kit::BadgeVariant::Accent)
            } else {
                (t!("ui.off"), rune_kit::BadgeVariant::Neutral)
            });
            let master_card = card_box("card-anim-master").child(switch_row(
                "opt-animations",
                t!("ui.enable_animations"),
                t!("ui.turns_all_fluid_interface_animations"),
                master_badge,
                st.animations,
                |s| change_settings(s, |c| c.animations = !c.animations),
            ));

            // The wheel isn't one of the animations the master switch turns off: its card never
            // dims with them.
            let wheels = crate::settings::WheelScroll::ALL
                .iter()
                .map(|&w| {
                    OptChoice::new(format!("wheel-{w:?}"), w.label(), st.wheel_scroll == w, move |s: &mut State, tx: &mut Tx| {
                        change_settings(s, |c| c.wheel_scroll = w);
                        w.apply(tx);
                    })
                })
                .collect();
            let wheel_title = t!("ui.mouse_wheel_scrolling");
            let wheel_menu = opt_dropdown(k, "wheel", wheel_title, menu_open("wheel"), wheels, &mut menus);
            let wheel_card = card_box("card-anim-wheel").child(control_row("row-wheel", wheel_title, t!("ui.how_a_list_glides_with_each"), wheel_menu));

            let effects_card = card_box("card-anim-effects")
                .opacity(if st.animations { 1.0 } else { 0.55 })
                .child(switch_row(
                    "opt-anim-hover",
                    t!("ui.fluid_hover_highlight"),
                    t!("ui.smoothly_glides_the_highlight_across"),
                    None,
                    st.animate_hover,
                    |s| change_settings(s, |c| c.animate_hover = !c.animate_hover),
                ))
                .child(divider())
                .child(switch_row(
                    "opt-anim-clipboard",
                    t!("ui.copy_cut_icon_animation_ctrl"),
                    t!("ui.gently_wiggles_icons_of_copied"),
                    None,
                    st.animate_clipboard,
                    |s| change_settings(s, |c| c.animate_clipboard = !c.animate_clipboard),
                ))
                .child(divider())
                .child(switch_row(
                    "opt-anim-zoom",
                    t!("ui.smooth_list_zoom_ctrl_scroll"),
                    t!("ui.fluidly_resizes_icons_rows_and"),
                    None,
                    st.animate_zoom,
                    |s| change_settings(s, |c| c.animate_zoom = !c.animate_zoom),
                ))
                .child(divider())
                .child(switch_row(
                    "opt-anim-selection",
                    t!("ui.smooth_selection_sort_tree_transitions"),
                    t!("ui.smooths_selection_highlights_including_keyboard"),
                    None,
                    st.animate_selection,
                    |s| change_settings(s, |c| c.animate_selection = !c.animate_selection),
                ));

            let visual_card = card_box("card-anim-visual").child(switch_row(
                "opt-zebra-stripes",
                t!("ui.alternating_row_stripes_zebra"),
                t!("ui.applies_a_subtle_alternating_background"),
                None,
                st.zebra_stripes,
                |s| change_settings(s, |c| c.zebra_stripes = !c.zebra_stripes),
            ));

            opt_page(k, "page-animations", t!("common.animations"))
                .child(opt_group(k, None, master_card, None))
                .child(opt_group(k, Some(t!("ui.scrolling")), wheel_card, None))
                .child(opt_group(k, Some(t!("ui.effects")), effects_card, None))
                .child(opt_group(k, Some(t!("ui.file_list")), visual_card, None))
        }
        OptionsTab::Experimental => {
            let banner = rune_kit::Callout::warning()
                .title("Experimental")
                .description(t!("ui.features_being_tried_out_and_advanced_options"))
                .description_font(k.ty.text_xsmall)
                .build(k)
                .key("exp-banner");

            let render_desc = if cfg!(windows) {
                t!("ui.switches_between_vector_smoothing_on")
            } else {
                t!("ui.this_system_uses_native_vector")
            };
            // Whether Mica shows now: Windows takes it only on some systems (Windows 11 22H2 or
            // later, a GPU drawing through DirectComposition), and Rune turns it off quietly when
            // it can't, so the row says so. While the window is promoting (reported supported) or
            // once Windows has shown it in this window, a frame without it is not a refusal.
            let seen = crate::MICA_SEEN.load(std::sync::atomic::Ordering::Relaxed);
            let (mica_badge, mica_note) = match (st.mica, backdrop, backdrop_supported) {
                (true, true, _) => (Some((t!("ui.on_badge"), rune_kit::BadgeVariant::Accent)), None),
                (true, false, false) if cfg!(windows) && !seen => (
                    Some((t!("ui.not_accepted_by_windows"), rune_kit::BadgeVariant::Subtle)),
                    Some(t!("ui.windows_didnt_turn_the_effect")),
                ),
                _ => (None, None),
            };
            let mica_desc = format!(
                "{}{}",
                t!("ui.a_windows_11_material_shows"),
                mica_note.unwrap_or_default()
            );
            // Which material, while the background is on: each one says what it shows.
            let material_desc = match st.material {
                crate::settings::Material::Mica => t!("ui.tints_the_window_lightly_with"),
                crate::settings::Material::MicaAlt => t!("ui.like_mica_with_the_wallpapers"),
                crate::settings::Material::Acrylic => t!("ui.blurs_what_lies_behind_the"),
            };
            let materials = crate::settings::Material::ALL
                .iter()
                .map(|&m| {
                    OptChoice::new(format!("material-{m:?}"), m.label(), st.material == m, move |s: &mut State, _: &mut Tx| {
                        change_settings(s, |c| c.material = m);
                    })
                })
                .collect();
            let material_title = t!("ui.effect");
            let material_menu = opt_dropdown(k, "material", material_title, menu_open("material"), materials, &mut menus);
            let material_row = control_row("row-material", material_title, material_desc, material_menu);
            let renders = TextRender::available()
                .iter()
                .map(|&r| {
                    OptChoice::new(format!("render-{r:?}"), r.label(), st.text_render == r, move |s: &mut State, tx: &mut Tx| {
                        change_settings(s, |c| c.text_render = r);
                        tx.set_font_smoothing(r.smoothing());
                    })
                })
                .collect();
            let render_title = t!("ui.text_sharpness_and_rendering");
            let render_menu = opt_dropdown(k, "render", render_title, menu_open("render"), renders, &mut menus);
            let exp_card = card_box("card-experimental")
                .child(control_row("row-render", render_title, render_desc, render_menu));
            let exp_card = if cfg!(windows) {
                exp_card
                    .child(divider())
                    .child(switch_row(
                        "opt-mica",
                        t!("ui.windows_11_translucent_background"),
                        &mica_desc,
                        mica_badge,
                        st.mica,
                        |s| change_settings(s, |c| c.mica = !c.mica),
                    ))
                    .child(if st.mica { divider() } else { el() })
                    .child(if st.mica { material_row } else { el() })
            } else {
                exp_card
            };
            let exp_card = exp_card
                .child(divider())
                .child(switch_row(
                    "opt-search-marker",
                    t!("ui.highlighter_on_search_results"),
                    t!("ui.marks_the_matched_letters_in"),
                    None,
                    st.search_marker,
                    |s| change_settings(s, |c| c.search_marker = !c.search_marker),
                ))
                .child(divider())
                .child(switch_row(
                    "opt-explorer-mode",
                    t!("ui.file_explorer_mode"),
                    t!("ui.tabs_sit_in_the_title_bar"),
                    None,
                    st.explorer_mode,
                    |s| change_settings(s, |c| c.explorer_mode = !c.explorer_mode),
                ));
            // On Windows, Acrylic is one of the effects above.
            let exp_card = if cfg!(windows) {
                exp_card
            } else {
                exp_card.child(divider()).child(switch_row(
                    "opt-acrylic",
                    t!("ui.acrylic_background"),
                    t!("ui.the_windows_background_and_the"),
                    None,
                    st.acrylic,
                    |s| change_settings(s, |c| c.acrylic = !c.acrylic),
                ))
            };
            // Rune does it only on Windows.
            let exp_card = if cfg!(windows) {
                exp_card.child(divider()).child(switch_row(
                    "opt-resize-sync",
                    t!("ui.resize_without_lag"),
                    t!("ui.dragging_the_windows_left_or"),
                    None,
                    st.resize_sync,
                    |s| change_settings(s, |c| c.resize_sync = !c.resize_sync),
                ))
            } else {
                exp_card
            };

            opt_page(k, "page-experimental", "Experimental").child(banner).child(opt_group(k, None, exp_card, None))
        }
        OptionsTab::Transfers => {
            let count_row = control_row;
            // Typed or stepped as the rule editor's numbers are.
            let most = i64::from(crate::settings::MAX_AT_ONCE);
            let uploads_label = t!("ui.simultaneous_uploads");
            let downloads_label = t!("ui.simultaneous_downloads");

            let concurrency = card_box("card-concurrency")
                .child(count_row(
                    "row-uploads",
                    uploads_label,
                    // The bounds kept on one line.
                    t!("ui.files_uploaded_at_the_same_time"),
                    number_field(k, "uploads", uploads_label, st.uploads.into(), 1, most, &opt.uploads, uploads_text, |s, n| {
                        change_settings(s, |c| c.uploads = at_once(n as i32))
                    }),
                ))
                .child(divider())
                .child(count_row(
                    "row-downloads",
                    downloads_label,
                    t!("ui.files_downloaded_at_the_same_time"),
                    number_field(k, "downloads", downloads_label, st.downloads.into(), 1, most, &opt.downloads, downloads_text, |s, n| {
                        change_settings(s, |c| c.downloads = at_once(n as i32))
                    }),
                ));

            let speed_card = card_box("card-segmented").child(switch_row(
                "opt-segmented",
                t!("ui.download_large_files_in_parallel"),
                t!("ui.splits_large_files_across_several"),
                Some(("≥ 64 MB", rune_kit::BadgeVariant::Subtle)),
                st.segmented_downloads,
                |s| change_settings(s, |c| c.segmented_downloads = !c.segmented_downloads),
            ));

            let queue_card = card_box("card-queue").child(switch_row(
                "opt-clear-done",
                t!("ui.clear_finished_automatically"),
                t!("ui.removes_transfers_from_the_queue"),
                None,
                st.clear_completed,
                toggle_clear_completed,
            ));

            let notify_card = card_box("card-notifications").child(switch_row(
                "opt-system-notifications",
                t!("notify.enable_notifications"),
                t!("notify.enable_notifications_desc"),
                None,
                st.system_notifications,
                |s| change_settings(s, |c| c.system_notifications = !c.system_notifications),
            ));

            let note = t!("ui.changes_to_simultaneous_transfers_and");

            opt_page(k, "page-transfers", t!("common.transfers"))
                .child(opt_group(k, Some(t!("ui.at_the_same_time")), concurrency, Some(note)).key("transfer-note"))
                .child(opt_group(k, Some(t!("ui.large_downloads")), speed_card, None))
                .child(opt_group(k, Some(t!("ui.queue")), queue_card, None))
                .child(opt_group(k, Some(t!("notify.group_label")), notify_card, None))
        }
        OptionsTab::Cache => cache_page(k, &opt.cache),
        OptionsTab::Plugins => plugins_page(s, k, opt, &mut menus),
        OptionsTab::Logs => {
            static EMPTY_LOG: std::sync::LazyLock<rune_kit::AnsiLog> = std::sync::LazyLock::new(rune_kit::AnsiLog::new);
            let query = opt.log_filter.text.trim();
            let matches = opt.log_ansi.find_matches(query, false);
            let active_idx = (!matches.is_empty()).then(|| opt.log_match_idx.min(matches.len() - 1));
            let active_pos = active_idx.map(|i| (matches[i].line, matches[i].range.start));
            let size_badge = if opt.log_bytes > 0 { format_size(opt.log_bytes) } else { t!("ui.empty").into() };

            let toggle_chip = |key: &'static str, label: &'static str, on: bool, flip: fn(&mut crate::settings::OptionsView)| {
                let fill = if on {
                    k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.12 })
                } else {
                    k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.04 })
                };
                let border = if on {
                    k.alpha(k.c.text_accent, if k.dark { 0.36 } else { 0.26 })
                } else {
                    k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 })
                };
                row()
                    .key(key)
                    .role("button")
                    .label(label)
                    .checked(on)
                    .focusable(true)
                    .focus_ring(2.0, 1.0, k.c.border_focus)
                    .h(24.0)
                    .px(9.0)
                    .center_y()
                    .radius(6.0)
                    .fill(fill)
                    .border(1.0, border)
                    .hover_fill(if on { fill } else { k.alpha(k.c.text_base, 0.08) })
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State| {
                        if let Some(Dialog::Options(opt)) = &mut s.dialog {
                            flip(opt);
                        }
                    })
                    .child(text(label).font(k.ty.text_xsmall_medium).color(if on { k.c.text_accent } else { k.c.text_muted }))
            };

            let copy_btn = rune_kit::CopyButton::on_press_tx(|s: &mut State, tx: &mut Tx| {
                let Some(Dialog::Options(opt)) = &s.dialog else { return };
                let log = opt.log_ansi.plain_text();
                let log = log.trim_end_matches('\n').to_owned();
                #[cfg(test)]
                {
                    s.last_copied = Some(log.clone());
                }
                tx.copy_then(log, |s: &mut State, result: Result<(), rune::CopyError>, tx: &mut Tx| match result {
                    Ok(()) => {
                        if let Some(Dialog::Options(opt)) = &mut s.dialog {
                            opt.log_copy.trigger_tx(rune_kit::CopyButton::DEFAULT_DURATION, tx);
                        }
                        s.status = t!("ui.log_copied_to_the_clipboard").into();
                    }
                    Err(rune::CopyError::Superseded) => {}
                    Err(e) => {
                        openexplorer_gdrive::log(&format!("copiar para a área de transferência: {e:?}"));
                        s.status = t!("actions.couldnt_copy_another_program_is").into();
                    }
                });
            })
            .show_label(true)
            .label(t!("common.copy"))
            .copied_label(t!("ui.copied"))
            .variant(ButtonVariant::Neutral)
            .disabled(opt.log_ansi.is_empty())
            .copied(opt.log_copy.is_copied())
            .build(k)
            .cursor(Cursor::Pointer)
            .key("log-copy");

            let tools = row()
                .key("log-tools")
                .w_full()
                .gap(6.0)
                .center_y()
                .child(opt_title(k, "Logs"))
                .child(rune_kit::Badge::new(size_badge).variant(rune_kit::BadgeVariant::Subtle).standard().build(k))
                .child(el().grow(1.0))
                .child(
                    Button::new(t!("common.refresh"))
                        .icon(&icons::REFRESH)
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut State| {
                            if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                opt.refresh_logs();
                            }
                        })
                        .build(k).cursor(Cursor::Pointer),
                )
                .child(copy_btn)
                .child(
                    Button::new(t!("ui.open_folder"))
                        .variant(ButtonVariant::Neutral)
                        .on_press(|s: &mut State| {
                            let dir = openexplorer_gdrive::local_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            if let Err(e) = crate::ops::open(&dir) {
                                crate::fail(s, e);
                            }
                        })
                        .build(k).cursor(Cursor::Pointer),
                )
                .child(
                    Button::new(t!("common.clear"))
                        .variant(ButtonVariant::Danger)
                        .disabled(opt.log_ansi.is_empty())
                        .on_press(|s: &mut State| match openexplorer_gdrive::clear_log() {
                            Ok(()) => {
                                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                                    opt.refresh_logs();
                                }
                                s.status = t!("ui.log_file_cleared").into();
                            }
                            Err(e) => crate::fail(s, e),
                        })
                        .build(k).cursor(Cursor::Pointer),
                );

            let mut find_bar = rune_kit::FindBar::new(&opt.log_filter)
                .appearance(rune_kit::FindBarAppearance::Inline)
                .boxed_input(true)
                .label(t!("ui.filter_log"))
                .placeholder(t!("ui.filter_log_entries_e_g"));
            if !query.is_empty() {
                find_bar = find_bar.matches(active_idx, matches.len());
            }
            let find_bar = find_bar
                .option(toggle_chip("log-toggle-numbers", t!("ui.log_line_numbers"), opt.log_line_numbers, |o| o.log_line_numbers = !o.log_line_numbers))
                .option(toggle_chip("log-toggle-wrap", t!("ui.log_wrap_lines"), opt.log_wrap, |o| o.log_wrap = !o.log_wrap))
                .on_edit(|s: &mut State| match &mut s.dialog {
                    Some(Dialog::Options(opt)) => &mut opt.log_filter,
                    _ => &mut s.name_edit,
                })
                .on_change(|s: &mut State, tx: &mut Tx| {
                    let Some(Dialog::Options(opt)) = &mut s.dialog else { return };
                    opt.log_match_idx = 0;
                    let q = opt.log_filter.text.trim();
                    if let Some(m) = opt.log_ansi.find_matches(q, false).first()
                        && let Some(key) = opt.log_ansi.row_key(m.line)
                    {
                        tx.scroll_into_view_in("log-box", key);
                    }
                })
                .on_step(|s: &mut State, forward: bool, tx: &mut Tx| {
                    let Some(Dialog::Options(opt)) = &mut s.dialog else { return };
                    let q = opt.log_filter.text.trim();
                    let found = opt.log_ansi.find_matches(q, false);
                    let count = found.len();
                    if count == 0 {
                        return;
                    }
                    let cur = opt.log_match_idx.min(count - 1);
                    let next = if forward { (cur + 1) % count } else { (cur + count - 1) % count };
                    opt.log_match_idx = next;
                    if let Some(key) = opt.log_ansi.row_key(found[next].line) {
                        tx.scroll_into_view_in("log-box", key);
                    }
                })
                .on_close(|s: &mut State, _: &mut Tx| {
                    if let Some(Dialog::Options(opt)) = &mut s.dialog {
                        opt.log_filter = rune::TextEdit::new("");
                        opt.log_match_idx = 0;
                    }
                })
                .build(k)
                .key("log-find");

            let viewer: El = if opt.log_ansi.is_empty() {
                opt_surface(k, col().key("log-empty").w_full().grow(1.0).center().padding(20.0))
                    .child(text(t!("ui.nothing_logged_in_openexplorer_log")).font(k.ty.text_small).color(k.c.text_muted).align(Align::Center))
            } else {
                rune_kit::LogView::new(|s: &State| match &s.dialog {
                    Some(Dialog::Options(opt)) => &opt.log_ansi,
                    _ => &EMPTY_LOG,
                })
                .line_numbers(opt.log_line_numbers)
                .wrap(opt.log_wrap)
                .stick_bottom(true)
                .search_query(query)
                .active_match_at(active_pos)
                .scroll_bar_styled(bar_style(k))
                .label("Logs")
                .build(s, k)
                .key("log-box")
            };

            col()
                .key("page-logs")
                .w_full()
                .h_full()
                .gap(12.0)
                .child(tools)
                .child(find_bar)
                .child(viewer)
        }
    };

    let main_scroll: El = if opt.tab == OptionsTab::Logs {
        col().key("opt-main-body").w_full().grow(1.0).min_h(0.0).px(28.0).pt(30.0).pb(16.0).child(page)
    } else {
        let page = col().key("opt-main-scroll").w_full().h_full().scroll(ScrollSpec { stick_bottom: opt.at_end }).child(col().w_full().px(28.0).pt(30.0).pb(28.0).child(page));
        crate::scrollbars::v_bar(k, "opt-main-scroll", page).w_full().grow(1.0)
    };

    let footer = row()
        .key("opt-footer")
        .w_full()
        .h(50.0)
        .px(16.0)
        .gap(8.0)
        .center_y()
        .justify_end()
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(Button::new(t!("common.done")).variant(ButtonVariant::Submit).on_press(close).build(k).cursor(Cursor::Pointer).default_button());

    let right_col = col().key("opt-right").grow(1.0).w(0.0).h_full().min_w(0.0).child(main_scroll).child(footer);
    let right_col = opt_page_fill(k, right_col);

    let mut body = row().key("opt-split").w_full().h(height).child(nav).child(right_col);
    // With a menu open, a press anywhere else in the dialog closes it and does nothing more.
    // The scrim lies inside the dialog: put among the menus, after the dialog, a press on it
    // went on to what lay under it (a section down the left).
    if opt.menu.is_some() {
        body = body.child(rune_kit::scrim("opt-menu-scrim", close_opt_menu));
    }

    // Without the kit's header, so the sections' panel and its line run from top to bottom.
    // Esc or a press outside with a menu open closes the menu.
    bare_modal(
        k,
        "options",
        t!("common.options"),
        width,
        body,
        |s: &mut State| match &mut s.dialog {
            Some(Dialog::Options(opt)) if opt.tab == OptionsTab::Plugins && opt.plugins.settings_dialog.is_some() => {
                opt.plugins.settings_dialog = None;
            }
            Some(Dialog::Options(opt)) if opt.tab == OptionsTab::Plugins && opt.plugins.perm_dialog.is_some() => {
                opt.plugins.perm_dialog = None;
            }
            Some(Dialog::Options(opt)) if opt.menu.is_some() => opt.menu = None,
            _ => close(s),
        },
        layer,
    );
    layer.extend(menus);
    if opt.tab == OptionsTab::Plugins
        && let Some(pd) = &opt.plugins.perm_dialog
    {
        let installing = matches!(
            &pd.target,
            crate::plugin_catalog::PermissionsTarget::CatalogInstall { entry }
                if s.plugin_catalog.installing.contains(&entry.id)
        );
        plugin_permissions_dialog(k, pd, installing, window_h, layer);
    }
    if opt.tab == OptionsTab::Plugins
        && let Some(sd) = &opt.plugins.settings_dialog
    {
        plugin_settings_dialog(k, sd, window_h, layer);
    }
}


/// The Opções sections that Pesquisar opções finds for `query`: those whose name, or the name of
/// one of their settings, holds it, whatever the case and accents. All of them for no query.
pub(crate) fn found_tabs(query: &str) -> Vec<crate::settings::OptionsTab> {
    use crate::settings::OptionsTab;
    let query = fold(query.trim());
    OptionsTab::ALL
        .into_iter()
        .filter(|&tab| query.is_empty() || std::iter::once(tab.label()).chain(tab_terms(tab).iter().copied()).any(|term| fold(term).contains(&query)))
        .collect()
}

/// `s` in lower case, without the accents Portuguese puts on its letters.
pub(crate) fn fold(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

/// The names of what an Opções section holds, as its page shows them: what Pesquisar opções
/// looks through besides the section's own name.
fn tab_terms(tab: crate::settings::OptionsTab) -> Vec<&'static str> {
    use crate::settings::OptionsTab;
    let mut terms = match tab {
        OptionsTab::General => vec![
            t!("ui.appearance"),
            t!("ui.app_theme"),
            t!("ui.interface_font"),
            t!("ui.language"),
            t!("ui.on_start_and_close"),
            t!("ui.open_with_the_system"),
            t!("ui.files"),
            t!("ui.show_hidden_files"),
            t!("ui.dont_move_local_files_to"),
            t!("ui.archive_extractor"),
            t!("ui.updates"),
            t!("ui.update_automatically"),
            t!("ui.check_for_updates"),
            t!("ui.about"),
            t!("ui.third_party_licenses"),
        ],
        OptionsTab::ContextMenu => vec![
            t!("ui.ctx_group_layout"),
            t!("ui.ctx_style"),
            t!("ui.ctx_card_compact"),
            t!("ui.ctx_card_classic"),
            t!("ui.ctx_group_preview"),
            t!("ui.ctx_reset_btn"),
            t!("ui.ctx_new"),
            t!("ui.ctx_new_on_items"),
            t!("ui.ctx_open_in_new_tab"),
            t!("ui.ctx_pin"),
            t!("ui.ctx_duplicate"),
            t!("ui.ctx_copy_path"),
            t!("ui.ctx_compare"),
            t!("ui.ctx_archives"),
            t!("ui.ctx_sort"),
            t!("ui.ctx_refresh"),
            t!("ui.ctx_selection_tools"),
            t!("ui.ctx_terminal"),
            t!("ui.ctx_reveal"),
            t!("ui.ctx_properties"),
        ],
        OptionsTab::Animations => vec![
            t!("ui.enable_animations"),
            t!("ui.scrolling"),
            t!("ui.mouse_wheel_scrolling"),
            t!("ui.effects"),
            t!("ui.fluid_hover_highlight"),
            t!("ui.copy_cut_icon_animation_ctrl"),
            t!("ui.smooth_list_zoom_ctrl_scroll"),
            t!("ui.smooth_selection_sort_tree_transitions"),
            t!("ui.file_list"),
            t!("ui.alternating_row_stripes_zebra"),
        ],
        OptionsTab::Transfers => vec![
            t!("ui.at_the_same_time"),
            t!("ui.simultaneous_uploads"),
            t!("ui.simultaneous_downloads"),
            t!("ui.large_downloads"),
            t!("ui.download_large_files_in_parallel"),
            t!("ui.queue"),
            t!("ui.clear_finished_automatically"),
            t!("notify.group_label"),
            t!("notify.enable_notifications"),
            t!("notify.enable_notifications_desc"),
        ],
        OptionsTab::Cache => vec![
            t!("ui.space_used_by_the_cache"),
            t!("ui.clear_cache"),
            t!("ui.google_drive_listings"),
            t!("ui.mega_accounts"),
            t!("ui.dropbox_accounts"),
            t!("ui.box_accounts"),
            t!("ui.backblaze_b2_listings"),
            t!("ui.onedrive_accounts"),
            t!("ui.telegram_accounts"),
            t!("ui.s3_accounts"),
            t!("ui.seafile_accounts"),
        ],
        OptionsTab::Plugins => vec![
            t!("plugins.installed_tab"),
            t!("plugins.catalog_tab"),
            t!("plugins.perm_btn"),
            t!("plugins.settings_btn"),
            t!("plugins.reload"),
            t!("plugins.refresh_catalog"),
            t!("ui.open_folder"),
        ],
        OptionsTab::Logs => vec![t!("ui.filter_log")],
        OptionsTab::Experimental => vec![
            t!("ui.text_sharpness_and_rendering"),
            t!("ui.highlighter_on_search_results"),
            t!("ui.file_explorer_mode"),
        ],
    };
    match tab {
        OptionsTab::General if cfg!(windows) => terms.extend([t!("ui.open_minimized_in_the_tray"), t!("ui.closing_the_window_keeps_the")]),
        OptionsTab::Experimental if cfg!(windows) => terms.extend([t!("ui.windows_11_translucent_background"), t!("ui.effect"), t!("ui.resize_without_lag")]),
        OptionsTab::Experimental => terms.push(t!("ui.acrylic_background")),
        _ => {}
    }
    terms
}

/// Opções › Cache: what each cache takes, and Limpar cache with its confirmation and what it
/// couldn't delete, drawn as the other pages are.
fn cache_page(k: &Kit, page: &crate::caches::Page) -> El {
    let usage = page.usage;
    let size = |n: Option<u64>| match n {
        Some(n) => format_size(n),
        None => t!("ui.measuring").into(),
    };
    let ink = |known: bool| if known { k.c.text_base } else { k.c.text_faint };
    let words = |title: &str, desc: String| opt_words(k, opt_row_title(k, title), &desc);
    let line = |key: &'static str, title: &str, desc: String, bytes: Option<u64>| {
        row().key(key).w_full().px(16.0).py(12.0).gap(16.0).center_y().child(words(title, desc)).child(text(size(bytes)).font(k.ty.text_small).color(ink(bytes.is_some())))
    };
    let divider = || opt_divider(k);

    let total_note = if page.clearing {
        t!("ui.clearing")
    } else if page.waiting != 0 && usage.is_some() {
        t!("ui.updating")
    } else {
        t!("ui.the_folders_below_added_up")
    };
    let total = row()
        .key("cache-total")
        .w_full()
        .px(16.0)
        .py(13.0)
        .gap(16.0)
        .center_y()
        .child(words(t!("ui.space_used_by_the_cache"), total_note.into()))
        .child(text(size(usage.map(crate::caches::Usage::total))).font(k.ty.body_medium).color(ink(usage.is_some())));

    let mut clear = Button::new(if page.clearing { t!("ui.clearing") } else { t!("ui.clear_cache") })
        .variant(ButtonVariant::Danger)
        .disabled(page.clearing || usage.is_some_and(|u| u.total() == 0));
    if !page.clearing {
        clear = clear.on_press(|s: &mut State| crate::caches::confirm(s, true));
    }
    let actions = row()
        .key("cache-actions")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(16.0)
        .center_y()
        .child(
            text(t!("ui.accounts_sessions_and_settings_arent"))
                .font(k.ty.text_xsmall)
                .color(k.c.text_muted)
                .wrap()
                .grow(1.0)
                .w(0.0)
                .min_w(0.0),
        )
        .child(clear.build(k).cursor(Cursor::Pointer).key("cache-clear"));

    let card = opt_card(k, "card-cache")
        .child(total)
        .child(divider())
        .child(line("cache-drive", t!("ui.google_drive_listings"), crate::cache::root().display().to_string(), usage.map(|u| u.drive)))
        .child(divider())
        .child(line("cache-mega", t!("ui.mega_accounts"), openexplorer_mega::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.mega)))
        .child(divider())
        .child(line("cache-dropbox", t!("ui.dropbox_accounts"), openexplorer_dropbox::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.dropbox)))
        .child(divider())
        .child(line("cache-box", t!("ui.box_accounts"), openexplorer_box::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.box_cloud)))
        .child(divider())
        .child(line("cache-b2", t!("ui.backblaze_b2_listings"), openexplorer_b2::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.b2)))
        .child(divider())
        .child(line("cache-onedrive", t!("ui.onedrive_accounts"), openexplorer_onedrive::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.onedrive)))
        .child(divider())
        .child(line("cache-telegram", t!("ui.telegram_accounts"), openexplorer_telegram::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.telegram)))
        .child(divider())
        .child(line("cache-s3", t!("ui.s3_accounts"), openexplorer_s3::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.s3)))
        .child(divider())
        .child(line("cache-seafile", t!("ui.seafile_accounts"), openexplorer_seafile::cache::dir().map_or_else(String::new, |d| d.display().to_string()), usage.map(|u| u.seafile)))
        .child(divider())
        .child(actions);

    let note = t!("ui.local_copies_of_google_drive");
    let mut out = opt_page(k, "page-cache", "Cache");
    if let Some(u) = usage.filter(|u| u.total() > 0) {
        let mut bars: Vec<(&str, f32)> = [
            (t!("ui.google_drive_listings"), u.drive),
            (t!("ui.mega_accounts"), u.mega),
            (t!("ui.dropbox_accounts"), u.dropbox),
            (t!("ui.box_accounts"), u.box_cloud),
            (t!("ui.backblaze_b2_listings"), u.b2),
            (t!("ui.onedrive_accounts"), u.onedrive),
            (t!("ui.telegram_accounts"), u.telegram),
            (t!("ui.s3_accounts"), u.s3),
            (t!("ui.seafile_accounts"), u.seafile),
        ]
        .into_iter()
        .filter(|&(_, b)| b > 0)
        .map(|(label, b)| (label, b as f32))
        .collect();
        bars.sort_by(|a, b| b.1.total_cmp(&a.1));
        let chart = rune_kit::BarChart::new("cache-chart")
            .horizontal()
            .label(t!("ui.cache_by_provider"))
            .color(k.c.text_accent)
            .bars(bars)
            .format(|v| format_size(v.max(0.0) as u64))
            .hovered(page.hovered)
            .on_hover(|s: &mut State, idx| {
                if let Some(Dialog::Options(opt)) = &mut s.dialog {
                    opt.cache.hovered = idx;
                }
            })
            .build(k);
        let chart_card = opt_surface(k, col().key("card-cache-chart").w_full().px(16.0).py(14.0).child(chart));
        out = out.child(opt_group(k, Some(t!("ui.cache_by_provider")), chart_card, None));
    }
    out = out.child(opt_group(k, None, card, Some(note)));

    if page.confirming {
        let cancel_btn = Button::new(t!("common.cancel"))
            .variant(ButtonVariant::Neutral)
            .on_press(|s: &mut State| crate::caches::confirm(s, false))
            .build(k)
            .cursor(Cursor::Pointer)
            .key("cache-cancel");
        let clear_yes_btn = Button::new(t!("ui.clear_cache"))
            .variant(ButtonVariant::Danger)
            .on_press(crate::caches::clear)
            .build(k)
            .cursor(Cursor::Pointer)
            .key("cache-clear-yes");
        let ask = rune_kit::Callout::warning()
            .role("alertdialog")
            .label(t!("ui.clear_the_cache"))
            .title(t!("ui.clear_the_cache"))
            .description(t!("ui.cloud_folders_and_accounts_will"))
            .description_font(k.ty.caption())
            .description_color(k.c.text_muted)
            .action(cancel_btn)
            .action(clear_yes_btn)
            .build(k)
            .key("cache-confirm");
        out = out.child(ask);
    }

    if let Some(e) = &page.error {
        out = out.child(
            rune_kit::Callout::danger()
                .role("alert")
                .child(
                    text(e.clone())
                        .font(k.ty.caption())
                        .color(k.c.danger.fg)
                        .selectable(true)
                        .selection_color(k.selection())
                        .wrap_anywhere()
                        .w_full()
                        .min_w(0.0),
                )
                .build(k)
                .key("cache-error"),
        );
    }
    out
}
