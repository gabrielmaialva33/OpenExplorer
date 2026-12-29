use super::*;

/// A dialog without the kit's header, its body edge to edge: Opções, whose sections' panel
/// runs from top to bottom. It closes as the kit's do (Esc, a press outside), through `close`;
/// `label` names it for screen readers. Keyed `{key}-dialog`.
pub(crate) fn bare_modal(k: &Kit, key: &str, label: &str, width: f32, body: El, close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    modal_shell(k, key, label, width, false, body, close, layer);
}

/// Alert variant of [`bare_modal`] (`role="alertdialog"`, outside clicks ignored so urgent
/// confirmations cannot be dismissed accidentally).
pub(crate) fn alert_modal(k: &Kit, key: &str, label: &str, width: f32, body: El, close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    modal_shell(k, key, label, width, true, body, close, layer);
}

#[allow(clippy::too_many_arguments)]
fn modal_shell(k: &Kit, key: &str, label: &str, width: f32, alert: bool, body: El, close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    let d = if alert { rune_kit::Dialog::alert(key, label) } else { rune_kit::Dialog::new(key, label) };
    d.open(true)
        .header(false)
        .fit()
        .width(width)
        .on_close(close)
        .child(body.radius(k.radius.md).clip_rounded(k.radius.md))
        .build(k, layer);
}

/// A dialog's title, in the size Opções' pages use under theirs.
pub(crate) fn dialog_title(k: &Kit, title: &str) -> El {
    text(title.to_string()).font(rune::TextStyle { size: 15.0, weight: 600.0, line_height: 21.0, ..k.ty.body_medium }).color(k.c.text_base).wrap().w_full().min_w(0.0)
}

/// A dialog's close X icon button.
pub(crate) fn dialog_close_button(k: &Kit, close: impl Fn(&mut State) + 'static) -> El {
    row()
        .key("dialog-close")
        .role("button")
        .label(t!("common.close"))
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .size(28.0, 28.0)
        .center()
        .radius(7.0)
        .hover(k.alpha(k.c.text_base, 0.06))
        .cursor(Cursor::Pointer)
        .on_press(close)
        .child(icon(k.glyph.close, 13.0).color(k.c.icon_muted))
}

/// A dialog's head: its title and an X that closes it.
pub(crate) fn dialog_head(k: &Kit, title: &str, close: impl Fn(&mut State) + 'static) -> El {
    row()
        .key("dialog-head")
        .w_full()
        .pl(20.0)
        .pr(12.0)
        .pt(14.0)
        .pb(4.0)
        .gap(8.0)
        .center_y()
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(dialog_title(k, title)))
        .child(dialog_close_button(k, close))
}

/// A dialog's foot: a line over it, `lead` on the left and `buttons` on the right.
pub(crate) fn dialog_foot(lead: El, buttons: Vec<El>, k: &Kit) -> El {
    row()
        .key("actions")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], opt_line(k))
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(lead))
        .children(buttons)
}

/// A dialog in the app's look: the page's colour, its head, `content` and its foot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn page_dialog(k: &Kit, key: &str, label: &str, width: f32, head: El, content: El, foot: El, close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    let body = opt_page_fill(k, col().key("content").w_full().min_h(0.0).shrink()).child(head).child(content).child(foot);
    bare_modal(k, key, label, width, body, close, layer);
}

/// Alert variant of [`page_dialog`] (`role="alertdialog"`, outside clicks ignored) with the
/// tinted footer band from `opt_nav_fill`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn alert_page_dialog(k: &Kit, key: &str, label: &str, width: f32, head: El, content: El, foot: El, close: impl Fn(&mut State) + Clone + 'static, layer: &mut Vec<El>) {
    let body = opt_page_fill(k, col().key("content").w_full().min_h(0.0).shrink()).child(head).child(content).child(foot.fill(opt_nav_fill(k)));
    alert_modal(k, key, label, width, body, close, layer);
}

/// A red button for what can't be undone: Excluir permanentemente, Esvaziar lixeira.
pub(crate) fn danger_button(k: &Kit, key: &'static str, label: &str, on_press: impl Fn(&mut State) + 'static) -> El {
    danger_button_tx(k, key, label, move |s: &mut State, _: &mut Tx| on_press(s))
}

/// [`danger_button`] whose press gets the change's [`Tx`].
pub(crate) fn danger_button_tx(k: &Kit, key: &'static str, label: &str, on_press: impl Fn(&mut State, &mut Tx) + 'static) -> El {
    // A full red in both themes: the dark theme's danger ink is too pale to carry white words.
    let fill = if k.dark { rune::oklch(0.56, 0.19, 25.0) } else { k.c.danger.fg };
    row()
        .key(key)
        .role("button")
        .label(label.to_string())
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .h(28.0)
        .px(12.0)
        .center()
        .radius(7.0)
        .fill(fill)
        .hover_fill(k.alpha(fill, 0.88))
        .instant_changes()
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(text(label.to_string()).font(k.ty.text_small_medium).color(Color::WHITE))
}

/// A dialog body's height: `most`, or less in a window too short for it, as [`options_size`]
/// works it out. Sincronizar › Opções takes it too.
pub(crate) fn dialog_body_height(window_h: Option<f32>, most: f32) -> f32 {
    window_h.map_or(most, |h| (h - 2.0 * 16.0 - 48.0).clamp(240.0, most))
}

// Opções' look: down the left, its sections, the chosen one on a quiet fill; on the right, the
// page's title over groups, each a small label over a card of rows, words on the left and the
// control on the right.

/// An Opções section down the left: its icon, if any, and name, the chosen one on a neutral
/// fill. Sincronizar › Opções lists its modes with it too.
pub(crate) fn opt_nav_item(k: &Kit, key: String, label: &str, glyph: Option<&'static rune::Icon>, active: bool) -> El {
    opt_nav_row(k, key, label, glyph.map(|g| icon(g, 16.0).color(k.c.icon_muted)), active, false)
}

/// [`opt_nav_item`] led by any element, such as an account's coloured logo. `strong`: every
/// name in full ink, not only the chosen one's (the accounts in Contas, read at a glance).
pub(crate) fn opt_nav_row(k: &Kit, key: String, label: &str, lead: Option<El>, active: bool, strong: bool) -> El {
    let on_fill = k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.07 });
    let mut item = row()
        .key(key)
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .radius(k.radius.md)
        .instant_changes()
        .transition_motion(Anim::INSTANT, Anim::INSTANT)
        .cursor(Cursor::Pointer)
        .fill(if active { on_fill } else { Color::TRANSPARENT })
        .hover_fill(if active { on_fill } else { k.alpha(k.c.text_base, 0.05) });
    if let Some(lead) = lead {
        item = item.child(lead);
    }
    item.child(text(label.to_string()).font(k.ty.text_small).color(if active || strong { k.c.text_base } else { k.c.text_muted }).truncate().grow(1.0).w(0.0).min_w(0.0))
}

// Opções' greys, as the reference's: the sections' panel a step darker than the page beside it,
// the cards a step off the page, a line between the panel and the page.

/// The panel the sections sit on, down the left of Opções and Sincronizar › Opções.
pub(crate) fn opt_nav_fill(k: &Kit) -> Color {
    rune::oklch(if k.dark { 0.173 } else { 0.9702 }, 0.0, 0.0)
}

/// The page beside the sections.
pub(crate) fn opt_page_fill(k: &Kit, el: El) -> El {
    el.fill(opt_page_color(k))
}

/// [`opt_page_fill`]'s colour.
pub(crate) fn opt_page_color(k: &Kit) -> Color {
    rune::oklch(if k.dark { 0.1913 } else { 0.9911 }, 0.0, 0.0)
}

/// The line between the sections' panel and the page.
pub(crate) fn opt_line(k: &Kit) -> Color {
    rune::oklch(if k.dark { 0.2562 } else { 0.9189 }, 0.0, 0.0)
}

/// An Opções page's title.
pub(super) fn opt_title(k: &Kit, title: &str) -> El {
    text(title.to_string()).font(rune::TextStyle { size: 18.0, weight: 600.0, line_height: 24.0, ..k.ty.body_medium }).color(k.c.text_base)
}

/// A card of Opções rows.
pub(crate) fn opt_card(k: &Kit, key: &'static str) -> El {
    opt_surface(k, col().key(key).w_full())
}

/// What an Opções card is drawn on: a step off the page behind it, lighter in the dark and
/// greyer in the light, without a border.
pub(crate) fn opt_surface(k: &Kit, el: El) -> El {
    el.radius(10.0).clip_rounded(10.0).fill(k.alpha(k.c.text_base, if k.dark { 0.065 } else { 0.04 }))
}

/// The line between two rows of a card, short of its edges.
pub(crate) fn opt_divider(k: &Kit) -> El {
    row().w_full().px(16.0).child(el().w_full().h(1.0).fill(k.alpha(k.c.text_base, if k.dark { 0.04 } else { 0.055 })))
}

/// A row's words: its name over what it does, if anything is said.
pub(crate) fn opt_words(k: &Kit, head: El, desc: &str) -> El {
    let words = col().grow(1.0).w(0.0).min_w(0.0).gap(3.0).child(head);
    if desc.is_empty() {
        return words;
    }
    words.child(text(desc.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0))
}

/// A row's name.
pub(crate) fn opt_row_title(k: &Kit, title: &str) -> El {
    text(title.to_string()).font(k.ty.text_small).color(k.c.text_base)
}

/// A group of an Opções page: its label, if any, over its card, and a note under it, if any.
pub(crate) fn opt_group(k: &Kit, label: Option<&str>, card: El, note: Option<&str>) -> El {
    let small = |words: &str| text(words.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0);
    let mut group = col().w_full().gap(8.0);
    if let Some(label) = label {
        group = group.child(row().w_full().px(2.0).child(text(label.to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_muted)));
    }
    group = group.child(card);
    if let Some(note) = note {
        group = group.child(row().w_full().px(2.0).child(small(note)));
    }
    group
}

/// An Opções page: its title over its groups.
pub(crate) fn opt_page(k: &Kit, key: &'static str, title: &str) -> El {
    col().key(key).w_full().gap(22.0).child(opt_title(k, title))
}

/// [`opt_page`] with a line under the title saying what the page is about.
pub(crate) fn opt_page_about(k: &Kit, key: &'static str, title: &str, about: &str) -> El {
    col().key(key).w_full().gap(22.0).child(
        col()
            .w_full()
            .gap(4.0)
            .child(opt_title(k, title))
            .child(text(about.to_string()).font(k.ty.text_small).color(k.c.text_muted).wrap().w_full().min_w(0.0)),
    )
}

/// A row of a card: its name and what it does on the left, `control` on the right.
pub(crate) fn opt_control_row(k: &Kit, key: &'static str, title: &str, desc: &str, control: El) -> El {
    row().key(key).w_full().px(16.0).py(13.0).gap(16.0).center_y().child(opt_words(k, opt_row_title(k, title), desc)).child(control)
}

/// A field of an account's form as a row of a card: its name on the left, the box on the right.
pub(crate) fn acct_line(k: &Kit, key: &'static str, label: &str, control: El) -> El {
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(text(label.to_string()).font(k.ty.text_small).color(k.c.text_base).w(150.0).shrink().min_w(0.0))
        .child(row().grow(1.0).w(0.0).min_w(0.0).child(control))
}

/// Where the account window keeps its tip.
pub(crate) fn account_tip(s: &mut State) -> Option<&mut Option<crate::tips::Tip>> {
    s.account_form.as_mut().map(|f| &mut f.tip)
}

/// A group of an account's form: its label, with the (i) of its tip if it has one, over its card.
pub(crate) fn acct_group(k: &Kit, label: &str, tip: Option<El>, card: El) -> El {
    let mut head = row().w_full().h(20.0).px(2.0).gap(4.0).center_y().child(text(label.to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_muted));
    if let Some(tip) = tip {
        head = head.child(tip);
    }
    col().w_full().gap(6.0).child(head).child(card)
}

/// A line under an account's form saying where its secret is kept, by a padlock.
pub(crate) fn acct_lock(k: &Kit, words: &str) -> El {
    row()
        .key("lock-note")
        .w_full()
        .px(2.0)
        .gap(6.0)
        .child(row().h(16.0).center_y().child(icon(k.glyph.lock, 12.0).color(k.c.icon_muted)))
        .child(text(words.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().grow(1.0).w(0.0).min_w(0.0))
}

/// The eye at the end of a password field: shows what was typed, or hides it again.
pub(crate) fn eye_toggle(
    k: &Kit,
    key: impl Into<String>,
    revealed: bool,
    flip: impl Fn(&mut State) + 'static,
) -> El {
    row()
        .key(key.into())
        .role("button")
        .label(if revealed { t!("ui.hide_password") } else { t!("ui.show_password") })
        .preserve_focus_on_press(true)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .size(22.0, 22.0)
        .center()
        .radius(k.radius.sm)
        .hover(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(flip)
        .child(icon(if revealed { k.glyph.eye_off } else { k.glyph.eye }, 15.0).color(k.c.icon_muted))
}

/// A warning that must not be missed (a password that, lost, loses the files): a warning
/// [`rune_kit::Callout`] with the triangle icon, as wide as the cards around it.
pub(crate) fn warn_strip(k: &Kit, key: &'static str, words: &str) -> El {
    rune_kit::Callout::warning()
        .icon(&icons::TRIANGLE_ALERT)
        .description(words)
        .description_font(k.ty.text_xsmall)
        .build(k)
        .key(key)
}

/// A paragraph of an account's form, between its cards.
pub(crate) fn acct_note(k: &Kit, words: &str) -> El {
    row().w_full().px(2.0).child(text(words.to_string()).font(k.ty.text_xsmall).color(k.c.text_muted).wrap().w_full().min_w(0.0))
}

/// The accounts of a cloud already connected, one to a row of a card.
pub(crate) fn acct_connected(k: &Kit, key: &'static str, names: &[&str]) -> El {
    let mut card = opt_card(k, key);
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            card = card.child(opt_divider(k));
        }
        card = card.child(
            row()
                .w_full()
                .px(16.0)
                .py(10.0)
                .gap(10.0)
                .center_y()
                .child(el().size(6.0, 6.0).radius(3.0).fill(k.c.success.fg))
                .child(text(name.to_string()).font(k.ty.text_small).color(k.c.text_base).truncate().min_w(0.0).grow(1.0)),
        );
    }
    opt_group(k, Some(t!("ui.already_connected")), card, None)
}

/// A card saying a cloud's app is set up, with the button that changes it.
pub(crate) fn acct_ready(k: &Kit, key: &'static str, title: &str, desc: &str, change: El) -> El {
    opt_card(k, key).child(
        row()
            .w_full()
            .px(16.0)
            .py(13.0)
            .gap(12.0)
            .center_y()
            .child(icon(k.glyph.lock, 16.0).color(k.c.success.fg))
            .child(opt_words(k, opt_row_title(k, title), desc))
            .child(change),
    )
}

/// A row of a card that turns something on or off: its name (and a badge) and what it does on
/// the left, a switch on the right. A press anywhere on the row flips it; the switch is keyed
/// `sw-{key}`.
pub(crate) fn opt_switch_row(
    k: &Kit,
    key: &'static str,
    title: &str,
    desc: &str,
    badge: Option<(&str, rune_kit::BadgeVariant)>,
    on: bool,
    toggle: impl Fn(&mut State) + Clone + 'static,
) -> El {
    let mut head = row().gap(6.0).center_y().child(opt_row_title(k, title));
    if let Some((b_label, b_var)) = badge {
        head = head.child(rune_kit::Badge::new(b_label).variant(b_var).build(k));
    }
    let words = opt_words(k, head, desc);
    let sw_key = format!("sw-{key}");
    let hover_key = sw_key.clone();
    let hover_slot = hovered_switch_slot();
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(13.0)
        .gap(16.0)
        .center_y()
        .hover(k.alpha(k.c.text_base, 0.025))
        .cursor(Cursor::Pointer)
        .on_hover_change_any(move |over, _| {
            set_hovered_switch(&hover_slot, &hover_key, HOVER_ROW, over);
        })
        .on_press(toggle.clone())
        .child(words)
        .child(opt_switch(k, sw_key, title, on, toggle))
}

const HOVER_ROW: u8 = 0b01;
const HOVER_SWITCH: u8 = 0b10;

#[derive(Default)]
struct HoveredSwitches(std::collections::HashMap<String, u8>);

type HoverMap = std::rc::Rc<std::cell::RefCell<HoveredSwitches>>;

fn hovered_switch_slot() -> HoverMap {
    rune::runtime_slot(Default::default, None)
}

fn set_hovered_switch(slot: &HoverMap, key: &str, bit: u8, over: bool) {
    let mut map = slot.borrow_mut();
    if over {
        *map.0.entry(key.to_owned()).or_insert(0) |= bit;
    } else if let Some(mask) = map.0.get_mut(key) {
        *mask &= !bit;
        if *mask == 0 {
            map.0.remove(key);
        }
    }
}

/// The switch of an Opções row, keyed `key`: an accent track with the knob on the right when on,
/// a grey one with it on the left when off, with a subtle macOS-like knob stretch on hover and
/// squash/stretch on press. The rule editor's rows use it too.
pub(crate) fn opt_switch(k: &Kit, key: String, title: &str, on: bool, toggle: impl Fn(&mut State) + 'static) -> El {
    opt_switch_tx(k, key, title, on, move |s, _| toggle(s))
}

/// [`opt_switch`] variant whose toggle callback also receives [`Tx`].
pub(crate) fn opt_switch_tx(k: &Kit, key: String, title: &str, on: bool, toggle: impl Fn(&mut State, &mut Tx) + 'static) -> El {
    opt_switch_tx_disabled(k, key, title, on, false, toggle)
}

/// [`opt_switch_tx`] with optional disabled styling and empty-key handling so callers (such as
/// plugin host nodes) can attach their own key without colliding.
pub(crate) fn opt_switch_tx_disabled(
    k: &Kit,
    key: String,
    title: &str,
    on: bool,
    disabled: bool,
    toggle: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    // Custom high-contrast toggle switch so the OFF track stands out clearly on the cards in
    // both light and dark themes.
    let track_bg = if on { k.c.text_accent } else { k.alpha(k.c.text_base, if k.dark { 0.22 } else { 0.16 }) };
    let track_border = if on { k.c.text_accent } else { k.alpha(k.c.text_base, 0.22) };
    let slot = hovered_switch_slot();
    let hovered = slot.borrow().0.contains_key(&key);
    let knob_w = if hovered { 19.0 } else { 16.0 };
    // `El::border` is paint-only unless `border_layout()` is set, so position inside the full 36×20 box.
    let knob_x = if on { 34.0 - knob_w } else { 2.0 };
    let knob = el()
        .key("thumb")
        .size(knob_w, 16.0)
        .absolute(knob_x, 2.0)
        .radius(8.0)
        .fill(k.c.white)
        .box_shadow(rune::Shadow { y: 1.0, blur: 2.0, color: k.dark_a(0.25), ..Default::default() })
        .token_motion(k.motion.control);
    let hover_key = key.clone();
    let mut sw = row()
        .role("switch")
        .label(title.to_string())
        .checked(on)
        .w(36.0)
        .h(20.0)
        .radius(10.0)
        .fill(track_bg)
        .border(1.0, track_border);
    if !key.is_empty() {
        sw = sw.key(key);
    }
    if disabled {
        return sw.disabled(true).opacity(0.45).cursor(Cursor::Default).child(knob);
    }
    sw.focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .cursor(Cursor::Pointer)
        .press_scale_xy(1.05, 0.95)
        .token_motion(k.motion.control)
        .on_hover_change_any(move |over, _| {
            set_hovered_switch(&slot, &hover_key, HOVER_SWITCH, over);
        })
        .on_press(toggle)
        .child(knob)
}

/// The picture leading an Opções row: a 32-point tile holding the icon of what the row sets,
/// on the accent's tint in its ink when that is on, a quiet grey when it is off.
pub(crate) fn opt_icon_tile(k: &Kit, glyph: &'static rune::Icon, on: bool) -> El {
    let (fill, line, ink) = if on {
        (k.alpha(k.c.text_accent, if k.dark { 0.20 } else { 0.11 }), k.alpha(k.c.text_accent, if k.dark { 0.30 } else { 0.20 }), k.c.text_accent)
    } else {
        (k.alpha(k.c.text_base, if k.dark { 0.06 } else { 0.05 }), k.alpha(k.c.text_base, 0.08), k.c.icon_muted)
    };
    row().size(32.0, 32.0).center().radius(k.radius.md).fill(fill).border(1.0, line).child(icon(glyph, 16.0).color(ink))
}

/// [`opt_control_row`] led by an [`opt_icon_tile`] of what it sets.
pub(super) fn opt_icon_control_row(k: &Kit, key: &'static str, glyph: &'static rune::Icon, title: &str, desc: &str, control: El) -> El {
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(11.0)
        .gap(12.0)
        .center_y()
        .child(opt_icon_tile(k, glyph, true))
        .child(opt_words(k, opt_row_title(k, title), desc))
        .child(control)
}

/// The line between two rows led by an [`opt_icon_tile`], starting under the rows' words.
pub(super) fn opt_icon_divider(k: &Kit) -> El {
    row().w_full().pl(60.0).pr(16.0).child(el().w_full().h(1.0).fill(k.alpha(k.c.text_base, if k.dark { 0.04 } else { 0.055 })))
}

/// A small grey capsule beside a row's name saying where what it sets shows (Espaço vazio,
/// Em itens…), in the look of [`count_chip`].
fn opt_scope_pill(k: &Kit, words: &str) -> El {
    let (_, fill, _) = tone(k, Tone::Grey);
    let ink = rune::color::hex(if k.dark { "#EBEBF5" } else { "#3C3C43" }).unwrap_or(k.c.text_muted);
    row()
        .h(18.0)
        .px(7.0)
        .center_y()
        .radius(9.0)
        .fill(fill)
        .child(text(words.to_string()).font(rune::TextStyle { weight: 500.0, ..k.ty.caption() }).color(ink))
}

/// [`opt_switch_row`] led by an [`opt_icon_tile`] of what it turns on, with a [`opt_scope_pill`]
/// after its name. A press anywhere on the row flips it; the switch is keyed `sw-{key}`.
#[allow(clippy::too_many_arguments)]
pub(super) fn opt_icon_switch_row(
    k: &Kit,
    key: &'static str,
    glyph: &'static rune::Icon,
    title: &str,
    scope: &str,
    desc: &str,
    on: bool,
    toggle: impl Fn(&mut State) + Clone + 'static,
) -> El {
    let head = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(text(title.to_string()).font(k.ty.text_small).color(k.c.text_base).truncate().shrink().min_w(0.0))
        .child(opt_scope_pill(k, scope));
    let sw_key = format!("sw-{key}");
    let hover_key = sw_key.clone();
    let hover_slot = hovered_switch_slot();
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(11.0)
        .gap(12.0)
        .center_y()
        .hover(k.alpha(k.c.text_base, 0.025))
        .cursor(Cursor::Pointer)
        .on_hover_change_any(move |over, _| {
            set_hovered_switch(&hover_slot, &hover_key, HOVER_ROW, over);
        })
        .on_press(toggle.clone())
        .child(opt_icon_tile(k, glyph, on))
        .child(opt_words(k, head, desc))
        .child(opt_switch(k, sw_key, title, on, toggle))
}

/// A group of an Opções page whose label is led by an icon, with `trailing` (a button) at the
/// label's right, over its card.
pub(super) fn opt_icon_group(k: &Kit, glyph: &'static rune::Icon, label: &str, trailing: Option<El>, card: El) -> El {
    let mut head = row()
        .w_full()
        .h(if trailing.is_some() { 28.0 } else { 18.0 })
        .px(2.0)
        .gap(6.0)
        .center_y()
        .child(icon(glyph, 13.0).color(k.c.icon_muted))
        .child(text(label.to_string()).font(k.ty.text_xsmall_medium).color(k.c.text_muted).truncate().grow(1.0).w(0.0).min_w(0.0));
    if let Some(trailing) = trailing {
        head = head.child(trailing);
    }
    col().w_full().gap(8.0).child(head).child(card)
}


/// An option of an Opções menu: its key, its name, whether it is the one in use, and what
/// choosing it does.
pub(crate) struct OptChoice {
    key: String,
    name: Cow<'static, str>,
    chosen: bool,
    choose: Choose,
    /// Red, under a line, without a check: Remover acesso.
    danger: bool,
}

/// What choosing an option of an Opções menu does.
type Choose = Rc<dyn Fn(&mut State, &mut Tx)>;

impl OptChoice {
    pub(crate) fn new(
        key: String,
        name: impl Into<Cow<'static, str>>,
        chosen: bool,
        choose: impl Fn(&mut State, &mut Tx) + 'static,
    ) -> OptChoice {
        OptChoice { key, name: name.into(), chosen, choose: Rc::new(choose), danger: false }
    }

    /// Drawn red, under a line, after the others: an action that takes something away.
    pub(crate) fn danger(mut self) -> OptChoice {
        self.danger = true;
        self
    }
}


/// A choice among a few: a field showing the chosen one's name and, pressed, a menu of its
/// choices under it, its right edge on the field's, the chosen one on a quiet fill with a check.
/// With the field focused, ↑ and ↓ take the one before or after, and Esc closes the menu.
/// `toggle` opens or closes it and `close` closes it; the field is keyed `{key}-trigger`, the
/// menu `{key}-menu`. Opções and Sincronizar's dialogs use it.
pub(crate) struct Dropdown<'a> {
    key: String,
    title: &'a str,
    open: bool,
    disabled: bool,
    width: Option<f32>,
    choices: Vec<OptChoice>,
    toggle: Rc<dyn Fn(&mut State)>,
    close: Rc<dyn Fn(&mut State)>,
}

impl<'a> Dropdown<'a> {
    pub(crate) fn new(
        key: impl Into<String>,
        title: &'a str,
        open: bool,
        choices: Vec<OptChoice>,
        toggle: impl Fn(&mut State) + 'static,
        close: impl Fn(&mut State) + 'static,
    ) -> Self {
        Dropdown { key: key.into(), title, open, disabled: false, width: None, choices, toggle: Rc::new(toggle), close: Rc::new(close) }
    }

    /// Dimmed, and neither opens nor takes keys.
    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// The field this wide, its name cut short if it must; otherwise it fits its name.
    pub(crate) fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// The field; the menu, while open, goes into `menus`, which the dialog draws over itself
    /// (and closes on a press outside).
    pub(crate) fn build(self, k: &Kit, menus: &mut Vec<El>) -> El {
        let Dropdown { key, title, open, disabled, width, choices, toggle, close } = self;
        let open = open && !disabled;
        let trigger = format!("{key}-trigger");
        let current = choices.iter().find(|c| c.chosen).map_or("", |c| c.name.as_ref());
        let order: Vec<Choose> = choices.iter().map(|c| c.choose.clone()).collect();
        let at = choices.iter().position(|c| c.chosen);
        let mut name = text(current.to_string()).font(k.ty.text_small).color(k.c.text_base);
        if width.is_some() {
            name = name.truncate().grow(1.0).w(0.0).min_w(0.0);
        }
        let mut field = row()
            .key(trigger.clone())
            .role("button")
            .label(format!("{title}: {current}"))
            .h(28.0)
            .pl(10.0)
            .pr(7.0)
            .gap(4.0)
            .center_y()
            .radius(7.0)
            .instant_changes()
            .transition_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(match (k.dark, open) {
                (false, false) => k.c.bg_base,
                (false, true) => k.alpha(k.c.text_base, 0.05),
                (true, open) => k.alpha(k.c.text_base, if open { 0.09 } else { 0.06 }),
            })
            .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.12 }))
            .child(name)
            .child(icon(k.glyph.chevron_down, 16.0).color(k.c.icon_base));
        if let Some(width) = width {
            field = field.w(width);
        }
        if disabled {
            return field.opacity(0.5);
        }
        let shut = close.clone();
        let field = field
            .focusable(true)
            .focus_ring(2.0, 1.0, k.c.border_focus)
            .hover_fill(k.alpha(k.c.text_base, if k.dark { 0.09 } else { 0.05 }))
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut State| toggle(s))
            .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
                let next = match (ev.key.clone(), at) {
                    // Esc closes the menu here, where the focus stays, before the dialog takes it.
                    (rune::Key::Escape, _) if open => {
                        shut(s);
                        return true;
                    }
                    (rune::Key::Down, Some(i)) => i + 1,
                    (rune::Key::Up, Some(i)) => i.saturating_sub(1),
                    (rune::Key::Down | rune::Key::Up, None) => 0,
                    _ => return false,
                };
                if let Some(choose) = order.get(next).filter(|_| Some(next) != at) {
                    choose(s, tx);
                }
                true
            });
        if !open {
            return field;
        }
        let lit = k.alpha(k.c.text_base, if k.dark { 0.08 } else { 0.06 });
        let mut menu = col().key(format!("{key}-menu")).role("listbox").label(title.to_string()).min_w(width.unwrap_or(160.0).max(120.0)).padding(5.0).gap(2.0);
        for choice in choices {
            let (choose, close) = (choice.choose, close.clone());
            if choice.danger {
                menu = menu.child(row().w_full().px(6.0).py(3.0).child(el().w_full().h(1.0).fill(k.alpha(k.c.text_base, 0.08)))).child(
                    row()
                        .key(choice.key)
                        .role("menuitem")
                        .label(choice.name.as_ref())
                        .w_full()
                        .h(32.0)
                        .px(10.0)
                        .center_y()
                        .radius(7.0)
                        .instant_changes()
                        .transition_motion(Anim::INSTANT, Anim::INSTANT)
                        .hover_fill(k.alpha(k.c.danger.fg, if k.dark { 0.16 } else { 0.08 }))
                        .cursor(Cursor::Pointer)
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            close(s);
                            choose(s, tx);
                        })
                        .child(text(choice.name.into_owned()).font(k.ty.text_small).color(k.c.danger.fg)),
                );
                continue;
            }
            menu = menu.child(
                row()
                    .key(choice.key)
                    .role("option")
                    .label(choice.name.as_ref())
                    .checked(choice.chosen)
                    .w_full()
                    .h(32.0)
                    .pl(10.0)
                    .pr(8.0)
                    .gap(20.0)
                    .center_y()
                    .radius(7.0)
                    .instant_changes()
                    .transition_motion(Anim::INSTANT, Anim::INSTANT)
                    .fill(if choice.chosen { lit } else { Color::TRANSPARENT })
                    .hover_fill(if choice.chosen { lit } else { k.alpha(k.c.text_base, 0.05) })
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        close(s);
                        choose(s, tx);
                    })
                    .child(text(choice.name.into_owned()).font(k.ty.text_small).color(k.c.text_base))
                    .child(el().grow(1.0))
                    .child(icon(k.glyph.check_small, 14.0).color(k.c.icon_base).opacity(if choice.chosen { 1.0 } else { 0.0 })),
            );
        }
        let surface = popup_surface(k, menu);
        menus.push(rune_kit::popover::anchored(k, surface, &trigger, rune_kit::Placement::BottomEnd, 6.0));
        field
    }
}

/// The colours the app's pills take: macOS's system ones, vivid, the dark theme's a step
/// lighter, as Finder and Mail draw their tags and counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Blue,
    Red,
    Green,
    Orange,
    Grey,
}

/// A tone's colour (for a dot or an icon), a pill's fill of it, and its words on that fill.
pub(crate) fn tone(k: &Kit, t: Tone) -> (Color, Color, Color) {
    let (base, ink, a) = match (t, k.dark) {
        (Tone::Blue, false) => ("#007AFF", "#0068DA", 0.14),
        (Tone::Blue, true) => ("#0A84FF", "#4DA3FF", 0.24),
        (Tone::Red, false) => ("#FF3B30", "#D70015", 0.14),
        (Tone::Red, true) => ("#FF453A", "#FF6961", 0.24),
        (Tone::Green, false) => ("#34C759", "#1F8A3B", 0.18),
        (Tone::Green, true) => ("#30D158", "#4CD964", 0.22),
        (Tone::Orange, false) => ("#FF9500", "#C93400", 0.16),
        (Tone::Orange, true) => ("#FF9F0A", "#FFB340", 0.24),
        (Tone::Grey, false) => ("#787880", "#8E8E93", 0.12),
        (Tone::Grey, true) => ("#787880", "#98989D", 0.24),
    };
    let hex = |h: &str| rune::color::hex(h).unwrap_or(k.c.text_base);
    let base = hex(base);
    (base, k.alpha(base, a), hex(ink))
}

/// A count chip in macOS's look: a capsule of its translucent grey, `glyph` (an icon or a dot)
/// and its words.
pub(crate) fn count_chip(k: &Kit, key: &'static str, glyph: El, words: String) -> El {
    let (_, fill, _) = tone(k, Tone::Grey);
    let ink = rune::color::hex(if k.dark { "#EBEBF5" } else { "#3C3C43" }).unwrap_or(k.c.text_muted);
    row()
        .key(key)
        .h(22.0)
        .px(9.0)
        .gap(5.0)
        .center_y()
        .radius(11.0)
        .fill(fill)
        .child(glyph)
        .child(text(words).font(rune::TextStyle { weight: 500.0, ..k.ty.caption() }).color(ink))
}

/// A tone's dot, for a [`count_chip`].
pub(crate) fn tone_dot(k: &Kit, t: Tone) -> El {
    el().size(6.0, 6.0).radius(3.0).fill(tone(k, t).0)
}

/// What a menu or a tip over a page is drawn on: a step lighter than the page in the dark, white
/// in the light, a faint line around it and a soft shadow under it.
pub(crate) fn popup_surface(k: &Kit, el: El) -> El {
    el.radius(10.0)
        .fill(popup_fill(k))
        .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.08 }))
        .box_shadow(rune::Shadow { y: 8.0, blur: 24.0, color: k.dark_a(if k.dark { 0.40 } else { 0.14 }), ..Default::default() })
}

/// [`popup_surface`]'s fill: a step lighter than the page in the dark, white in the light.
pub(crate) fn popup_fill(k: &Kit) -> Color {
    if k.dark { rune::oklch(0.215, 0.0, 0.0) } else { k.c.bg_base }
}

/// Anchored dropdown menu container shared by the toolbar layout menu, search scope menu, and
/// new-tab provider filter. Kept distinct from [`popup_surface`] to preserve its exact styling.
pub(super) fn dropdown_surface(k: &Kit, menu: El) -> El {
    let dropdown_bg = if k.dark { rune::oklch(0.22, 0.008, 255.0) } else { k.c.bg_base };
    menu.radius(k.radius.md)
        .fill(dropdown_bg)
        .border(1.0, k.c.border_weak)
        .box_shadow(rune::Shadow { y: 6.0, blur: 18.0, color: k.dark_a(0.32), ..Default::default() })
}


pub(super) fn ui_count(n: usize) -> String {
    thousands(n)
}

/// How many a search found: "1 resultado", "12 resultados".
pub(super) fn results(n: usize) -> String {
    tn!("ui.results", n, number = ui_count(n))
}


/// Windows' icon for `key` once it has loaded, else the app's own `fallback`.
pub(crate) fn shell_icon(s: &State, key: Option<&IconKey>, fallback: &'static Icon, size: f32) -> El {
    match key.and_then(|k| s.icons.get_sized(k, size, text_zoom())).filter(|i| i.is_ready() && i.error().is_none()) {
        Some(image) => el().size(size, size).pixels(image.pixels()),
        None => icon(fallback, size),
    }
}

/// The icon Explorer would show for `e`: its type's program's (VLC's for a video VLC opens),
/// or a local folder's own Windows icon when it's a special/customized folder (Documentos,
/// Downloads, Imagens, OneDrive…). A Drive shortcut to a folder keeps the app's linked-folder
/// icon.
pub(crate) fn entry_icon(s: &State, loc: &Location, e: &crate::model::Entry, size: f32) -> El {
    let kind = e.kind();
    let fallback = kind_icon(kind);
    if kind == Kind::FolderLink {
        return icon(fallback, size);
    }
    // A folder holding an encrypted folder: the app's padlock folder, saying so.
    if crate::encrypted::of_entry(s, loc, e).is_some() {
        return icon(&icons::FOLDER_LOCK, size).help(t!("encrypted.encrypted_folder"));
    }
    // A disk in Este Computador: its own icon, as the tree shows it.
    if *loc == Location::Computer {
        return shell_icon(s, sysicons::key_for(e, loc).as_ref(), &icons::DISK, size);
    }
    if e.is_dir
        && let Some(path) = loc.local_path(e)
    {
        let key = IconKey::Dir(path);
        if let Some(image) = s.icons.get_sized(&key, size, text_zoom()).filter(|i| i.is_ready() && i.error().is_none()) {
            return el().size(size, size).pixels(image.pixels());
        }
    }
    shell_icon(s, sysicons::key_for(e, loc).as_ref(), fallback, size)
}

/// Renders either the decoded local photo/video thumbnail inside a subtle rounded card (Option A)
/// with a discrete corner badge on videos, or falls back to `entry_icon`.
pub(super) fn grid_tile_artwork(
    s: &State,
    k: &Kit,
    loc: &Location,
    e: &crate::model::Entry,
    icon_size: f32,
    thumb_px: u32,
    shows_thumbs: bool,
) -> El {
    if shows_thumbs
        && let Some((path, _)) = crate::thumbnails::local_thumb_target(loc, e, s.previews.missing_codecs())
    {
        let key = crate::thumbnails::key_for(e, path, thumb_px);
        if let crate::thumbnails::ThumbLookup::Ready(art) = s.thumbs.lookup(&key) {
            let pad = if icon_size >= 80.0 { 3.0 } else { 2.0 };
            let inner_r = if icon_size >= 80.0 { 4.0 } else { 3.0 };
            let mut slot = row()
                .size(icon_size, icon_size)
                .padding(pad)
                .center()
                .radius(k.radius.sm)
                .clip_rounded(k.radius.sm)
                .fill(k.alpha(k.c.text_base, if k.dark { 0.055 } else { 0.035 }))
                .border(1.0, k.alpha(k.c.text_base, if k.dark { 0.10 } else { 0.075 }))
                .child(
                    el().w_full()
                        .h_full()
                        .radius(inner_r)
                        .clip_rounded(inner_r)
                        .pixels_fit(&art.pixels, rune::SurfaceFit::Fit),
                );
            if art.kind == crate::thumbnails::ThumbKind::Video {
                let (inset, badge_h, badge_px, glyph_sz) = if icon_size >= 140.0 {
                    (6.0, 20.0, 6.0, 12.0)
                } else if icon_size >= 80.0 {
                    (4.0, 18.0, 5.0, 10.0)
                } else {
                    (2.0, 14.0, 4.0, 9.0)
                };
                let badge = row()
                    .pin(None, None, Some(inset), Some(inset))
                    .h(badge_h)
                    .px(badge_px)
                    .center()
                    .radius(badge_h / 2.0)
                    .fill(k.dark_a(0.76))
                    .border(1.0, k.alpha(Color::WHITE, 0.24))
                    .child(icon(&icons::FILM, glyph_sz).color(Color::WHITE));
                slot = slot.child(badge);
            }
            return slot;
        }
    }
    entry_icon(s, loc, e, icon_size)
}

pub(super) fn kind_icon(kind: Kind) -> &'static Icon {
    match kind {
        Kind::Folder => &icons::FOLDER,
        Kind::FolderLink => &icons::FOLDER_LINK,
        Kind::Image => &icons::IMAGE,
        Kind::Video => &icons::VIDEO,
        Kind::Audio => &icons::AUDIO,
        Kind::Pdf => &icons::PDF,
        Kind::Doc => &icons::DOC,
        Kind::Sheet => &icons::SHEET,
        Kind::Slides => &icons::SLIDES,
        Kind::Archive => &icons::ARCHIVE,
        Kind::Code => &icons::CODE,
        Kind::Text => &icons::TEXT,
        Kind::App => &icons::APP,
        Kind::Torrent => &icons::TORRENT,
        Kind::Other => &icons::FILE,
    }
}


/// A plan's size without a needless ",0": "15 GB", "2 TB", but "1,5 TB".
pub(crate) fn whole_size(b: u64) -> String {
    let s = format_size(b);
    match s.split_once(' ') {
        Some((n, unit)) if n.ends_with(",0") || n.ends_with(".0") => format!("{} {unit}", &n[..n.len() - 2]),
        _ => s,
    }
}

/// A count with its thousands grouped: "1.946" in Portuguese, "1,946" in English.
pub fn thousands(n: usize) -> String {
    openexplorer_i18n::grouped(n as u64)
}
