//! Inline expandable folder row UI helpers for Details view.

use openexplorer_i18n::t;
use rune::{Cursor, El, Tx, el, icon, row, text};
use rune_kit::Kit;

use crate::expand::NoteKind;
use crate::model::Entry;
use crate::{State, icons};

/// Horizontal indentation per nesting depth level (points).
pub(crate) const INDENT_STEP: f32 = 16.0;

/// Hit box width and height for the inline folder disclosure chevron (points).
pub(crate) const CHEVRON_BOX: f32 = 16.0;

/// Opacity for hidden items when "Show hidden items" is enabled (matches Explorer dimmed dotfiles).
pub(crate) fn hidden_opacity(show_hidden: bool, entry: &Entry) -> f32 {
    if show_hidden && entry.name.starts_with('.') { 0.60 } else { 1.0 }
}

/// Blank `CHEVRON_BOX` spacer placed before files in folders that contain at least one subfolder,
/// keeping depth-0 file icons vertically aligned with depth-0 folder icons.
pub(crate) fn chevron_spacer() -> El {
    el().size(CHEVRON_BOX, CHEVRON_BOX)
}

/// `16×16pt` disclosure chevron (or delayed loading spinner) for an expandable folder row.
/// Both single- and double-click toggle inline expansion without triggering row selection or open.
pub(crate) fn chevron_button(
    s: &State,
    k: &Kit,
    p: usize,
    key: String,
    expanded: bool,
    show_spinner: bool,
    row_h: f32,
) -> El {
    let glyph = if show_spinner {
        icon(&icons::SPINNER, 12.0).color(k.c.icon_faint)
    } else if s.settings.selection_animated() {
        icon(&icons::CHEVRON, 12.0)
            .key("exp-chev-ico")
            .animated_changes()
            .motion(rune::Spring::NONE)
            .transition_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)
            .color(k.c.icon_faint)
            .origin(0.5, 0.5)
            .rotate(if expanded { std::f32::consts::FRAC_PI_2 } else { 0.0 })
            .rotate_motion(crate::anim::ease_out_curve(0.16))
    } else {
        icon(if expanded { &icons::CHEVRON_DOWN } else { &icons::CHEVRON }, 12.0).color(k.c.icon_faint)
    };
    let label = if expanded { t!("ui.collapse") } else { t!("ui.expand") };
    let key_press = key.clone();
    let key_dbl = key;
    row()
        .key("exp-chev")
        .role("button")
        .label(label)
        .help(label)
        .size(CHEVRON_BOX, CHEVRON_BOX.min(row_h))
        .center()
        .radius(k.radius.sm)
        .hover(k.alpha(k.c.text_base, 0.08))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            crate::expand::toggle(s, tx, p, &key_press);
        })
        .on_double_press(move |s: &mut State, tx: &mut Tx| {
            crate::expand::toggle(s, tx, p, &key_dbl);
        })
        .child(glyph)
}

/// Renders `depth` clickable vertical `1.0pt` indent guide lanes (`INDENT_STEP` wide each,
/// centered at `+7.5pt`). Clicking any guide collapses that ancestor folder and scrolls it
/// into view if off-screen.
pub(crate) fn indent_guides(
    k: &Kit,
    p: usize,
    depth: u16,
    ancestor_keys: &[String],
    row_h: f32,
) -> El {
    let rest = k.alpha(k.c.text_base, if k.dark { 0.12 } else { 0.10 });
    let hover_line = k.alpha(k.c.text_accent, 0.80);
    let hover_lane = k.alpha(k.c.text_accent, if k.dark { 0.12 } else { 0.08 });
    let mut strip = row().key("exp-guides").h(row_h).center_y();
    for level in 0..usize::from(depth) {
        let line = el().w(1.0).h_full().fill(rest).hover(hover_line);
        let mut lane = row()
            .key(format!("g-{level}"))
            .w(INDENT_STEP)
            .h(row_h)
            .pl(7.5)
            .center_y()
            .child(line);
        if let Some(anc) = ancestor_keys.get(level).cloned() {
            lane = lane
                .role("button")
                .label(t!("ui.collapse_branch"))
                .help(t!("ui.collapse_branch"))
                .hover(hover_lane)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::expand::collapse_ancestor(s, tx, p, &anc);
                })
                .on_double_press(|_: &mut State| {});
        }
        strip = strip.child(lane);
    }
    strip
}

/// Renders an indented placeholder note row inside an expanded folder (`Loading…`,
/// `This folder is empty`, or a danger-colored error with a clickable retry link).
#[allow(clippy::too_many_arguments)]
pub(crate) fn note_row(
    s: &State,
    k: &Kit,
    p: usize,
    parent_key: &str,
    depth: u16,
    kind: &NoteKind,
    ancestor_keys: &[String],
    row_h: f32,
    total_w: f32,
) -> El {
    let mut font = k.ty.text_xsmall;
    font.size = s.zoom[p].font_size(font.size);

    let mut content = row()
        .key(crate::row_key(&crate::expand::note_row_key(parent_key)))
        .role("row")
        .w_full()
        .min_w(total_w)
        .h(row_h)
        .px(6.0)
        .center_y();

    if depth > 0 {
        content = content.child(indent_guides(k, p, depth, ancestor_keys, row_h));
    }
    content = content.child(chevron_spacer());

    let body = match kind {
        NoteKind::Loading => text(t!("common.loading").to_string())
            .font(font)
            .color(k.c.text_muted)
            .truncate()
            .shrink()
            .min_w(0.0),
        NoteKind::Empty => text(t!("ui.this_folder_is_empty").to_string())
            .font(font)
            .color(k.c.text_faint)
            .truncate()
            .shrink()
            .min_w(0.0),
        NoteKind::Error(message) => {
            let retry_key = parent_key.to_string();
            let err_text = text(message.clone())
                .font(font)
                .color(k.c.danger.fg)
                .truncate()
                .shrink()
                .min_w(0.0)
                .help_when_truncated(message.clone());
            let retry_btn = row()
                .key("exp-retry")
                .role("button")
                .label(t!("ui.click_to_retry"))
                .px(5.0)
                .h((row_h - 4.0).max(14.0))
                .center_y()
                .radius(k.radius.sm)
                .hover(k.alpha(k.c.danger.fg, 0.12))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    crate::expand::retry_node(s, tx, p, &retry_key);
                })
                .child(text(t!("ui.click_to_retry").to_string()).font(font).color(k.c.danger.fg));
            row().gap(6.0).center_y().grow(1.0).min_w(0.0).child(err_text).child(retry_btn)
        }
    };

    content.child(row().pl(4.0).grow(1.0).min_w(0.0).center_y().child(body))
}
