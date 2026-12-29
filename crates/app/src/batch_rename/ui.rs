//! The independent "Renomear em massa" window: the mode tabs, the search and replace page, the
//! media workspace and its popups. The rules page is in `rules_ui.rs`.

use openexplorer_i18n::{t, tn, tr};
use rune::{Align, Anim, Color, Cursor, Cx, El, ScrollSpec, Spring, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, ScrollBar};

use super::{BatchRename, Mode, Preview, submit};
use crate::icons;
use crate::media_rename::{self, ANIME_PRESETS, DataSource, EpisodeOrder, MOVIE_PRESETS, MatchMode, MediaKind, MediaLang, MediaPopup, PrefDropdown, SERIES_PRESETS};
use crate::model::shown;
use crate::{State, ui};

// NOTE(i18n): "TheMovieDB · Filme" / "TheTVDB · Filme" are hardcoded Portuguese literals;
// kept unchanged during this structural refactor.
const MEDIA_DATASOURCES: [(DataSource, MediaKind, &str); 4] = [
    (DataSource::Tmdb, MediaKind::Series, "TheMovieDB · TV"),
    (DataSource::Tmdb, MediaKind::Movie, "TheMovieDB · Filme"),
    (DataSource::Tvdb, MediaKind::Series, "TheTVDB · TV"),
    (DataSource::Tvdb, MediaKind::Movie, "TheTVDB · Filme"),
];

fn batch_edit(s: &mut State, pick: fn(&mut BatchRename) -> &mut TextEdit) -> &mut TextEdit {
    match &mut s.batch_rename {
        Some(b) => pick(b),
        None => &mut s.name_edit,
    }
}

enum PosterFail {
    Ignore,
    Icon,
    Labeled,
}

#[allow(clippy::too_many_arguments)]
fn poster_frame(
    s: &State,
    k: &rune_kit::Kit,
    url: Option<&str>,
    size: (f32, f32),
    radius: f32,
    icon_size: f32,
    placeholder_color: Color,
    on_fail: PosterFail,
) -> El {
    let (w, h) = size;
    if let Some(img) = url.and_then(|u| s.posters.get(u)) {
        return el().size(w, h).radius(radius).pixels(img.pixels());
    }
    if url.is_some_and(|u| s.posters.has_failed(u)) {
        match on_fail {
            PosterFail::Ignore => {}
            PosterFail::Icon => {
                return row()
                    .size(w, h)
                    .radius(radius)
                    .center()
                    .fill(k.alpha(k.c.danger.fg, if k.dark { 0.12 } else { 0.08 }))
                    .border(1.0, k.alpha(k.c.danger.fg, 0.35))
                    .child(icon(&icons::TRIANGLE_ALERT, icon_size).color(k.c.danger.fg));
            }
            PosterFail::Labeled => {
                return col()
                    .key("poster-failed")
                    .size(w, h)
                    .px(8.0)
                    .gap(6.0)
                    .radius(radius)
                    .center()
                    .fill(k.alpha(k.c.danger.fg, if k.dark { 0.10 } else { 0.06 }))
                    .border(1.0, k.alpha(k.c.danger.fg, 0.35))
                    .child(icon(&icons::TRIANGLE_ALERT, 24.0).color(k.c.danger.fg))
                    .child(
                        text(t!("batch_rename.poster_failed"))
                            .font(k.ty.caption())
                            .color(k.c.danger.fg)
                            .align(Align::Center)
                            .wrap()
                            .w_full()
                            .min_w(0.0),
                    );
            }
        }
    }
    row()
        .size(w, h)
        .radius(radius)
        .center()
        .fill(k.c.surface_raised)
        .border(1.0, k.c.border_weak)
        .child(icon(&icons::VIDEO, icon_size).color(placeholder_color))
}

pub fn window_title() -> &'static str {
    t!("batch_rename.batch_rename")
}

/// Renders the independent, movable and resizable "Renomear em massa" native window.
pub fn batch_rename_window_view(s: &State, cx: &mut Cx<State>) -> El {
    if s.is_placeholder {
        return el();
    }
    // Its hover is instant, as the window's own (`hover_motion_within` below).
    let k = ui::window_kit(s, cx, Anim::INSTANT);
    cx.caption_color(k.c.text_base);

    // The look of Opções: the page, its cards a step off it, the modes in a panel down the left.
    let window_bg = ui::opt_page_color(&k);
    let panel_bg = k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.04 });
    let panel_border = k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.09 });
    let accent_bg = k.c.bg_icon_button_contrast;

    let title_leading = row()
        .gap(8.0)
        .center_y()
        .child(icon(&icons::M_RENAME, 15.0).color(k.c.text_accent))
        .child(text(window_title()).font(k.ty.text_small).color(k.c.text_base));

    let titlebar = rune_kit::WindowTitlebar::from_insets(cx.chrome_insets())
        .key("batch-rename-titlebar")
        .leading_padding(14.0)
        .fill(window_bg)
        .leading(title_leading)
        .build(&k);

    let default_br;
    let br = match &s.batch_rename {
        Some(br) => br.as_ref(),
        None => {
            default_br = BatchRename::placeholder();
            &default_br
        }
    };

    let preview = br.preview();
    let total = br.items.len();
    let checked_count = br.checked.iter().filter(|c| **c).count();
    let all_checked = total > 0 && checked_count == total;

    // The modes, side by side at the top: the chosen one raised on the track.
    let tab_btn = |key: &'static str, label: &'static str, target: Mode| -> El {
        let active = br.mode == target;
        let on_fill = if k.dark { k.alpha(k.c.text_base, 0.12) } else { k.c.bg_base };
        let mut b = row()
            .key(key)
            .role("tab")
            .label(label)
            .checked(active)
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .h(26.0)
            .px(14.0)
            .center_y()
            .radius(7.0)
            .instant_changes()
            .transition_motion(Anim::INSTANT, Anim::INSTANT)
            .cursor(Cursor::Pointer)
            .fill(if active { on_fill } else { Color::TRANSPARENT })
            .hover_fill(if active { on_fill } else { k.alpha(k.c.text_base, 0.05) })
            .on_press(move |s: &mut State| {
                if target != Mode::Rules {
                    s.rules_sortable = crate::windows::new_rules_sortable();
                }
                if let Some(b) = &mut s.batch_rename {
                    b.mode = target;
                }
            })
            .child(text(label).font(if active { k.ty.text_small_medium } else { k.ty.text_small }).color(if active { k.c.text_base } else { k.c.text_muted }));
        if active {
            b = b.border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 }));
        }
        b
    };
    let mode_tabs = row().key("mode-tabs").w_full().pb(4.0).justify_center().child(
        row()
            .padding(3.0)
            .gap(2.0)
            .center_y()
            .radius(9.0)
            .fill(k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.05 }))
            .child(tab_btn("tab-simple", t!("batch_rename.search_replace"), Mode::Simple))
            .child(tab_btn("tab-media", t!("batch_rename.media"), Mode::Media))
            .child(tab_btn("tab-rules", t!("batch_rename.rules"), Mode::Rules)),
    );

    let mut layer: Vec<El> = Vec::new();

    let content = match br.mode {
        Mode::Simple => {
            let search_placeholder = if br.use_regex {
                t!("batch_rename.e_g_pad")
            } else {
                t!("batch_rename.text_to_search")
            };
            let replace_placeholder = if br.use_regex {
                t!("batch_rename.e_g_1_empty_removes")
            } else {
                t!("batch_rename.replace_with_empty_removes")
            };

            let search_input = crate::rules_ui::field_box(
                &k,
                t!("batch_rename.search_for"),
                search_placeholder,
                Some(&icons::SEARCH),
                preview.regex_error.is_some(),
                &br.search,
                |s| batch_edit(s, |br| &mut br.search),
                Some(|s: &mut State, _: &mut Tx| submit(s)),
            );

            let replace_input = crate::rules_ui::field_box(
                &k,
                t!("batch_rename.replace_with"),
                replace_placeholder,
                None,
                false,
                &br.replace,
                |s| batch_edit(s, |br| &mut br.replace),
                Some(|s: &mut State, _: &mut Tx| submit(s)),
            );

            let inputs_row = row()
                .key("criteria-inputs")
                .w_full()
                .gap(10.0)
                .child(
                    col()
                        .key("batch-search-wrap")
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(text(t!("batch_rename.search_for")).font(k.ty.text_xsmall_medium).color(k.c.text_base))
                        .child(search_input),
                )
                .child(
                    col()
                        .key("batch-replace-wrap")
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                        .gap(4.0)
                        .child(text(t!("batch_rename.replace_with")).font(k.ty.text_xsmall_medium).color(k.c.text_base))
                        .child(replace_input),
                );

            let options_row = row()
                .key("criteria-options")
                .w_full()
                .gap(18.0)
                .center_y()
                .child(crate::rules_ui::instant_checkbox(
                    &k,
                    accent_bg,
                    "opt-replace-all".into(),
                    br.replace_all,
                    t!("batch_rename.replace_all_occurrences"),
                    |s| {
                        if let Some(br) = &mut s.batch_rename {
                            br.replace_all = !br.replace_all;
                        }
                    },
                ))
                .child(crate::rules_ui::instant_checkbox(
                    &k,
                    accent_bg,
                    "opt-case-insensitive".into(),
                    br.case_insensitive,
                    t!("batch_rename.case_insensitive_checkbox"),
                    |s| {
                        if let Some(br) = &mut s.batch_rename {
                            br.case_insensitive = !br.case_insensitive;
                        }
                    },
                ))
                .child(crate::rules_ui::instant_checkbox(
                    &k,
                    accent_bg,
                    "opt-regex".into(),
                    br.use_regex,
                    t!("batch_rename.use_regex"),
                    |s| {
                        if let Some(br) = &mut s.batch_rename {
                            br.use_regex = !br.use_regex;
                        }
                    },
                ));

            let mut criteria_card = col()
                .key("criteria-card")
                .w_full()
                .padding(14.0)
                .gap(10.0)
                .radius(10.0)
                .fill(panel_bg)
                .child(inputs_row)
                .child(options_row);

            if let Some(err) = &preview.regex_error {
                criteria_card = criteria_card.child(
                    text(err.clone())
                        .key("regex-error")
                        .font(k.ty.text_xsmall)
                        .color(k.c.danger.fg)
                        .wrap()
                        .w_full()
                        .min_w(0.0),
                );
            }

            let has_fields = !br.search.text.is_empty() || !br.replace.text.is_empty();
            let util_bar = crate::rules_ui::shared_util_bar(
                &k,
                total,
                br.read_only,
                "btn-simple-analyze",
                total > 0,
                |s| {
                    if let Some(b) = &mut s.batch_rename {
                        let sample = b.items.first().map(|e| shown(&e.name)).unwrap_or_default();
                        b.simple_analyze_input = TextEdit::new(sample);
                        b.simple_analyze_open = true;
                    }
                },
                "btn-simple-export",
                "btn-simple-clear",
                t!("batch_rename.clear_fields"),
                has_fields,
                |s| {
                    if let Some(b) = &mut s.batch_rename {
                        let mut search = TextEdit::new("");
                        search.focused = true;
                        b.search = search;
                        b.replace = TextEdit::new("");
                    }
                },
            );

            let preview_panel = crate::rules_ui::shared_preview_panel(&k, br, &preview, all_checked, panel_bg, panel_border, accent_bg);
            let footer = crate::rules_ui::shared_footer(
                &k,
                br,
                &preview,
                preview.can_submit(),
                preview.regex_error.as_deref(),
            );

            if br.simple_analyze_open {
                let steps = br.analyze_simple_sample(&br.simple_analyze_input.text);
                crate::rules_ui::render_steps_analyze_modal(
                    &k,
                    "simple-analyze-modal",
                    t!("batch_rename.analyze_replace"),
                    &br.simple_analyze_input,
                    |s| batch_edit(s, |b| &mut b.simple_analyze_input),
                    steps,
                    |s| {
                        if let Some(b) = &mut s.batch_rename {
                            b.simple_analyze_open = false;
                        }
                    },
                    panel_border,
                    &mut layer,
                );
            }

            col()
                .key("content")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .px(20.0)
                .pt(4.0)
                .pb(14.0)
                .gap(10.0)
                .motion(Spring::NONE)
                .instant_changes()
                .child(mode_tabs)
                .child(criteria_card)
                .child(util_bar)
                .child(preview_panel)
                .child(footer)
        }
        Mode::Media => media_workspace(s, &k, br, &preview, all_checked, panel_bg, panel_border, accent_bg, mode_tabs, &mut layer),
        Mode::Rules => crate::rules_ui::rules_workspace(s, &k, br, &preview, all_checked, panel_bg, panel_border, accent_bg, mode_tabs, &mut layer),
    };

    let root = col()
        .key("batch-rename-window")
        .w_full()
        .h_full()
        .fill(window_bg)
        .child(titlebar)
        .child(content)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT);

    crate::ui::window_root(root, layer, window_bg)
}

/// Renders the ReNamer-consistent "Mídia · TMDB / TVDB" workspace:
/// Top action toolbar (Match, Buscar título, Presets, Editar formato, Preferências),
/// compact Match & Format summary panel, shared utility bar (Analisar, Copiar prévia, Limpar match),
/// resizable 4-column preview grid (Estado | Nome | Novo Nome | Erro), and unified footer.
#[allow(clippy::too_many_arguments)]
fn media_workspace(
    s: &State,
    k: &rune_kit::Kit,
    br: &BatchRename,
    preview: &Preview,
    all_checked: bool,
    panel_bg: Color,
    panel_border: Color,
    accent_bg: Color,
    mode_tabs: El,
    layer: &mut Vec<El>,
) -> El {
    let m = &br.media;
    let total = br.items.len();
    let busy = m.searching || m.loading_episodes;
    let can_submit = preview.can_submit() && !busy;
    let has_any_key = !m.keys.tmdb.is_empty() || !m.keys.tvdb.is_empty();

    let match_btn_label = if m.searching {
        t!("batch_rename.matching")
    } else if m.loading_episodes {
        t!("batch_rename.episodes")
    } else {
        "Match"
    };

    let media_toolbar = row()
        .key("media-toolbar")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(
            row()
                .key("btn-media-match")
                .role("button")
                .h(28.0)
                .px(10.0)
                .gap(5.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.12 }))
                .hover_fill(k.alpha(k.c.text_accent, if k.dark { 0.28 } else { 0.18 }))
                .border(1.0, k.alpha(k.c.text_accent, 0.45))
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.popup = Some(MediaPopup::MatchMenu);
                    }
                })
                .child(icon(&icons::SEARCH, 12.0).color(k.c.text_accent))
                .child(text(match_btn_label).font(k.ty.text_xsmall_medium).color(k.c.text_accent)),
        )
        .child(crate::rules_ui::tool_btn(k, "btn-media-pick", t!("batch_rename.pick_title"), !busy, |s| {
            if let Some(b) = &mut s.batch_rename {
                b.media.open_picker();
            }
        }))
        .child(crate::rules_ui::tool_btn(k, "btn-media-presets", t!("batch_rename.presets"), true, |s| {
            if let Some(b) = &mut s.batch_rename {
                b.media.popup = Some(MediaPopup::PresetsMenu);
            }
        }))
        .child(crate::rules_ui::tool_btn(k, "btn-media-format", t!("batch_rename.edit_format_button"), true, |s| {
            if let Some(b) = &mut s.batch_rename {
                b.media.popup = Some(MediaPopup::EditFormat);
            }
        }))
        .child(el().grow(1.0))
        .child(
            row()
                .key("media-prefs-btn")
                .role("button")
                .h(28.0)
                .px(10.0)
                .gap(6.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(k.c.surface_raised)
                .hover_fill(k.c.hover)
                .border(1.0, k.c.border_weak)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.popup = Some(MediaPopup::Preferences);
                    }
                })
                .child(el().size(6.0, 6.0).radius(3.0).fill(if has_any_key { k.c.success.fg } else { k.c.warning.fg }))
                .child(text(t!("batch_rename.preferences")).font(k.ty.text_xsmall_medium).color(k.c.text_base)),
        );

    let cfg_summary = format!(
        "{} · {} · {} · {} · {}",
        m.source.label(),
        m.kind.label(),
        m.order.label(),
        m.lang.label(),
        m.match_mode.label(),
    );

    let panel_header = row()
        .key("media-panel-header")
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .fill(k.c.surface_raised)
        .border_sides([0.0, 0.0, 1.0, 0.0], panel_border)
        .child(text(t!("batch_rename.match_format")).font(k.ty.text_xsmall_medium).color(k.c.text_muted))
        .child(el().grow(1.0))
        .child(text(cfg_summary).font(k.ty.caption()).color(k.c.text_faint).truncate());

    let panel_body: El = if let Some(cand) = m.active_candidate() {
        let thumb = poster_frame(s, k, cand.poster_url.as_deref(), (32.0, 48.0), 3.0, 15.0, k.c.text_accent, PosterFail::Ignore);
        let title_str = match cand.year {
            Some(y) => format!("{} ({y})", cand.title),
            None => cand.title.clone(),
        };
        let ep_info = if m.loading_episodes {
            t!("batch_rename.loading_episode_list").to_string()
        } else if cand.kind == MediaKind::Series {
            tn!("batch_rename.format_episodes_loaded", m.episodes.len(), text = m.format.text)
        } else {
            tr!("batch_rename.format_text", text = m.format.text)
        };
        let mut info_col = col()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .gap(3.0)
            .child(text(title_str).font(k.ty.text_small_medium).color(k.c.text_accent).w_full().min_w(0.0).truncate())
            .child(text(ep_info).font(k.ty.caption()).color(k.c.text_muted).w_full().min_w(0.0).truncate());
        if let Some(err) = &m.error {
            info_col = info_col.child(text(err.clone()).font(k.ty.caption()).color(k.c.danger.fg).w_full().min_w(0.0).truncate());
        }
        row()
            .key("media-active-match")
            .w_full()
            .min_h(72.0)
            .px(12.0)
            .py(8.0)
            .gap(12.0)
            .center_y()
            .child(thumb)
            .child(info_col)
            .child(crate::rules_ui::tool_btn(k, "btn-media-change", t!("batch_rename.change"), true, |s| {
                if let Some(b) = &mut s.batch_rename {
                    b.media.open_picker();
                }
            }))
    } else {
        let mut inner = col()
            .gap(3.0)
            .items_center()
            .child(
                row()
                    .gap(6.0)
                    .center_y()
                    .child(icon(&icons::SEARCH, 14.0).color(k.c.text_accent))
                    .child(
                        text(t!("batch_rename.click_here_or_match_to"))
                        .font(k.ty.body_medium)
                        .color(k.c.text_muted),
                    ),
            )
            .child(
                text(tr!("batch_rename.detected_text_format_format", text = m.query.text, format = m.format.text))
                .font(k.ty.caption())
                .color(k.c.text_faint),
            );
        if let Some(err) = &m.error {
            inner = inner.child(text(err.clone()).font(k.ty.caption()).color(k.c.danger.fg));
        }
        row()
            .key("media-empty-click")
            .role("button")
            .w_full()
            .min_h(72.0)
            .px(14.0)
            .py(8.0)
            .center()
            .cursor(Cursor::Pointer)
            .hover_fill(k.c.hover)
            .on_press(|s: &mut State| {
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(MediaPopup::MatchMenu);
                }
            })
            .child(inner)
    };

    let media_panel = col()
        .key("media-summary-panel")
        .w_full()
        .radius(k.radius.md)
        .fill(panel_bg)
        .border(1.0, panel_border)
        .clip_soft(0.0)
        .child(panel_header)
        .child(panel_body);

    let can_clear = m.selected.is_some() || !m.candidates.is_empty() || m.error.is_some();
    let util_bar = crate::rules_ui::shared_util_bar(
        k,
        total,
        br.read_only,
        "btn-media-analyze",
        total > 0,
        |s| {
            if let Some(b) = &mut s.batch_rename {
                let sample = b.items.first().map(|e| shown(&e.name)).unwrap_or_default();
                b.media.analyze_input = TextEdit::new(sample);
                b.media.popup = Some(MediaPopup::Analyze);
            }
        },
        "btn-media-export",
        "btn-media-clear",
        t!("batch_rename.clear_match"),
        can_clear,
        |s| {
            if let Some(b) = &mut s.batch_rename {
                b.media.clear_match();
            }
        },
    );

    let preview_panel = crate::rules_ui::shared_preview_panel(k, br, preview, all_checked, panel_bg, panel_border, accent_bg);
    let footer = crate::rules_ui::shared_footer(k, br, preview, can_submit, m.error.as_deref());

    // Render any open submenu / modal in the overlay layer.
    if let Some(popup) = m.popup {
        render_media_popup(s, k, br, popup, panel_border, layer);
    }

    col()
        .key("content")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(16.0)
        .pt(6.0)
        .pb(14.0)
        .gap(8.0)
        .motion(Spring::NONE)
        .instant_changes()
        .child(mode_tabs)
        .child(media_toolbar)
        .child(media_panel)
        .child(util_bar)
        .child(preview_panel)
        .child(footer)
}

pub(crate) fn close_popup(s: &mut State) {
    let mut refetch = false;
    if let Some(b) = &mut s.batch_rename {
        let picker = b.media.popup == Some(MediaPopup::SelectMatch);
        b.media.close_popup();
        b.media.open_dropdown = None;
        // The picker went back to a show whose episodes were still on their way when it opened.
        refetch = picker && !b.media.loading_episodes && b.media.episodes_for.is_none() && b.media.active_candidate().is_some_and(|c| c.kind == MediaKind::Series);
    }
    if refetch {
        media_rename::fetch_selected_episodes(s);
    }
}

fn render_media_popup(s: &State, k: &rune_kit::Kit, br: &BatchRename, popup: MediaPopup, _panel_border: Color, layer: &mut Vec<El>) {
    use crate::rules_ui::{rename_button, rename_dialog, rename_menu, rename_menu_label, rename_menu_line, rename_menu_row};
    let m = &br.media;

    match popup {
        MediaPopup::MatchMenu => {
            let is_anime = m.kind == MediaKind::Series && m.order == EpisodeOrder::Absolute;
            let is_series = m.kind == MediaKind::Series && m.order != EpisodeOrder::Absolute;
            let is_movie = m.kind == MediaKind::Movie;
            let item = |key: &str, name: &str, hint: String, chosen: bool, f: fn(&mut State)| rename_menu_row(k, key.to_string(), None, name.to_string(), Some(hint), chosen, f);
            let rows = col()
                .w_full()
                .child(rename_menu_label(k, t!("batch_rename.episode_mode_series")))
                .child(item("match-tmdb-tv", "TheMovieDB", "TMDB".into(), is_series && m.source == DataSource::Tmdb, |s| media_rename::match_with(s, DataSource::Tmdb, MediaKind::Series)))
                .child(item("match-tvdb-tv", "TheTVDB", "TVDB".into(), is_series && m.source == DataSource::Tvdb, |s| media_rename::match_with(s, DataSource::Tvdb, MediaKind::Series)))
                .child(rename_menu_line(k))
                .child(rename_menu_label(k, t!("batch_rename.anime_mode")))
                .child(item("match-tmdb-anime", "TheMovieDB", t!("common.absolute").into(), is_anime && m.source == DataSource::Tmdb, |s| media_rename::match_anime(s, DataSource::Tmdb)))
                .child(item("match-tvdb-anime", "TheTVDB", t!("common.absolute").into(), is_anime && m.source == DataSource::Tvdb, |s| media_rename::match_anime(s, DataSource::Tvdb)))
                .child(rename_menu_line(k))
                .child(rename_menu_label(k, t!("batch_rename.movie_mode")))
                .child(item("match-tmdb-mv", "TheMovieDB", "TMDB".into(), is_movie && m.source == DataSource::Tmdb, |s| media_rename::match_with(s, DataSource::Tmdb, MediaKind::Movie)))
                .child(item("match-tvdb-mv", "TheTVDB", "TVDB".into(), is_movie && m.source == DataSource::Tvdb, |s| media_rename::match_with(s, DataSource::Tvdb, MediaKind::Movie)))
                .child(rename_menu_line(k))
                .child(rename_menu_label(k, t!("batch_rename.smart_mode")))
                .child(item("match-auto", t!("common.automatic"), t!("batch_rename.auto_detects_series_anime_or").into(), false, media_rename::match_auto))
                .child(rename_menu_row(k, "match-manual".into(), None, t!("batch_rename.pick_title_manually").into(), None, false, |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.open_picker();
                    }
                }))
                .child(rename_menu_line(k))
                .child(rename_menu_row(k, "match-edit-format".into(), None, t!("batch_rename.edit_format_menu").into(), None, false, |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.popup = Some(MediaPopup::EditFormat);
                    }
                }))
                .child(rename_menu_row(k, "match-preferences".into(), None, t!("batch_rename.preferences_menu").into(), None, false, |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.popup = Some(MediaPopup::Preferences);
                    }
                }));
            rename_menu(k, "media-match-menu", "btn-media-match", 330.0, rows, close_popup, layer);
        }
        MediaPopup::PresetsMenu => {
            let mut rows = col().w_full();
            let groups: [(&str, &[media_rename::FormatPreset], bool); 3] = [
                (t!("batch_rename.series"), SERIES_PRESETS, false),
                (t!("batch_rename.anime"), ANIME_PRESETS, true),
                (t!("batch_rename.movies"), MOVIE_PRESETS, false),
            ];
            for (g, (label, presets, absolute)) in groups.into_iter().enumerate() {
                if g > 0 {
                    rows = rows.child(rename_menu_line(k));
                }
                rows = rows.child(rename_menu_label(k, label));
                for (idx, p) in presets.iter().enumerate() {
                    let tpl = p.template;
                    rows = rows.child(rename_menu_row(k, format!("preset-{g}-{idx}"), None, p.label().into(), Some(tpl.into()), m.format.text.trim() == tpl, move |s: &mut State| {
                        let mut reordered = false;
                        if let Some(b) = &mut s.batch_rename {
                            b.media.format = TextEdit::new(tpl);
                            if absolute {
                                reordered = b.media.order != EpisodeOrder::Absolute;
                                b.media.order = EpisodeOrder::Absolute;
                            }
                            b.media.popup = None;
                        }
                        // The episodes loaded are in the order left: the absolute one is another
                        // list, as when the order changes in Preferences.
                        if reordered {
                            media_rename::fetch_selected_episodes(s);
                        }
                    }));
                }
            }
            rows = rows.child(rename_menu_line(k)).child(rename_menu_row(k, "preset-edit".into(), None, t!("batch_rename.edit_custom_format").into(), None, false, |s: &mut State| {
                if let Some(b) = &mut s.batch_rename {
                    b.media.popup = Some(MediaPopup::EditFormat);
                }
            }));
            rename_menu(k, "media-presets-menu", "btn-media-presets", 420.0, rows, close_popup, layer);
        }
        MediaPopup::EditFormat => {
            let input = crate::rules_ui::field_box(
                k,
                t!("common.format"),
                "{n} - {s00e00} - {t}",
                None,
                false,
                &m.format,
                |s| batch_edit(s, |b| &mut b.media.format),
                Some(|s: &mut State, _: &mut Tx| close_popup(s)),
            );
            let tokens = text(t!("batch_rename.tokens_n_title_y_year")).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0);
            let body = col().w_full().gap(8.0).child(input).child(row().w_full().px(2.0).child(tokens));
            rename_dialog(k, "media-edit-format", t!("batch_rename.edit_format"), 480.0, body, vec![rename_button(k, t!("common.done"), true, true, close_popup)], close_popup, layer);
        }
        MediaPopup::Preferences => {
            let flag_el = |lang: MediaLang| -> El {
                match s.posters.flag(lang) {
                    Some(img) => el().size(18.0, 13.5).radius(2.0).pixels(img.pixels()),
                    None => el().size(18.0, 13.5).radius(2.0).fill(k.c.surface_raised),
                }
            };
            let combo_field = |key: &'static str, label: &'static str, leading: Option<El>, value: String, dd: PrefDropdown| -> El {
                let field = crate::rules_ui::rename_choice_field(k, key, leading, value, m.open_dropdown == Some(dd), 220.0, move |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.open_dropdown = if b.media.open_dropdown == Some(dd) { None } else { Some(dd) };
                    }
                });
                row().w_full().px(16.0).py(8.0).gap(12.0).center_y().child(text(label).font(k.ty.text_small).color(k.c.text_base).grow(1.0).w(0.0).min_w(0.0)).child(field)
            };

            let ds_label = MEDIA_DATASOURCES
                .iter()
                .find(|&&(src, kind, _)| src == m.source && kind == m.kind)
                .map_or("", |&(_, _, label)| label);

            let options_card = ui::opt_card(k, "pref-options-card")
                .child(combo_field("dd-datasource", t!("batch_rename.datasource"), None, ds_label.to_string(), PrefDropdown::Datasource))
                .child(ui::opt_divider(k))
                .child(combo_field("dd-order", t!("batch_rename.episode_order"), None, m.order.label().to_string(), PrefDropdown::EpisodeOrder))
                .child(ui::opt_divider(k))
                .child(combo_field("dd-language", t!("batch_rename.language"), Some(flag_el(m.lang)), m.lang.label().to_string(), PrefDropdown::Language))
                .child(ui::opt_divider(k))
                .child(combo_field("dd-match-mode", t!("batch_rename.match_mode"), None, m.match_mode.label().to_string(), PrefDropdown::MatchMode));

            let key_status = |filled: bool| -> El {
                row()
                    .gap(5.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(if filled { k.c.success.fg } else { k.c.text_faint }))
                    .child(
                        text(if filled { t!("batch_rename.configured") } else { t!("batch_rename.not_set") })
                            .font(k.ty.caption())
                            .color(if filled { k.c.success.fg } else { k.c.text_faint }),
                    )
            };

            let tmdb_in = crate::rules_ui::field_box(
                k,
                "TMDB API Key",
                t!("batch_rename.v3_api_key_or_read"),
                None,
                false,
                &m.tmdb_key_edit,
                |s| batch_edit(s, |b| &mut b.media.tmdb_key_edit),
                Some(|s: &mut State, _: &mut Tx| media_rename::save_keys(s)),
            );

            let tvdb_in = crate::rules_ui::field_box(
                k,
                "TVDB API Key",
                t!("batch_rename.tvdb_v4_api_key"),
                None,
                false,
                &m.tvdb_key_edit,
                |s| batch_edit(s, |b| &mut b.media.tvdb_key_edit),
                Some(|s: &mut State, _: &mut Tx| media_rename::save_keys(s)),
            );

            let key_part = |title: &'static str, filled: bool, field: El| {
                col()
                    .w_full()
                    .px(16.0)
                    .py(10.0)
                    .gap(8.0)
                    .child(row().w_full().center_y().child(text(title).font(k.ty.text_small).color(k.c.text_base).grow(1.0).w(0.0).min_w(0.0)).child(key_status(filled)))
                    .child(field)
            };
            let keys_card = ui::opt_card(k, "pref-keys-card")
                .child(key_part("TheMovieDB (TMDB)", !m.tmdb_key_edit.text.trim().is_empty(), tmdb_in))
                .child(ui::opt_divider(k))
                .child(key_part("TheTVDB (v4)", !m.tvdb_key_edit.text.trim().is_empty(), tvdb_in));

            let mut body = col()
                .w_full()
                .gap(16.0)
                .child(options_card)
                .child(keys_card);

            if let Some(err) = &m.error {
                body = body.child(text(err.clone()).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
            }

            let buttons = vec![rename_button(k, t!("common.cancel"), false, true, close_popup), rename_button(k, t!("common.save"), true, true, media_rename::save_keys)];
            rename_dialog(k, "media-preferences", t!("batch_rename.media_preferences"), 540.0, body, buttons, close_popup, layer);

            // Real anchored floating dropdown attached directly beneath the clicked combobox!
            if let Some(dd) = m.open_dropdown {
                let dd_item = |key: String, leading: Option<El>, label: String, active: bool, on_press: Box<dyn Fn(&mut State) + 'static>| -> El {
                    rename_menu_row(k, key, leading, label, None, active, move |s: &mut State| on_press(s)).role("option")
                };

                let mut list = col().key("pref-dd-list").w_full();
                let (anchor_key, menu_w) = match dd {
                    PrefDropdown::Datasource => {
                        for (idx, (src, kind, label)) in MEDIA_DATASOURCES.into_iter().enumerate() {
                            let active = m.source == src && m.kind == kind;
                            list = list.child(dd_item(
                                format!("opt-ds-{idx}"),
                                None,
                                label.into(),
                                active,
                                Box::new(move |s| {
                                    if let Some(b) = &mut s.batch_rename {
                                        b.media.source = src;
                                        b.media.set_kind(kind);
                                        b.media.open_dropdown = None;
                                    }
                                }),
                            ));
                        }
                        ("dd-datasource", 210.0)
                    }
                    PrefDropdown::EpisodeOrder => {
                        for ord in EpisodeOrder::ALL {
                            let active = m.order == ord;
                            list = list.child(dd_item(
                                format!("opt-ord-{ord:?}"),
                                None,
                                ord.label().into(),
                                active,
                                Box::new(move |s| {
                                    if let Some(b) = &mut s.batch_rename {
                                        b.media.order = ord;
                                        b.media.open_dropdown = None;
                                    }
                                    media_rename::fetch_selected_episodes(s);
                                }),
                            ));
                        }
                        ("dd-order", 180.0)
                    }
                    PrefDropdown::Language => {
                        for lang in MediaLang::ALL {
                            let active = m.lang == lang;
                            list = list.child(dd_item(
                                format!("opt-lang-{lang:?}"),
                                Some(flag_el(lang)),
                                lang.label().into(),
                                active,
                                Box::new(move |s| {
                                    if let Some(b) = &mut s.batch_rename {
                                        b.media.lang = lang;
                                        b.media.open_dropdown = None;
                                    }
                                }),
                            ));
                        }
                        ("dd-language", 240.0)
                    }
                    PrefDropdown::MatchMode => {
                        for mm in MatchMode::ALL {
                            let active = m.match_mode == mm;
                            list = list.child(dd_item(
                                format!("opt-mm-{mm:?}"),
                                None,
                                mm.label().into(),
                                active,
                                Box::new(move |s| {
                                    if let Some(b) = &mut s.batch_rename {
                                        b.media.match_mode = mm;
                                        b.media.open_dropdown = None;
                                    }
                                }),
                            ));
                        }
                        ("dd-match-mode", 180.0)
                    }
                };

                rename_menu(k, "pref-dd-surface", anchor_key, f32::max(menu_w, 220.0), list, |s: &mut State| {
                    if let Some(b) = &mut s.batch_rename {
                        b.media.open_dropdown = None;
                    }
                }, layer);
            }
        }
        MediaPopup::SelectMatch => {
            let query_input = crate::rules_ui::field_box(
                k,
                t!("batch_rename.title"),
                t!("batch_rename.type_the_series_anime_or"),
                Some(&icons::SEARCH),
                false,
                &m.query,
                |s| batch_edit(s, |b| &mut b.media.query),
                Some(|s: &mut State, _: &mut Tx| media_rename::start_search(s)),
            );

            let search_bar = row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(query_input.grow(1.0).w(0.0).min_w(0.0))
                .child(
                    Button::new(if m.searching { t!("batch_rename.searching") } else { t!("batch_rename.search_button") })
                        .variant(ButtonVariant::Submit)
                        .disabled(m.searching)
                        .on_press(media_rename::start_search)
                        .build(k)
                        .cursor(Cursor::Pointer),
                );

            let mut body = col().w_full().gap(10.0).child(search_bar);
            if let Some(err) = &m.error {
                body = body.child(text(err.clone()).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
            }

            if !m.candidates.is_empty() {
                // Left: clean hairline-divided list (no heavy nested boxes).
                let mut list = col().key("select-match-list").w_full();
                for (i, cand) in m.candidates.iter().enumerate() {
                    let active = m.selected == Some(i);
                    let thumb = poster_frame(s, k, cand.poster_url.as_deref(), (34.0, 50.0), 3.0, 15.0, k.c.text_faint, PosterFail::Icon);
                    let meta = match cand.year {
                        Some(y) => format!("{y} · {}", cand.kind.label()),
                        None => cand.kind.label().to_string(),
                    };
                    let mut text_col = col()
                        .grow(1.0)
                        .w(0.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(cand.title.clone())
                                .font(if active { k.ty.text_small_medium } else { k.ty.text_small })
                                .color(if active { k.c.text_accent } else { k.c.text_base })
                                .truncate()
                                .w_full()
                                .min_w(0.0),
                        )
                        .child(text(meta).font(k.ty.caption()).color(k.c.text_muted));
                    if let Some(orig) = &cand.original_title {
                        text_col = text_col.child(text(orig.clone()).font(k.ty.caption()).color(k.c.text_faint).truncate().w_full().min_w(0.0));
                    }

                    let mut r = row()
                        .key(format!("pick-cand-{i}"))
                        .role("button")
                        .w_full()
                        .px(10.0)
                        .py(7.0)
                        .gap(10.0)
                        .center_y()
                        .cursor(Cursor::Pointer)
                        .fill(if active { k.alpha(k.c.text_accent, if k.dark { 0.18 } else { 0.09 }) } else { Color::TRANSPARENT })
                        .hover_fill(if active { k.alpha(k.c.text_accent, if k.dark { 0.22 } else { 0.12 }) } else { k.c.hover })
                        .on_press(move |s: &mut State| media_rename::preview_candidate(s, i))
                        .child(
                            el()
                                .w(3.0)
                                .h(34.0)
                                .radius(1.5)
                                .fill(if active { k.c.text_accent } else { Color::TRANSPARENT }),
                        )
                        .child(thumb)
                        .child(text_col);
                    if i + 1 < m.candidates.len() {
                        r = r.border_sides([0.0, 0.0, 1.0, 0.0], k.alpha(k.c.text_base, if k.dark { 0.04 } else { 0.055 }));
                    }
                    list = list.child(r);
                }

                let left_list = ui::opt_surface(k, col().key("select-match-scroll").grow(1.0).w(0.0).h(380.0).min_w(0.0))
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list)
                    .scroll_bar_styled(ui::bar_style(k));

                // Right: large poster artwork & full scrollable synopsis preview.
                let detail_pane: El = if let Some(cand) = m.active_candidate() {
                    let poster_url = cand.poster_url.as_deref();
                    let failed_url = poster_url.filter(|u| s.posters.has_failed(u)).map(str::to_string);
                    let big_poster = poster_frame(s, k, poster_url, (116.0, media_rename::POSTER_PT), 6.0, 28.0, k.c.text_faint, PosterFail::Labeled);
                    let meta = match cand.year {
                        Some(y) => format!("{y} · {} · {}", cand.kind.label(), cand.source.label()),
                        None => format!("{} · {}", cand.kind.label(), cand.source.label()),
                    };
                    let mut inner = col()
                        .w_full()
                        .padding(12.0)
                        .gap(8.0)
                        .child(row().w_full().center().child(big_poster));
                    if let Some(retry_url) = failed_url {
                        inner = inner.child(
                            row().w_full().center().child(
                                Button::new(t!("common.retry"))
                                    .icon(&icons::REFRESH)
                                    .variant(ButtonVariant::Neutral)
                                    .control_size(ControlSize::Regular)
                                    .on_press(move |s: &mut State| {
                                        s.posters.retry(&retry_url);
                                    })
                                    .build(k)
                                    .key("poster-retry")
                                    .cursor(Cursor::Pointer),
                            ),
                        );
                    }
                    inner = inner
                        .child(text(cand.title.clone()).font(k.ty.text_small_medium).color(k.c.text_base).wrap().w_full().min_w(0.0))
                        .child(text(meta).font(k.ty.caption()).color(k.c.text_muted));
                    if !cand.overview.is_empty() {
                        inner = inner.child(text(cand.overview.clone()).font(k.ty.caption()).color(k.c.text_muted).wrap().w_full().min_w(0.0));
                    }
                    ui::opt_surface(k, col().key("select-match-detail").w(248.0).h(380.0))
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(inner)
                        .scroll_bar_styled(ui::bar_style(k))
                } else {
                    el().w(248.0)
                };

                body = body.child(row().w_full().gap(10.0).child(left_list).child(detail_pane));
            } else if !m.searching && m.error.is_none() {
                body = body.child(
                    ui::opt_surface(k, row().w_full().h(120.0).center())
                        .child(text(t!("batch_rename.type_a_title_above_and")).font(k.ty.text_small).color(k.c.text_faint)),
                );
            }

            let can_confirm = m.active_candidate().is_some();
            let buttons = vec![rename_button(k, t!("common.cancel"), false, true, close_popup), rename_button(k, t!("batch_rename.select"), true, can_confirm, media_rename::confirm_selected_candidate)];
            rename_dialog(k, "media-select-match", t!("batch_rename.select_match"), 700.0, body, buttons, close_popup, layer);
        }
        MediaPopup::Analyze => {
            let steps = m.analyze_sample(&m.analyze_input.text, &br.loc);
            crate::rules_ui::render_steps_analyze_modal(
                k,
                "media-analyze-modal",
                t!("batch_rename.analyze_media"),
                &m.analyze_input,
                |s| batch_edit(s, |b| &mut b.media.analyze_input),
                steps,
                close_popup,
                _panel_border,
                layer,
            );
        }
    }
}
