//! Orthogonal Miller columns Rune UI with Windhawk `FitMillerColumns` zero-void layout and
//! native 240 Hz GPU compositor Material 3 Emphasized SharedAxis animations (zero Rune springs).

use std::collections::HashSet;

use rune_kit::ScrollBar;

use super::*;
use crate::anim::{
    MILLER_EXIT_SECS, MILLER_TRANSITION_SECS, m3_emphasized_anim_if, shared_axis_transition,
};
use crate::layout::{PICKER_PANE, clamp_miller_col};
use crate::miller::{
    self, DIVIDER_W, SHARED_AXIS_TRAVEL, col_key, col_loc_identity, col_row_key, strip_key,
};
use crate::model::Entry;

/// Top-level Miller columns view for pane `p`.
pub(crate) fn columns_view(s: &State, k: &Kit, p: usize) -> El {
    let pane = &s.panes[p];
    let default_w = clamp_miller_col(s.layout.miller_col_w);
    let vp_w = if pane.miller.viewport_w > 0.0 {
        pane.miller.viewport_w
    } else {
        s.views[p].rect[2].max(0.0)
    };
    let animate = s.settings.animations;
    let is_dragging = pane.miller.dragging_divider.is_some();
    let m3_width = m3_emphasized_anim_if(animate && !is_dragging, MILLER_TRANSITION_SECS);
    let m3_enter = m3_emphasized_anim_if(animate, MILLER_TRANSITION_SECS);
    let m3_exit = m3_emphasized_anim_if(animate, MILLER_EXIT_SECS);

    let col_count = pane.miller.cols.len().max(1);
    let active_col = if pane.miller.cols.is_empty() {
        0
    } else {
        pane.miller.active_col.min(col_count - 1)
    };
    let widths = if pane.miller.cols.is_empty() {
        vec![default_w.max(vp_w)]
    } else {
        pane.miller.layout_widths(default_w, vp_w)
    };

    let mut strip_inner = row()
        .key(format!("miller-cols-{p}"))
        .instant_changes()
        .h_full()
        .items_stretch();

    if pane.miller.held_end > 0.0 && pane.miller.cols.iter().any(|c| c.loading) {
        let min_total = pane.miller.strip_total_width(default_w, vp_w);
        strip_inner = strip_inner.min_w(min_total);
    }

    for col_idx in 0..col_count {
        let col_w = widths.get(col_idx).copied().unwrap_or(default_w);
        let is_last = col_idx + 1 == col_count;
        strip_inner = strip_inner.child(miller_column(
            s, k, p, col_idx, active_col, col_w, animate, m3_width, m3_enter, m3_exit,
        ));
        // Windhawk rule: draw divider only between adjacent columns; never draw a dead trailing
        // divider after the rightmost full-fill column.
        if !is_last {
            strip_inner = strip_inner.child(miller_divider(s, k, p, col_idx, m3_width));
        }
    }

    let scrolled = s.views[p].scroll.clone();
    let strip = row()
        .key(strip_key(p))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll_x()
        .on_scroll_offset(move |at| scrolled.set(at.into()))
        .on_wheel(move |s: &mut State, _: rune::WheelEvent, _: &mut Tx| {
            s.panes[p].miller.anim.scroll_tween = None;
            false
        })
        .on_layout_tx(move |s: &mut State, r: [f32; 4], tx: &mut Tx| {
            let prev_w = s.panes[p].miller.viewport_w;
            s.views[p].rect = r;
            s.panes[p].miller.viewport_w = r[2];
            let rh = s.zoom[p].row_height().max(1.0);
            s.page_rows[p] = ((r[3] - 12.0) / rh).floor().max(1.0) as usize;
            let width_changed = (prev_w - r[2]).abs() > 0.5;
            if let Some(target_x) = s.panes[p].miller.scroll_target_x.take() {
                miller::start_scroll_tween(s, tx, p, target_x, s.settings.animations);
            }
            if !width_changed {
                tx.live_only();
            }
        })
        .child(strip_inner)
        .scroll_bar_styled(bar_style(k).horizontal())
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0);

    col()
        .key(format!("miller-columns-{p}"))
        .instant_changes()
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(strip)
}

#[allow(clippy::too_many_arguments)]
fn miller_column(
    s: &State,
    k: &Kit,
    p: usize,
    col_idx: usize,
    active_col: usize,
    col_w: f32,
    animate: bool,
    m3_width: Anim,
    m3_enter: Anim,
    m3_exit: Anim,
) -> El {
    let n = col_entries(s, p, col_idx).len();
    let loading = col_loading(s, p, col_idx);
    let err = col_error(s, p, col_idx);
    let next_spinning = col_opened_child(s, p, col_idx).is_some()
        && s.panes[p].miller.is_col_spinning(col_idx + 1, s.now);
    let loc = col_loc(s, p, col_idx);
    let loc_key = col_loc_identity(loc);
    let anim_dir = s.panes[p].miller.cols.get(col_idx).map_or(0, |c| c.anim_dir);

    let body_content = if let Some(err_msg) = err {
        column_error_notice(k, p, col_idx, err_msg)
    } else if loading && n == 0 {
        column_notice(k, t!("common.loading"), k.c.text_muted)
    } else if n == 0 {
        column_notice(k, t!("ui.this_folder_is_empty"), k.c.text_faint)
    } else {
        column_virtual_list(s, k, p, col_idx, active_col, col_w, next_spinning)
    };

    // Fixed target width inside `instant_changes()` so rows/icons/text stay 100% instant and never
    // re-ellipsize mid-animation while the outer wrapper glides width on the 240 Hz GPU compositor.
    let mut body = col()
        .key(format!("mcol-body-{p}-{col_idx}-{loc_key}"))
        .w(col_w)
        .h_full()
        .min_h(0.0)
        .instant_changes()
        .child(body_content);

    body = if animate && (anim_dir == 2 || anim_dir == -2) {
        let dy = if anim_dir > 0 { SHARED_AXIS_TRAVEL } else { -SHARED_AXIS_TRAVEL };
        body.transition(shared_axis_transition(0.0, dy))
            .transition_motion(m3_enter, m3_exit)
    } else if animate && col_idx > 0 {
        body.transition(rune::Transition {
            insertion: rune::Effect::IDENTITY,
            removal: rune::Effect {
                opacity: 0.0,
                offset: rune::Vec2::ZERO,
                offset_fraction: rune::Vec2::ZERO,
                opacity_window: (0.65, 1.0),
                ..rune::Effect::IDENTITY
            },
            pop_layout: true,
            springs: rune::SpringPair::NONE,
        })
        .transition_motion(Anim::INSTANT, m3_exit)
    } else {
        body.transition(rune::Transition::none())
            .transition_motion(Anim::INSTANT, Anim::INSTANT)
    };

    let mut wrap = col()
        .key(format!("miller-col-wrap-{p}-{col_idx}"))
        .animated_changes()
        .motion(rune::Spring::NONE)
        .fill(k.c.bg_base)
        .paint_order(-(col_idx as i16))
        .w(col_w)
        .min_w(col_w)
        .h_full()
        .min_h(0.0)
        .clip_soft(0.0)
        .frame_motion(m3_width);

    wrap = if col_idx > 0 && animate {
        wrap.transition(shared_axis_transition(SHARED_AXIS_TRAVEL, 0.0))
            .transition_motion(m3_enter, m3_exit)
    } else {
        wrap.transition(rune::Transition::none())
            .transition_motion(Anim::INSTANT, Anim::INSTANT)
    };
    if animate && (anim_dir == 2 || anim_dir == -2) {
        let dy = if anim_dir > 0 { SHARED_AXIS_TRAVEL } else { -SHARED_AXIS_TRAVEL };
        wrap = wrap
            .child_exit(shared_axis_transition(0.0, dy))
            .child_exit_motion(m3_exit);
    }

    wrap.on_press(move |s: &mut State, tx: &mut Tx| {
        miller::click_empty(s, p, col_idx);
        tx.focus(pane_key(p), false);
    })
    .on_secondary_press(move |s: &mut State, at: rune::PointerPress, tx: &mut Tx| {
        miller::right_click_empty(s, p, col_idx, at, tx);
    })
    .on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| {
        crate::dnd::miller_col_dropped(s, p, col_idx, files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation())
    })
    .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| {
        crate::dnd::miller_col_feedback(s, p, col_idx, info)
    })
    .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| {
        crate::dnd::miller_col_drop_hover(s, p, col_idx, over, tx)
    })
    .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| {
        crate::dnd::miller_col_drop_hover(s, p, col_idx, true, tx)
    })
    .child(body)
}

fn column_notice(k: &Kit, msg: &str, color: Color) -> El {
    col()
        .w_full()
        .grow(1.0)
        .padding(12.0)
        .child(text(msg.to_string()).font(k.ty.text_xsmall).color(color).wrap())
}

fn column_error_notice(k: &Kit, p: usize, col_idx: usize, err: &str) -> El {
    col()
        .w_full()
        .grow(1.0)
        .padding(12.0)
        .gap(6.0)
        .child(text(err.to_string()).font(k.ty.text_xsmall).color(k.c.danger.fg).wrap())
        .child(
            row()
                .key(format!("mcol-retry-{p}-{col_idx}"))
                .role("button")
                .label(t!("ui.click_to_retry"))
                .h(24.0)
                .px(8.0)
                .center_y()
                .radius(k.radius.sm)
                .hover(k.c.hover)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| miller::retry_col(s, tx, p, col_idx))
                .child(text(t!("ui.click_to_retry")).font(k.ty.text_xsmall).color(k.c.text_accent)),
        )
}

fn column_virtual_list(
    s: &State,
    k: &Kit,
    p: usize,
    col_idx: usize,
    active_col: usize,
    col_w: f32,
    next_spinning: bool,
) -> El {
    let n = col_entries(s, p, col_idx).len();
    let row_h = s.zoom[p].row_height();
    let icon_sz = s.zoom[p].icon_size();
    let mut row_font = k.ty.text_small;
    row_font.size = s.zoom[p].font_size(row_font.size);
    let version = col_version(s, p, col_idx);
    let opened = col_opened_child(s, p, col_idx).map(str::to_string);
    let cursor = col_cursor(s, p, col_idx).map(str::to_string);
    let sel_len = col_selected(s, p, col_idx).len();
    let spin_tick = if next_spinning { (s.now * 30.0) as u64 } else { 0 };
    let kit = k.clone();

    let rows = col()
        .key(format!("mcol-rows-{p}-{col_idx}"))
        .w_full()
        .py(4.0)
        .growth(GrowthSpec { spring: rune::Spring::NONE, ..GrowthSpec::default() })
        .virtual_rows(
            n,
            row_h,
            move |s: &State, i| {
                let id = col_entries(s, p, col_idx)
                    .get(i)
                    .map(|e| e.id.as_str())
                    .unwrap_or("");
                Cow::Owned(col_row_key(col_idx, id))
            },
            move |s: &State, i| miller_row(s, &kit, p, col_idx, active_col, i, row_h, icon_sz, row_font, next_spinning),
        )
        .virtual_fill(rune::VirtualFill::Lazy)
        .virtual_rows_version((
            version,
            (col_w.to_bits(), row_h.to_bits()),
            col_idx == active_col,
            s.active == p,
            opened,
            sel_len,
            cursor,
            next_spinning,
            spin_tick,
            s.settings.show_extensions,
            s.renaming.as_ref().map(|(rp, e)| (*rp, e.id.clone())),
            crate::drop_row_of(s, p, true).map(str::to_string),
        ));

    let scroll_y = s.panes[p].miller.cols.get(col_idx).map(|c| c.scroll_y.clone());
    col()
        .key(col_key(p, col_idx))
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |at| {
            if let Some(ref cell) = scroll_y {
                cell.set(at.offset[1].max(0.0));
            }
        })
        .child(rows)
        .scroll_bar_styled(bar_style(k))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
}

#[allow(clippy::too_many_arguments)]
fn miller_row(
    s: &State,
    k: &Kit,
    p: usize,
    col_idx: usize,
    active_col: usize,
    i: usize,
    row_h: f32,
    icon_sz: f32,
    row_font: rune::TextStyle,
    next_spinning: bool,
) -> El {
    let entries = col_entries(s, p, col_idx);
    let Some(e) = entries.get(i) else {
        return el().h(row_h);
    };
    let loc = col_loc(s, p, col_idx);
    let is_active_col = col_idx == active_col;
    let is_sel = col_selected(s, p, col_idx).contains(&e.id);
    let is_opened = col_opened_child(s, p, col_idx) == Some(e.id.as_str());
    let is_cursor = s.active == p && is_active_col && !is_sel && col_cursor(s, p, col_idx) == Some(e.id.as_str());
    let is_cut = s.clip.as_ref().is_some_and(|c| {
        c.mode == ClipMode::Cut && c.from == *loc && c.items.iter().any(|it| it.id == e.id)
    });
    let is_hidden = e.name.starts_with('.');

    let hover = k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.05 });
    let ancestor_fill = k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.07 });

    let mut r = row()
        .key(col_row_key(col_idx, &e.id))
        .role("row")
        .label(shown(&e.name))
        .focus_selected(is_active_col && is_sel)
        .h(row_h)
        .mx(4.0)
        .px(6.0)
        .gap(6.0)
        .center_y()
        .radius(5.0)
        .clip_soft(5.0);

    r = if is_active_col && is_sel {
        r.fill(selection_fill(k))
    } else if !is_active_col && is_opened {
        r.fill(ancestor_fill)
    } else {
        r.fill(Color::TRANSPARENT).hover(hover)
    };

    if is_cursor {
        r = r.outline(1.0, -1.0, k.c.border_focus);
    }
    if is_cut {
        r = r.opacity(0.55);
    } else if is_hidden {
        r = r.opacity(0.60);
    }

    let rename_look = RenameLook {
        font: row_font,
        ink: k.c.text_base,
        fill: k.c.bg_base,
        edge: k.c.border_focus,
        selection: k.selection(),
    };
    let label_el = match &s.renaming {
        Some((rp, item))
            if *rp == p
                && is_active_col
                && item.id == e.id
                && s.renaming_loc.as_ref().is_none_or(|rl| rl == loc) =>
        {
            rename_field(s, rename_look)
        }
        _ => text(listed_name(s, e))
            .font(row_font)
            .color(k.c.text_base)
            .truncate()
            .grow(1.0)
            .w(0.0)
            .min_w(0.0)
            .help_when_truncated(shown(&e.name)),
    };

    r = r.child(entry_icon(s, loc, e, icon_sz)).child(label_el);

    if e.is_dir {
        r = r.child(folder_trailing(s, k, p, col_idx, &e.id, is_active_col, is_sel, is_opened, next_spinning, row_h));
    }

    let drop_lit = (k.alpha(k.c.text_accent, if k.dark { 0.32 } else { 0.22 }), k.c.text_accent);
    wire_miller_row_interactions(miller_folder_drop(r, s, p, col_idx, loc, e, drop_lit), p, col_idx, loc, e)
}

#[allow(clippy::too_many_arguments)]
fn folder_trailing(
    s: &State,
    k: &Kit,
    p: usize,
    col_idx: usize,
    id: &str,
    is_active_col: bool,
    is_sel: bool,
    is_opened: bool,
    next_spinning: bool,
    row_h: f32,
) -> El {
    // Active column opened folder when a sibling is selected: shrink full-row highlight to a
    // compact accent pill badge around the trailing `>` chevron.
    let chevron_badge = is_active_col && is_opened && !is_sel;
    let glyph = if is_opened && next_spinning {
        let angle = ((s.now * std::f64::consts::TAU * 1.25) % std::f64::consts::TAU) as f32;
        let tint = if chevron_badge { k.c.submit_fg } else { k.c.text_accent };
        icon(&icons::SPINNER, 12.0)
            .color(tint)
            .origin(0.5, 0.5)
            .rotate(angle)
            .rotate_motion(Anim::INSTANT)
    } else {
        let tint = if chevron_badge {
            k.c.submit_fg
        } else if is_sel || is_opened {
            k.c.text_base
        } else {
            k.c.icon_faint
        };
        icon(&icons::CHEVRON, 12.0).color(tint)
    };

    let key = if chevron_badge {
        "mcol-open-badge".to_string()
    } else {
        format!("mcol-chev-{col_idx}-{id}")
    };
    let label = if is_opened {
        t!("ui.collapse")
    } else {
        t!("actions.open_in_side_column")
    };
    let id_press = id.to_string();
    let h = 16.0_f32.min(row_h);
    let mut btn = row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .size(18.0, h)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            miller::toggle_chevron_at(s, tx, p, col_idx, &id_press);
            tx.focus(pane_key(p), false);
        })
        .on_double_press(|_: &mut State| {})
        .child(glyph);

    if chevron_badge {
        btn = btn
            .radius(8.0)
            .fill(k.c.bg_icon_button_contrast)
            .hover(k.alpha(k.c.bg_icon_button_contrast, 0.85));
    } else {
        btn = btn
            .radius(k.radius.sm)
            .hover(k.alpha(k.c.text_base, 0.10));
    }
    btn
}

fn miller_folder_drop(
    el: El,
    s: &State,
    p: usize,
    col_idx: usize,
    loc: &Location,
    e: &Entry,
    lit: (Color, Color),
) -> El {
    if !e.is_dir {
        return el;
    }
    let to = crate::encrypted::opened(s, crate::folder_in(loc, e));
    let drop_id = crate::dnd::format_miller_spring_key(col_idx, &e.id);
    let el = if crate::drop_row_of(s, p, true) == Some(drop_id.as_str()) {
        el.fill(lit.0).outline(1.5, -1.5, lit.1)
    } else {
        el
    };
    let (drop_to, feedback_to, hover_to, move_to) = (to.clone(), to.clone(), to.clone(), to.clone());
    let (name, hover_id, move_id, own) = (shown(&e.name), drop_id.clone(), drop_id, std::ffi::OsString::from(&e.name));
    el.on_drop_files(move |s: &mut State, files: &[PathBuf], tx: &mut Tx| {
        let plan = crate::landing_plan(s, Some(&drop_to), files, tx.drag_mods(), tx.drag_operations(), tx.drop_operation());
        crate::dropped_into(s, p, drop_to.clone(), files, plan)
    })
    .accepts_drag(move |s: &State, paths: &[PathBuf]| {
        let ours = s.last_drag.as_ref().is_some_and(|(from, dragged)| *from == p && dragged.as_slice() == paths);
        let carried = paths.iter().any(|f| match &to {
            Location::Local(dir) => crate::dnd::path_within(dir, f),
            Location::Mock(_) => ours && f.file_name() == Some(own.as_os_str()),
            _ => false,
        });
        !carried
    })
    .drop_feedback(move |s: &State, info: &rune::DropInfo<'_>| {
        crate::folder_drop_feedback(s, Some(&feedback_to), &name, info)
    })
    .on_drop_hover(move |s: &mut State, over, tx: &mut Tx| {
        crate::folder_drop_hover(s, crate::DropRow::List(p, hover_id.clone()), Some(&hover_to), over, tx)
    })
    .on_drop_move(move |s: &mut State, _: rune::PointerEvent, tx: &mut Tx| {
        crate::folder_drop_hover(s, crate::DropRow::List(p, move_id.clone()), Some(&move_to), true, tx)
    })
}

fn wire_miller_row_interactions(el: El, p: usize, col_idx: usize, loc: &Location, e: &Entry) -> El {
    let id_press = e.id.clone();
    let id_dbl = e.id.clone();
    let id_menu = e.id.clone();
    let id_drag = e.id.clone();
    let id_start = e.id.clone();
    let middle_target = (e.is_dir && p != PICKER_PANE).then(|| (loc.clone(), e.clone()));

    el.on_press(move |s: &mut State, tx: &mut Tx| {
        let mods = tx.mods();
        miller::click_row(s, tx, p, col_idx, &id_press, mods.cmd || mods.ctrl, mods.shift);
        tx.focus(pane_key(p), false);
    })
    .on_double_press(move |s: &mut State, tx: &mut Tx| {
        miller::double_click_row(s, tx, p, col_idx, &id_dbl);
    })
    .on_secondary_press(move |s: &mut State, at: rune::PointerPress, tx: &mut Tx| {
        miller::right_click_row(s, p, col_idx, &id_menu, at, tx);
    })
    .on_middle_press(move |s: &mut State, _: &mut Tx| {
        if let Some((ref parent_loc, ref entry)) = middle_target {
            let loc = crate::encrypted::opened(s, crate::folder_in(parent_loc, entry));
            crate::tabs::open_tab_behind(s, p, loc);
        }
    })
    .drag_out(move |s: &State| crate::dnd::drag_item_in_col(s, p, col_idx, &id_drag))
    .on_drag_start(move |s: &mut State, _| {
        miller::activate_for_drag(s, p, col_idx, &id_start);
        let paths = paths_for(s, p, &dragged_ids(&s.panes[p], &id_start), false);
        s.last_drag = Some((p, paths));
    })
    .on_drag_end(move |s: &mut State, outcome: DragOutcome, tx: &mut Tx| {
        s.spring_load = None;
        let dragged = s.last_drag.take();
        if dragged.is_none() {
            return;
        }
        s.status = match outcome {
            DragOutcome::Cancelled | DragOutcome::Escaped | DragOutcome::NotAccepted => t!("ui.drag_canceled").into(),
            DragOutcome::Copied => t!("ui.drag_ended_copied").into(),
            DragOutcome::Moved | DragOutcome::MovedInferred => t!("common.drag_ended_moved").into(),
            o => tr!("ui.drag_ended_outcome", outcome = format!("{:?}", o)),
        };
        if let Some((from, paths)) = dragged.filter(|(from, _)| *from == p) {
            crate::watch_dragged(s, from, paths, tx);
        }
    })
}

fn miller_divider(s: &State, k: &Kit, p: usize, col_idx: usize, m3_width: Anim) -> El {
    let is_dragging = s.panes[p].miller.dragging_divider == Some(col_idx);
    let line_color = if is_dragging { k.c.border_focus } else { k.c.border_weak };

    row()
        .key(format!("miller-div-{p}-{col_idx}"))
        .animated_changes()
        .motion(rune::Spring::NONE)
        .frame_motion(m3_width)
        .transition(rune::Transition::none())
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .paint_order(-(col_idx as i16))
        .role("separator")
        .label(t!("ui.drag_to_resize_double_click"))
        .w(DIVIDER_W)
        .min_w(DIVIDER_W)
        .h_full()
        .justify_center()
        .cursor(Cursor::ResizeColumn)
        .hover(k.alpha(k.c.border_focus, 0.18))
        .press(k.alpha(k.c.border_focus, 0.32))
        .on_drag(move |s: &mut State, d: &mut Drag, tx: &mut Tx| {
            if !s.panes[p].is_miller_split() {
                return;
            }
            let alt = tx.mods().alt;
            match d.phase {
                Phase::Down if d.clicks >= 2 => {
                    let default_w = s.layout.miller_col_w;
                    let fitted = s.panes[p].miller.auto_fit_col(col_idx, default_w);
                    d.data = fitted;
                    s.panes[p].miller.dragging_divider = None;
                }
                Phase::Down => {
                    let vp_w = s.panes[p].miller.viewport_w;
                    let widths = s.panes[p].miller.layout_widths(s.layout.miller_col_w, vp_w);
                    d.data = widths
                        .get(col_idx)
                        .copied()
                        .unwrap_or_else(|| s.panes[p].miller.col_width(col_idx, s.layout.miller_col_w));
                    s.panes[p].miller.dragging_divider = Some(col_idx);
                }
                _ if d.cancelled() => {
                    s.panes[p].miller.dragging_divider = None;
                    let restored = clamp_miller_col(d.data);
                    if alt {
                        s.layout.miller_col_w = restored;
                    } else if let Some(c) = s.panes[p].miller.cols.get_mut(col_idx) {
                        c.width_override = Some(restored);
                    }
                }
                Phase::Move => {
                    let next_w = clamp_miller_col(d.data + d.dx);
                    if alt {
                        s.layout.miller_col_w = next_w;
                        for c in &mut s.panes[p].miller.cols {
                            c.width_override = None;
                        }
                    } else if let Some(c) = s.panes[p].miller.cols.get_mut(col_idx) {
                        c.width_override = Some(next_w);
                    }
                }
                Phase::Up => {
                    s.panes[p].miller.dragging_divider = None;
                    let next_w = clamp_miller_col(d.data + d.dx);
                    if alt {
                        s.layout.miller_col_w = next_w;
                        for c in &mut s.panes[p].miller.cols {
                            c.width_override = None;
                        }
                        if (next_w - d.data).abs() > 0.25 {
                            s.layout.save();
                        }
                    } else if let Some(c) = s.panes[p].miller.cols.get_mut(col_idx) {
                        c.width_override = Some(next_w);
                    }
                }
            }
        })
        .child(el().w(1.0).h_full().fill(line_color))
}

// ---------------------------------------------------------------------------------------------
// Safe read accessors (with fallback to `pane` root before `ensure_root` runs)

fn col_entries(s: &State, p: usize, col_idx: usize) -> &[Entry] {
    let pane = &s.panes[p];
    if let Some(c) = pane.miller.cols.get(col_idx) {
        &c.entries
    } else if col_idx == 0 {
        &pane.entries
    } else {
        &[]
    }
}

fn col_loc(s: &State, p: usize, col_idx: usize) -> &Location {
    let pane = &s.panes[p];
    pane.miller.cols.get(col_idx).map_or(&pane.loc, |c| &c.loc)
}

fn col_selected(s: &State, p: usize, col_idx: usize) -> &HashSet<String> {
    let pane = &s.panes[p];
    pane.miller.cols.get(col_idx).map_or(&pane.selected, |c| &c.selected)
}

fn col_cursor(s: &State, p: usize, col_idx: usize) -> Option<&str> {
    let pane = &s.panes[p];
    pane.miller
        .cols
        .get(col_idx)
        .map_or(pane.cursor.as_deref(), |c| c.cursor.as_deref())
}

fn col_opened_child(s: &State, p: usize, col_idx: usize) -> Option<&str> {
    s.panes[p].miller.cols.get(col_idx).and_then(|c| c.opened_child.as_deref())
}

fn col_loading(s: &State, p: usize, col_idx: usize) -> bool {
    let pane = &s.panes[p];
    pane.miller
        .cols
        .get(col_idx)
        .map_or(pane.loading, |c| c.loading || (col_idx == pane.miller.active_col && pane.loading))
}

fn col_error(s: &State, p: usize, col_idx: usize) -> Option<&str> {
    let pane = &s.panes[p];
    pane.miller
        .cols
        .get(col_idx)
        .map_or(pane.error.as_deref(), |c| c.error.as_deref())
}

fn col_version(s: &State, p: usize, col_idx: usize) -> u64 {
    let pane = &s.panes[p];
    pane.miller.cols.get(col_idx).map_or(pane.version, |c| c.version)
}
