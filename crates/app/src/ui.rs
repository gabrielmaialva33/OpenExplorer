//! The window: a toolbar, two panes (each a location tree beside a file list, under a
//! navigation bar and over a status bar), and the message line.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rune::{Align, Anim, Color, Cursor, Cx, Drag, DragOutcome, El, GrowthSpec, Icon, KeyEvent, LiveRegion, Phase, ScrollSpec, Span, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit, MenuEntry, MenuItem, Toast, ToastRegion, context_menu};

use crate::conflict::{self, Choice};
use crate::model::{Kind, Location, SortCol, Space, ViewMode, crumbs, format_bytes, format_long, format_size, format_size_exact, format_time, format_time_secs, shown};
use crate::actions::{self, Act, ClipMode, Dialog};
use crate::{ContextSub, MainTab, State, click, drag_item, dragged_ids, dropped, go_back, go_forward, go_up, key, load, navigate, open, pane_key, paths_for, row_key, set_sort, set_sort_exact};
use crate::icons;
use crate::ops::Stage;
use openexplorer_i18n::{Key, key, t, tn, tr};
use crate::sysicons::{self, IconKey};
use crate::transfers;
use crate::layout::{self, clamp_col, clamp_tree};
use crate::rules_ui::number_field;

mod account_window;
mod accounts_hub;
mod chrome;
mod dialogs;
pub(crate) mod expand;
mod list;
mod menus;
pub(crate) mod miller;
mod options;
mod options_plugins;
mod pane;
mod primitives;
mod tabs;
mod tree;
#[cfg(test)]
mod tests;

pub use account_window::{account_window_view, account_window_title};
#[cfg(test)]
pub use chrome::quota_label;
pub use primitives::thousands;

pub(crate) use accounts_hub::{HubQuota, HubCard, drive_quota, server_quota, hub_cards};
pub(crate) use chrome::resize;
pub(crate) use dialogs::{small_alert_dialog, small_dialog, dialog};
#[cfg(all(test, windows))]
pub(crate) use dialogs::name_limit;
pub(crate) use list::{grip, bar_style, list_key, HEADER_H};
pub(crate) use menus::{menu_at, spaced, menu_kit, address_context, tab_context, address_field_context, tree_context, context};
#[cfg(test)]
pub(crate) use menus::normalize_entries;
pub(crate) use options::fold;
#[cfg(test)]
pub(crate) use options::{ctx_preview_file, ctx_preview_empty, found_tabs, mini_rows_normalized};
pub(crate) use pane::{pane, window_edges, fit_view, listed_name, address_key, search_key};
pub(crate) use primitives::{alert_page_dialog, bare_modal, dialog_title, dialog_close_button, dialog_head, dialog_foot, page_dialog, danger_button, danger_button_tx, dialog_body_height, opt_nav_item, opt_nav_row, opt_nav_fill, opt_page_fill, opt_page_color, opt_line, opt_card, opt_surface, opt_divider, opt_words, opt_row_title, opt_group, opt_page, opt_page_about, opt_control_row, acct_line, account_tip, acct_group, acct_lock, eye_toggle, warn_strip, acct_note, acct_connected, acct_ready, opt_switch_row, opt_switch, opt_switch_tx_disabled, OptChoice, Dropdown, Tone, tone, count_chip, tone_dot, popup_surface, popup_fill, shell_icon, entry_icon, whole_size};
pub(crate) use tree::{selection_fill, capacity_bar, tree_meter, tree_key, tree_shown_w};

use accounts_hub::accounts_hub;
use chrome::{transfers, explorer_titlebar, toolbar, Split, splitter, panes, statusbar, quota_help};
use dialogs::{close, quit_question, fingerprint_lines, RenameLook, rename_field};
use list::{GRID_GAP, LIST_COL_W, LIST_COL_GAP, LIST_HORIZ_MAX, grid_columns_for, list_rows_for, list};
use menus::{fallback_menu, transfer_context, push_normalized_entries, new_menu_entries, sort_menu_entries};
use options::{toggle_show_hidden, toggle_show_extensions, toggle_adaptive_layout, opt_dropdown, options_dialog};
use options_plugins::{plugin_permissions_dialog, plugin_settings_dialog, plugins_page};
use pane::{pane_border, title_panes, pane_drop_hover};
use primitives::{dropdown_surface, opt_title, opt_icon_control_row, opt_icon_divider, opt_icon_switch_row, opt_icon_group, ui_count, results, grid_tile_artwork, kind_icon};
pub(crate) use tabs::close_menus;
use tabs::{tab_strip, tab_ghost, TitleSlot, new_tab_picker};
#[cfg(test)]
use tabs::open_folders_in_tabs;
use tree::tree;

const ROW_H: f32 = crate::ROW_H;

/// Open Explorer's themed `Kit`: replaces `Kit::neutral`'s stark black `Submit` button with the
/// app's accent blue and softens `Neutral` buttons in light mode across every window and dialog.
pub(crate) fn kit(dark: bool) -> Kit {
    let mut k = Kit::neutral(dark);
    if dark {
        k.c.bg_icon_button_contrast = rune::oklch(0.60, 0.15, 252.0);
        k.c.submit_hover = k.alpha(Color::WHITE, 0.10);
        k.c.contrast_pressed = k.alpha(Color::BLACK, 0.14);
    } else {
        k.c.bg_icon_button_contrast = rune::oklch(0.54, 0.165, 255.0);
        k.c.submit_hover = k.alpha(Color::BLACK, 0.10);
        k.c.contrast_pressed = k.alpha(Color::BLACK, 0.18);
        k.c.bg_button_neutral = rune::oklch(0.965, 0.0, 0.0);
    }
    k.c.submit_highlight = k.alpha(Color::WHITE, 0.14);
    k.c.submit_fg = Color::WHITE;
    k.c.submit_icon = Color::WHITE;
    k.metrics.dialog = Some(rune_kit::DialogMetrics {
        border_width: 1.0,
        border_color: Some(k.alpha(k.c.text_base, if dark { 0.14 } else { 0.06 })),
        fill: Some(opt_page_color(&k)),
        ..rune_kit::DialogMetrics::kit(&k)
    });
    k
}

/// What each window's view starts with. The whole window is zoomed by the system's text size
/// (Windows: Acessibilidade > Tamanho do texto; GNOME: text scaling), so text grows with the
/// rows and boxes that hold it. And the `Kit` controls that take its hover default (text
/// fields, check boxes, selects, toasts) hover with `hover`, also in the layer of menus and
/// dialogs, which a window's `hover_motion_within` doesn't reach: the app's 80 ms glide, or at
/// once. Its `Button` and `Menu` take none. Enter presses the focused button, as on Windows: Tab
/// to Cancel in Delete and Enter cancels, where it used to press the dialog's default button.
pub(crate) fn window_kit(s: &State, cx: &mut Cx<State>, hover: Anim) -> Kit {
    cx.press_on_return();
    let zoom = cx.system_text_scale();
    cx.zoom(zoom);
    TEXT_ZOOM.with(|z| z.set(zoom));
    DISPLAY_SCALE.with(|d| d.set(cx.env().scale));
    let mut k = kit(s.settings.theme.dark(cx.system_dark()));
    k.motion = k.motion.hover_motion(hover, hover);
    cx.help_look(
        rune_kit::TooltipStyle::from_kit(&k, rune_kit::TooltipAppearance::Compact)
            .max_width(300.0)
            .help_look(),
    );
    k
}

thread_local! {
    /// The zoom the last view ran with (`window_kit`), for the parts of it that pick a bitmap
    /// by size. The system has one text size, so every window has the same.
    static TEXT_ZOOM: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
    /// Display scale factor observed in `window_kit` (`cx.env().scale`), for crisp HiDPI thumbnails.
    static DISPLAY_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// The zoom the views run with: the system's text size, 1 at 100 %.
pub(crate) fn text_zoom() -> f32 {
    TEXT_ZOOM.with(std::cell::Cell::get)
}

/// The display scale factor observed on the active window (`1.0` at 100% DPI).
pub(crate) fn display_scale() -> f32 {
    DISPLAY_SCALE.with(std::cell::Cell::get)
}

/// The hover the main and account windows glide with: the app's 80 ms curve while Opções keeps
/// hover animations on, at once otherwise.
pub(crate) fn hover_motion(s: &State) -> Anim {
    if s.settings.hover_animated() { crate::anim::hover_curve() } else { Anim::INSTANT }
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    if s.is_placeholder {
        return el();
    }
    crate::sync_plugin_roots(s);
    let k = window_kit(s, cx, hover_motion(s));
    cx.caption_color(k.c.text_base);
    let title_leading = row()
        .gap(8.0)
        .center_y()
        .child(icon(&icons::APP_ICON, 18.0))
        .child(text("Open Explorer").font(k.ty.text_small).color(k.c.text_base));
    // Under Mica (Opções, Experimental) the title bar lets the backdrop through, as the page does.
    // Turned off in Opções, the view paints the window's own background at once, and Mica leaves
    // once that has faded in (see `poll`).
    let active = cx.window_backdrop().is_active();
    if active {
        crate::MICA_SEEN.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let backdrop = active && s.settings.mica;
    // The acrylic background (Experimental, off Windows) shows through the same parts.
    let see_through = backdrop || s.acrylic;
    let insets = cx.chrome_insets();
    // Menus and dialogs draw in a layer above everything; floating Customize renders under menus and dialogs.
    let mut layer = Vec::new();
    if crate::sidebar::has_sidebar_overlay(s) {
        let (w, h) = cx.window_size();
        crate::sidebar::floating_layers(s, &k, false, [w, h], &mut layer);
    }
    // File explorer mode (Opções, Experimental): the panes' tabs are the title bar, as in
    // Windows' File Explorer, and the row of Explorar, Contas, Sincronizar and Agendar goes.
    let explorer = s.settings.explorer_mode;
    let (titlebar, toolbar_el) = if explorer {
        (explorer_titlebar(s, &k, insets, &mut layer), el())
    } else {
        let titlebar = rune_kit::WindowTitlebar::from_insets(insets)
            .key("main-titlebar")
            .leading_padding(12.0)
            .fill(if see_through { Color::TRANSPARENT } else { k.c.bg_base })
            .leading(title_leading)
            .build(&k);
        (titlebar, toolbar(s, &k, &mut layer))
    };
    // Those of Procurar pasta's pane, and a dialog opened there, draw in its own window.
    let menu = context(s, &k, false, &mut layer);
    let tree_menu = tree_context(s, &k, false, &mut layer);
    let queue_menu = transfer_context(s, &k, &mut layer);
    let address_menu = address_context(s, &k, false, &mut layer);
    let tab_menu = tab_context(s, &k, &mut layer);
    let address_field_menu = address_field_context(s, &k, false, &mut layer);
    // The window's size, so Opções, Registrar conta and the task editor always fit inside
    // short windows from the very first frame they open, and Opções grows with a large one.
    let window = (s.dialog.is_some() || s.tasks.editor.is_some()).then(|| cx.layout_with("window", |r| [r[2], r[3]])).flatten();
    let window_h = window.map(|w| w[1]);
    if !s.dialog_in_picker {
        let backdrop_supported = matches!(s.dialog, Some(actions::Dialog::Options(_)))
            && cx.window_backdrop_supported(s.settings.material.backdrop());
        dialog(s, &k, window, backdrop, backdrop_supported, &mut layer);
    }
    crate::tasks_ui::dialogs(s, &k, window_h, &mut layer);
    quit_question(s, &k, &mut layer);
    // Linux: a menu Rune asks for (a text field's Recortar, Copiar, Colar), as the system draws
    // none there.
    if let Some(request) = &s.popup {
        fallback_menu(request, |s| s.popup = None, &k, &mut layer);
    }
    notice_toast(s, &k, crate::runtime::NoticeWindow::Main, &mut layer);
    let main_content = match s.main_tab {
        MainTab::Explore => panes(s, &k, see_through, &mut layer),
        MainTab::Accounts => {
            s.thumbs.demand.clear_inactive_panes(0);
            accounts_hub(s, &k)
        }
        MainTab::Sync => {
            s.thumbs.demand.clear_inactive_panes(0);
            crate::sync_ui::sync_view(s, &k, backdrop, &mut layer)
        }
        MainTab::Tasks => {
            s.thumbs.demand.clear_inactive_panes(0);
            crate::tasks_ui::tasks_view(s, &k, backdrop, &mut layer)
        }
    };
    let page = if see_through { Color::TRANSPARENT } else { k.c.page };
    let body = col()
        .key("window")
        .w_full()
        .h_full()
        .fill(page)
        .child(titlebar)
        .child(toolbar_el)
        .child(main_content)
        .child(transfers(s, &k))
        .child(menu)
        .child(tree_menu)
        .child(queue_menu)
        .child(address_menu)
        .child(address_field_menu)
        .child(tab_menu)
        .children(tab_ghost(s, &k))
        // The mouse's side buttons anywhere else in Explorar: Voltar and Avançar in the active
        // pane (over a pane, its own handler took them first).
        .on_button(|s: &mut State, button, _: &mut Tx| crate::side_button_in_window(s, button))
        // Fluid 80 ms hover transition when hover animations are on; instant otherwise.
        .hover_motion_within(hover_motion(s), hover_motion(s))
        .on_key(|s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == rune::Key::Escape
                && (s.view_menu_open
                    || s.more_menu_open
                    || s.view_mode_menu.is_some()
                    || s.pane_new_menu.is_some()
                    || s.pane_sort_menu.is_some()
                    || s.search_scope_menu.is_some()
                    || s.sidebar_customize.is_some()
                    || s.sidebar_section_menu.is_some())
            {
                s.view_menu_open = false;
                s.more_menu_open = false;
                s.view_mode_menu = None;
                s.pane_new_menu = None;
                s.pane_sort_menu = None;
                s.search_scope_menu = None;
                s.sidebar_customize = None;
                s.sidebar_section_menu = None;
                s.section_drag = None;
                return true;
            }
            if ev.key == rune::Key::Function(5) {
                match s.main_tab {
                    MainTab::Explore => {
                        if !s.tabs[s.active].is_picker() {
                            crate::refresh_with_scroll(s, s.active, tx);
                        }
                    }
                    MainTab::Accounts => crate::refresh_all_quotas(s),
                    MainTab::Sync => crate::sync::start_compare(s),
                    MainTab::Tasks => crate::tasks_ui::reload(s),
                }
                return true;
            }
            crate::browser_key_in_window(s, &ev.key, tx)
        });
    // Experimental, off Windows: the system's material behind the page, showing around the
    // panes and through their folder trees. Unfilled, it takes the material's own tint; where
    // the system draws none, Rune paints a near-opaque neutral one.
    let body = if s.acrylic { body.system_material(rune::SystemMaterial::Sidebar) } else { body };
    // The image preview (Space on an image) over all the rest. The window's size is read only
    // while it shows: reading it rebuilds the view on every resize.
    if s.preview.is_some() {
        let (w, h) = cx.window_size();
        crate::preview::layer(s, &k, [w, h], cx.env().scale, &mut layer);
    }
    // Compare Files overlay (above dialogs and preview, below Licenças).
    if s.compare.is_some() {
        let (w, h) = cx.window_size();
        crate::compare::layer(s, &k, [w, h], &mut layer);
    }
    // Opções' Licenças de terceiros, over Opções.
    if s.licenses.is_some() {
        let (w, h) = cx.window_size();
        crate::licenses::layer(s, &k, [w, h], &mut layer);
    }
    window_root(body, layer, page)
}

/// A window's root: `base` with `layer` above it (see [`rune_kit::root`]), on the window's own
/// background `fill`. Rune draws the system's menus (a text field's Recortar, Copiar, Colar on
/// Windows) and its tooltips as light or dark as that fill; a see-through one (Mica, Acrylic)
/// leaves them to the app's theme, which `Tx::set_color_scheme` keeps current.
pub(crate) fn window_root(base: El, layer: Vec<El>, fill: Color) -> El {
    rune_kit::root(base, layer).fill(fill)
}

/// Recent action notices stacked at the bottom right (up to 3) using [`rune_kit::ToastStack`],
/// with a tone indicator dot, prominent undo/redo action, pause-on-hover/focus, and a shrinking
/// bottom countdown bar. Drawn in the main window and in Procurar pasta while open.
pub(crate) fn notice_toast(s: &State, k: &Kit, window: crate::runtime::NoticeWindow, layer: &mut Vec<El>) {
    let entries = s.notices.entries();
    if entries.is_empty() {
        return;
    }
    let now = s.notices.clock_for(window, s.now);
    let mut region = ToastRegion::new().gap(10.0);
    for entry in entries {
        let id = entry.id;
        let dot_color = if entry.options.alert { k.c.danger.fg } else { k.c.text_accent };
        let bar_color = k.alpha(dot_color, if k.dark { 0.80 } else { 0.72 });
        let mut toast = Toast::new(format!("notice-{id}"), entry.options.message.clone())
            .wrap_title(true)
            .lead(el().size(8.0, 8.0).radius(4.0).fill(dot_color))
            .role(if entry.options.alert { "alert" } else { "status" })
            // Not a live region of its own: `notice` announces each message once (assertively for errors).
            .live_region(LiveRegion::Off)
            .countdown(entry.timer, entry.options.duration, now)
            .progress_color(bar_color)
            .progress_height(2.5)
            .on_close(move |s: &mut State| crate::runtime::dismiss_notice(s, window, id));
        // The latest action's notice offers to take it back (or to redo what was just undone).
        if let Some(redo) = s.undo.offers(&entry.options.message) {
            toast = toast.action(k, if redo { t!("ui.redo") } else { t!("common.undo") }, true, move |s: &mut State, _| {
                crate::runtime::dismiss_notice(s, window, id);
                crate::undo::undo(s, redo);
            });
        }
        region = region.toast(toast.build(k));
    }
    layer.push(
        region
            .build(k)
            .label(t!("notify.group_label"))
            .on_hover_change(move |s: &mut State, over, tx| crate::runtime::set_notice_hovered(s, window, over, tx))
            .on_focus_within_change(move |s: &mut State, within, tx| crate::runtime::set_notice_focused(s, window, within, tx)),
    );
}
