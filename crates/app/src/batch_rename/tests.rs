use super::*;
use crate::media_rename::{DataSource, MediaKind, MediaPopup};

fn file(name: &str) -> Entry {
    Entry {
        id: name.into(),
        name: name.into(),
        is_dir: false,
        size: Some(1024),
        modified: None,
        mime: None,
        target: None,
        starred: false,
        md5: None,
        drive_origin: None,
    }
}

fn local_br(names: &[&str], others: &[&str]) -> BatchRename {
    let items = names.iter().map(|n| file(n)).collect();
    let other_names = others.iter().map(|n| (*n).to_string()).collect();
    BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), items, other_names)
}

#[test]
fn literal_replace_first_and_all_occurrences() {
    let mut br = local_br(&["PAD-Genivaldo-Parte I.pdf", "PAD-Genivaldo-Parte II.pdf"], &[]);
    br.search = TextEdit::new("-");
    br.replace = TextEdit::new(" ");
    br.replace_all = false;

    let p = br.preview();
    assert!(p.can_submit());
    assert_eq!(p.changed_count, 2);
    assert_eq!(p.rows[0].next, "PAD Genivaldo-Parte I.pdf");
    assert_eq!(p.rows[1].next, "PAD Genivaldo-Parte II.pdf");

    br.replace_all = true;
    let p = br.preview();
    assert!(p.can_submit());
    assert_eq!(p.rows[0].next, "PAD Genivaldo Parte I.pdf");
    assert_eq!(p.rows[1].next, "PAD Genivaldo Parte II.pdf");
}

#[test]
fn case_insensitive_works_for_literal_and_regex() {
    let mut br = local_br(&["PAD-Relatório-pad.pdf", "pad-RELATÓRIO.pdf"], &[]);
    br.search = TextEdit::new("pad");
    br.replace = TextEdit::new("$1_DOC");
    br.replace_all = true;

    // Case-sensitive: only lowercase "pad" matches; literal "$1" is not expanded.
    br.case_insensitive = false;
    let p = br.preview();
    assert_eq!(p.rows[0].next, "PAD-Relatório-$1_DOC.pdf");
    assert_eq!(p.rows[1].next, "$1_DOC-RELATÓRIO.pdf");

    // Case-insensitive literal: matches both "PAD" and "pad", still no "$1" expansion.
    br.case_insensitive = true;
    let p = br.preview();
    assert_eq!(p.rows[0].next, "$1_DOC-Relatório-$1_DOC.pdf");
    assert_eq!(p.rows[1].next, "$1_DOC-RELATÓRIO.pdf");

    // Case-insensitive literal with Unicode accents ("relatório" matches "Relatório" and "RELATÓRIO").
    br.search = TextEdit::new("relatório");
    br.replace = TextEdit::new("Informe");
    let p = br.preview();
    assert_eq!(p.rows[0].next, "PAD-Informe-pad.pdf");
    assert_eq!(p.rows[1].next, "pad-Informe.pdf");

    // Case-insensitive regex:
    br.use_regex = true;
    br.search = TextEdit::new(r"^pad-(.+)");
    br.replace = TextEdit::new("DOC-$1");
    let p = br.preview();
    assert_eq!(p.rows[0].next, "DOC-Relatório-pad.pdf");
    assert_eq!(p.rows[1].next, "DOC-RELATÓRIO.pdf");
}

#[test]
fn regex_replace_with_capture_groups_and_invalid_pattern() {
    let mut br = local_br(&["PAD-Genivaldo-Parte I.pdf", "PAD-Genivaldo-Parte II.pdf"], &[]);
    br.use_regex = true;
    br.search = TextEdit::new(r"^PAD-([^-]+)-Parte (.+)\.pdf$");
    br.replace = TextEdit::new("$1 ($2).pdf");

    let p = br.preview();
    assert!(p.can_submit());
    assert_eq!(p.rows[0].next, "Genivaldo (I).pdf");
    assert_eq!(p.rows[1].next, "Genivaldo (II).pdf");

    // Invalid regex disables submit and reports error.
    br.search = TextEdit::new("[unclosed");
    let p = br.preview();
    assert!(p.regex_error.is_some());
    assert!(!p.can_submit());
}

#[test]
fn unchecked_items_are_skipped_and_protected_from_collision() {
    let mut br = local_br(&["a.pdf", "b.pdf"], &[]);
    br.checked[0] = false;
    br.search = TextEdit::new("b");
    br.replace = TextEdit::new("a");

    let p = br.preview();
    assert!(!p.can_submit());
    assert_eq!(p.changed_count, 1);
    assert_eq!(p.error_count, 1);
    assert!(p.rows[1].error.is_some());
}

#[test]
fn detects_duplicate_targets_and_sibling_collisions() {
    let mut br = local_br(&["doc1.pdf", "doc2.pdf"], &["final.pdf"]);
    br.use_regex = true;
    br.search = TextEdit::new(r"doc\d");
    br.replace = TextEdit::new("same");

    let p = br.preview();
    assert!(!p.can_submit());
    assert_eq!(p.error_count, 2);

    br.search = TextEdit::new("doc1");
    br.replace = TextEdit::new("final");
    br.use_regex = false;
    let p = br.preview();
    assert!(!p.can_submit());
    assert_eq!(p.error_count, 1);
    assert!(p.rows[0].error.is_some());

    // A sibling's name in other letters is the same name where the disks ignore case
    // (Windows, macOS), and another name on Linux.
    br.replace = TextEdit::new("FINAL");
    let p = br.preview();
    assert_eq!(p.can_submit(), !ops::IGNORES_CASE);
    assert_eq!(p.error_count, usize::from(ops::IGNORES_CASE));
    assert_eq!(p.rows[0].error.is_some(), ops::IGNORES_CASE);
}

#[test]
fn local_batch_executes_swaps_and_chains_cleanly() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, b"from-a").unwrap();
    std::fs::write(&b, b"from-b").unwrap();

    let rec = undo::Rec::default();
    let res = run_local_batch(vec![(a.clone(), "b.txt".into()), (b.clone(), "a.txt".into())], &rec);
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(std::fs::read(&a).unwrap(), b"from-b");
    assert_eq!(std::fs::read(&b).unwrap(), b"from-a");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn failed_swap_batch_puts_every_item_back() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-rollback-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for n in ["a.txt", "b.txt", "c.txt", "x.txt"] {
        std::fs::write(dir.join(n), n).unwrap();
    }
    // c → x can't go: x is taken by a file outside the batch, as a hidden one would be.
    let rec = undo::Rec::default();
    let res = run_local_batch(vec![(dir.join("a.txt"), "b.txt".into()), (dir.join("b.txt"), "a.txt".into()), (dir.join("c.txt"), "x.txt".into())], &rec);
    assert!(res.is_err());
    let mut names: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt", "c.txt", "x.txt"]);
    assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "a.txt");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn server_swaps_are_refused_in_the_preview() {
    let server = openexplorer_remote::Server {
        id: "s".into(),
        name: "s".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "h".into(),
        port: 22,
        user: "u".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 1,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    let loc = Location::Server { server: Box::new(server), path: vec![], find: None };
    let mut br = BatchRename::new(loc, vec![file("a.txt"), file("b.txt")], vec![]);
    br.mode = Mode::Rules;
    br.rules.rules = vec![crate::rules_rename::Rule::new(crate::rules_rename::RuleConfig::Mapping {
        entries: vec![("a".into(), "b".into()), ("b".into(), "a".into())],
        allow_reuse: true,
        partial_match: false,
        inverse: false,
        case_sensitive: true,
        skip_ext: true,
    })];
    let p = br.preview();
    assert_eq!(p.rows[0].next, "b.txt");
    assert_eq!(p.rows[1].next, "a.txt");
    assert!(!p.can_submit(), "{p:?}");
    assert!(p.rows.iter().all(|r| r.error.is_some()));
}

#[test]
fn media_names_never_mix_two_shows() {
    use crate::media_rename::{Candidate, DataSource, EpisodeInfo, MediaKind, MediaPopup};
    let mut br = BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), vec![file("Show S01E01.mkv"), file("Behind the scenes.mkv")], vec![]);
    let cand = |id: &str, title: &str| Candidate { id: id.into(), source: DataSource::Tmdb, kind: MediaKind::Series, title: title.into(), original_title: None, year: None, overview: String::new(), poster_url: None };
    br.media.candidates = vec![cand("1", "Alpha"), cand("2", "Beta")];
    br.media.selected = Some(0);
    br.media.episodes = vec![
        EpisodeInfo { season: 1, episode: 1, absolute: Some(1), title: "Alpha Pilot".into() },
        EpisodeInfo { season: 1, episode: 2, absolute: Some(2), title: "Alpha Two".into() },
    ];
    br.media.episodes_for = Some("1".into());
    assert_eq!(br.media.format_item(0, &br.loc).as_deref(), Some("Alpha - S01E01 - Alpha Pilot.mkv"));
    // An extra without a number, among numbered files, is left alone.
    assert_eq!(br.media.format_item(1, &br.loc), None);
    // Beta only highlighted in the picker: it never takes Alpha's episode titles.
    br.media.selected = Some(1);
    br.media.popup = Some(MediaPopup::SelectMatch);
    assert_eq!(br.media.format_item(0, &br.loc).as_deref(), Some("Beta - S01E01.mkv"));
    // Leaving the picker without confirming goes back to Alpha.
    br.media.close_popup();
    assert_eq!(br.media.selected, Some(0));
}

#[test]
fn hash_tags_wait_in_the_background() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-hash-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "abc").unwrap();
    let mut br = BatchRename::new(Location::Local(dir.clone()), vec![file("a.txt")], vec![]);
    br.mode = Mode::Rules;
    let mut cfg = crate::rules_rename::RuleConfig::default_for(crate::rules_rename::RuleKind::Insert);
    if let crate::rules_rename::RuleConfig::Insert { text, .. } = &mut cfg {
        *text = ":Hash_CRC32: ".into();
    }
    br.rules.rules = vec![crate::rules_rename::Rule::new(cfg)];
    let first = br.preview();
    assert!(first.waiting && !first.can_submit(), "{first:?}");
    let mut done = None;
    for _ in 0..500 {
        let p = br.preview();
        if !p.waiting {
            done = Some(p);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let p = done.expect("the hash arrives");
    assert_eq!(p.rows[0].next, "352441C2 a.txt");
    assert!(p.can_submit());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn simple_and_media_analyzers_produce_trace_steps() {
    let mut br = local_br(&["Avatar - S01E01 - No horizonte.mkv"], &[]);
    br.search = TextEdit::new("S01");
    br.replace = TextEdit::new("Temporada 1 ");
    let steps = br.analyze_simple_sample("Avatar - S01E01 - No horizonte.mkv");
    assert_eq!(steps.len(), 3);
    assert_eq!(steps[2].1, "Avatar - Temporada 1 E01 - No horizonte.mkv");
    assert!(steps[2].2.is_none());

    let m_steps = br.media.analyze_sample("Avatar - S01E01 - No horizonte.mkv", &br.loc);
    assert_eq!(m_steps.len(), 4);
    assert!(m_steps[0].1.contains("S01E01"));

    br.media.error = Some("erro".into());
    br.media.clear_match();
    assert!(br.media.error.is_none());
    assert!(br.media.selected.is_none());
}

#[test]
fn two_shows_in_one_batch_never_take_one_name() {
    use crate::media_rename::{Candidate, DataSource, EpisodeInfo, MediaKind};
    let items = vec![file("Alpha.S01E01.mkv"), file("Alpha.S01E02.mkv"), file("Beta.S01E02.mkv")];
    let mut br = BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), items, vec![]);
    br.mode = Mode::Media;
    br.media.candidates = vec![Candidate { id: "1".into(), source: DataSource::Tmdb, kind: MediaKind::Series, title: "Alpha".into(), original_title: None, year: None, overview: String::new(), poster_url: None }];
    br.media.selected = Some(0);
    br.media.episodes = vec![
        EpisodeInfo { season: 1, episode: 1, absolute: Some(1), title: "Pilot".into() },
        EpisodeInfo { season: 1, episode: 2, absolute: Some(2), title: "Two".into() },
    ];
    br.media.episodes_for = Some("1".into());
    let p = br.preview();
    assert_eq!(p.rows[0].next, "Alpha - S01E01 - Pilot.mkv");
    assert_eq!(p.rows[1].next, "Alpha - S01E02 - Two.mkv");
    // The other show's file is left alone, and its row says why.
    assert!(!p.rows[2].changed && p.rows[2].error.is_none(), "{:?}", p.rows[2]);
    assert!(p.rows[2].note.is_some());
    assert!(p.rows[0].note.is_none());
    assert!(p.can_submit());

    // The user searched the other show, and picked it: now its file is the one named.
    br.media.searched_title = "beta".into();
    br.media.candidates[0].title = "Beta".into();
    let p = br.preview();
    assert_eq!(p.rows[2].next, "Beta - S01E02 - Two.mkv");
    assert!(!p.rows[0].changed && !p.rows[1].changed && p.rows[0].note.is_some() && p.rows[2].note.is_none(), "{p:?}");
    // A search no file names (another spelling of the title) names the files of most.
    br.media.searched_title = "the alpha show".into();
    let p = br.preview();
    assert!(p.rows[0].changed && p.rows[1].changed && !p.rows[2].changed, "{p:?}");
}

#[test]
fn closing_the_media_preferences_drops_a_key_typed_but_not_saved() {
    let mut br = local_br(&["a.mkv"], &[]);
    br.media.keys = crate::media_rename::MediaKeys { tmdb: "saved".into(), tvdb: String::new() };
    br.media.tmdb_key_edit = TextEdit::new("typed and left");
    br.media.tvdb_key_edit = TextEdit::new("typed too");
    br.media.popup = Some(MediaPopup::Preferences);
    br.media.close_popup();
    assert_eq!(br.media.tmdb_key_edit.text, "saved");
    assert_eq!(br.media.tvdb_key_edit.text, "");
}

#[test]
fn cancelling_the_title_picker_keeps_the_match_as_it_was() {
    use crate::media_rename::{Answer, Candidate, DataSource, MediaKind};
    let movie = |id: &str, title: &str| Candidate { id: id.into(), source: DataSource::Tmdb, kind: MediaKind::Movie, title: title.into(), original_title: None, year: Some(2010), overview: String::new(), poster_url: None };
    let mut br = local_br(&["Inception.2010.mkv"], &[]);
    br.mode = Mode::Media;
    // No key: nothing of this test asks the services anything.
    br.media.keys = Default::default();
    br.media.candidates = vec![movie("1", "Inception")];
    br.media.selected = Some(0);
    let (named, query) = (br.preview().rows[0].next.clone(), br.media.query.text.clone());
    assert!(named.starts_with("Inception"), "{named}");

    // In the picker another title is searched, and its results arrive.
    br.media.open_picker();
    br.media.query = TextEdit::new("Interstellar");
    br.media.search_seq = 7;
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let found = vec![movie("2", "Interstellar"), movie("3", "Interstellar 2")];
    crate::media_rename::arrived(&mut s, Answer::Search { seq: 7, result: Ok(found.clone()) });
    let b = s.batch_rename.as_mut().unwrap();
    assert_eq!(b.media.active_candidate().map(|c| c.title.as_str()), Some("Interstellar"));

    // Cancel: the files keep the names of the match there was, not the first result's.
    b.media.close_popup();
    assert_eq!(b.media.active_candidate().map(|c| c.title.as_str()), Some("Inception"));
    assert_eq!(b.media.query.text, query);
    assert_eq!(b.preview().rows[0].next, named);

    // Picked instead, the new title stays when the picker closes.
    b.media.open_picker();
    b.media.search_seq = 8;
    crate::media_rename::arrived(&mut s, Answer::Search { seq: 8, result: Ok(found) });
    crate::media_rename::select_candidate(&mut s, 1);
    let b = s.batch_rename.as_mut().unwrap();
    b.media.close_popup();
    assert_eq!(b.media.active_candidate().map(|c| c.title.as_str()), Some("Interstellar 2"));
}

#[test]
fn a_rule_opens_on_two_clicks_not_on_one() {
    let mut br = local_br(&["a.txt"], &[]);
    br.mode = Mode::Rules;
    br.rules.rules = vec![crate::rules_rename::Rule::new(crate::rules_rename::RuleConfig::default_for(crate::rules_rename::RuleKind::Insert))];
    // As after adding it: the rule is the selected one.
    br.rules.selected = Some(0);
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    let (x, y) = rt.find("rule-row-0").expect("the rule's row");
    let editing = |rt: &mut rune::Runtime<State>| {
        let mut index = None;
        rt.update(|s, _| index = s.batch_rename.as_ref().unwrap().rules.editor.edit_index);
        index
    };
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(editing(&mut rt), None);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(editing(&mut rt), Some(0));
}

/// A number field of the rule editor left for another rule: it lets go of its text before
/// the other rule's settings come, so the number it puts back on leaving (here the one in
/// use, its text being no number) never lands in the other rule's fields.
#[test]
fn a_number_field_left_for_another_rule_keeps_to_its_own() {
    use crate::rules_rename::{RuleConfig, RuleEditorState, RuleKind};
    let mut br = local_br(&["a.txt"], &[]);
    br.mode = Mode::Rules;
    br.rules.editor = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Padding));
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, crate::rule_editor::rule_editor_window_view, (900.0, 620.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };
    let first_number = |rt: &mut rune::Runtime<State>| {
        let mut out = (RuleKind::Insert, String::new());
        rt.update(|s, _| {
            let ed = &s.batch_rename.as_ref().unwrap().rules.editor;
            out = (ed.kind, ed.nums[0].text.clone());
        });
        out
    };
    assert_eq!(first_number(&mut rt), (RuleKind::Padding, "2".into()));
    click(&mut rt, "pad-pnl");
    rt.key(rune::KeyEvent { key: rune::Key::End, mods: rune::Mods::default() });
    rt.key(rune::KeyEvent { key: rune::Key::Backspace, mods: rune::Mods::default() });
    rt.key(rune::KeyEvent { key: rune::Key::Text("x".into()), mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(first_number(&mut rt), (RuleKind::Padding, "x".into()));
    // Substituir has no numbers: its fields stay empty.
    click(&mut rt, "rk-Replace");
    assert_eq!(first_number(&mut rt), (RuleKind::Replace, String::new()));
}

#[test]
fn the_focused_search_fields_caret_blinks_while_the_window_is_in_front() {
    // Visible quads drawn right after typing, 0.3 s, 0.6 s and 1.1 s later, with a 0.5 s on
    // and 0.5 s off blink (hard blink keeps the instance slot and sets alpha to 0 while hidden).
    let visible_quads = |rt: &rune::Runtime<State>| rt.instances.iter().filter(|q| q.fill[3] > 0.0).count();
    let quads = |in_front: bool| {
        let mut br = local_br(&["a.txt"], &[]);
        br.search.focused = true;
        let mut s = crate::init();
        s.batch_rename = Some(Box::new(br));
        let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
        rt.set_system_caret_blink(Some((0.5, 0.5)));
        rt.window_focus(in_front);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        // Typing shows the caret for a whole on period.
        rt.key(rune::KeyEvent::from(rune::Key::Text("x".into())));
        rt.frame(0.0);
        let mut seen = vec![visible_quads(&rt)];
        for dt in [0.3, 0.3, 0.5] {
            rt.frame(dt);
            seen.push(visible_quads(&rt));
        }
        seen
    };
    let front = quads(true);
    assert_eq!(front, vec![front[0], front[0], front[0] - 1, front[0]], "shown, shown, hidden, shown again");
    let behind = quads(false);
    assert_eq!(behind, vec![front[0] - 1; 4], "behind another window the field draws no caret");
}

#[test]
fn two_clicks_on_a_rules_own_controls_do_not_open_it() {
    use crate::rules_rename::{Rule, RuleConfig, RuleKind};
    let mut br = local_br(&["a.txt"], &[]);
    br.mode = Mode::Rules;
    br.rules.rules = vec![Rule::new(RuleConfig::default_for(RuleKind::Insert)), Rule::new(RuleConfig::default_for(RuleKind::Delete))];
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };
    let state = |rt: &mut rune::Runtime<State>| {
        let mut out = (None, Vec::new());
        rt.update(|s, _| {
            let rules = &s.batch_rename.as_ref().unwrap().rules;
            out = (rules.editor.edit_index, rules.rules.iter().map(|r| r.enabled).collect());
        });
        out
    };
    // Its box, off and on again.
    click(&mut rt, "rule-en-0");
    assert_eq!(state(&mut rt), (None, vec![false, true]));
    click(&mut rt, "rule-en-0");
    assert_eq!(state(&mut rt), (None, vec![true, true]));
    // Two rules removed one after the other, at the same place.
    click(&mut rt, "rule-del-0");
    click(&mut rt, "rule-del-0");
    assert_eq!(state(&mut rt), (None, vec![]));
}

#[test]
fn a_folder_and_a_file_in_it_are_not_renamed_together() {
    // A search's results can list a folder and a file inside it. Renamed together, the
    // file's path changes under it, and neither the batch nor its undo could find it.
    let loc = Location::Found(Box::new(crate::model::Found { text: "x".into(), within: None, place: String::new() }));
    let item = |path: &str, is_dir: bool| Entry { id: path.into(), is_dir, ..file(path.rsplit('/').next().unwrap()) };
    let items = vec![item("C:/tmp/x-pasta", true), item("C:/tmp/x-pasta/x-nota.txt", false), item("C:/tmp/x-solto.txt", false)];
    let mut br = BatchRename::new(loc, items, vec![]);
    br.search = TextEdit::new("x-");
    br.replace = TextEdit::new("y-");
    let p = br.preview();
    assert!(p.rows[0].error.is_none() && p.rows[2].error.is_none(), "{p:?}");
    assert!(p.rows[1].error.is_some());
    assert!(!p.can_submit());
    // Without the folder, the file can go.
    br.checked[0] = false;
    assert!(br.preview().can_submit());
}

#[test]
fn a_folder_and_a_file_in_it_are_not_renamed_together_on_a_server() {
    let server = openexplorer_remote::Server {
        id: "s".into(),
        name: "s".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "h".into(),
        port: 22,
        user: "u".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 1,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    // A search's results there: each item's id is its path under the folder searched.
    let loc = Location::Server { server: Box::new(server), path: vec!["docs".into()], find: Some("x".into()) };
    let item = |path: &str, is_dir: bool| Entry { id: path.into(), is_dir, ..file(path.rsplit('/').next().unwrap()) };
    let items = vec![item("x-pasta", true), item("x-pasta/x-nota.txt", false), item("x-solto.txt", false)];
    let paths: Vec<_> = items.iter().map(|e| servers::path_of(&loc, e)).collect();
    assert_eq!(paths[1].as_deref().and_then(|p| p.rsplit_once('/')).map(|(dir, _)| dir), paths[0].as_deref(), "{paths:?}");
    let mut br = BatchRename::new(loc, items, vec![]);
    br.search = TextEdit::new("x-");
    br.replace = TextEdit::new("y-");
    let p = br.preview();
    assert!(p.rows[0].error.is_none() && p.rows[2].error.is_none(), "{p:?}");
    assert!(p.rows[1].error.is_some());
}

#[test]
fn a_batch_with_a_folder_and_a_file_in_it_renames_nothing() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-nested-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("X")).unwrap();
    std::fs::write(dir.join("X").join("f.txt"), "f").unwrap();
    let rec = undo::Rec::default();
    let res = run_local_batch(vec![(dir.join("X"), "Y".into()), (dir.join("X").join("f.txt"), "g.txt".into())], &rec);
    assert!(res.is_err());
    assert!(dir.join("X").join("f.txt").exists() && !dir.join("Y").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tag_read_from_the_file_arrives_in_the_background() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-sign-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("foto.bin"), [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]).unwrap();
    std::fs::write(dir.join("notas.bin"), "nothing known").unwrap();
    let mut br = BatchRename::new(Location::Local(dir.clone()), vec![file("foto.bin"), file("notas.bin")], vec![]);
    br.mode = Mode::Rules;
    let mut cfg = crate::rules_rename::RuleConfig::default_for(crate::rules_rename::RuleKind::Extension);
    if let crate::rules_rename::RuleConfig::Extension { set_new, detect_binary, .. } = &mut cfg {
        (*set_new, *detect_binary) = (false, true);
    }
    br.rules.rules = vec![crate::rules_rename::Rule::new(cfg)];
    // The window never reads the files itself: the first preview waits for them.
    let first = br.preview();
    assert!(first.waiting && !first.can_submit(), "{first:?}");
    assert_eq!(first.rows[0].next, "foto.bin");
    let mut done = None;
    for _ in 0..500 {
        let p = br.preview();
        if !p.waiting {
            done = Some(p);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let p = done.expect("the signatures arrive");
    assert_eq!(p.rows[0].next, "foto.png");
    assert_eq!(p.rows[1].next, "notas.bin");
    assert!(p.can_submit());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_preview_table_builds_only_the_rows_in_view() {
    let items: Vec<Entry> = (0..10_000).map(|i| file(&format!("foto {i:05}.jpg"))).collect();
    let mut br = BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), items, vec![]);
    br.search = TextEdit::new("foto");
    br.replace = TextEdit::new("praia");
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    let texts = |rt: &mut rune::Runtime<State>| {
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.elements().into_iter().filter_map(|e| e.text).collect::<Vec<_>>()
    };
    let shown = texts(&mut rt);
    assert!(shown.iter().any(|t| t == "praia 00000.jpg"), "{shown:?}");
    let built = shown.iter().filter(|t| t.starts_with("praia ")).count();
    assert!(built < 200, "{built} rows built");
    assert!(!shown.iter().any(|t| t == "praia 09999.jpg"));

    // A change in what to replace reaches the rows already built.
    rt.update(|s, _| s.batch_rename.as_mut().unwrap().replace = TextEdit::new("serra"));
    let shown = texts(&mut rt);
    assert!(shown.iter().any(|t| t == "serra 00000.jpg") && !shown.iter().any(|t| t.starts_with("praia ")), "{shown:?}");

    // A click on a row's box unchecks its item, and the row shows it left alone.
    let (x, y) = rt.find("rules-chk-foto 00002.jpg").expect("the third row's box");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    let shown = texts(&mut rt);
    rt.update(|s, _| assert_eq!(s.batch_rename.as_ref().unwrap().checked[..4], [true, true, false, true]));
    assert!(!shown.iter().any(|t| t == "serra 00002.jpg") && shown.iter().any(|t| t == "serra 00003.jpg"), "{shown:?}");

    // The other two tabs draw the same table, as short.
    for mode in [Mode::Media, Mode::Rules] {
        rt.update(move |s, _| s.batch_rename.as_mut().unwrap().mode = mode);
        let shown = texts(&mut rt);
        let built = shown.iter().filter(|t| t.starts_with("foto ")).count();
        assert!(shown.iter().any(|t| t == "foto 00000.jpg") && built < 400, "{mode:?}: {built} names built");
    }

    // Scrolled to its end, the table builds the last rows and lets go of the first.
    rt.update(|s, tx| {
        s.batch_rename.as_mut().unwrap().mode = Mode::Simple;
        tx.scroll_into_view_in("rules-preview-scroll", crate::rules_ui::preview_row_key("foto 09999.jpg"));
    });
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let shown = texts(&mut rt);
    assert!(shown.iter().any(|t| t == "serra 09999.jpg"), "{shown:?}");
    assert!(!shown.iter().any(|t| t == "serra 00000.jpg"));
}

/// The names of a batch of `n` files, for the benchmarks below.
fn many(n: usize) -> Vec<Entry> {
    (0..n).map(|i| file(&format!("Report_Final.of.the.Project_{i:06} (copy) [2024-03-15] DVD.pdf"))).collect()
}

/// What one preview pass costs for 10,000 names, rule by rule. Run the three with
/// `cargo test --release -p openexplorer -- --ignored --nocapture batch_rename_cost`.
#[test]
#[ignore = "benchmark"]
fn batch_rename_cost_preview() {
    use crate::rules_rename::{Occurrences, Rule, RuleConfig, RuleKind};
    let mut br = BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), many(10_000), vec![]);
    br.mode = Mode::Rules;
    let mut clean_up = RuleConfig::default_for(RuleKind::CleanUp);
    if let RuleConfig::CleanUp { strip_parens, strip_brackets, replace_dot, replace_underscore, .. } = &mut clean_up {
        (*strip_parens, *strip_brackets, *replace_dot, *replace_underscore) = (true, true, true, true);
    }
    let mut case = RuleConfig::default_for(RuleKind::Case);
    if let RuleConfig::Case { force_fragments, .. } = &mut case {
        *force_fragments = true;
    }
    let replace = RuleConfig::Replace { find: "final".into(), replace: "v2".into(), occurrences: Occurrences::All, case_sensitive: false, whole_words: false, skip_ext: true, wildcards: false };
    let rows = (0..20).map(|i| (format!("term{i}"), format!("new{i}"))).chain([("project".to_string(), "work".to_string())]).collect();
    let mapping = RuleConfig::Mapping { entries: rows, allow_reuse: true, partial_match: true, inverse: false, case_sensitive: false, skip_ext: true };
    let date = RuleConfig::default_for(RuleKind::ReformatDate);
    let stack = vec![clean_up.clone(), case.clone(), replace.clone(), date.clone(), RuleConfig::default_for(RuleKind::Serialize)];
    for (label, rules) in [("Replace", vec![replace]), ("Clean Up", vec![clean_up]), ("Case with fragments", vec![case]), ("Reformat Date", vec![date]), ("Mapping of 21 rows", vec![mapping]), ("a stack of 5", stack)] {
        br.rules.rules = rules.into_iter().map(Rule::new).collect();
        let mut runs: Vec<f64> = (0..5)
            .map(|_| {
                let started = std::time::Instant::now();
                assert_eq!(br.preview().error_count, 0);
                started.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        runs.sort_by(f64::total_cmp);
        println!("preview of 10,000 names, {label}: {:.1} ms best, {:.1} ms median of 5", runs[0], runs[2]);
    }
}

/// What a change costs the batch window: the handler, the view and a frame, as the real
/// loop does (no GPU).
#[test]
#[ignore = "benchmark"]
fn batch_rename_cost_window() {
    for n in [10_000usize, 100_000] {
        let mut br = BatchRename::new(Location::Local(PathBuf::from("C:/tmp")), many(n), vec![]);
        br.search = TextEdit::new("Final");
        br.replace = TextEdit::new("v2");
        let mut s = crate::init();
        s.batch_rename = Some(Box::new(br));
        let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
        let started = std::time::Instant::now();
        rt.frame(0.1);
        let first = started.elapsed().as_secs_f64() * 1e3;
        let mut runs: Vec<f64> = (0..9)
            .map(|_| {
                let started = std::time::Instant::now();
                rt.update(|s, _| {
                    let b = s.batch_rename.as_mut().unwrap();
                    b.replace_all = !b.replace_all;
                });
                rt.frame(0.1);
                started.elapsed().as_secs_f64() * 1e3
            })
            .collect();
        runs.sort_by(f64::total_cmp);
        println!("window with {n} files: first frame {first:.0} ms, a change and its frame {:.1} ms best, {:.1} ms median of 9", runs[0], runs[4]);
    }
}

/// Renaming 10,000 files where each takes the next one's name, against renaming them one
/// by one to names nobody has.
#[test]
#[ignore = "benchmark"]
fn batch_rename_cost_chain() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-chain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let n = 10_000;
    for i in 0..n {
        std::fs::write(dir.join(format!("f_{i:06}.txt")), b"x").unwrap();
    }
    let started = std::time::Instant::now();
    for i in 0..n {
        std::fs::rename(dir.join(format!("f_{i:06}.txt")), dir.join(format!("g_{i:06}.txt"))).unwrap();
    }
    let raw = started.elapsed().as_secs_f64();
    let jobs = (0..n).map(|i| (dir.join(format!("g_{i:06}.txt")), format!("f_{i:06}.txt"))).collect();
    let started = std::time::Instant::now();
    run_local_batch(jobs, &undo::Rec::default()).unwrap();
    let plain = started.elapsed().as_secs_f64();
    let jobs = (0..n).map(|i| (dir.join(format!("f_{i:06}.txt")), format!("f_{:06}.txt", i + 1))).collect();
    let started = std::time::Instant::now();
    run_local_batch(jobs, &undo::Rec::default()).unwrap();
    let chain = started.elapsed().as_secs_f64();
    println!("{n} files on disk: fs::rename alone {raw:.1} s, the batch {plain:.1} s, a chain through temporary names {chain:.1} s");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[cfg(windows)]
fn a_name_ending_in_a_dot_shows_as_windows_keeps_it() {
    // Windows drops the dots and spaces a name ends with: the preview shows the name the
    // file will really have, and sees that it's taken.
    let mut br = local_br(&["a.txt", "c.txt"], &["b"]);
    br.search = TextEdit::new(".txt");
    br.replace = TextEdit::new(".");
    br.checked[1] = false;
    let p = br.preview();
    assert_eq!(p.rows[0].next, "a");
    assert!(p.rows[0].error.is_none());
    br.search = TextEdit::new("a.txt");
    br.replace = TextEdit::new("b. .");
    let p = br.preview();
    assert_eq!(p.rows[0].next, "b");
    assert!(p.rows[0].error.is_some());
}

/// A Drive batch rename shows each new name as soon as Google answers it, before the next
/// item is asked: the row takes its sorted place, still selected. Once every item went, the
/// folder isn't read again; a batch that failed partway reads it again at the end. Search
/// results keep where each item was found, and are searched again at the end.
#[test]
fn a_drive_batch_rename_shows_each_name_as_google_answers() {
    use crate::model::{DriveOrigin, Space};
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    let loc = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![("a".into(), "a".into())] };
    s.panes[0].go(loc.clone());
    s.panes[0].set_entries(Ok(vec![file("a.txt"), file("b.txt"), file("c.txt")]));
    s.panes[0].selected = ["a.txt".to_string()].into();
    let names = |s: &State| s.panes[0].entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    let answer = |id: &str, name: &str| openexplorer_gdrive::DriveFile {
        id: id.into(),
        name: name.into(),
        is_dir: false,
        size: Some(1024),
        modified: None,
        mime: "text/plain".into(),
        target: None,
        starred: false,
        md5: None,
        drive_id: None,
        owned_by_me: None,
    };
    let done = |s: &mut State| {
        s.outbox.send(crate::Msg::Done { reload: vec![loc.clone()], result: Ok(String::new()) }).unwrap();
        crate::poll(s, 0.0, &mut Tx::default());
    };
    // Check the request counter instead of `loading`: without an account, the listing error can
    // arrive during the same `poll()` and clear `loading` right away.
    let reads = |s: &State| s.live[0].load(std::sync::atomic::Ordering::Relaxed);

    let (tell, rec) = (actions::teller(&s), undo::Rec::default());
    let pairs = vec![(file("a.txt"), "z.txt".to_string()), (file("b.txt"), "y.txt".to_string())];
    let mut asked = 0;
    let result = rename_on_drive(pairs, &loc, "t@t", &rec, &tell, |id, name| {
        if asked == 1 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            assert_eq!(names(&s), ["b.txt", "c.txt", "z.txt"], "the first shows before the second is asked");
        }
        asked += 1;
        Ok(answer(id, name))
    });
    assert!(result.is_ok());
    crate::poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(names(&s), ["c.txt", "y.txt", "z.txt"]);
    assert_eq!(s.panes[0].selected, ["a.txt".to_string()].into(), "still selected under its new name");
    let before = reads(&s);
    done(&mut s);
    assert_eq!(reads(&s), before, "every item went: not read again");

    // The second item fails: the first shows at once all the same, and the end reads the
    // folder again.
    let pairs = vec![(file("c.txt"), "x.txt".to_string()), (file("y.txt"), "w.txt".to_string())];
    let result = rename_on_drive(pairs, &loc, "t@t", &rec, &tell, |id, name| if id == "c.txt" { Ok(answer(id, name)) } else { Err("no".into()) });
    assert!(result.is_err());
    crate::poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(names(&s), ["x.txt", "y.txt", "z.txt"]);
    let before = reads(&s);
    done(&mut s);
    assert_eq!(reads(&s), before + 1, "read again");

    // In search results the item keeps where it was found, and the search runs again.
    let found = Location::DriveSearch(Box::new(crate::model::DriveSearch { text: "nota".into() }));
    let origin = DriveOrigin { email: "t@t".into(), shared_drive: None, owned_by_me: true, label: "My Drive".into() };
    let item = Entry { drive_origin: Some(Box::new(origin)), ..file("n.txt") };
    let crate::Msg::Placed(placed) = actions::renamed_on_drive(&found, &item, answer("n.txt", "m.txt")) else { panic!("not placed") };
    let (_, arrived) = placed.arrived.expect("arrived");
    assert_eq!((arrived.name.as_str(), arrived.drive_origin.map(|o| o.email)), ("m.txt", Some("t@t".to_string())));
    assert!(actions::rename_settled(&found).is_none());
}

/// A batch rename on a server (OneDrive, MEGA, FTP…) shows each new name as soon as the
/// server answers it: one by one where it takes them one at a time, a request's worth
/// together where it batches them (Dropbox). The row, whose id is its name, stays selected
/// and focused under the new one. Once every item went, the folder isn't read again; a
/// batch where one failed renames the others and reads the folder again at the end. Search
/// results take the new name under their path, and are searched again.
#[test]
fn a_server_batch_rename_shows_each_name_as_the_server_answers() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    let server = openexplorer_remote::Server::mega("t@t");
    let loc = servers::folder(&server, vec!["Fotos".into()]);
    s.panes[0].go(loc.clone());
    s.panes[0].set_entries(Ok(vec![file("a.txt"), file("b.txt"), file("c.txt")]));
    s.panes[0].selected = ["a.txt".to_string()].into();
    s.panes[0].cursor = Some("a.txt".into());
    let names = |s: &State| s.panes[0].entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    let moves = |pairs: &[(&str, &str)]| -> Vec<ServerRename> {
        pairs.iter().map(|(old, new)| ServerRename { item: file(old), name: new.to_string(), from: format!("/Fotos/{old}"), to: format!("/Fotos/{new}") }).collect()
    };
    let done = |s: &mut State| {
        s.outbox.send(crate::Msg::Done { reload: vec![loc.clone()], result: Ok(String::new()) }).unwrap();
        crate::poll(s, 0.0, &mut Tx::default());
    };
    let reads = |s: &State| s.live[0].load(std::sync::atomic::Ordering::Relaxed);

    let (tell, rec) = (actions::teller(&s), undo::Rec::default());
    let mut asked = 0;
    let result = rename_on_server(moves(&[("a.txt", "z.txt"), ("b.txt", "y.txt")]), &loc, &server, &rec, &tell, 1, |req| {
        assert_eq!(req.len(), 1, "one at a time");
        if asked == 1 {
            crate::poll(&mut s, 0.0, &mut Tx::default());
            assert_eq!(names(&s), ["b.txt", "c.txt", "z.txt"], "the first shows before the second is asked");
        }
        asked += 1;
        req.iter().map(|_| Ok(())).collect()
    });
    assert!(result.is_ok());
    crate::poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(names(&s), ["c.txt", "y.txt", "z.txt"]);
    assert_eq!((&s.panes[0].selected, s.panes[0].cursor.as_deref()), (&["z.txt".to_string()].into(), Some("z.txt")));
    let before = reads(&s);
    done(&mut s);
    assert_eq!(reads(&s), before, "every item went: not read again");

    // Two in one request, as Dropbox takes them; the second fails, the first shows.
    let result = rename_on_server(moves(&[("c.txt", "x.txt"), ("y.txt", "z.txt")]), &loc, &server, &rec, &tell, 2, |req| {
        assert_eq!(req.len(), 2, "together");
        vec![Ok(()), Err("exists".into())]
    });
    assert!(result.is_err());
    crate::poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(names(&s), ["x.txt", "y.txt", "z.txt"]);
    let before = reads(&s);
    done(&mut s);
    assert_eq!(reads(&s), before + 1, "read again");

    // In a search's results the id is the path from where the search began.
    let found = Location::Server { server: Box::new(server), path: Vec::new(), find: Some("n".into()) };
    let item = Entry { id: "Fotos/n.txt".into(), ..file("n.txt") };
    let crate::Msg::Placed(placed) = servers::renamed_on_server(&found, &item, "m.txt") else { panic!("not placed") };
    let (left, arrived) = (placed.left.expect("left").1, placed.arrived.expect("arrived").1);
    assert_eq!((left.as_str(), arrived.id.as_str(), arrived.name.as_str()), ("Fotos/n.txt", "Fotos/m.txt", "m.txt"));
    assert!(servers::rename_settled(&found).is_none());
}

#[test]
fn read_only_blocks_can_submit_and_submit() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-ro-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "hello").unwrap();

    let mut br = BatchRename::new(Location::Local(dir.clone()), vec![file("a.txt")], vec![]);
    br.search = TextEdit::new("a.txt");
    br.replace = TextEdit::new("b.txt");
    assert!(br.preview().can_submit());

    br.read_only = true;
    let preview = br.preview();
    assert_eq!(preview.changed_count, 1);
    assert!(!preview.can_submit());

    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    submit(&mut s);
    assert!(s.batch_rename.is_some(), "submit must refuse and keep state when read_only is true");
    assert!(dir.join("a.txt").exists() && !dir.join("b.txt").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn collect_folder_entries_respects_include_subfolders_and_deduplicates() {
    let root = std::env::temp_dir().join(format!("oe-batch-rename-folders-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir_a = root.join("a");
    let dir_a_sub = dir_a.join("sub");
    let dir_b = root.join("b");
    std::fs::create_dir_all(&dir_a_sub).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("one.txt"), "1").unwrap();
    std::fs::write(dir_a_sub.join("nested.txt"), "2").unwrap();
    std::fs::write(dir_b.join("two.txt"), "3").unwrap();
    std::fs::write(dir_a.join(".hidden.txt"), "4").unwrap();

    let shallow = collect_folder_entries(&[dir_a.clone(), dir_a.clone(), dir_b.clone()], false);
    let shallow_names: Vec<&str> = shallow.iter().map(|(_, e)| e.name.as_str()).collect();
    assert_eq!(shallow_names, vec!["one.txt", "two.txt"]);

    let deep = collect_folder_entries(&[dir_a.clone(), dir_b.clone()], true);
    let deep_names: Vec<&str> = deep.iter().map(|(_, e)| e.name.as_str()).collect();
    assert_eq!(deep_names, vec!["one.txt", "nested.txt", "two.txt"]);

    let mut br = BatchRename::new(Location::Local(dir_a.clone()), vec![file("one.txt")], vec![]);
    br.append_folder_items(deep);
    assert!(matches!(br.loc, Location::Found(_)));
    let item_names: Vec<&str> = br.items.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(item_names, vec!["one.txt", "nested.txt", "two.txt"]);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn open_folder_dialog_exposes_checkboxes_and_applies_read_only_and_subfolders() {
    let root = std::env::temp_dir().join(format!("oe-batch-rename-dialog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir_a = root.join("a");
    let dir_sub = dir_a.join("sub");
    std::fs::create_dir_all(&dir_sub).unwrap();
    std::fs::write(dir_a.join("top.txt"), "1").unwrap();
    std::fs::write(dir_sub.join("deep.txt"), "2").unwrap();

    let mut s = crate::init();
    s.batch_rename = Some(Box::new(BatchRename::new(Location::Local(dir_a.clone()), vec![], vec![])));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| open_folder_dialog(tx));
    let (kind, opts) = rt.file_dialog().expect("open_folders dialog is open");
    assert_eq!(kind, rune::FileDialogKind::Folder);
    assert_eq!(
        opts.checkboxes,
        vec![
            rune::FileDialogCheckbox {
                id: CB_INCLUDE_SUBFOLDERS.into(),
                label: t!("dialog.include_subfolders").into(),
                checked: false,
            },
            rune::FileDialogCheckbox {
                id: CB_READ_ONLY.into(),
                label: t!("dialog.read_only").into(),
                checked: false,
            },
        ]
    );

    rt.resolve_file_dialog_choice(Some(rune::FileDialogChoice::new(
        vec![dir_a.clone()],
        None,
        vec![CB_INCLUDE_SUBFOLDERS.into(), CB_READ_ONLY.into()],
    )))
    .unwrap();
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        let br = s.batch_rename.as_mut().unwrap();
        assert!(br.read_only);
        let names: Vec<&str> = br.items.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["deep.txt", "top.txt"]);
        br.search = TextEdit::new("txt");
        br.replace = TextEdit::new("md");
        assert!(!br.preview().can_submit());
    });

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn read_only_pill_and_add_folders_button_render_across_modes() {
    for mode in [Mode::Simple, Mode::Media, Mode::Rules] {
        let mut rt = rune::Runtime::new(crate::init(), batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
        rt.update(move |s, _| {
            let mut b = local_br(&["a.txt"], &[]);
            b.search = TextEdit::new("a");
            b.replace = TextEdit::new("b");
            b.read_only = true;
            b.mode = mode;
            s.batch_rename = Some(Box::new(b));
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.find("batch-read-only-pill").is_some(), "{mode:?}: read-only pill visible");
        assert!(rt.find("btn-add-folders").is_some(), "{mode:?}: add-folders button visible");
    }
}

#[test]
fn select_match_failed_poster_shows_retry_button() {
    let mut br = local_br(&["Show S01E01.mkv"], &[]);
    br.mode = Mode::Media;
    br.media.popup = Some(MediaPopup::SelectMatch);
    let url = "https://example.invalid/poster.jpg".to_string();
    br.media.candidates = vec![media_rename::Candidate {
        source: DataSource::Tmdb,
        kind: MediaKind::Series,
        id: "1".into(),
        title: "Show".into(),
        original_title: None,
        year: Some(2024),
        overview: "Desc".into(),
        poster_url: Some(url.clone()),
    }];
    br.media.selected = Some(0);

    let mut s = crate::init();
    s.posters.start(rune::ImageCache::new(std::sync::Arc::new(|| {})));
    assert!(s.posters.fetch_with(&url, |_| Err(rune::ImageError("bad".into()))));
    s.batch_rename = Some(Box::new(br));

    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (900.0, 700.0), rune::Env::new(false, 1.0));
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
        let mut failed = false;
        rt.update(|s, _| failed = s.posters.has_failed(&url));
        if failed {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    rt.frame(1.0 / 60.0);
    assert!(rt.find("poster-failed").is_some(), "failed poster placeholder shown");
    assert!(rt.find("poster-retry").is_some(), "retry button shown");
}

#[test]
fn read_only_refuses_enter_in_simple_and_submit_in_media_and_rules() {
    let dir = std::env::temp_dir().join(format!("oe-batch-rename-ro-modes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("alpha.txt"), "1").unwrap();

    // 1. Simple mode: Enter inside focused search field refuses when read_only == true.
    let mut br = BatchRename::new(Location::Local(dir.clone()), vec![file("alpha.txt")], vec![]);
    br.search = TextEdit::new("alpha");
    br.search.focused = true;
    br.replace = TextEdit::new("beta");
    br.read_only = true;
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    rt.key(rune::KeyEvent { key: rune::Key::Enter, mods: rune::Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| assert!(s.batch_rename.is_some(), "Enter in Simple must not submit while read_only"));
    assert!(dir.join("alpha.txt").exists() && !dir.join("beta.txt").exists());

    // 2. Rules mode: submit() refuses even with a valid renaming rule when read_only == true.
    let mut br_rules = BatchRename::new(Location::Local(dir.clone()), vec![file("alpha.txt")], vec![]);
    br_rules.mode = Mode::Rules;
    br_rules.rules.rules = vec![crate::rules_rename::Rule::new(crate::rules_rename::RuleConfig::Replace {
        find: "alpha".into(),
        replace: "beta".into(),
        occurrences: crate::rules_rename::Occurrences::All,
        case_sensitive: false,
        whole_words: false,
        skip_ext: true,
        wildcards: false,
    })];
    assert!(br_rules.preview().can_submit());
    br_rules.read_only = true;
    assert!(!br_rules.preview().can_submit());
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br_rules));
    submit(&mut s);
    assert!(s.batch_rename.is_some(), "Rules submit must refuse while read_only");
    assert!(dir.join("alpha.txt").exists() && !dir.join("beta.txt").exists());

    // 3. Media mode: submit() refuses even with a valid match when read_only == true.
    let mut br_media = BatchRename::new(Location::Local(dir.clone()), vec![file("Show S01E01.txt")], vec![]);
    br_media.mode = Mode::Media;
    br_media.media.candidates = vec![media_rename::Candidate {
        source: DataSource::Tmdb,
        kind: MediaKind::Series,
        id: "1".into(),
        title: "Show".into(),
        original_title: None,
        year: Some(2024),
        overview: String::new(),
        poster_url: None,
    }];
    br_media.media.selected = Some(0);
    br_media.media.episodes_for = Some("1".into());
    br_media.media.episodes = vec![media_rename::EpisodeInfo {
        season: 1,
        episode: 1,
        absolute: Some(1),
        title: "Pilot".into(),
    }];
    assert!(br_media.preview().can_submit());
    br_media.read_only = true;
    assert!(!br_media.preview().can_submit());
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br_media));
    submit(&mut s);
    assert!(s.batch_rename.is_some(), "Media submit must refuse while read_only");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_folder_dialog_preserves_existing_read_only_lock() {
    let root = std::env::temp_dir().join(format!("oe-batch-rename-keep-ro-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("one.txt"), "1").unwrap();

    let mut br = BatchRename::new(Location::Local(root.clone()), vec![], vec![]);
    br.read_only = true;
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| open_folder_dialog(tx));
    rt.resolve_file_dialog_choice(Some(rune::FileDialogChoice::new(
        vec![root.clone()],
        None,
        vec![],
    )))
    .unwrap();
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        let br = s.batch_rename.as_ref().unwrap();
        assert!(br.read_only, "second open_folder_dialog with read_only unchecked must preserve read_only lock");
        assert_eq!(br.items.len(), 1);
    });

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn rules_can_be_reordered_by_dragging_their_grip_handle() {
    use crate::rules_rename::{Rule, RuleConfig, RuleKind};
    let mut br = local_br(&["a.txt"], &[]);
    br.mode = Mode::Rules;
    br.rules.rules = [RuleKind::Replace, RuleKind::Serialize, RuleKind::Case]
        .map(|k| Rule::new(RuleConfig::default_for(k)))
        .to_vec();
    let id0 = br.rules.rules[0].id;
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    // Dragging the row body (not the grip handle) must NOT start a reorder drag.
    let [rx, ry, rw, rh] = rt.presented("rule-row-0").expect("rule-row-0").0;
    let body_x = rx + rw * 0.5;
    let body_y = ry + rh * 0.5;
    let [_r2x, r2y, _r2w, r2h] = rt.presented("rule-row-2").expect("rule-row-2").0;
    let target_y = r2y + r2h * 0.8;
    rt.pointer_move(body_x, body_y);
    rt.pointer_down(body_x, body_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(body_x, (body_y + target_y) * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(body_x, target_y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(body_x, target_y);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.batch_rename.as_ref().unwrap().rules.rules.iter().map(|r| r.config.kind()).collect::<Vec<_>>(),
        vec![RuleKind::Replace, RuleKind::Serialize, RuleKind::Case],
        "body drag must not reorder rules"
    );

    // Dragging the grip handle past row 2 reorders [Replace, Serialize, Case] -> [Serialize, Case, Replace].
    let grip_key = format!("rule-grip-{id0}");
    let [gx, gy, gw, gh] = rt.presented(&grip_key).expect("rule-grip-0").0;
    let from = [gx + gw * 0.5, gy + gh * 0.5];
    let to = [from[0], r2y + r2h * 0.85];
    rt.pointer_move(from[0], from[1]);
    rt.pointer_down(from[0], from[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(from[0], (from[1] + to[1]) * 0.5);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(to[0], to[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(to[0], to[1]);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    let br = rt.state.batch_rename.as_ref().unwrap();
    assert_eq!(
        br.rules.rules.iter().map(|r| r.config.kind()).collect::<Vec<_>>(),
        vec![RuleKind::Serialize, RuleKind::Case, RuleKind::Replace],
        "grip drag should reorder rules"
    );
    assert_eq!(br.rules.selected, Some(2));
}

#[test]
fn escape_cancels_active_rule_drag_without_closing_batch_rename() {
    use crate::rules_rename::{Rule, RuleConfig, RuleKind};
    let mut br = local_br(&["a.txt"], &[]);
    br.mode = Mode::Rules;
    br.rules.rules = [RuleKind::Replace, RuleKind::Serialize]
        .map(|k| Rule::new(RuleConfig::default_for(k)))
        .to_vec();
    let id0 = br.rules.rules[0].id;
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    let grip_key = format!("rule-grip-{id0}");
    let [gx, gy, gw, gh] = rt.presented(&grip_key).expect("rule-grip-0").0;
    let from = [gx + gw * 0.5, gy + gh * 0.5];
    rt.pointer_move(from[0], from[1]);
    rt.pointer_down(from[0], from[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(from[0], from[1] + 24.0);
    rt.frame(1.0 / 60.0);
    assert!(
        !matches!(rt.state.rules_sortable.phase(), rune_kit::SortablePhase::Idle),
        "expected active drag before Escape"
    );

    let esc = rune::KeyEvent { key: rune::Key::Escape, mods: rune::Mods::default() };
    let mut handled = false;
    rt.update(|s, tx| handled = crate::windows::batch_rename_window_key(s, &esc, tx));
    assert!(handled, "Escape should cancel the active rule drag");
    assert!(rt.state.batch_rename.is_some(), "Escape must not close Batch Rename during an active drag");
    assert!(matches!(rt.state.rules_sortable.phase(), rune_kit::SortablePhase::Idle));
    assert_eq!(
        rt.state.batch_rename.as_ref().unwrap().rules.rules.iter().map(|r| r.config.kind()).collect::<Vec<_>>(),
        vec![RuleKind::Replace, RuleKind::Serialize],
        "Escape cancel must leave rule order unchanged"
    );
}

#[test]
fn duplicate_and_preset_rules_receive_distinct_ids() {
    use crate::rules_rename::{Rule, RuleConfig, RuleKind, RulesPopup, RulesState};
    let mut rs = RulesState::with_presets(vec![]);
    let orig = Rule::new(RuleConfig::default_for(RuleKind::Insert));
    rs.rules.push(orig.clone());
    rs.selected = Some(0);
    rs.duplicate_selected();
    assert_eq!(rs.rules.len(), 2);
    assert_ne!(rs.rules[0].id, rs.rules[1].id, "duplicated rule must get a unique SortableItem id");
    assert_eq!(rs.rules[0], rs.rules[1], "Rule::eq compares config/enabled/comment, not id");
    assert_eq!(rs.rules[0], orig);

    // Preset JSON skips `id` and deserialization assigns a fresh unique id.
    let json = serde_json::to_string(&orig).expect("serialize rule");
    assert!(!json.contains("\"id\""), "Rule.id must be skipped in preset JSON");
    let loaded: Rule = serde_json::from_str(&json).expect("deserialize rule");
    assert_ne!(loaded.id, orig.id, "deserialized preset rule must get a fresh id");
    assert_eq!(loaded, orig);

    // Loading a preset through the modal assigns fresh distinct IDs.
    let mut br = local_br(&["a.txt"], &[]);
    br.mode = Mode::Rules;
    br.rules.presets = vec![crate::rules_rename::RulePreset {
        name: "dup".into(),
        rules: vec![orig.clone(), orig.clone()],
    }];
    br.rules.popup = Some(RulesPopup::Presets);
    let mut s = crate::init();
    s.batch_rename = Some(Box::new(br));
    let mut rt = rune::Runtime::new(s, batch_rename_window_view, (860.0, 620.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    // Click the saved "dup" preset's Load button (last matching button, after built-in presets).
    let load_btn = rt
        .elements()
        .into_iter()
        .rfind(|e| e.role == "button" && e.label.as_deref() == Some(openexplorer_i18n::t!("rules_ui.load")))
        .expect("saved preset Load button");
    let [lx, ly, lw, lh] = load_btn.rect;
    rt.pointer_move(lx + lw * 0.5, ly + lh * 0.5);
    rt.pointer_down(lx + lw * 0.5, ly + lh * 0.5);
    rt.pointer_up(lx + lw * 0.5, ly + lh * 0.5);
    rt.frame(1.0 / 60.0);
    let loaded_rules = &rt.state.batch_rename.as_ref().unwrap().rules.rules;
    assert_eq!(loaded_rules.len(), 2, "preset load should populate both rules from dup preset");
    let unique_ids: std::collections::HashSet<u64> = loaded_rules.iter().map(|r| r.id).collect();
    assert_eq!(unique_ids.len(), 2, "loaded preset rules must have distinct IDs");
    assert!(!unique_ids.contains(&orig.id));
}
