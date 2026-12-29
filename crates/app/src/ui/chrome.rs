use super::*;

// ---------------------------------------------------------------------------------------------
// Transfer queue

/// The queue's columns, as in Air Explorer.
const QUEUE_LABELS: [Key; 8] = [
    key!("ui.operation"),
    key!("ui.source"),
    key!("ui.destination"),
    key!("ui.status"),
    key!("ui.size"),
    key!("ui.progress"),
    key!("ui.speed"),
    key!("ui.time_left"),
];

/// A row of the queue, and its column header.
const QUEUE_ROW_H: f32 = 24.0;
const QUEUE_HEADER_H: f32 = 24.0;
/// The first column: the row's Pause/Resume + Cancelar, or Remover da lista, in view however
/// wide the others are made.
const QUEUE_ACTION_W: f32 = 54.0;

fn queue_cell(w: f32) -> El {
    row().w(w).h_full().px(6.0).gap(6.0).center_y().clip_soft(0.0)
}

/// Origem or Destino: the disk's (or Drive's) icon and the path.
fn queue_end(s: &State, k: &Kit, w: f32, end: &transfers::End) -> El {
    let glyph = match &end.disk {
        Some(disk) => shell_icon(s, Some(&sysicons::drive_key(disk)), &icons::DISK, 14.0),
        None => icon(&icons::CLOUD, 14.0),
    };
    queue_cell(w).child(glyph).child(text(end.text.clone()).font(k.ty.text_xsmall).color(k.c.text_base).truncate().shrink().min_w(0.0).help_when_truncated(end.text.clone()))
}

/// The bar with its percentage over it, as in Air Explorer, in rounded corners and a soft
/// edge: both live values of the row, so a transfer moving on redraws them without building
/// the view again.
fn queue_bar(k: &Kit, shown: &transfers::Shown, failed: bool) -> El {
    let ink = if failed { k.c.danger.fg } else { k.c.text_accent };
    let fill = el().key("fill").w_full().h_full().radius(3.0).fill(k.alpha(ink, if k.dark { 0.45 } else { 0.30 })).live_rect(&shown.fill);
    row()
        .key("bar")
        .role("progressbar")
        .label(t!("ui.progress"))
        .range_value(0.0, 0.0, 1.0)
        .live_range_value(&shown.fraction)
        .w(0.0)
        .grow(1.0)
        .max_w(transfers::BAR_MAX)
        .h(transfers::BAR_H)
        .radius(4.0)
        .clip_rounded(4.0)
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.16 } else { 0.14 }))
        .fill(k.alpha(k.c.text_base, if k.dark { 0.05 } else { 0.025 }))
        .child(fill)
        .child(row().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().child(text(shown.percent.get().to_string()).w_full().align(Align::Center).font(k.ty.text_xsmall).color(k.c.text_base).live_text(&shown.percent)))
}

fn queue_row(s: &State, k: &Kit, t_: &transfers::Transfer) -> El {
    let p = &t_.progress;
    let w = s.layout.queue_cols;
    let muted = |t: String| text(t).font(k.ty.text_xsmall).color(k.c.text_base).truncate().shrink().min_w(0.0);
    // A live text paints inside the box it was laid out in: the cell's width, not its words'.
    let live = |value: &rune::LiveText, ink: Color| muted(value.get().to_string()).w(0.0).grow(1.0).color(ink).live_text(value);
    // The stage as a pill in its tone, as Sincronizar's actions are drawn.
    let pause = p.pause_reason();
    let shade = match p.stage() {
        Stage::Waiting | Stage::Running if p.cancelled() => Tone::Orange,
        Stage::Waiting | Stage::Running if pause != crate::ops::PauseReason::None => Tone::Orange,
        Stage::Waiting | Stage::Skipped => Tone::Grey,
        Stage::Running => Tone::Green,
        Stage::Done => Tone::Blue,
        Stage::Cancelled => Tone::Orange,
        Stage::Failed => Tone::Red,
    };
    let (_, fill, ink) = tone(k, shade);
    let failed = p.stage() == Stage::Failed;
    let label = live(&t_.shown.state, ink).font(rune::TextStyle { weight: 500.0, ..k.ty.text_xsmall }).align(Align::Center);
    // On hover, the words as the row was last built: a failure's stay as they are.
    let label = if failed { label } else { label.help_when_truncated(t_.state_text()) };
    // A fixed width: its words change while it runs ("Em andamento · 120 de 1.946"), and a
    // live text paints inside the box it was laid out in.
    let pill = row().key("state-pill").w((w[3] - 12.0).clamp(0.0, 170.0)).h(20.0).px(8.0).center_y().radius(10.0).fill(fill).child(label);
    let mut state_cell = queue_cell(w[3]).child(pill);
    if failed {
        state_cell = state_cell.help(p.error());
    }
    let (op_icon, op) = match t_.op {
        transfers::Op::Copy => (&icons::M_COPY, t_.op.label()),
        transfers::Op::Move => (&icons::M_CUT, t_.op.label()),
        transfers::Op::Upload => (&icons::UPLOAD, t_.op.label()),
        transfers::Op::Download => (&icons::DOWNLOAD, t_.op.label()),
    };
    let row_ref = p.clone();
    let action_cell = if p.over() {
        row()
            .w(QUEUE_ACTION_W)
            .h_full()
            .center()
            .child(crate::rules_ui::icon_btn(k, "queue-remove".into(), &icons::M_DELETE, t!("ui.remove_from_list"), true, false, move |s: &mut State| actions::remove_transfer(s, &row_ref)).size(22.0, 22.0))
    } else {
        let row_pause = p.clone();
        let pause_btn = if p.is_paused() {
            crate::rules_ui::icon_btn(k, "queue-resume".into(), &icons::MEDIA_PLAY, t!("transfers.resume"), !p.cancelled(), false, move |s: &mut State| actions::resume_transfer(s, &row_pause))
        } else {
            crate::rules_ui::icon_btn(k, "queue-pause".into(), &icons::MEDIA_PAUSE, t!("transfers.pause"), !p.cancelled(), false, move |s: &mut State| actions::pause_transfer(s, &row_pause))
        };
        let cancel_btn = crate::rules_ui::icon_btn(k, "queue-cancel".into(), k.glyph.close, t!("common.cancel"), !p.cancelled(), false, move |s: &mut State| {
            actions::cancel_transfer(&row_ref);
            crate::power::sync_keep_awake(s);
        });
        row().w(QUEUE_ACTION_W).h_full().center().gap(2.0).child(pause_btn.size(22.0, 22.0)).child(cancel_btn.size(22.0, 22.0))
    };
    row()
        .key(format!("t-{:p}", std::sync::Arc::as_ptr(p)))
        .role("row")
        .label(format!("{op} {}", t_.from.text))
        .w_full()
        .h(QUEUE_ROW_H)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], k.alpha(k.c.text_base, if k.dark { 0.05 } else { 0.045 }))
        .hover(k.alpha(k.c.text_base, 0.035))
        .on_secondary_press({
            let row = p.clone();
            move |s: &mut State, at: rune::PointerPress, _: &mut Tx| s.transfer_menu = Some((Some(row.clone()), at))
        })
        .child(action_cell)
        .child(queue_cell(w[0]).child(icon(op_icon, 14.0).color(k.c.icon_muted)).child(muted(op.into())))
        .child(queue_end(s, k, w[1], &t_.from))
        .child(queue_end(s, k, w[2], &t_.to))
        .child(state_cell)
        .child(queue_cell(w[4]).child(live(&t_.shown.size, k.c.text_muted)))
        .child(queue_cell(w[5]).child(queue_bar(k, &t_.shown, failed)))
        .child(queue_cell(w[6]).child(live(&t_.shown.speed, k.c.text_muted)))
        .child(queue_cell(w[7]).child(live(&t_.shown.left, k.c.text_muted)))
}

/// The transfer queue under the panes: its top says how many are under way and how far all of
/// them are, with Limpar finalizadas and Cancelar todas; under it the table, a row per item.
/// It shows only while there's a row; its top edge drags to change its height, and its
/// columns resize as the file list's do.
pub(super) fn transfers(s: &State, k: &Kit) -> El {
    if s.transfers.is_empty() {
        return el().key("queue-wrap");
    }
    let (mut running, mut waiting, mut paused_offline, mut paused_manual, mut failed, mut done) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    for t in &s.transfers {
        let p = &t.progress;
        match p.stage() {
            Stage::Waiting | Stage::Running if p.pause_reason() == crate::ops::PauseReason::Offline => paused_offline += 1,
            Stage::Waiting | Stage::Running if p.pause_reason() == crate::ops::PauseReason::Manual => paused_manual += 1,
            Stage::Running => running += 1,
            Stage::Waiting => waiting += 1,
            Stage::Failed => failed += 1,
            Stage::Done => done += 1,
            _ => {}
        }
    }
    let chip = |key: &'static str, dot: Option<Tone>, words: String| count_chip(k, key, dot.map_or_else(el, |t| tone_dot(k, t)), words);
    let mut chips = row().key("queue-chips").gap(8.0).center_y().grow(1.0).shrink().min_w(0.0).clip_soft(0.0);
    if running > 0 {
        chips = chips.child(chip("queue-running", Some(Tone::Green), tr!("ui.queue_in_progress", number = thousands(running))));
    }
    if waiting > 0 {
        chips = chips.child(chip("queue-waiting", None, tr!("ui.queue_waiting", number = thousands(waiting))));
    }
    if paused_offline > 0 {
        chips = chips.child(chip("queue-paused-offline", Some(Tone::Orange), tn!("ui.queue_paused_offline", paused_offline, number = thousands(paused_offline))));
    }
    if paused_manual > 0 {
        chips = chips.child(chip("queue-paused", Some(Tone::Orange), tn!("ui.queue_paused", paused_manual, number = thousands(paused_manual))));
    }
    if failed > 0 {
        chips = chips.child(chip("queue-failed", Some(Tone::Red), tr!("ui.queue_failed", number = thousands(failed))));
    }
    if done > 0 {
        chips = chips.child(chip("queue-done", Some(Tone::Blue), tn!("ui.queue_done", done, number = thousands(done))));
    }
    let any_pausable = s.transfers.iter().any(|t| !t.progress.over() && !t.progress.cancelled() && !t.progress.is_paused());
    let any_resumable = s.transfers.iter().any(|t| !t.progress.over() && !t.progress.cancelled() && t.progress.is_paused());
    let any_over = s.transfers.iter().any(|t| t.progress.over());
    let any_live = s.transfers.iter().any(|t| !t.progress.over());
    let top = row()
        .key("queue-top")
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.07 }))
        .child(text(t!("common.transfers")).font(k.ty.text_small_medium).color(k.c.text_base).mr(4.0))
        .child(chips)
        .child(queue_totals(s, k))
        .child(crate::rules_ui::icon_btn(k, "queue-pause-all".into(), &icons::MEDIA_PAUSE, t!("ui.pause_all"), any_pausable, false, actions::pause_all_transfers))
        .child(crate::rules_ui::icon_btn(k, "queue-resume-all".into(), &icons::MEDIA_PLAY, t!("ui.resume_all"), any_resumable, false, actions::resume_all_transfers))
        .child(crate::rules_ui::icon_btn(k, "queue-clear".into(), &icons::ERASER, t!("ui.clear_finished"), any_over, false, actions::clear_transfers))
        .child(crate::rules_ui::icon_btn(k, "queue-cancel-all".into(), k.glyph.close, t!("ui.cancel_all"), any_live, false, actions::cancel_all_transfers));

    let w = s.layout.queue_cols;
    let total: f32 = w.iter().sum::<f32>() + QUEUE_ACTION_W;
    let grips = (0..8).map(|i| {
        let edge = QUEUE_ACTION_W + w[..=i].iter().sum::<f32>();
        grip(k, &format!("queue-grip-{i}"), edge, QUEUE_HEADER_H, move |s| &mut s.layout.queue_cols[i], layout::QUEUE_COLS[i], move |v| layout::clamp_queue_col(i, v))
    });
    // The columns' names, muted and without lines between them; the grips still resize them.
    let header = row()
        .key("queue-header")
        .w_full()
        .h(QUEUE_HEADER_H)
        .fill(k.c.bg_base)
        .sticky_top(0.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.05 }))
        .child(el().w(QUEUE_ACTION_W))
        .children(QUEUE_LABELS.iter().enumerate().map(|(i, &label)| queue_cell(w[i]).child(text(openexplorer_i18n::text(label)).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().min_w(0.0))))
        .children(grips);
    // Only the rows in view are built: copying a 5,000-file folder makes 5,000 rows.
    let kit = k.clone();
    let rows = col()
        .key("queue-rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            s.transfers.len(),
            QUEUE_ROW_H,
            |s: &State, i| Cow::Owned(format!("t-{:p}", std::sync::Arc::as_ptr(&s.transfers[i].progress))),
            move |s: &State, i| queue_row(s, &kit, &s.transfers[i]),
        )
        .virtual_rows_version((s.queue_version, k.dark, s.settings.language.name(), s.layout.queue_cols.map(f32::to_bits)));
    // One viewport scrolls both ways, as the file list's: sideways when the columns are wider
    // than the window, with the header stuck to the top.
    let table = col().key("queue-table").w_full().min_w(total).child(header).child(rows);
    let queue = col()
        .key("queue")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .clip_rounded(0.0)
        .fill(k.c.bg_base)
        // It runs to the window's left, right and bottom edges, which draw its line there.
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .on_secondary_press(|s: &mut State, at: rune::PointerPress, _: &mut Tx| s.transfer_menu = Some((None, at)))
        .child(top)
        // As in the file list: the bar runs below the header, beside the rows.
        .child(crate::scrollbars::xy_bars(k, "queue-viewport", col().key("queue-viewport").w_full().h_full().scroll_xy().child(table), QUEUE_HEADER_H, 22.0, s.waker.clone()).w_full().grow(1.0).min_h(0.0));
    // The strip above the queue drags up and down to change its height. On a window too
    // short for it, the queue gives way rather than the panes.
    let edge = splitter(k, "queue-edge", 6.0, Split::Up, |s: &mut State| &mut s.layout.queue_h, layout::QUEUE_H, layout::clamp_queue_h);
    col().key("queue-wrap").w_full().h(s.layout.queue_h + 6.0).shrink().min_h(layout::QUEUE_H_MIN).child(edge).child(queue)
}

/// The queue's top while something is under way: "0,25 / 4,41 GB", a thin bar, and the speed
/// of everything running.
fn queue_totals(s: &State, k: &Kit) -> El {
    if s.transfers_live == 0 {
        return el().key("totals");
    }
    let sums = &s.queue_totals;
    // Live texts paint inside the box they were laid out in: wide enough for the most they say.
    let small = |value: &rune::LiveText, w: f32| text(value.get().to_string()).w(w).align(Align::End).font(k.ty.text_xsmall).color(k.c.text_muted).live_text(value);
    let (bar_w, bar_h) = transfers::TOTAL_BAR;
    row()
        .key("totals")
        .gap(8.0)
        .mr(6.0)
        .center_y()
        .child(small(&sums.text, 140.0))
        .child(
            row()
                .w(bar_w)
                .h(bar_h)
                .radius(bar_h / 2.0)
                .clip_rounded(bar_h / 2.0)
                .fill(k.alpha(k.c.text_base, if k.dark { 0.12 } else { 0.08 }))
                .child(el().w_full().h_full().fill(k.c.text_accent).live_rect(&sums.fill)),
        )
        .child(small(&sums.speed, 76.0))
}


// ---------------------------------------------------------------------------------------------
// Toolbar

/// A toolbar action: icon and label side by side, greyed out when it can't run.
fn tool<F: Fn(&mut State, &mut Tx) + 'static>(k: &Kit, key: &str, glyph: &'static Icon, label: &str, enabled: bool, f: F) -> El {
    let ink = if enabled { k.c.text_base } else { k.c.text_faint };
    let mut b = row()
        .key(key.to_string())
        .role("button")
        .label(label.to_string())
        .h(30.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(k.radius.sm)
        .child(icon(glyph, 18.0).color(ink).opacity(if enabled { 1.0 } else { 0.45 }))
        .child(text(label.to_string()).font(k.ty.text_small).color(ink));
    if enabled {
        b = b.hover(k.c.hover).press(k.c.pressed).cursor(Cursor::Pointer).on_press(f);
    }
    b
}

/// Visualizar: one, two or four panes, from its menu. `compact` draws the icon alone, as in the
/// title bar of file explorer mode.
fn view_button(s: &State, k: &Kit, layer: &mut Vec<El>, compact: bool) -> El {
    let view_label = t!("ui.view");
    let view_anchor = "toolbar-view";
    let view_open = s.view_menu_open;
    let view_btn = row()
        .key(view_anchor)
        .role("button")
        .label(view_label)
        .help(t!("ui.choose_the_pane_layout"))
        .h(30.0)
        .px(if compact { 7.0 } else { 8.0 })
        .gap(if compact { 4.0 } else { 6.0 })
        .center_y()
        .radius(k.radius.sm)
        .fill(if view_open { k.c.hover } else { Color::TRANSPARENT })
        .hover(k.c.hover)
        .press(k.c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut State| {
            let next = !s.view_menu_open;
            close_menus(s);
            s.view_menu_open = next;
        })
        .child(icon(&icons::VIEW_MONITOR, 16.0).color(k.c.text_base))
        .children((!compact).then(|| text(view_label).font(k.ty.text_small).color(k.c.text_base)))
        .child(icon(&icons::CHEVRON_DOWN, 12.0).color(k.c.icon_muted));

    if view_open {
        layer.push(rune_kit::scrim("view-menu-scrim", |s: &mut State| s.view_menu_open = false));
        let mut menu = col().key("view-menu").w(196.0).padding(4.0).gap(2.0);
        for layout in crate::settings::PaneLayout::ALL {
            let selected = s.settings.pane_layout == layout;
            let item = row()
                .key(format!("view-opt-{layout:?}"))
                .role("menuitem")
                .label(layout.label())
                .checked(selected)
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(10.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(if selected { k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.10 }) } else { Color::TRANSPARENT })
                .hover(k.c.hover)
                .cursor(Cursor::Pointer)
                // The panes take their new places at once, without sliding there.
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    tx.instant();
                    crate::set_pane_layout(s, layout);
                })
                .child(icon(layout.icon(), 16.0).color(if selected { k.c.text_accent } else { k.c.icon_muted }))
                .child(text(layout.label()).font(if selected { k.ty.text_small_medium } else { k.ty.text_small }).color(k.c.text_base).grow(1.0));
            menu = menu.child(item);
        }
        layer.push(rune_kit::popover::anchored(k, dropdown_surface(k, menu), view_anchor, if compact { rune_kit::Placement::BottomEnd } else { rune_kit::Placement::BottomStart }, 4.0));
    }
    view_btn
}

/// Atualizar, for what the window shows: the active pane's folder, the accounts' storage, the
/// folders to sync, the scheduled tasks.
fn reload_tool(s: &State, k: &Kit) -> El {
    let refresh_help = match s.main_tab {
        MainTab::Explore => t!("ui.reload_the_current_folder"),
        MainTab::Accounts => t!("ui.refresh_storage_usage_across_accounts"),
        MainTab::Sync => t!("ui.compare_configured_folders"),
        MainTab::Tasks => t!("ui.reload_the_scheduled_tasks"),
    };
    tool(k, "reload-all", &icons::REFRESH, t!("common.refresh"), true, |s: &mut State, tx: &mut Tx| match s.main_tab {
        MainTab::Explore => {
            if !s.tabs[s.active].is_picker() {
                crate::refresh_with_scroll(s, s.active, tx);
            }
        }
        MainTab::Accounts => crate::refresh_all_quotas(s),
        MainTab::Sync => crate::sync::start_compare(s),
        MainTab::Tasks => crate::tasks_ui::reload(s),
    })
    .help(refresh_help)
    .help_keys(["F5"])
}

/// The title bar of file explorer mode (Opções, Experimental). In Explorar it is the top panes'
/// tabs, each strip right over its pane, the last one ending in Visualizar and the ⋯ menu before
/// the window's own buttons; the empty stretches move the window. In Contas, Sincronizar and
/// Agendar it leads back to Explorar beside the screen's name.
pub(super) fn explorer_titlebar(s: &State, k: &Kit, insets: rune::ChromeInsets, layer: &mut Vec<El>) -> El {
    if s.main_tab != MainTab::Explore {
        let (glyph, title): (&'static Icon, &str) = match s.main_tab {
            MainTab::Accounts => (&icons::TAB_ACCOUNTS, t!("common.accounts")),
            MainTab::Sync => (&icons::TAB_SYNC, t!("ui.sync")),
            _ => (&crate::tasks_ui::TAB_ICON, t!("ui.scheduled_tasks")),
        };
        let back_label = t!("ui.back_to_explore");
        let back = k
            .interactive(
                row()
                    .key("title-back")
                    .role("button")
                    .label(back_label)
                    .help(back_label)
                    .focusable(true)
                    .focus_ring(2.0, 1.0, k.c.border_focus)
                    .size(32.0, 30.0)
                    .center()
                    .radius(k.radius.sm)
                    .hover(k.c.hover)
                    .press(k.c.pressed)
                    .cursor(Cursor::Pointer),
            )
            .on_press(|s: &mut State| crate::set_main_tab(s, MainTab::Explore))
            .child(icon(&icons::BACK, 16.0).color(k.c.text_base));
        let lead = row()
            .gap(8.0)
            .center_y()
            .child(back)
            .child(icon(glyph, 16.0).color(k.c.icon_muted))
            .child(text(title).font(k.ty.text_small_medium).color(k.c.text_base));
        return rune_kit::WindowTitlebar::from_insets(insets)
            .key("main-titlebar")
            .leading_padding(6.0)
            .fill(Color::TRANSPARENT)
            .leading(lead)
            .trailing(update_toolbar_pill(s, k))
            .trailing(reload_tool(s, k))
            .trailing(more_button(s, k, layer))
            .build(k);
    }
    let height = if insets.height > 0.0 { insets.height } else { 40.0 };
    let panes = title_panes(s);
    // Laid out as the panes are (`panes`): against the window's sides, with the 40 point gutter
    // between two, so each strip and what ends it sit right over its pane.
    let mut band = row().key("main-titlebar").role("toolbar").w_full().h(height).items_end().window_drag();
    for (i, &p) in panes.iter().enumerate() {
        if i > 0 {
            band = band.child(el().w(40.0).h_full());
        }
        let border = pane_border(s, k, p);
        let slot = TitleSlot { height, lead: if i == 0 { insets.leading } else { 0.0 }, first: i == 0 };
        // Tabs past the strip's width are cut off rather than pushing on what follows them.
        let strip = row().w(0.0).grow(1.0).min_w(0.0).h_full().clip_rounded(0.0).child(tab_strip(s, k, p, border, Some(slot)));
        let mut over_pane = row().key(format!("title-pane-{p}")).w(0.0).grow(1.0).min_w(0.0).h_full().child(strip);
        if i + 1 == panes.len() {
            // The last strip ends in the window's buttons, which never shrink: Visualizar and ⋯
            // stay whole however many tabs are open, ⋯ being the only way to Contas and Opções.
            over_pane = over_pane.child(
                row()
                    .key("title-controls")
                    // Visualizar, ⋯ and the window's buttons, which a dragged tab keeps clear of.
                    .on_layout_tx(|s: &mut State, r: [f32; 4], tx: &mut Tx| {
                        s.title_clear[1] = r;
                        tx.live_only();
                    })
                    .h_full()
                    .gap(2.0)
                    .center_y()
                    .border_sides([0.0, 0.0, 1.0, 0.0], border)
                    .child(update_toolbar_pill(s, k))
                    .child(view_button(s, k, layer, true))
                    .child(more_button(s, k, layer))
                    // Room for the window's own buttons, which Rune draws over this corner.
                    .child(el().w(insets.trailing + 4.0)),
            );
        }
        band = band.child(over_pane);
    }
    band
}

/// The ⋯ of file explorer mode's title bar: Contas, Sincronizar, Agendar and Opções, which the
/// row of buttons holds otherwise. A dot on it while one of them is busy, as their buttons show.
fn more_button(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let anchor = "title-more";
    let open = s.more_menu_open;
    let waiting_oauth = s.login.is_some() || s.servers.onedrive.login.is_some() || s.servers.dropbox_login.is_some() || s.servers.box_login.is_some();
    let tasks_running = s.tasks.sched.running.is_some() || s.tasks.sched.background_task().is_some();
    let label = t!("ui.more");
    let mut button = k
        .interactive(
            row()
                .key(anchor)
                .role("button")
                .label(label)
                .help(label)
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .size(32.0, 30.0)
                .center()
                .radius(k.radius.sm)
                .fill(if open { k.c.hover } else { Color::TRANSPARENT })
                .hover(k.c.hover)
                .press(k.c.pressed)
                .cursor(Cursor::Pointer),
        )
        .on_press(|s: &mut State| {
            let next = !s.more_menu_open;
            close_menus(s);
            s.more_menu_open = next;
        })
        .child(icon(&icons::MORE, 18.0).color(k.c.text_base));
    if waiting_oauth || s.sync.is_busy() || tasks_running {
        button = button.child(el().pin(None, Some(5.0), Some(5.0), None).size(6.0, 6.0).radius(3.0).fill(k.c.text_accent));
    }
    if open {
        let total_accounts = s.accounts.len() + s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)).count();
        let item = |key: &str, glyph: &'static Icon, name: &str, hint: Option<String>, tab: MainTab| {
            crate::rules_ui::rename_menu_row(k, key.to_string(), Some(icon(glyph, 15.0).color(k.c.icon_muted)), name.to_string(), hint, false, move |s: &mut State| {
                crate::set_main_tab(s, tab)
            })
        };
        let rows = col()
            .w_full()
            .padding(5.0)
            .child(item("more-accounts", &icons::TAB_ACCOUNTS, t!("common.accounts"), (total_accounts > 0).then(|| total_accounts.to_string()), MainTab::Accounts))
            .child(item("more-sync", &icons::TAB_SYNC, t!("ui.sync"), None, MainTab::Sync))
            .child(item("more-tasks", &crate::tasks_ui::TAB_ICON, t!("ui.scheduled_tasks"), tasks_running.then(|| tn!("ui.n_running", 1)), MainTab::Tasks))
            .child(crate::rules_ui::rename_menu_line(k))
            .child(crate::rules_ui::rename_menu_row(
                k,
                "more-options".to_string(),
                Some(icon(&icons::SETTINGS, 15.0).color(k.c.icon_muted)),
                t!("common.options").to_string(),
                None,
                false,
                |s: &mut State| {
                    s.more_menu_open = false;
                    s.dialog = Some(Dialog::Options(Box::new(crate::settings::OptionsView::open(crate::settings::OptionsTab::General, &s.settings))));
                },
            ));
        let surface = popup_surface(k, col().key("more-menu").role("menu").w(220.0)).child(rows).modal(true, |s: &mut State| s.more_menu_open = false);
        layer.push(rune_kit::popover::anchored(k, surface, anchor, rune_kit::Placement::BottomEnd, 4.0));
    }
    button
}

pub(super) fn toolbar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let sep = || el().w(1.0).h(20.0).mx(6.0).fill(k.c.border_weak);
    let waiting_oauth = s.login.is_some() || s.servers.onedrive.login.is_some() || s.servers.dropbox_login.is_some() || s.servers.box_login.is_some();
    let total_accounts = s.accounts.len() + s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)).count();

    // `running`: words in a blue pill after the label, as Agendar's while a task runs.
    let nav_tab = |key: &'static str, tab: MainTab, glyph: &'static Icon, label: &str, badge: Option<usize>, busy_dot: bool, running: Option<String>| -> El {
        let on = s.main_tab == tab;
        let ink = if on { k.c.text_accent } else { k.c.text_base };
        let icon_ink = if on { k.c.text_accent } else { k.c.icon_muted };
        let font = if on { k.ty.text_small_medium } else { k.ty.text_small };

        let mut inner = row()
            .h(32.0)
            .px(12.0)
            .gap(7.0)
            .center_y()
            .radius(k.radius.md)
            .child(icon(glyph, 16.0).color(icon_ink))
            .child(text(label.to_string()).font(font).color(ink));

        if let Some(words) = running {
            let (_, fill, ink) = tone(k, Tone::Blue);
            inner = inner.child(
                row()
                    .key(format!("{key}-running"))
                    .h(16.0)
                    .px(6.0)
                    .center()
                    .radius(8.0)
                    .fill(fill)
                    .child(text(words).font(rune::TextStyle { weight: 500.0, ..k.ty.caption() }).color(ink)),
            );
        } else if busy_dot {
            inner = inner.child(el().size(6.0, 6.0).radius(3.0).fill(k.c.text_accent));
        } else if let Some(count) = badge.filter(|&n| n > 0) {
            let pill_bg = if on {
                k.alpha(k.c.text_accent, if k.dark { 0.22 } else { 0.12 })
            } else {
                k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.065 })
            };
            let pill_fg = if on { k.c.text_accent } else { k.c.text_muted };
            inner = inner.child(
                row()
                    .h(17.0)
                    .px(5.5)
                    .center()
                    .radius(8.5)
                    .fill(pill_bg)
                    .child(text(count.to_string()).font(k.ty.caption()).color(pill_fg)),
            );
        }

        if on {
            inner = inner.child(
                row()
                    .pin(Some(12.0), None, Some(12.0), Some(0.0))
                    .justify_center()
                    .child(el().w(22.0).h(2.5).radius(1.5).fill(k.c.text_accent)),
            );
        }

        k.interactive(
            inner
                .key(key)
                .role("tab")
                .label(label.to_string())
                .checked(on)
                .focusable(true)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .hover(if on { k.alpha(k.c.text_accent, 0.08) } else { k.c.hover })
                .press(k.c.pressed)
                .cursor(Cursor::Pointer),
        )
        .on_press(move |s: &mut State| crate::set_main_tab(s, tab))
    };

    // One task runs at a time across the app.
    let tasks_running = (s.tasks.sched.running.is_some() || s.tasks.sched.background_task().is_some()).then(|| tn!("ui.n_running", 1));

    let view_btn = view_button(s, k, layer, false);

    row()
        .key("toolbar")
        .w_full()
        .h(42.0)
        .px(8.0)
        .gap(3.0)
        .center_y()
        .fill(k.c.bg_base)
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
        .child(nav_tab("tab-explore", MainTab::Explore, &icons::TAB_EXPLORE, t!("ui.explore"), None, false, None))
        .child(nav_tab("tab-accounts", MainTab::Accounts, &icons::TAB_ACCOUNTS, t!("common.accounts"), Some(total_accounts), waiting_oauth, None))
        .child(nav_tab("tab-sync", MainTab::Sync, &icons::TAB_SYNC, t!("ui.sync"), None, s.sync.is_busy(), None))
        .child(nav_tab("tab-tasks", MainTab::Tasks, &crate::tasks_ui::TAB_ICON, t!("ui.scheduled_tasks"), None, false, tasks_running))
        .child(sep())
        .child(reload_tool(s, k))
        .child(view_btn)
        .child(el().grow(1.0))
        .child(update_toolbar_pill(s, k))
        .child(tool(k, "options", &icons::SETTINGS, t!("common.options"), true, |s: &mut State, _| {
            s.dialog = Some(Dialog::Options(Box::new(crate::settings::OptionsView::open(crate::settings::OptionsTab::General, &s.settings))));
        }))
}

fn update_toolbar_pill(s: &State, k: &Kit) -> El {
    let Some(rel) = &s.updater.release else {
        return el();
    };
    let label = if s.updater.is_ready() {
        t!("ui.restart_to_update").to_string()
    } else {
        tr!("ui.update_v_version", version = rel.version)
    };
    let fill = k.alpha(k.c.text_accent, if k.dark { 0.22 } else { 0.12 });
    let hover = k.alpha(k.c.text_accent, if k.dark { 0.30 } else { 0.18 });
    let border = k.alpha(k.c.text_accent, 0.45);
    k.interactive(
        row()
            .key("toolbar-update")
            .role("button")
            .label(label.clone())
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .h(26.0)
            .px(10.0)
            .mr(4.0)
            .gap(6.0)
            .center_y()
            .radius(13.0)
            .fill(fill)
            .hover(hover)
            .border(1.0, border)
            .cursor(Cursor::Pointer),
    )
    .on_press(actions::open_update_dialog)
    .child(icon(&icons::DOWNLOAD, 13.0).color(k.c.text_accent))
    .child(text(label).font(k.ty.caption()).color(k.c.text_accent))
}


// ---------------------------------------------------------------------------------------------
// Splitters

/// The drag that resizes something to `size`: Down keeps the starting size, each move sets it
/// to the start plus the travel (through `clamp`), a cancelled drag puts it back, and a double
/// click sets `default`. Returns whether the layout changed and should be saved: on a double
/// click, and on release when the size ended up different.
/// `step` is how far the pointer moved along the size: `d.dx` for a width, `-d.dy` for a
/// height grown upwards.
pub(crate) fn resize(d: &mut Drag, step: f32, size: &mut f32, default: f32, clamp: impl Fn(f32) -> f32) -> bool {
    match d.phase {
        Phase::Down if d.clicks >= 2 => {
            // The release of this click resizes from the default, so it doesn't undo it.
            *size = default;
            d.data = default;
            true
        }
        Phase::Down => {
            d.data = *size;
            false
        }
        _ if d.cancelled() => {
            *size = d.data;
            false
        }
        Phase::Move => {
            *size = clamp(d.data + step);
            false
        }
        Phase::Up => {
            *size = clamp(d.data + step);
            *size != d.data
        }
    }
}

/// Which way a [`splitter`] drags.
#[derive(Clone, Copy)]
pub(super) enum Split {
    /// A vertical bar dragged sideways (between a pane's tree and its list): a width.
    Right,
    /// A horizontal strip dragged up (over the transfer queue): a height that grows upwards.
    Up,
}

/// A bar `thick` across to drag, showing a line on hover and while dragged. `size` picks the
/// width or height it changes in the layout; a double click puts it back to `default`.
pub(super) fn splitter(k: &Kit, key: &str, thick: f32, way: Split, size: impl Fn(&mut State) -> &mut f32 + 'static, default: f32, clamp: fn(f32) -> f32) -> El {
    let line = k.c.border_focus;
    let bar = match way {
        Split::Right => row().w(thick).h_full().cursor(Cursor::ResizeColumn),
        Split::Up => row().w_full().h(thick).cursor(Cursor::ResizeRow),
    };
    bar.key(key.to_string())
        .role("separator")
        .label(t!("ui.drag_to_resize_double_click"))
        .justify_center()
        .hover(k.alpha(line, 0.18))
        .press(k.alpha(line, 0.32))
        .on_drag(move |s: &mut State, d: &mut Drag, _tx: &mut Tx| {
            let step = match way {
                Split::Right => d.dx,
                Split::Up => -d.dy,
            };
            if resize(d, step, size(s), default, clamp) {
                s.layout.save();
            }
        })
}

/// The explore panes: one full-width pane, two side by side (default), or four in a 2×2 grid.
/// `backdrop`: Mica shows behind the window (Opções, Experimental). They run to the window's
/// left, right and bottom edges, as Contas, Sincronizar and Agendar do; only the top keeps a
/// strip, under the toolbar (see [`window_edges`]).
pub(super) fn panes(s: &State, k: &Kit, backdrop: bool, layer: &mut Vec<El>) -> El {
    s.thumbs.demand.clear_inactive_panes(s.settings.pane_layout.count());
    // In file explorer mode the top panes' tabs are in the title bar, right above them.
    let top = if s.settings.explorer_mode { 0.0 } else { 6.0 };
    match s.settings.pane_layout {
        crate::settings::PaneLayout::One => row()
            .key("panes")
            .w_full()
            .grow(1.0)
            .min_h(160.0)
            .pt(top)
            .child(pane(s, k, 0, backdrop, layer)),
        crate::settings::PaneLayout::Two => row()
            .key("panes")
            .w_full()
            .grow(1.0)
            .min_h(160.0)
            .pt(top)
            .child(pane(s, k, 0, backdrop, layer))
            .child(gutter(s, k, 0, 1, false))
            .child(pane(s, k, 1, backdrop, layer)),
        crate::settings::PaneLayout::Four => {
            let pair = |row_key: &'static str, left: usize, right: usize, layer: &mut Vec<El>| {
                row()
                    .key(row_key)
                    .w_full()
                    .grow(1.0)
                    .h(0.0)
                    .min_h(120.0)
                    .child(pane(s, k, left, backdrop, layer))
                    .child(gutter(s, k, left, right, true))
                    .child(pane(s, k, right, backdrop, layer))
            };
            col()
                .key("panes")
                .w_full()
                .grow(1.0)
                .min_h(260.0)
                .pt(top)
                .gap(6.0)
                .child(pair("panes-top", 0, 1, layer))
                .child(pair("panes-bottom", 2, 3, layer))
        }
    }
}

/// The strip between two horizontal panes, as in Air Explorer: the window's own background, empty
/// but for two small triangles that copy the selection of one pane into the folder the other
/// shows. A triangle is blue while its pane has something selected, grey otherwise.
fn gutter(s: &State, k: &Kit, left: usize, right: usize, centered: bool) -> El {
    let arrow = |key: String, glyph: &'static Icon, help: &str, from: usize, to: usize| {
        let ready = !s.tabs[from].is_picker() && !s.tabs[to].is_picker() && !s.panes[from].selected.is_empty();
        let ink = if ready { k.alpha(k.c.text_accent, 0.7) } else { k.alpha(k.c.icon_faint, 0.6) };
        let b = el().key(key).role("button").label(help.to_string()).help(help.to_string()).size(28.0, 28.0).center().radius(k.radius.sm);
        let b = if ready { b.hover(k.c.hover).press(k.c.pressed).cursor(Cursor::Pointer) } else { b };
        b.on_press(move |s: &mut State| {
            if !s.tabs[from].is_picker() && !s.tabs[to].is_picker() {
                actions::copy_across(s, from, to);
            }
        })
        // Lucide's chevrons take half its square: drawn larger, they read as the triangles did.
        .child(icon(glyph, 22.0).color(ink))
    };
    let (gutter_key, right_key, left_key) = if (left, right) == (0, 1) {
        ("gutter".to_string(), "copy-right".to_string(), "copy-left".to_string())
    } else {
        (format!("gutter-{left}-{right}"), format!("copy-right-{left}-{right}"), format!("copy-left-{left}-{right}"))
    };
    // Sincronizar takes the folders of the first two panes: its button is in the strip
    // between them, above the triangles, which stay where they are without it.
    let with_sync = (left, right) == (0, 1);
    let mut g = col().key(gutter_key).w(40.0).h_full().items_center().gap(6.0);
    g = if centered { g.justify_center() } else { g.pt(if with_sync { 82.0 } else { 126.0 }) };
    if with_sync {
        let syncable = |p: usize| !s.tabs[p].is_picker() && crate::sync::SyncLocation::from_location(&s.panes[p].loc).is_some();
        let sync_ink = if syncable(0) && syncable(1) { k.c.text_base } else { k.alpha(k.c.icon_faint, 0.65) };
        let sync_help = t!("ui.synchronize_the_left_pane_folder");
        g = g.child(
            el().key("gutter-sync")
                .role("button")
                .label(sync_help)
                .help(sync_help)
                .size(28.0, 28.0)
                .mb(10.0)
                .center()
                .radius(k.radius.sm)
                .hover(k.c.hover)
                .press(k.c.pressed)
                .cursor(Cursor::Pointer)
                .on_press(crate::sync::open_from_panes)
                .child(icon(&icons::TAB_SYNC, 16.0).color(sync_ink)),
        );
    }
    g.child(arrow(right_key, &icons::COPY_RIGHT, t!("ui.copy_the_selection_from_the"), left, right))
        .child(arrow(left_key, &icons::COPY_LEFT, t!("ui.copy_the_selection_from_the_right_pane"), right, left))
}


// ---------------------------------------------------------------------------------------------
// Status bar

// ---------------------------------------------------------------------------------------------
// Status bar

pub(super) fn statusbar(s: &State, k: &Kit, p: usize) -> El {
    let pane = &s.panes[p];
    let expanded_details = !pane.is_miller_split() && pane.shown_mode() == ViewMode::Details && s.settings.expandable_folders && pane.expand.has_expanded();
    let (n, sel_count, sel_bytes) = if expanded_details {
        let mut items = 0usize;
        let mut count = 0usize;
        let mut bytes = 0u64;
        for row in &pane.expand.rows {
            if let crate::expand::VisibleRow::Item { key, entry, .. } = row {
                items += 1;
                if pane.selected.contains(key) {
                    count += 1;
                    if let Some(sz) = entry.size {
                        bytes = bytes.saturating_add(sz);
                    }
                }
            }
        }
        (items, count, bytes)
    } else {
        let mut count = 0usize;
        let mut bytes = 0u64;
        if !pane.selected.is_empty() {
            for e in &pane.entries {
                if pane.selected.contains(&e.id) {
                    count += 1;
                    if let Some(sz) = e.size {
                        bytes = bytes.saturating_add(sz);
                    }
                }
            }
        }
        (pane.entries.len(), count, bytes)
    };
    let mut left = tn!("ui.item_count", n, number = thousands(n));
    if sel_count > 0 {
        left.push_str(&tn!("ui.selected", sel_count, number = thousands(sel_count)));
        if sel_bytes > 0 {
            left.push_str(&format!(" ({})", format_size(sel_bytes)));
        }
    }
    if pane.loading {
        left.push_str(t!("ui.loading"));
    }
    let right = pane.free.map(|b| tr!("ui.size_free", size = format_size(b))).unwrap_or_default();
    // A Drive account's storage, beside My Drive's folders (a shared drive's files count
    // against its organisation, not the account).
    let quota = match &pane.loc {
        Location::Drive { email, space: Space::MyDrive, .. } => s.quotas.get(email).copied().flatten().map(|q| (quota_label(&q), q.limit.filter(|l| *l > 0).map(|l| q.usage as f64 / l as f64), quota_help(q))),
        // A cloud account's storage, anywhere in it.
        loc => crate::accounts::quota_bar(s, loc),
    };
    let (right, used, help) = match quota {
        Some((label, used, help)) => (label, used, help),
        None => (right, None, String::new()),
    };
    let meter = used.map(|u| u.min(1.0) as f32).map(|used| {
        let fill = if used >= 0.9 { k.c.danger.fg } else { k.c.text_accent };
        row()
            .key("quota-meter")
            .w(64.0)
            .h(6.0)
            .mr(8.0)
            .radius(3.0)
            .fill(k.c.border_weak)
            .clip_soft(3.0)
            .child(el().w(64.0 * used).h_full().radius(3.0).fill(fill))
    });
    let mut bar = row()
        .key("statusbar")
        .w_full()
        .h(24.0)
        .px(10.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(text(left).font(k.ty.text_xsmall).color(k.c.text_muted).truncate().shrink().min_w(0.0).grow(1.0));
    let zoom_pct = s.zoom[p].percent();
    if zoom_pct != 100 {
        bar = bar.child(
            row()
                .key("zoom-reset")
                .role("button")
                .label(t!("ui.reset_zoom_ctrl_0"))
                .help(t!("ui.click_or_press_ctrl_0"))
                .h(16.0)
                .px(5.0)
                .mr(8.0)
                .center()
                .radius(4.0)
                .fill(k.alpha(k.c.text_accent, if k.dark { 0.16 } else { 0.10 }))
                .hover(k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.16 }))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    if s.zoom[p].reset(s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                        tx.wake_after(std::time::Duration::ZERO);
                    }
                })
                .child(text(format!("{zoom_pct}%")).font(k.ty.caption()).color(k.c.text_accent)),
        );
    }
    if let Some(m) = meter {
        bar = bar.child(m);
    }
    let right = text(right).font(k.ty.text_xsmall).color(k.c.text_muted);
    bar.child(if help.is_empty() { right } else { right.key("quota").help(help) })
}

/// The status bar's word on an account's storage: "12,3 GB livres de 15 GB", or what it uses
/// when there's no limit.
pub fn quota_label(q: &openexplorer_gdrive::Quota) -> String {
    match (q.limit, q.free()) {
        (Some(limit), Some(free)) => tr!("common.free_free_of_total", free = format_size(free), total = whole_size(limit)),
        _ => tr!("ui.size_used_unlimited", size = format_size(q.usage)),
    }
}

/// The quota's breakdown, on hover.
pub(super) fn quota_help(q: openexplorer_gdrive::Quota) -> String {
    let mut out = match q.limit {
        Some(l) => tr!("common.used_size_of_whole_size", size = format_size(q.usage), whole_size = whole_size(l)),
        None => tr!("ui.used_size", size = format_size(q.usage)),
    };
    out.push_str(&tr!("ui.in_drive_in_drive_trash", in_drive = format_size(q.in_drive), in_trash = format_size(q.in_trash)));
    out.push_str(&tr!("ui.gmail_and_photos_size", size = format_size(q.usage.saturating_sub(q.in_drive))));
    out
}
