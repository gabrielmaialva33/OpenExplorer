//! PascalScript code editor widget (`rune_kit::CodeEditor`) with syntax highlighting,
//! live static syntax diagnostics (`rules_script::diagnose`), and wavy error underlines.

use openexplorer_i18n::t;
use rune::{Color, El, TextDecoration, TextEdit, Tx, el, row, text};
use rune_kit::{CodeEditor, Kit};

use crate::State;
use crate::rules_rename::RuleEditorState;
use crate::rules_script;

/// Built PascalScript editor element and optional diagnostic/compile status banner.
pub struct PascalEditorView {
    pub editor: El,
    pub banner: Option<El>,
}

/// Builds the PascalScript `CodeEditor` bound to `RuleEditorState::edit_a`.
pub fn editor(k: &Kit, ed: &RuleEditorState) -> PascalEditorView {
    editor_for(
        k,
        &ed.edit_a,
        ed.script_status.as_ref(),
        |s: &mut State| s.batch_rename.as_mut().map(|b| &mut b.rules.editor.edit_a),
        |s: &mut State, _| {
            if let Some(b) = &mut s.batch_rename {
                b.rules.editor.script_status = None;
            }
        },
    )
}

/// Generic builder for the PascalScript `CodeEditor` + live diagnostics banner.
pub fn editor_for<S: 'static>(
    k: &Kit,
    edit: &TextEdit,
    script_status: Option<&Result<String, String>>,
    on_edit: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    on_change: impl Fn(&mut S, &mut Tx) + 'static,
) -> PascalEditorView {
    let diags = rules_script::diagnose(&edit.text);
    let has_syntax_err = !diags.is_empty();
    let invalid = has_syntax_err || matches!(script_status, Some(Err(_)));
    let decorations: Vec<TextDecoration> = diags
        .iter()
        .map(|d| TextDecoration::underline(d.span.clone()).wavy().color(k.c.danger.fg))
        .collect();

    let editor = CodeEditor::new(edit)
        .key("pascal-script-editor")
        .language("pascal")
        .tab_width(2)
        .height(240.0)
        .scroll_bar(true)
        .label(t!("rule_editor.script"))
        .invalid(invalid)
        .text_decorations(decorations)
        .on_edit_opt(on_edit)
        .on_change(on_change)
        .build(k);

    let banner = if let Some(first) = diags.first() {
        Some(status_banner(k, "pascal-editor-error", k.c.danger.fg, first.message.clone()))
    } else if let Some(st) = script_status {
        match st {
            Ok(msg) => Some(status_banner(k, "pascal-editor-ok", k.c.success.fg, msg.clone())),
            Err(msg) => Some(status_banner(k, "pascal-editor-error", k.c.danger.fg, msg.clone())),
        }
    } else {
        None
    };

    PascalEditorView { editor, banner }
}

fn status_banner(k: &Kit, key: &'static str, ink: Color, msg: String) -> El {
    row()
        .key(key)
        .w_full()
        .gap(6.0)
        .center_y()
        .px(2.0)
        .child(el().size(6.0, 6.0).radius(3.0).fill(ink))
        .child(text(msg).font(k.ty.text_xsmall).color(ink).wrap().grow(1.0).w(0.0).min_w(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Cx, DecorationStyle, Env, Key, KeyEvent, Mods, PaintCommand, Runtime, col};

    struct TestState {
        edit: TextEdit,
        status: Option<Result<String, String>>,
        dark: bool,
        submitted: usize,
    }

    fn test_view(s: &TestState, _: &mut Cx<TestState>) -> El {
        let k = crate::ui::kit(s.dark);
        let ps = editor_for(
            &k,
            &s.edit,
            s.status.as_ref(),
            |st: &mut TestState| Some(&mut st.edit),
            |st: &mut TestState, _| st.status = None,
        );
        let mut root = col().w(560.0).gap(8.0).padding(12.0).child(ps.editor);
        if let Some(banner) = ps.banner {
            root = root.child(banner);
        }
        root.child(
            el().key("submit-btn")
                .size(80.0, 24.0)
                .default_button()
                .on_press(|st: &mut TestState| st.submitted += 1),
        )
    }

    fn wavy_underlines(rt: &mut Runtime<TestState>) -> Vec<(Color, [f32; 4])> {
        let snap = rt.frame_snapshot(0.0).snapshot;
        snap.commands
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Fill {
                    role,
                    color,
                    shape,
                    decoration_style: Some(DecorationStyle::Wavy),
                    ..
                } if *role == "underline" => Some((*color, shape.rect)),
                _ => None,
            })
            .collect()
    }

    fn approx_color(a: Color, b: Color) -> bool {
        (a.r - b.r).abs() < 0.03
            && (a.g - b.g).abs() < 0.03
            && (a.b - b.b).abs() < 0.03
            && (a.a - b.a).abs() < 0.03
    }

    #[test]
    fn valid_pascal_script_renders_no_wavy_error_decorations_or_banner() {
        let state = TestState {
            edit: TextEdit::new("begin\n  FileName := 'Doc_' + FileName;\nend."),
            status: None,
            dark: false,
            submitted: 0,
        };
        let mut rt = Runtime::new(state, test_view, (600.0, 360.0), Env::new(false, 1.0));
        let wavy = wavy_underlines(&mut rt);
        assert!(wavy.is_empty(), "valid script should have no wavy error underlines, got {wavy:?}");
        assert!(rt.find("pascal-editor-error").is_none());
        assert!(rt.find("pascal-script-editor").is_some());
    }

    #[test]
    fn invalid_pascal_script_renders_wavy_underline_and_error_banner() {
        for dark in [false, true] {
            let state = TestState {
                edit: TextEdit::new("begin\n  FileName := 'Doc_' + FileName\n  FileName := 'x';\nend."),
                status: None,
                dark,
                submitted: 0,
            };
            let mut rt = Runtime::new(state, test_view, (600.0, 360.0), Env::new(dark, 1.0));
            let wavy = wavy_underlines(&mut rt);
            let danger = crate::ui::kit(dark).c.danger.fg;
            assert!(!wavy.is_empty(), "invalid script (dark={dark}) must emit wavy underline");
            assert!(
                wavy.iter().any(|(c, _)| approx_color(*c, danger)),
                "wavy underline must use kit danger color (dark={dark}): {wavy:?}"
            );
            assert!(rt.find("pascal-editor-error").is_some(), "error banner missing (dark={dark})");
        }
    }

    #[test]
    fn enter_and_tab_edit_without_submitting_default_button() {
        let mut edit = TextEdit::new("begin");
        edit.set_caret(edit.text.len());
        let state = TestState { edit, status: None, dark: false, submitted: 0 };
        let mut rt = Runtime::new(state, test_view, (600.0, 360.0), Env::new(false, 1.0));
        rt.frame(0.0);

        let (x, y) = rt.find("input").expect("editor input");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);

        rt.update(|s, _| s.edit.set_caret(s.edit.text.len()));
        rt.frame(0.0);

        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.0);

        assert_eq!(rt.state.submitted, 0, "Enter inside CodeEditor must not trigger default_button");
        assert_eq!(rt.state.edit.text, "begin\n  ");
    }
}
