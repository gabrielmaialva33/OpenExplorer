use super::*;
use crate::model::Pane;
use crate::{init, pane_key};

type Rt = rune::Runtime<State>;

fn folder(name: &str, files: &[(&str, String)]) -> PathBuf {
    let dir = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, body) in files {
        std::fs::write(dir.join(file), body).unwrap();
    }
    dir
}

fn windowed(dir: PathBuf, at: &str) -> Rt {
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(dir));
    s.panes[1] = Pane::new(Location::Mock(vec![]));
    crate::load(&mut s, 0);
    let waker: Waker = Arc::new(|| {});
    s.previews.start(ImageCache::new(waker.clone()));
    s.previews.set_math_waker(waker);
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    frames(&mut rt);
    rt.update(|s, tx| {
        crate::click(s, 0, at, Mods::default());
        tx.focus(pane_key(0), false);
    });
    frames(&mut rt);
    rt
}

fn frames(rt: &mut Rt) {
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
}

fn settle(rt: &mut Rt) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn ctrl_mods() -> Mods {
    Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() }
}

fn ctrl_f(rt: &mut Rt) {
    rt.key(KeyEvent { key: Key::Command('f'), mods: ctrl_mods() });
    frames(rt);
}

fn hit(rt: &mut Rt, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    frames(rt);
}

fn hit_shift(rt: &mut Rt, key: Key) {
    rt.key(KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } });
    frames(rt);
}

fn type_query(rt: &mut Rt, text: &str) {
    rt.update(|s, tx| {
        if let Some(lb) = &mut s.preview {
            lb.find.query = rune::TextEdit::new(text);
        }
        find::changed(s, tx);
    });
    frames(rt);
}

fn doc_ready(rt: &mut Rt) {
    for _ in 0..500 {
        let mut ready = false;
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
            ready = doc(s).is_some();
        });
        frames(rt);
        if ready {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the document never loaded");
}

fn pdf_settled(rt: &mut Rt) {
    for _ in 0..1000 {
        let mut done = false;
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
            done = settled(s) && pdf(s).is_some_and(preview_pdf::Doc::opened);
        });
        frames(rt);
        if done {
            settle(rt);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the PDF never settled");
}

fn read_find(rt: &mut Rt) -> (bool, Option<usize>, usize, bool, bool) {
    let mut out = (false, None, 0, false, false);
    rt.update(|s, _| {
        if let Some(lb) = &s.preview {
            out = (
                lb.find.open,
                lb.find.active,
                lb.find.matches.len(),
                lb.find.capped,
                lb.find.invalid_regex,
            );
        }
    });
    out
}

fn is_open(rt: &mut Rt) -> bool {
    let mut open = false;
    rt.update(|s, _| open = s.preview.is_some());
    open
}

fn wait_find_done(rt: &mut Rt) {
    for _ in 0..500 {
        let mut done = false;
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
            done = s.preview.as_ref().is_some_and(|lb| !lb.find.searching);
        });
        frames(rt);
        if done {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("background find never finished");
}

/// Code preview: `Ctrl+F` opens and focuses `FindBar`, highlights matches, auto-scrolls to a
/// match far down the file, wraps `F3`/`Shift+F3`, handles case/regex toggles and invalid regex,
/// keeps preview open when typing Space/Left/Right/`+`, and closes in two `Esc` steps.
#[test]
fn code_preview_find_navigation_toggles_and_two_step_escape() {
    let mut code = String::new();
    for i in 1..=300 {
        if i == 250 {
            code.push_str("let TARGET_UNIQUE = 250;\n");
        } else if i == 10 {
            code.push_str("let target_lower = 10;\n");
        } else {
            code.push_str(&format!("let row_{i} = {i};\n"));
        }
    }
    let dir = folder("openexplorer-find-test-code", &[("sample.rs", code)]);
    let mut rt = windowed(dir, "sample.rs");
    hit(&mut rt, Key::Text(" ".into()));
    doc_ready(&mut rt);

    ctrl_f(&mut rt);
    assert!(rt.find(find::BAR_KEY).is_some(), "FindBar shown");
    assert!(read_find(&mut rt).0);
    let input_suffix = format!("{}/{}/value/input", find::BAR_KEY, find::INPUT_KEY);
    assert!(
        rt.elements().into_iter().any(|e| e.focused && e.path.ends_with(&input_suffix)),
        "FindBar query input focused (presented_focus_key={:?})",
        rt.presented_focus_key()
    );

    // Typing Space, +, Left, Right while focused in FindBar must NOT close, zoom, or step,
    // and characters land in the query buffer via `on_edit_opt`.
    for ch in [" ", "+", "a"] {
        hit(&mut rt, Key::Text(ch.into()));
    }
    hit(&mut rt, Key::Left);
    hit(&mut rt, Key::Right);
    assert!(is_open(&mut rt));
    assert!(read_find(&mut rt).0);
    rt.update(|s, _| {
        assert_eq!(s.preview.as_ref().unwrap().find.query.text, " +a");
    });

    // Case-insensitive literal search finds both `target_lower` and `TARGET_UNIQUE`.
    type_query(&mut rt, "target");
    assert_eq!(read_find(&mut rt), (true, Some(0), 2, false, false));
    assert_eq!(crate::rune_labels_on(rune::Label::MatchCount(1, 2), false), Some("1 de 2".into()));
    let expected = rune::labels::label(rune::Label::MatchCount(1, 2));
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(texts.iter().any(|t| t == &expected), "counter shows {expected:?}: {texts:?}");

    // Re-pressing Ctrl+F selects the existing query text.
    ctrl_f(&mut rt);
    rt.update(|s, _| {
        let q = &s.preview.as_ref().unwrap().find.query;
        assert_eq!((q.anchor, q.focus), (0, q.text.len()), "Ctrl+F selects full query");
    });

    // F3 jumps to match 2 (line 250) and auto-scrolls it into view.
    hit(&mut rt, Key::Function(3));
    settle(&mut rt);
    assert_eq!(read_find(&mut rt).1, Some(1));
    assert!(rt.find("5:249").is_some(), "line 250 row scrolled into view");
    assert!(rt.find(find::ACTIVE_KEY).is_some(), "active highlight keyed");

    // F3 wraps back to 0; Shift+F3 wraps back to 1.
    hit(&mut rt, Key::Function(3));
    assert_eq!(read_find(&mut rt).1, Some(0));
    hit_shift(&mut rt, Key::Function(3));
    assert_eq!(read_find(&mut rt).1, Some(1));

    // Case-sensitive toggle restricts to `TARGET_UNIQUE`.
    rt.update(find::toggle_case);
    type_query(&mut rt, "TARGET");
    assert_eq!(read_find(&mut rt), (true, Some(0), 1, false, false));

    // Regex mode supports pattern matching (row_200..row_290 except line 250 = 9 matches).
    rt.update(find::toggle_regex);
    type_query(&mut rt, "row_2[0-9]0");
    wait_find_done(&mut rt);
    assert_eq!(read_find(&mut rt), (true, Some(0), 9, false, false));

    // Zero-length regex produces no infinite loop or empty matches.
    type_query(&mut rt, "^");
    wait_find_done(&mut rt);
    assert_eq!(read_find(&mut rt), (true, None, 0, false, false));

    // Invalid regex reports error safely without crashing.
    type_query(&mut rt, "[unclosed");
    wait_find_done(&mut rt);
    assert_eq!(read_find(&mut rt), (true, None, 0, false, true));

    // First Esc closes only FindBar; second Esc closes Quick Preview and returns focus to pane.
    hit(&mut rt, Key::Escape);
    assert!(is_open(&mut rt), "first Esc keeps preview open");
    assert!(!read_find(&mut rt).0, "first Esc closes FindBar");
    hit(&mut rt, Key::Escape);
    assert!(!is_open(&mut rt), "second Esc closes preview");
    assert_eq!(rt.presented_focus_key(), Some(pane_key(0).as_str()));
}

/// Large files (`> 64 KiB`) search off-thread, cap at `MAX_MATCHES`, and drop stale results.
#[test]
fn large_file_caps_matches_and_drops_stale_results() {
    let body = "alpha beta gamma\n".repeat(12_000);
    assert!(body.len() > 64 << 10);
    let dir = folder("openexplorer-find-test-large", &[("big.txt", body)]);
    let mut rt = windowed(dir, "big.txt");
    hit(&mut rt, Key::Text(" ".into()));
    doc_ready(&mut rt);
    ctrl_f(&mut rt);
    type_query(&mut rt, "alpha");
    wait_find_done(&mut rt);
    let (open, active, total, capped, invalid) = read_find(&mut rt);
    assert!(open && !invalid && capped);
    assert_eq!(active, Some(0));
    assert_eq!(total, find::MAX_MATCHES);

    // A stale background message with an old search_id must be ignored.
    rt.update(|s, tx| {
        let seq = s.preview.as_ref().unwrap().seq;
        let stale = s.preview.as_ref().unwrap().find.search_id.saturating_sub(1);
        let result = find::FindResult { matches: find::FindMatches::None, capped: false, invalid_regex: false, pdf_truncated_pages: None };
        find::arrived(s, seq, stale, result, tx);
    });
    assert_eq!(read_find(&mut rt).2, find::MAX_MATCHES);
}

/// Formatted Markdown: literal & regex search matches rendered text (ignoring hidden link URLs
/// and `**` markers) and highlights occurrences.
#[test]
fn markdown_preview_find_matches_rendered_text_only() {
    let md = "# Título\n\nTexto com **destaque** e [um link](https://secret-url.invalid/needle).\n\nOutro Destaque aqui.\n";
    let dir = folder("openexplorer-find-test-md", &[("doc.md", md.into())]);
    let mut rt = windowed(dir, "doc.md");
    hit(&mut rt, Key::Text(" ".into()));
    doc_ready(&mut rt);
    ctrl_f(&mut rt);

    // Hidden link destination is not matched.
    type_query(&mut rt, "secret-url");
    assert_eq!(read_find(&mut rt), (true, None, 0, false, false));

    // Formatted bold word and second occurrence both match case-insensitively.
    type_query(&mut rt, "destaque");
    assert_eq!(read_find(&mut rt), (true, Some(0), 2, false, false));
    assert!(rt.find(find::ACTIVE_KEY).is_some(), "active highlight mounted in Markdown");

    // Regex search works across rendered blocks.
    rt.update(find::toggle_regex);
    type_query(&mut rt, "Dest\\w+");
    wait_find_done(&mut rt);
    assert_eq!(read_find(&mut rt), (true, Some(0), 2, false, false));
}

/// Virtualised single-table Markdown (`> 32` rows): searches rendered cell text, highlights
/// matches, and auto-scrolls to a match near the bottom of the table on `F3`.
#[test]
fn markdown_table_find_matches_and_scrolls_rows() {
    let mut md = String::from("| ID | Name | Note |\n|---|---|---|\n");
    for i in 1..=60 {
        let note = match i {
            2 => "needle_first",
            55 => "needle_last",
            _ => "ordinary",
        };
        md.push_str(&format!("| {i} | Item {i} | {note} |\n"));
    }
    let dir = folder("openexplorer-find-test-md-table", &[("big.md", md)]);
    let mut rt = windowed(dir, "big.md");
    hit(&mut rt, Key::Text(" ".into()));
    doc_ready(&mut rt);
    rt.update(|s, _| {
        assert!(doc(s).is_some_and(preview_text::Doc::is_markdown_table));
    });

    ctrl_f(&mut rt);
    type_query(&mut rt, "needle_");
    assert_eq!(read_find(&mut rt), (true, Some(0), 2, false, false));
    assert!(rt.find(find::ACTIVE_KEY).is_some(), "active highlight mounted in table row");

    hit(&mut rt, Key::Function(3));
    settle(&mut rt);
    assert_eq!(read_find(&mut rt).1, Some(1));
    assert!(rt.find("b0/r54").is_some(), "row 55 scrolled into view");
    assert!(rt.find(find::ACTIVE_KEY).is_some(), "active highlight mounted after jump");
}

/// Markdown LaTeX `math` and `latex` fenced blocks render via the sandboxed WebAssembly engine
/// (`role="img"`, `key="math"`) and invalid TeX falls back safely without crashing.
#[test]
fn markdown_math_fences_render_in_wasm_sandbox() {
    let md = "# Math\n\n```math\n\\frac{1}{2} + \\sqrt{x}\n```\n\n```latex\ne^{i\\pi} + 1 = 0\n```\n\n```math\n\\notacommand{x}\n```\n";
    let dir = folder("openexplorer-math-test", &[("math.md", md.into())]);
    let mut rt = windowed(dir, "math.md");
    hit(&mut rt, Key::Text(" ".into()));
    doc_ready(&mut rt);

    let mut rendered_count = 0usize;
    for _ in 0..500 {
        rt.update(|s, tx| {
            crate::poll(s, 0.0, tx);
        });
        frames(&mut rt);
        rendered_count = rt
            .elements()
            .into_iter()
            .filter(|e| !e.exiting && e.key.as_deref() == Some("math") && e.role == "img" && e.rect[2] > 0.0 && e.rect[3] > 0.0)
            .count();
        if rendered_count >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    assert!(rendered_count >= 2, "expected at least 2 rendered math blocks, got {rendered_count}");
}

/// PDF preview: `Ctrl+F` extracts text off-thread, matches across pages, renders highlight
/// overlays, jumps pages on `F3`/`Shift+F3`, and closes in two `Esc` steps.
#[test]
fn pdf_preview_find_jumps_pages_and_renders_highlights() {
    let dir = folder("openexplorer-find-test-pdf", &[]);
    std::fs::write(dir.join("manual.pdf"), include_bytes!("../../tests/data/manual.pdf")).unwrap();
    let mut rt = windowed(dir, "manual.pdf");
    hit(&mut rt, Key::Text(" ".into()));
    pdf_settled(&mut rt);

    ctrl_f(&mut rt);
    type_query(&mut rt, "capítulo");
    wait_find_done(&mut rt);
    let (open, active, total, _, invalid) = read_find(&mut rt);
    assert!(open && !invalid);
    assert!(total >= 2, "expected matches across multiple pages, got {total}");
    assert_eq!(active, Some(0));
    assert!(rt.find(find::ACTIVE_KEY).is_some(), "active PDF highlight overlay mounted");

    let mut first_page = 0usize;
    rt.update(|s, _| {
        if let Some(lb) = &s.preview
            && let find::FindMatches::Pdf(ms) = &lb.find.matches
        {
            first_page = ms[0].page;
        }
    });
    // Advance until we reach a match on a later page.
    let mut jumped = false;
    let bar_rect = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(find::BAR_KEY))
        .expect("FindBar rect")
        .rect;
    for _ in 0..total {
        hit(&mut rt, Key::Function(3));
        settle(&mut rt);
        let mut page = first_page;
        rt.update(|s, _| {
            if let Some(lb) = &s.preview
                && let Some(i) = lb.find.active
                && let find::FindMatches::Pdf(ms) = &lb.find.matches
            {
                page = ms[i].page;
            }
        });
        if page > first_page {
            jumped = true;
            assert!(rt.find(find::ACTIVE_KEY).is_some(), "later page highlight mounted after F3");
            break;
        }
    }
    assert!(jumped, "F3 jumped to a later page match");
    // FindBar must stay strictly left of the PDF vertical scrollbar strip.
    let (px, pw) = {
        let mut bounds = (0.0, 0.0);
        rt.update(|s, _| {
            if let Some(lb) = &s.preview
                && let Shown::Pdf(doc) = &lb.shown
            {
                bounds = preview_pdf::area_bounds([1280.0, 800.0], doc.widest(), lb.pdf_zoom);
            }
        });
        bounds
    };
    assert!(
        bar_rect[0] + bar_rect[2] <= px + pw + 0.5,
        "FindBar right {} exceeds PDF page right {}",
        bar_rect[0] + bar_rect[2],
        px + pw
    );

    // Two-step Escape closes FindBar first, then Quick Preview.
    hit(&mut rt, Key::Escape);
    assert!(is_open(&mut rt));
    assert!(!read_find(&mut rt).0);
    hit(&mut rt, Key::Escape);
    assert!(!is_open(&mut rt));
}

/// Truncated PDF text index reports how many leading pages were searched instead of silently
/// showing plain "no results" or an unmarked match count.
#[test]
fn pdf_find_reports_truncated_index_in_status_text() {
    let dir = folder("openexplorer-find-test-pdf-trunc", &[]);
    std::fs::write(dir.join("manual.pdf"), include_bytes!("../../tests/data/manual.pdf")).unwrap();
    let mut rt = windowed(dir, "manual.pdf");
    hit(&mut rt, Key::Text(" ".into()));
    pdf_settled(&mut rt);

    let full_index = Arc::new(preview_pdf::PdfTextIndex {
        pages: vec![
            preview_pdf::PdfPageText {
                text: "alpha beta".into(),
                glyphs: vec![preview_pdf::PdfGlyph { start: 0, end: 5, rect: [10.0, 10.0, 20.0, 10.0] }],
            },
            preview_pdf::PdfPageText { text: String::new(), glyphs: Vec::new() },
            preview_pdf::PdfPageText { text: String::new(), glyphs: Vec::new() },
        ],
        total_bytes: 100,
        indexed_pages: 3,
        truncated: false,
    });
    let trunc_index = Arc::new(preview_pdf::PdfTextIndex {
        pages: vec![
            preview_pdf::PdfPageText {
                text: "alpha beta".into(),
                glyphs: vec![preview_pdf::PdfGlyph { start: 0, end: 5, rect: [10.0, 10.0, 20.0, 10.0] }],
            },
            preview_pdf::PdfPageText { text: String::new(), glyphs: Vec::new() },
            preview_pdf::PdfPageText { text: String::new(), glyphs: Vec::new() },
        ],
        total_bytes: 100,
        indexed_pages: 2,
        truncated: true,
    });
    let sizes = vec![[595.0, 842.0]; 3];
    let full_res = find::execute_job(
        find::SearchJob::Pdf { index: full_index, sizes: sizes.clone() },
        "alpha",
        false,
        false,
        &std::sync::atomic::AtomicU64::new(1),
        1,
    )
    .unwrap();
    assert_eq!(full_res.pdf_truncated_pages, None);

    let trunc_hit = find::execute_job(
        find::SearchJob::Pdf { index: Arc::clone(&trunc_index), sizes: sizes.clone() },
        "alpha",
        false,
        false,
        &std::sync::atomic::AtomicU64::new(1),
        1,
    )
    .unwrap();
    assert_eq!(trunc_hit.pdf_truncated_pages, Some(2));
    assert_eq!(trunc_hit.matches.len(), 1);

    let trunc_none = find::execute_job(
        find::SearchJob::Pdf { index: trunc_index, sizes },
        "missing",
        false,
        false,
        &std::sync::atomic::AtomicU64::new(1),
        1,
    )
    .unwrap();
    assert_eq!(trunc_none.pdf_truncated_pages, Some(2));
    assert_eq!(trunc_none.matches.len(), 0);

    // Mount FindBar with truncated hit and truncated empty result and verify status text renders.
    ctrl_f(&mut rt);
    rt.update(|s, tx| {
        if let Some(lb) = &mut s.preview {
            lb.find.query = rune::TextEdit::new("alpha");
            lb.find.apply_result(trunc_hit);
        }
        let _ = tx;
    });
    frames(&mut rt);
    let expected_hit = openexplorer_i18n::tn!("preview.find_pdf_truncated_count", 2, at = 1, total = 1);
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(texts.iter().any(|t| t == &expected_hit), "expected {expected_hit:?} in {texts:?}");

    rt.update(|s, _| {
        if let Some(lb) = &mut s.preview {
            lb.find.query = rune::TextEdit::new("missing");
            lb.find.apply_result(trunc_none);
        }
    });
    frames(&mut rt);
    let expected_none = openexplorer_i18n::tn!("preview.find_pdf_truncated_none", 2);
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(texts.iter().any(|t| t == &expected_none), "expected {expected_none:?} in {texts:?}");
}
