//! Native Open Explorer / `rune_kit` host nodes (`ui.button`, `ui.switch`, `ui.checkbox`,
//! `ui.segmented`, `ui.badge`, `ui.icon`, `ui.loader`) exposed to sandboxed plugins.

use rune::{Color, Cursor, El, Icon, Tx, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, CheckboxColors, ControlSize, Kit, Loader, SegmentedControl,
    SegmentedMetrics,
};
use rune_psychoscript::{Data, HostNode, NodeArgs, ScriptOptions};

use crate::{State, icons, ui};

const MAX_SEGMENT_ITEMS: usize = 16;

pub(super) fn plugin_kit(dark: bool) -> Kit {
    let mut k = ui::kit(dark);
    k.segments_fit_labels = true;
    k.metrics.segmented = Some(SegmentedMetrics {
        height: 28.0,
        padding_x: 8.0,
        radius: 8.0,
        inset: 2.0,
        gap: 2.0,
    });
    k.metrics.checkbox = Some(CheckboxColors {
        fill: k.c.bg_icon_button_contrast,
        border: k.c.bg_icon_button_contrast,
        mark: Color::WHITE,
        unchecked_fill: Some(if dark {
            k.alpha(k.c.text_base, 0.06)
        } else {
            k.c.bg_base
        }),
        unchecked_border: Some(k.alpha(k.c.text_base, if dark { 0.30 } else { 0.24 })),
        radius: 4.5,
        ..CheckboxColors::kit(&k)
    });
    k
}

pub(super) fn lookup_icon(name: &str, k: &Kit) -> Option<&'static Icon> {
    Some(match name {
        "film" => &icons::FILM,
        "folder" => &icons::TAB_EXPLORE,
        "search" => &icons::SEARCH,
        "refresh" => &icons::REFRESH,
        "upload" => &icons::UPLOAD,
        "arrow-right" => &icons::FORWARD,
        "star" => &icons::M_STAR,
        "check" => k.glyph.check,
        "check-circle" => &icons::M_CHECK_CIRCLE,
        "warning" => &icons::TRIANGLE_ALERT,
        "info" => &icons::INFO,
        "trash" => &icons::M_DELETE,
        "chevron-right" => &icons::CHEVRON,
        "chevron-down" => &icons::CHEVRON_DOWN,
        "file" => &icons::OPT_LOGS,
        "alert" => &icons::M_ALERT_CIRCLE,
        _ => return None,
    })
}

fn parse_tone(name: &str) -> ui::Tone {
    match name {
        "blue" | "accent" | "info" => ui::Tone::Blue,
        "green" | "ok" | "success" => ui::Tone::Green,
        "orange" | "amber" | "warn" | "warning" => ui::Tone::Orange,
        "red" | "danger" | "error" => ui::Tone::Red,
        _ => ui::Tone::Grey,
    }
}

pub(super) fn register_ui_nodes(opts: ScriptOptions) -> ScriptOptions {
    opts.node(
        HostNode::new("button", build_button_node)
            .props(|name| {
                matches!(
                    name,
                    "label" | "variant" | "size" | "icon" | "trailingIcon" | "disabled" | "onPress"
                )
            }),
    )
    .node(
        HostNode::new("switch", build_switch_node)
            .props(|name| matches!(name, "checked" | "label" | "disabled" | "onToggle")),
    )
    .node(
        HostNode::new("checkbox", build_checkbox_node).props(|name| {
            matches!(name, "checked" | "indeterminate" | "label" | "disabled" | "onToggle")
        }),
    )
    .node(
        HostNode::new("segmented", build_segmented_node)
            .props(|name| matches!(name, "items" | "value" | "label" | "w" | "onChange")),
    )
    .node(
        HostNode::new("badge", build_badge_node)
            .props(|name| matches!(name, "text" | "tone" | "icon")),
    )
    .node(
        HostNode::new("icon", build_icon_node)
            .props(|name| matches!(name, "name" | "size" | "tone" | "color")),
    )
    .node(
        HostNode::new("loader", build_loader_node)
            .props(|name| matches!(name, "size" | "tone" | "color")),
    )
}

fn build_button_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let label = args.content().or_else(|| args.string("label")).unwrap_or("").to_owned();
    let variant = match args.string("variant") {
        Some("primary") => ButtonVariant::Submit,
        Some("ghost") => ButtonVariant::Ghost,
        Some("danger") => ButtonVariant::Danger,
        _ => ButtonVariant::Neutral,
    };
    let ctrl_size = match args.string("size") {
        Some("sm") => ControlSize::Regular,
        _ => ControlSize::Large,
    };
    let disabled = args.flag("disabled");
    let leading = args.string("icon").and_then(|n| lookup_icon(n, &k));
    let trailing = args.string("trailingIcon").and_then(|n| lookup_icon(n, &k));
    let on_press = args.press_later("onPress");

    let mut btn = Button::new(label).variant(variant).control_size(ctrl_size).disabled(disabled);
    if let Some(glyph) = leading {
        btn = btn.icon(glyph);
    }
    if let Some(glyph) = trailing {
        btn = btn.trailing_with(move |c| icon(glyph, 13.0).color(c));
    }
    if !disabled && let Some(cb) = on_press {
        btn = btn.on_press(move |s: &mut State, tx: &mut Tx| {
            cb.run::<State>(s, tx, Vec::new());
            s.plugins.bump_verify_ver();
        });
    }
    let out = btn.build(&k).cursor(if disabled {
        Cursor::Default
    } else {
        Cursor::Pointer
    });
    Ok(out)
}

fn build_switch_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let checked = args.flag("checked");
    let disabled = args.flag("disabled");
    let label = args.string("label").unwrap_or("").to_owned();
    let on_toggle = (!disabled).then(|| args.press_later("onToggle")).flatten();
    Ok(ui::opt_switch_tx_disabled(&k, String::new(), &label, checked, disabled, move |s, tx| {
        if let Some(cb) = &on_toggle {
            cb.run::<State>(s, tx, vec![("checked", Data::Bool(!checked))]);
            s.plugins.bump_verify_ver();
        }
    }))
}

fn build_checkbox_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let checked = args.flag("checked");
    let indeterminate = args.flag("indeterminate");
    let disabled = args.flag("disabled");
    let label = args.string("label").unwrap_or("").to_owned();
    let on_toggle = args.press_later("onToggle");

    let mut cb = Checkbox::new(checked)
        .indeterminate(indeterminate)
        .hide_label()
        .disabled(disabled);
    if !label.is_empty() {
        cb = cb.label(label);
    }
    if !disabled && let Some(press) = on_toggle {
        cb = cb.on_toggle_tx(move |s: &mut State, tx: &mut Tx| {
            press.run::<State>(s, tx, vec![("checked", Data::Bool(!checked))]);
            s.plugins.bump_verify_ver();
        });
    }
    Ok(cb.build(&k).cursor(if disabled {
        Cursor::Default
    } else {
        Cursor::Pointer
    }))
}

fn parse_segment_items(data: Option<Data>) -> (Vec<String>, Vec<String>, Vec<Option<String>>) {
    let mut ids = Vec::new();
    let mut labels = Vec::new();
    let mut keys = Vec::new();
    let Some(Data::List(items)) = data else {
        return (ids, labels, keys);
    };
    for item in items.into_iter().take(MAX_SEGMENT_ITEMS) {
        match item {
            Data::String(s) if !s.is_empty() => {
                ids.push(s.clone());
                labels.push(s);
                keys.push(None);
            }
            Data::Map(map) => {
                let id = map
                    .get("id")
                    .and_then(Data::as_str)
                    .map(str::to_owned)
                    .unwrap_or_default();
                let label = map
                    .get("label")
                    .and_then(Data::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| id.clone());
                if id.is_empty() && label.is_empty() {
                    continue;
                }
                let key = map
                    .get("key")
                    .and_then(Data::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                ids.push(if id.is_empty() { label.clone() } else { id });
                labels.push(label);
                keys.push(key);
            }
            _ => {}
        }
    }
    (ids, labels, keys)
}

fn build_segmented_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let (ids, labels, keys) = parse_segment_items(args.data("items"));
    if ids.is_empty() {
        return Ok(el());
    }
    let current = args.string("value").unwrap_or("");
    let selected = ids.iter().position(|id| id == current);
    let label = args.string("label").unwrap_or("").to_owned();
    let w_opt = args
        .number("w")
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| (n as f32).clamp(120.0, 1200.0));
    let on_change = args.press_later("onChange");

    let mut seg = SegmentedControl::new(&labels, selected).as_tabs().width(w_opt);
    if !label.is_empty() {
        seg = seg.label(label);
    }
    for (i, key) in keys.into_iter().enumerate() {
        if let Some(key) = key {
            seg = seg.segment_key(i, key);
        }
    }
    if let Some(cb) = on_change {
        seg = seg.on_pick(move |s: &mut State, idx, tx: &mut Tx| {
            if let Some(id) = ids.get(idx) {
                cb.run::<State>(s, tx, vec![("value", Data::String(id.clone()))]);
                s.plugins.bump_verify_ver();
            }
        });
    }
    Ok(seg.build(&k))
}

fn build_badge_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let label = args.content().or_else(|| args.string("text")).unwrap_or("").to_owned();
    let tone_kind = args.string("tone").map_or(ui::Tone::Grey, parse_tone);
    let (_, fill, tone_ink) = ui::tone(&k, tone_kind);
    let ink = if tone_kind == ui::Tone::Grey {
        rune::color::hex(if k.dark { "#EBEBF5" } else { "#3C3C43" }).unwrap_or(k.c.text_muted)
    } else {
        tone_ink
    };
    let glyph = args.string("icon").and_then(|n| lookup_icon(n, &k));
    let mut pill = row().h(20.0).px(8.0).gap(4.0).center_y().radius(10.0).fill(fill);
    if let Some(g) = glyph {
        pill = pill.child(icon(g, 11.0).color(ink));
    }
    Ok(pill.child(text(label).font(rune::TextStyle { weight: 500.0, ..k.ty.caption() }).color(ink)))
}

fn resolve_icon_color(args: &NodeArgs, k: &Kit, default: Color) -> Color {
    if let Some(c) = args.color("color") {
        return c;
    }
    match args.string("tone") {
        Some("muted") => k.c.icon_muted,
        Some("faint") => k.c.icon_faint,
        Some("base") => k.c.icon_base,
        Some(t @ ("blue" | "accent" | "info" | "green" | "ok" | "success" | "orange" | "amber" | "warn" | "warning" | "red" | "danger" | "error")) => {
            ui::tone(k, parse_tone(t)).0
        }
        _ => default,
    }
}

fn build_icon_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let size = args
        .number("size")
        .filter(|n| n.is_finite())
        .map_or(14.0, |n| (n as f32).clamp(8.0, 32.0));
    let Some(glyph) = args.string("name").and_then(|n| lookup_icon(n, &k)) else {
        return Ok(el().size(size, size));
    };
    let color = resolve_icon_color(args, &k, k.c.icon_muted);
    Ok(icon(glyph, size).color(color))
}

fn build_loader_node(args: &mut NodeArgs) -> Result<El, String> {
    let k = plugin_kit(args.dark());
    let size = args
        .number("size")
        .filter(|n| n.is_finite())
        .map_or(14.0, |n| (n as f32).clamp(10.0, 32.0));
    let color = resolve_icon_color(args, &k, k.c.text_accent);
    Ok(Loader::new().size(size).color(color).build(&k))
}
