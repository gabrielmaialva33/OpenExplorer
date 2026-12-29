//! The preview's look: the picture or sheet, the header, the counter, the arrows, the media
//! bar and the cards shown while a file loads or can't show.

use super::media::{seek, set_volume, toggle_mute, toggle_play};
use super::*;

/// Width of Rune's zoom bar under the image (`image_zoom::Preview`), which it centres on its own:
/// 2 pt of padding each side, three 24 pt icon buttons (−, +, close), the level's 68 pt, a 1 pt
/// divider with 2 pt each side and four 2 pt gaps between its five parts:
/// 4 + 72 + 68 + 5 + 8 = 157. The counter sits left of it.
pub(super) const ZOOM_BAR_W: f32 = 157.0;
/// Width of the video and audio control bar under the preview, which sits centred like Rune's
/// zoom bar: play/pause, elapsed time, seek slider, duration, divider, mute, volume slider,
/// divider and close. The counter sits left of it.
pub(super) const MEDIA_BAR_W: f32 = 460.0;
/// The arrows' chips, square.
pub(super) const CHIP: f32 = 30.0;

pub(super) fn zoom_of(s: &mut State) -> &mut ImageZoom {
    &mut s.preview_zoom
}

/// "6,5 MB · 01/12/2026", with the type first when `kind` ("Arquivo HEIC · …").
pub(super) fn facts(e: &Entry, kind: bool) -> String {
    let kind = kind.then(|| e.kind_label());
    kind.into_iter().chain(e.size.map(format_size)).chain(e.modified.map(format_date)).collect::<Vec<_>>().join(" · ")
}

#[allow(deprecated)]
pub(super) fn transform_controls(k: &Kit, lb: &Lightbox, zoom: &ImageZoom, window: [f32; 2], natural: [f32; 2]) -> El {
    let is_fill = lb.transform.fill_mode && zoom.zoomed();
    let band_approx = 44.0 + (k.text_size(24.0) - 24.0).max(k.text_size(16.0) - 16.0);
    let (body, fitted) = zoom.measure(window, natural, band_approx);

    let ccw = crate::rules_ui::icon_btn(
        k,
        "image-preview-rotate-ccw".into(),
        &icons::ROTATE_CCW,
        t!("preview.rotate_left"),
        true,
        false,
        |s| rotate(s, -1),
    )
    .size(24.0, 24.0);
    let cw = crate::rules_ui::icon_btn(
        k,
        "image-preview-rotate-cw".into(),
        &icons::ROTATE_CW,
        t!("preview.rotate_right"),
        true,
        false,
        |s| rotate(s, 1),
    )
    .size(24.0, 24.0);
    let div = el().key("image-preview-transform-divider").size(1.0, 16.0).mx(2.0).fill(k.c.border_base);

    let (fill_glyph, fill_label) = if is_fill {
        (&icons::MINIMIZE_2, t!("preview.fit_to_window"))
    } else {
        (&icons::MAXIMIZE_2, t!("preview.fill_window"))
    };
    let fill_ink = if is_fill { k.c.text_accent } else { k.c.icon_muted };
    let mut fill_btn = row()
        .key("image-preview-fill-fit")
        .role("button")
        .label(fill_label.to_string())
        .help(fill_label.to_string())
        .size(24.0, 24.0)
        .center()
        .radius(7.0)
        .instant_changes()
        .transition_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .cursor(Cursor::Pointer)
        .hover_fill(k.alpha(k.c.text_base, 0.08))
        .on_press(move |s: &mut State, tx: &mut Tx| toggle_fill(s, body, fitted, tx))
        .child(icon(fill_glyph, 15.0).color(fill_ink));
    if is_fill {
        fill_btn = fill_btn.fill(k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.14 }));
    }

    let pill = row()
        .key("image-preview-transform-bar")
        .h(28.0)
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .on_background_press(|_: &mut State| {})
        .child(ccw)
        .child(cw)
        .child(div)
        .child(fill_btn);
    ui::popup_surface(k, pill)
}

fn office_overlay_open(s: &State) -> bool {
    s.dialog.is_some()
        || s.compare.is_some()
        || s.licenses.is_some()
        || s.quit_asked
        || s.menu.is_some()
        || s.tree_menu.is_some()
        || s.sidebar_customize.is_some()
        || s.sidebar_section_menu.is_some()
        || s.popup.is_some()
        || s.view_menu_open
        || s.more_menu_open
        || s.view_mode_menu.is_some()
        || s.search_scope_menu.is_some()
        || s.tab_menu.is_some()
        || s.address_menu.is_some()
        || s.address_field_menu.is_some()
        || s.transfer_menu.is_some()
}

pub(super) fn header_icon_btn(
    k: &Kit,
    key: &'static str,
    glyph: &'static rune::Icon,
    label: &'static str,
    active: bool,
    press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    icon_toggle_btn(k, key, glyph, label, 7.0, 15.0, active, false, press)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn icon_toggle_btn(
    k: &Kit,
    key: &'static str,
    glyph: &'static rune::Icon,
    label: &'static str,
    radius: f32,
    icon_size: f32,
    active: bool,
    keeps_selection: bool,
    press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label.to_string())
        .help(label.to_string())
        .size(24.0, 24.0)
        .center()
        .radius(radius)
        .instant_changes()
        .transition_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .cursor(Cursor::Pointer)
        .hover_fill(k.alpha(k.c.text_base, 0.08))
        .on_press(press)
        .child(icon(glyph, icon_size).color(if active { k.c.text_accent } else { k.c.icon_muted }));
    if keeps_selection {
        btn = btn.keeps_text_selection();
    }
    if active {
        btn = btn.fill(k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.14 }));
    }
    btn
}

/// The preview over everything else in the main window, on the dialogs' scrim, in a window of
/// `window` points drawn at `scale` pixels a point.
pub fn layer(s: &State, k: &Kit, window: [f32; 2], scale: f32, layer: &mut Vec<El>) {
    let Some(lb) = &s.preview else { return };
    VIEWPORT.with(|v| v.set((window[0].max(window[1]), scale)));
    let e = &lb.items[lb.at];
    layer.push(el().key("image-preview-scrim").absolute(0.0, 0.0).w_full().h_full().fill(k.c.scrim).token_motion(k.motion.overlay).a11y_hidden());
    let ready = match &lb.shown {
        Shown::Image(image) if image.is_ready() && image.error().is_none() => {
            let active = active_image(lb, image);
            active.intrinsic_size().map(|natural| (active, natural))
        }
        _ => None,
    };
    let many = lb.items.len() >= 2;
    let mut body = if let Some((image, natural)) = ready {
        // The zoom bar on the header's white: only its fill changes, as the kit's radius
        // rounds the picture too.
        let mut bar = k.clone();
        bar.c.layer_01 = ui::popup_fill(k);
        let picture = el().key("image-preview-picture").pixels(image.pixels());
        let flank = transform_controls(k, lb, &s.preview_zoom, window, natural);
        let mut preview = Preview::new(zoom_of, natural, picture)
            .trailing(flank)
            .on_close(close)
            .on_key(key)
            .build(&s.preview_zoom, &bar, window, !s.settings.zoom_animated())
            .child(header(s, k, lb, e));
        if many {
            preview = preview.child(counter(k, lb, window, None, ZOOM_BAR_W));
        }
        preview
    } else if matches!(lb.shown, Shown::Doc(_)) {
        let level = format!("{}%", preview_text::LEVELS[lb.level.min(preview_text::LEVELS.len() - 1)]);
        let mut root = waiting_root(Some(preview_text::scroll_key(lb.seq)))
            .child(preview_text::sheet_with_find(s, k, doc, lb.seq, lb.level, wide(lb), window, Some(&lb.find)))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, level, zoom_text, close));
        if lb.find.open {
            root = root.child(find::bar(k, lb, window));
        }
        if many {
            root = root.child(counter(k, lb, window, None, ZOOM_BAR_W));
        }
        root
    } else if let Shown::Pdf(doc) = &lb.shown
        && doc.opened()
    {
        // The zoom's percent in this window, not the one the pages were last laid out in.
        preview_pdf::shown_in(window, scale);
        let level = format!("{}%", doc.percent(lb.pdf_zoom).round());
        let page = (doc.pages() >= 2).then(|| preview_pdf::page_chip(k, doc));
        let mut root = waiting_root(Some(preview_pdf::scroll_key(lb.seq)))
            .child(preview_pdf::pages(k, doc, lb.pdf_zoom, window, scale, s.waker.clone(), lb.find.version))
            .child(header(s, k, lb, e))
            .child(preview_text::zoom_bar(k, level, zoom_pdf, close));
        if lb.find.open {
            root = root.child(find::bar(k, lb, window));
        }
        if many || page.is_some() {
            root = root.child(counter(k, lb, window, page, ZOOM_BAR_W));
        }
        root
    } else if let Shown::Media(player) = &lb.shown {
        // A video draws even while it opens: it only opens once a frame draws it.
        let is_audio = player.is_audio();
        let shown = if is_audio { audio_card(k, lb, e, player) } else { video(player) };
        let mut root = waiting_root(None).child(shown).child(header(s, k, lb, e)).child(media_bar(k, lb, player));
        if many {
            root = root.child(counter(k, lb, window, None, MEDIA_BAR_W));
        }
        if let Some(info_chip) = media_info_chip(k, lb, window, is_audio) {
            root = root.child(info_chip);
        }
        if !is_audio
            && let Some(tip) = super::scrubber::popover(k, &lb.scrubber, window)
        {
            root = root.child(tip);
        }
        root
    } else if let Shown::Office(office) = &lb.shown {
        let overlay_open = office_overlay_open(s);
        match office.attach_once() {
            Ok(()) => {
                office.set_visible(!overlay_open);
                if !overlay_open {
                    office.sync_rect();
                }
                let host = if overlay_open {
                    el().key(format!("preview-office-{}", lb.seq)).w_full().h_full()
                } else {
                    el().key(format!("preview-office-{}", lb.seq)).w_full().h_full().native_view_under(office.view())
                };
                let sheet = col()
                    .key(format!("preview-office-card-{}", lb.seq))
                    .w_full()
                    .h_full()
                    .padding(8.0)
                    .on_background_press(|_: &mut State| {})
                    .child(host);
                #[cfg(windows)]
                let pins = (
                    Some(crate::win_preview::PREVIEW_PIN_LEFT),
                    Some(crate::win_preview::PREVIEW_PIN_TOP),
                    Some(crate::win_preview::PREVIEW_PIN_RIGHT),
                    Some(crate::win_preview::PREVIEW_PIN_BOTTOM),
                );
                #[cfg(not(windows))]
                let pins = (Some(44.0), Some(56.0), Some(44.0), Some(56.0));
                let card = ui::popup_surface(k, sheet).pin(pins.0, pins.1, pins.2, pins.3);
                let mut root = waiting_root(None).child(card).child(header(s, k, lb, e));
                if many {
                    root = root.child(counter(k, lb, window, None, 0.0));
                }
                root
            }
            Err(why) => waiting_root(None).child(fallback(k, e, &why, false)),
        }
    } else {
        let card = match &lb.shown {
            Shown::Image(image) if image.is_ready() => {
                let retry = matches!(lb.loc, Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. });
                let msg = if retry {
                    image.error().map(|err| err.0.as_str()).filter(|m| !m.is_empty()).unwrap_or(t!("preview.couldnt_read_this_image"))
                } else {
                    t!("preview.couldnt_read_this_image")
                };
                fallback(k, e, msg, retry)
            }
            Shown::Loading | Shown::Shell(_) | Shown::Image(_) | Shown::Doc(_) | Shown::Pdf(_) | Shown::Media(_) | Shown::Office(_) => loading(k, e),
            Shown::Failed(why) => {
                let retry = matches!(lb.loc, Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. });
                fallback(k, e, why, retry)
            }
        };
        waiting_root(None).child(card)
    };
    if many {
        body = body.child(arrow(k, true, lb.images, window)).child(arrow(k, false, lb.images, window));
    }
    layer.push(body);
}

/// The root while there's no picture to zoom (a text file, loading, or no preview): what Rune's
/// preview root does, with the same key, so the keys and focus work alike. The wheel anywhere
/// scrolls the text file's view keyed `scroll`, when there's one; else it does nothing.
pub(super) fn waiting_root(scroll: Option<String>) -> El {
    let root = el()
        .key(image_zoom::KEY)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .modal_tx(false, escape_or_close)
        // A press on the backdrop closes it; the cards keep theirs.
        .on_background_press(close)
        .focusable(true)
        .no_focus_ring()
        .on_key(waiting_key);
    match scroll {
        Some(key) => root.wheel_scrolls(key),
        None => root.on_wheel(|_: &mut State, _, _: &mut Tx| true),
    }
}

/// The file's name and facts and Abrir, on a pop-up surface centred at the top; for a text
/// file or a PDF, the button for its width before Abrir.
#[allow(deprecated)]
pub(super) fn header(s: &State, k: &Kit, lb: &Lightbox, e: &Entry) -> El {
    let words = row()
        .gap(8.0)
        .pr(6.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .child(ui::entry_icon(s, &lb.loc, e, 16.0))
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).truncate().shrink().min_w(0.0).max_w(320.0))
        .child(text(facts(e, false)).font(k.ty.text_xsmall).color(k.c.text_muted));
    // The size Rune's zoom bar gives its own buttons: 24 pt high, close sides.
    let open = Button::new(t!("common.open")).icon(&icons::EXTERNAL_LINK).variant(ButtonVariant::Neutral).size(rune_kit::ButtonSize::Small).on_press(open_in_app).build(k).key("image-preview-open");
    let bar = row()
        .key("image-preview-header")
        .h(28.0)
        .pl(8.0)
        .pr(2.0)
        .gap(2.0)
        .center_y()
        .min_w(0.0)
        .on_background_press(|_: &mut State| {})
        .child(words)
        .child(el().size(1.0, 16.0).mx(2.0).fill(k.c.border_base));
    let bar = if can_export_webp(lb) {
        let copy_btn = crate::rules_ui::icon_btn(
            k,
            "image-preview-copy-webp".into(),
            &icons::M_COPY,
            t!("preview.copy_as_webp"),
            true,
            false,
            copy_as_webp,
        )
        .size(24.0, 24.0);
        let save_btn = header_icon_btn(
            k,
            "image-preview-save-webp",
            &icons::DOWNLOAD,
            t!("preview.save_as_webp"),
            false,
            save_as_webp,
        );
        bar.child(copy_btn).child(save_btn)
    } else {
        bar
    };
    let bar = if preview_text::form(e).is_some() || preview_pdf::is_pdf(e) {
        let find_btn = header_icon_btn(
            k,
            "image-preview-find",
            &icons::SEARCH,
            t!("preview.find_in_file"),
            lb.find.open,
            toggle_find,
        );
        let wide = if preview_pdf::is_pdf(e) { lb.pdf_zoom == Zoom::Width } else { wide(lb) };
        let (glyph, label) = if wide { (&icons::FOLD_HORIZONTAL, t!("preview.reading_width")) } else { (&icons::UNFOLD_HORIZONTAL, t!("preview.full_width")) };
        bar.child(find_btn)
            .child(crate::rules_ui::icon_btn(k, "image-preview-width".into(), glyph, label, true, false, toggle_width).size(24.0, 24.0))
    } else {
        bar
    };
    let bar = if can_print(lb) {
        let print_keys: &[&str] = if cfg!(target_os = "macos") { &["⌘", "P"] } else { &["Ctrl", "P"] };
        let print_btn = crate::rules_ui::icon_btn(
            k,
            "image-preview-print".into(),
            &icons::PRINTER,
            t!("preview.print"),
            true,
            false,
            print_current,
        )
        .size(24.0, 24.0)
        .help_keys(print_keys.iter().copied());
        bar.child(print_btn)
    } else {
        bar
    };
    let bar = bar.child(open);
    row().key("image-preview-top").pin(Some(EDGE), Some(EDGE), Some(EDGE), None).justify_center().child(ui::popup_surface(k, bar))
}

/// "3 of 12", left of the bottom bar of `bar_w` points and level with it (when there are
/// several files); then `page`, a PDF's page chip, when there's one.
pub(super) fn counter(k: &Kit, lb: &Lightbox, window: [f32; 2], page: Option<El>, bar_w: f32) -> El {
    let right = window[0] / 2.0 + bar_w / 2.0 + 8.0;
    let mut chips = row().key("image-preview-count-row").pin(Some(0.0), None, Some(right), Some(EDGE)).justify_end().gap(8.0);
    if lb.items.len() >= 2 {
        let words = tr!("preview.position", at = lb.at + 1, total = lb.items.len());
        let chip = row()
            .key("image-preview-count")
            .h(28.0)
            .px(12.0)
            .center_y()
            .on_background_press(|_: &mut State| {})
            .child(text(words).font(k.ty.text_small.features("'tnum' 1")).color(k.c.text_muted));
        chips = chips.child(ui::popup_surface(k, chip));
    }
    chips.children(page)
}

/// The previous (`back`) or next file, on a chip at the window's side, named an image's when
/// they're all `images`.
pub(super) fn arrow(k: &Kit, back: bool, images: bool, window: [f32; 2]) -> El {
    let label = match (back, images) {
        (true, true) => t!("preview.previous_image"),
        (true, false) => t!("preview.previous_file"),
        (false, true) => t!("preview.next_image"),
        (false, false) => t!("preview.next_file"),
    };
    let (key, glyph, by) = if back { ("image-preview-previous", &icons::CHEVRON_LEFT, -1) } else { ("image-preview-next", &icons::CHEVRON, 1) };
    let button = crate::rules_ui::icon_btn(k, key.into(), glyph, label, true, false, move |s: &mut State| step(s, by));
    let x = if back { 4.0 } else { window[0] - 4.0 - CHIP };
    let chip = row().key(format!("{key}-chip")).size(CHIP, CHIP).center().on_background_press(|_: &mut State| {}).child(button);
    ui::popup_surface(k, chip).absolute(x, ((window[1] - CHIP) / 2.0).max(0.0))
}

/// The name beside a spinner while the image comes.
pub(super) fn loading(k: &Kit, e: &Entry) -> El {
    let card = row()
        .key("image-preview-loading")
        .h(44.0)
        .pl(16.0)
        .pr(18.0)
        .gap(10.0)
        .center_y()
        .min_w(0.0)
        .on_background_press(|_: &mut State| {})
        .child(Spinner::new().size(16.0).color(k.c.text_base).build(k))
        .child(text(shown(&e.name)).font(k.ty.text_small).color(k.c.text_base).truncate().shrink().min_w(0.0).max_w(480.0));
    col().key("image-preview-loading-area").pin(Some(EDGE), Some(44.0), Some(EDGE), Some(44.0)).center().child(ui::popup_surface(k, card))
}

/// `m:ss` (or `h:mm:ss` past an hour), rounded down to whole seconds.
pub(super) fn format_media_time(seconds: f64) -> String {
    let total = if seconds.is_finite() { seconds.max(0.0).floor() as u64 } else { 0 };
    let hours = total / 3600;
    let mins = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 { format!("{hours}:{mins:02}:{secs:02}") } else { format!("{mins}:{secs:02}") }
}

/// What a press on the video or the audio file's card says it does: play, or pause.
pub(super) fn play_label(player: &Player) -> &'static str {
    if player.is_playing() { t!("preview.pause") } else { t!("preview.play") }
}

/// The video, as large as it fits between the header and the bottom, and the arrows (where a
/// text file's sheet sits). A press on it plays or pauses.
pub(super) fn video(player: &Player) -> El {
    el().key("preview-media-video")
        .pin(Some(44.0), Some(56.0), Some(44.0), Some(56.0))
        .video(player, SurfaceFit::Fit)
        .role("button")
        .label(play_label(player))
        .on_press(toggle_play)
}

/// Floating bottom bar shared by video and audio: play/pause, position scrub slider with tabular
/// timestamps, mute button, volume slider and close.
pub(super) fn media_bar(k: &Kit, lb: &Lightbox, player: &Player) -> El {
    let playing = player.is_playing();
    let play_glyph = if playing { &icons::MEDIA_PAUSE } else { &icons::MEDIA_PLAY };
    let play_words = play_label(player);
    let play_btn = IconButton::new(play_glyph).variant(IconButtonVariant::Ghost).label(play_words).help(play_words).on_press(toggle_play).build(k).key("preview-media-play");

    let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
    let pos = dur.map_or(0.0, |d| player.time().clamp(0.0, d));
    let elapsed_txt = format_media_time(pos);
    let total_txt = dur.map(format_media_time).unwrap_or_else(|| "--:--".into());
    let tnum = k.ty.text_xsmall.features("'tnum' 1");
    let elapsed = text(elapsed_txt.clone()).font(tnum).color(k.c.text_muted).px(4.0);
    let total = text(total_txt).font(tnum).color(k.c.text_muted).px(4.0);

    let is_video = !player.is_audio();
    let scrub = Slider::new("preview-media-seek", pos as f32)
        .range(0.0..=dur.unwrap_or(1.0) as f32)
        .control_size(ControlSize::Small)
        .fill()
        .label(t!("preview.seek"))
        .hide_label()
        .value_text(elapsed_txt)
        .keyboard_step(5.0)
        .disabled(dur.is_none())
        .on_change(move |s: &mut State, v, done| {
            seek(s, f64::from(v), done);
            if is_video {
                super::scrubber::on_drag(s, f64::from(v), done);
            }
        })
        .build(k);
    let mut scrub_wrap = row().key("preview-media-seek-wrap").grow(1.0).min_w(80.0).h_full().center_y().child(scrub);
    if is_video {
        scrub_wrap = scrub_wrap
            .on_pointer_move_local(|s: &mut State, ev, _| super::scrubber::on_hover_move(s, ev))
            .on_hover_change(|s: &mut State, h, _| super::scrubber::on_hover_change(s, h));
    }

    let has_sound = player.has_sound().unwrap_or(true);
    let effective_vol = if !has_sound || lb.muted { 0.0 } else { lb.volume };
    let vol_glyph = if effective_vol <= 0.001 {
        &icons::VOLUME_OFF
    } else if effective_vol <= 0.5 {
        &icons::VOLUME_LOW
    } else {
        &icons::VOLUME_HIGH
    };
    let vol_label = if lb.muted { t!("preview.unmute") } else { t!("preview.mute") };
    let mute_btn = IconButton::new(vol_glyph)
        .variant(IconButtonVariant::Ghost)
        .label(vol_label)
        .help(vol_label)
        .disabled(!has_sound)
        .on_press(toggle_mute)
        .build(k)
        .key("preview-media-mute");
    let vol_slider = Slider::new("preview-media-volume", effective_vol)
        .range(0.0..=1.0)
        .control_size(ControlSize::Mini)
        .width(64.0)
        .label(t!("preview.volume"))
        .hide_label()
        .value_text(format!("{}%", (effective_vol * 100.0).round() as u32))
        .keyboard_step(0.1)
        .disabled(!has_sound)
        .on_change(|s: &mut State, v, _| set_volume(s, v))
        .build(k)
        .mr(2.0);

    let close_btn = IconButton::new(k.glyph.close).variant(IconButtonVariant::Ghost).label(rune::labels::label(rune::Label::Close)).on_press(close).build(k).key(rune_kit::image_zoom::CLOSE_KEY);

    let divider = |key: &'static str| el().key(key).size(1.0, 16.0).mx(2.0).fill(k.c.border_base);
    let bar = row()
        .key("image-preview-controls")
        .w(MEDIA_BAR_W)
        .h(28.0)
        .padding(2.0)
        .gap(2.0)
        .center_y()
        .radius(8.0)
        .fill(ui::popup_fill(k))
        .on_background_press(|_: &mut State| {})
        .child(play_btn)
        .child(elapsed)
        .child(scrub_wrap)
        .child(total)
        .child(divider("preview-media-divider-1"))
        .child(mute_btn)
        .child(vol_slider)
        .child(divider("image-preview-divider"))
        .child(close_btn);
    row().pin(Some(0.0), None, Some(0.0), Some(EDGE)).justify_center().child(k.elevate(bar, &k.elevation.floating))
}

/// Compact metadata pill flanking the right side of the media control bar (symmetric to `counter`).
pub(super) fn media_info_chip(k: &Kit, lb: &Lightbox, window: [f32; 2], is_audio: bool) -> Option<El> {
    let summary = lb.media_info.as_ref()?.preview_summary(is_audio)?;
    let left = window[0] / 2.0 + MEDIA_BAR_W / 2.0 + 8.0;
    let max_w = (window[0] - left - EDGE).max(0.0);
    if max_w < 80.0 {
        return None;
    }
    let chip = row()
        .key("preview-media-info")
        .h(28.0)
        .px(10.0)
        .max_w(max_w)
        .min_w(0.0)
        .center_y()
        .help(summary.clone())
        .on_background_press(|_: &mut State| {})
        .child(text(summary).font(k.ty.text_xsmall.features("'tnum' 1")).color(k.c.text_muted).truncate().shrink().min_w(0.0));
    Some(row().key("preview-media-info-row").pin(Some(left), None, Some(EDGE), Some(EDGE)).justify_start().child(ui::popup_surface(k, chip)))
}

/// Clean card for an audio file with interactive waveform, paired with the shared bottom
/// [`media_bar`]. A press on the card header toggles play or pause.
pub(super) fn audio_card(k: &Kit, lb: &Lightbox, e: &Entry, player: &Player) -> El {
    let (_, badge_fill, badge_ink) = crate::ui::tone(k, crate::ui::Tone::Orange);
    let playing = player.is_playing();
    let status = if playing { t!("preview.playing") } else { t!("preview.paused") };
    let dur = player.duration().filter(|d| d.is_finite() && *d > 0.0);
    let pill_text = if let Some(d) = dur {
        format!("{status} · {} / {}", format_media_time(player.time().clamp(0.0, d)), format_media_time(d))
    } else {
        status.to_string()
    };
    let pill = row()
        .h(22.0)
        .px(10.0)
        .center()
        .radius(11.0)
        .fill(if playing { badge_fill } else { k.c.layer_02 })
        .child(text(pill_text).font(k.ty.text_xsmall.features("'tnum' 1")).color(if playing { badge_ink } else { k.c.text_muted }));
    let badge = row().size(44.0, 44.0).center().radius(22.0).fill(badge_fill).child(icon(&icons::MUSIC, 22.0).color(badge_ink));
    let meta = facts(e, false);
    let mut title_col = col()
        .grow(1.0)
        .w(0.0)
        .min_w(0.0)
        .gap(2.0)
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).truncate().w_full().min_w(0.0));
    if !meta.is_empty() {
        title_col = title_col.child(text(meta).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().w_full().min_w(0.0));
    }
    let head = row()
        .key("preview-media-audio")
        .w_full()
        .gap(12.0)
        .center_y()
        .role("button")
        .label(play_label(player))
        .cursor(Cursor::Pointer)
        .on_press(toggle_play)
        .child(badge)
        .child(title_col)
        .child(pill);
    let mut card = col()
        .key("preview-media-audio-card")
        .w(520.0)
        .px(24.0)
        .py(20.0)
        .gap(14.0)
        .on_background_press(|_: &mut State| {})
        .child(head);
    if let Some(wf) = super::waveform::view(k, &lb.waveform, player) {
        card = card.child(wf);
    }
    col().key("preview-media-audio-area").pin(Some(EDGE), Some(56.0), Some(EDGE), Some(56.0)).center().child(ui::popup_surface(k, card))
}

/// No picture: the file, `why`, and a way to open it in its program (or retry a failed cloud fetch).
pub(super) fn fallback(k: &Kit, e: &Entry, why: &str, retry: bool) -> El {
    let small = |words: String| text(words).font(k.ty.text_xsmall).color(k.c.text_muted).align(Align::Center).wrap().w_full().min_w(0.0);
    let open = Button::new(t!("preview.open_in_default_app")).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular).on_press(open_in_app).build(k).key("image-preview-open");
    let mut actions = row().mt(16.0).gap(8.0);
    if retry {
        let retry_btn = Button::new(t!("common.retry"))
            .icon(&icons::REFRESH)
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Regular)
            .on_press(|s: &mut State| retry_image(s))
            .build(k)
            .key("image-preview-retry");
        actions = actions.child(retry_btn);
    }
    actions = actions.child(open);
    let glyph = if e.kind() == Kind::Audio {
        &icons::MUSIC
    } else if e.kind() == Kind::Video {
        &icons::FILM
    } else if preview_text::form(e).is_some() || preview_pdf::is_pdf(e) {
        &icons::FILE_TEXT
    } else {
        &icons::PICTURE
    };
    let card = col()
        .key("image-preview-fallback")
        .w(340.0)
        .px(24.0)
        .pt(24.0)
        .pb(20.0)
        .items_center()
        .on_background_press(|_: &mut State| {})
        .child(icon(glyph, 32.0).color(k.c.icon_muted))
        .child(text(shown(&e.name)).font(k.ty.text_small_medium).color(k.c.text_base).align(Align::Center).truncate().w_full().min_w(0.0).mt(12.0))
        .child(small(facts(e, true)))
        .child(small(why.to_string()).mt(2.0))
        .child(actions);
    col().key("image-preview-fallback-area").pin(Some(EDGE), Some(44.0), Some(EDGE), Some(44.0)).center().child(ui::popup_surface(k, card))
}
