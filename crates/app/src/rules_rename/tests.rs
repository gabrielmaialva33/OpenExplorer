use super::helpers::*;
use super::*;
use crate::model::{Entry, Location};
use crate::rules_script;

#[test]
fn renamer_parity_numeral_systems_and_edge_cases() {
    // Numeral systems & edge cases (including 1-symbol custom inputs that must never loop).
    assert_eq!(format_num_system(1, NumSystem::None, ""), "");
    assert_eq!(format_num_system(-3, NumSystem::Decimal, ""), "-3");
    assert_eq!(format_num_system(-1, NumSystem::EnglishLetters, ""), "");
    assert_eq!(format_num_system(0, NumSystem::EnglishLetters, ""), "");
    assert_eq!(format_num_system(1, NumSystem::EnglishLetters, ""), "a");
    assert_eq!(format_num_system(26, NumSystem::EnglishLetters, ""), "z");
    assert_eq!(format_num_system(27, NumSystem::EnglishLetters, ""), "ba");
    assert_eq!(format_num_system(676, NumSystem::EnglishLetters, ""), "zz");
    assert_eq!(format_num_system(677, NumSystem::EnglishLetters, ""), "baa");
    assert_eq!(format_num_system(0, NumSystem::Roman, ""), "");
    assert_eq!(format_num_system(4000, NumSystem::Roman, ""), "MMMM");
    assert_eq!(format_num_system(0, NumSystem::SimplifiedChinese, ""), "〇");
    assert_eq!(format_num_system(10, NumSystem::SimplifiedChinese, ""), "一十");
    assert_eq!(format_num_system(101, NumSystem::SimplifiedChinese, ""), "一百零一");
    assert_eq!(format_num_system(1, NumSystem::MusicNotes, ""), "C0");
    assert_eq!(format_num_system(13, NumSystem::MusicNotes, ""), "C1");
    assert_eq!(format_num_system(0, NumSystem::CustomNumeric, "01"), "0");
    assert_eq!(format_num_system(5, NumSystem::CustomNumeric, "01"), "101");
    assert_eq!(format_num_system(1, NumSystem::CustomNumeric, "0"), "");
    assert_eq!(format_num_system(1_000_000, NumSystem::CustomAlphabetic, "A").len(), 255);

    // Whole words only in Replace & case-sensitive duplicate extension stripping.
    let loc = Location::Local(PathBuf::from("C:/tmp"));
    let items = vec![file("cat.txt"), file("concatenate.txt"), file("a.TXT.txt.txt"), file("txt.txt")];
    let rules = vec![
        rule(RuleConfig::Replace {
            find: "cat".into(),
            replace: "dog".into(),
            occurrences: Occurrences::All,
            case_sensitive: false,
            whole_words: true,
            wildcards: false,
            skip_ext: true,
        }),
        rule(RuleConfig::Extension {
            set_new: false,
            new_ext: String::new(),
            append_original: false,
            detect_binary: false,
            remove_duplicates: true,
            dup_case_sensitive: true,
        }),
    ];
    let out = evaluate_rules(&rules, &items, &[true, true, true, true], &loc);
    assert_eq!(out[0].0, "dog.txt");
    assert_eq!(out[1].0, "concatenate.txt");
    assert_eq!(out[2].0, "a.TXT.txt");
    assert_eq!(out[3].0, "txt.txt");

    // Dotfile serialization & StripWhere::Everything.
    let dot_items = vec![file(".hidden"), file("note.md")];
    let ser = vec![rule(RuleConfig::Serialize {
        start: 1,
        repeat: 1,
        step: 1,
        reset_every_on: false,
        reset_every: 10,
        reset_folder_change: false,
        reset_name_change: false,
        pad_zeros: false,
        pad_length: 2,
        num_system: NumSystem::Decimal,
        custom_symbols: String::new(),
        where_mode: InsertWhere::Prefix,
        position: 1,
        skip_ext: true,
    })];
    let ser_out = evaluate_rules(&ser, &dot_items, &[true, true], &loc);
    assert_eq!(ser_out[0].0, "1.hidden");
    assert_eq!(ser_out[1].0, "2note.md");

    // Backward-compatible deserialization of Serialize without `custom_symbols`.
    let legacy_json = r#"{"Serialize":{"start":1,"repeat":1,"step":1,"reset_every_on":false,"reset_every":10,"reset_folder_change":false,"reset_name_change":false,"pad_zeros":false,"pad_length":2,"num_system":"AlphaLower","where_mode":"Prefix","position":1,"skip_ext":true}}"#;
    let parsed: RuleConfig = serde_json::from_str(legacy_json).unwrap();
    assert!(matches!(parsed, RuleConfig::Serialize { num_system: NumSystem::EnglishLetters, custom_symbols, .. } if custom_symbols.is_empty()));
}

fn file(name: &str) -> Entry {
    Entry {
        id: name.into(),
        name: name.into(),
        is_dir: false,
        size: Some(2048),
        modified: None,
        mime: None,
        target: None,
        starred: false,
        md5: None,
        drive_origin: None,
    }
}

#[cfg(test)]
fn rule(config: RuleConfig) -> Rule {
    Rule::new(config)
}

#[test]
fn insert_delete_remove_and_replace_rules() {
    let items = vec![file("Relatorio_Final_2025.pdf")];
    let loc = Location::Local(PathBuf::from("C:/docs"));
    let rules = vec![
        rule(RuleConfig::Replace {
            find: "_".into(),
            replace: " ".into(),
            occurrences: Occurrences::All,
            case_sensitive: false,
            whole_words: false,
            skip_ext: true,
            wildcards: false,
        }),
        rule(RuleConfig::Insert {
            text: "[OK] ".into(),
            where_mode: InsertWhere::Prefix,
            position: 1,
            rtl: false,
            after_text: String::new(),
            before_text: String::new(),
            skip_ext: true,
        }),
        rule(RuleConfig::Delete {
            from_mode: DeleteFrom::Delimiter,
            from_pos: 1,
            from_delim: " 2025".into(),
            until_mode: DeleteUntil::UntilEnd,
            until_count: 1,
            until_delim: String::new(),
            delete_current: false,
            skip_ext: true,
            rtl: false,
            keep_delimiters: false,
        }),
    ];
    let res = evaluate_rules(&rules, &items, &[true], &loc);
    assert_eq!(res[0].0, "[OK] Relatorio Final.pdf");
}

#[test]
fn rearrange_case_serialize_and_cleanup_rules() {
    let items = vec![file("artist - track_one [1080p].MP3"), file("artist - track_two (demo).MP3")];
    let loc = Location::Local(PathBuf::from("C:/music"));
    let rules = vec![
        rule(RuleConfig::CleanUp {
            strip_parens: true,
            strip_brackets: true,
            strip_braces: false,
            replace_dot: false,
            replace_comma: false,
            replace_underscore: true,
            replace_plus: false,
            replace_dash: false,
            replace_pct20: false,
            skip_versions: true,
            fix_spaces: true,
            normalize_unicode_spaces: true,
            strip_emoji: false,
            strip_accents: false,
            space_before_camel: false,
            prepare_sharepoint: false,
            skip_ext: true,
        }),
        rule(RuleConfig::Rearrange {
            split_mode: RearrangeSplit::Delimiters,
            delimiters: " - ".into(),
            new_pattern: "$2 - $1".into(),
            skip_ext: true,
            rtl: false,
        }),
        rule(RuleConfig::Case {
            mode: CaseMode::TitleCase,
            preserve_case: false,
            skip_ext: true,
            force_fragments: false,
            fragments: String::new(),
            ext_lower: true,
            ext_upper: false,
        }),
        rule(RuleConfig::Serialize {
            start: 1,
            repeat: 1,
            step: 1,
            reset_every_on: false,
            reset_every: 1,
            reset_folder_change: false,
            reset_name_change: false,
            pad_zeros: true,
            pad_length: 2,
            num_system: NumSystem::Decimal,
            custom_symbols: String::new(),
            where_mode: InsertWhere::Prefix,
            position: 1,
            skip_ext: true,
        }),
    ];
    // Insert " - " separator after serialize using a quick rule:
    let res = evaluate_rules(&rules, &items, &[true, true], &loc);
    assert_eq!(res[0].0, "01Track One - Artist.mp3");
    assert_eq!(res[1].0, "02Track Two - Artist.mp3");
}

#[test]
fn reformat_date_reads_and_writes_custom_month_names() {
    let date = |find: &str, replace: &str, custom: bool, name: &str| {
        let rules = vec![rule(RuleConfig::ReformatDate {
            find_fmt: find.into(),
            replace_fmt: replace.into(),
            whole_words: false,
            skip_ext: true,
            custom_short_months: custom,
            short_months: "jan,fev,mar,abr,mai,jun,jul,ago,set,out,nov,dez".into(),
            custom_long_months: custom,
            long_months: "janeiro,fevereiro,março,abril,maio,junho,julho,agosto,setembro,outubro,novembro,dezembro".into(),
            adjust_on: false,
            adjust_amount: 0,
            adjust_unit: TimeUnit::Days,
        })];
        evaluate_rules(&rules, &[file(name)], &[true], &Location::Local(PathBuf::from("C:/tmp"))).remove(0).0
    };
    // Custom long and short names are read, ignoring case, and written.
    assert_eq!(date("dd mmmm yyyy", "yyyy-mm-dd", true, "Foto 15 Março 2024.jpg"), "Foto 2024-03-15.jpg");
    assert_eq!(date("yyyy-mm-dd", "dd mmm yyyy", true, "2024-02-05.txt"), "05 fev 2024.txt");
    assert_eq!(date("yyyy-mm-dd", "mmmm", true, "x 2024-06-30.txt"), "x junho.txt");
    // With the boxes off, the names stay English.
    assert_eq!(date("dd mmm yyyy", "yyyy-mm-dd", false, "15 Mar 2024.txt"), "2024-03-15.txt");
    assert_eq!(date("dd mmm yyyy", "yyyy-mm-dd", false, "15 mar 2024 a.txt"), "2024-03-15 a.txt");
    assert_eq!(date("yyyy-mm-dd", "dd mmmm yy", false, "2024-12-01.txt"), "01 December 24.txt");
    // A list without 12 names falls back to English; an impossible date is left alone.
    let short_list = |n: &str| {
        let rules = vec![rule(RuleConfig::ReformatDate {
            find_fmt: "dd mmm yyyy".into(),
            replace_fmt: "yyyy-mm-dd".into(),
            whole_words: false,
            skip_ext: true,
            custom_short_months: true,
            short_months: "a,b,c".into(),
            custom_long_months: false,
            long_months: String::new(),
            adjust_on: false,
            adjust_amount: 0,
            adjust_unit: TimeUnit::Days,
        })];
        evaluate_rules(&rules, &[file(n)], &[true], &Location::Local(PathBuf::from("C:/tmp"))).remove(0).0
    };
    assert_eq!(short_list("15 Mar 2024.txt"), "2024-03-15.txt");
    assert_eq!(date("yyyy-mm-dd", "dd.mm.yyyy", false, "2024-02-30.txt"), "2024-02-30.txt");
    assert_eq!(date("yyyymmdd hh-nn", "dd/mm/yy hh:nn", false, "20240105 07-30.txt"), "05/01/24 07:30.txt");
}

#[test]
fn reformat_date_pascal_script_translit_and_mapping() {
    let items = vec![file("Ação_2026-11-26.txt")];
    let loc = Location::Local(PathBuf::from("C:/tmp"));
    let rules = vec![
        rule(RuleConfig::Translit {
            alphabet: DEFAULT_LATIN_TRANSLIT.into(),
            direction: TranslitDir::Forward,
            auto_case: true,
            skip_ext: true,
        }),
        rule(RuleConfig::ReformatDate {
            find_fmt: "yyyy-mm-dd".into(),
            replace_fmt: "dd-mm-yyyy".into(),
            whole_words: true,
            skip_ext: true,
            custom_short_months: false,
            short_months: String::new(),
            custom_long_months: false,
            long_months: String::new(),
            adjust_on: true,
            adjust_amount: 1,
            adjust_unit: TimeUnit::Days,
        }),
        rule(RuleConfig::PascalScript {
            code: "begin\n  FileName := WideUpperCase(WideExtractBaseName(FileName)) + WideExtractFileExt(FileName);\nend.".into(),
        }),
    ];
    let res = evaluate_rules(&rules, &items, &[true], &loc);
    assert_eq!(res[0].0, "ACAO_27-11-2026.txt");
    assert!(res[0].1.is_none());
}

#[test]
fn strip_extension_padding_regex_user_input_and_mapping() {
    let items = vec![file("  7 - Demo File.TMP  ")];
    let loc = Location::Local(PathBuf::from("C:/tmp"));
    let rules = vec![
        rule(RuleConfig::Strip {
            english: false,
            english_chars: String::new(),
            digits: false,
            digits_chars: String::new(),
            symbols: false,
            symbols_chars: String::new(),
            brackets: false,
            brackets_chars: String::new(),
            custom: true,
            custom_chars: " ".into(),
            unicode_range: false,
            unicode_range_str: String::new(),
            where_mode: StripWhere::Right,
            invert: false,
            case_sensitive: false,
            skip_ext: false,
        }),
        rule(RuleConfig::Extension {
            set_new: true,
            new_ext: "log".into(),
            append_original: false,
            detect_binary: false,
            remove_duplicates: false,
            dup_case_sensitive: false,
        }),
        rule(RuleConfig::Regex {
            pattern: r"^\s*(\d+)\s*-\s*(.+)$".into(),
            replace: "$1_$2".into(),
            case_sensitive: false,
            skip_ext: true,
        }),
        rule(RuleConfig::Padding {
            pad_numbers: true,
            pad_numbers_len: 3,
            strip_zeros: false,
            pad_text: false,
            pad_text_len: 0,
            pad_text_chars: String::new(),
            pad_text_side: Side::Left,
            skip_ext: true,
        }),
        rule(RuleConfig::Mapping {
            entries: vec![("Demo File".into(), "Sample".into())],
            allow_reuse: false,
            partial_match: true,
            inverse: false,
            case_sensitive: true,
            skip_ext: true,
        }),
    ];
    let res = evaluate_rules(&rules, &items, &[true], &loc);
    assert_eq!(res[0].0, "Sample.log");
    assert!(res[0].1.is_none());

    let ui_rules = vec![rule(RuleConfig::UserInput {
        lines: "custom_name".into(),
        mode: UserInputMode::Replace,
        skip_ext: true,
        trim_lines: true,
        skip_empty: true,
    })];
    let ui_res = evaluate_rules(&ui_rules, &[file("orig.txt")], &[true], &loc);
    assert_eq!(ui_res[0].0, "custom_name.txt");
}

#[test]
fn accents_never_break_the_delete_rule_or_scripts() {
    // Delete from position 3, counted from the right, up to "-": the slice is by characters.
    let cfg = RuleConfig::Delete {
        from_mode: DeleteFrom::Position,
        from_pos: 3,
        from_delim: String::new(),
        until_mode: DeleteUntil::Delimiter,
        until_count: 1,
        until_delim: "-".into(),
        delete_current: false,
        skip_ext: true,
        rtl: true,
        keep_delimiters: false,
    };
    let loc = Location::Local(PathBuf::from("C:/tmp"));
    // It used to slice inside "ã" and panic.
    let out = evaluate_rules(&[rule(cfg.clone())], &[file("ããã-xy.txt")], &[true], &loc);
    assert_eq!(out[0].0, "ããã-xy.txt");
    // From the last character, back to "-": "xy" goes.
    let mut cfg = cfg;
    if let RuleConfig::Delete { from_pos, .. } = &mut cfg {
        *from_pos = 1;
    }
    let out = evaluate_rules(&[rule(cfg)], &[file("ããã-xy.txt")], &[true], &loc);
    assert_eq!(out[0].0, "ããã-.txt");
    // A (* comment *) with accents compiles.
    assert!(rules_script::compile("(* ação *) begin FileName := 'x' + FileName; end.").is_ok());
}

#[test]
fn saving_the_editor_finds_the_rule_again_after_the_list_changed() {
    let mut rs = RulesState::new();
    for text in ["a", "b", "c"] {
        let mut cfg = RuleConfig::default_for(RuleKind::Insert);
        if let RuleConfig::Insert { text: t, .. } = &mut cfg {
            *t = text.into();
        }
        rs.rules.push(Rule::new(cfg));
    }
    rs.open_edit(1);
    // Meanwhile, in the batch window, the first rule goes.
    rs.selected = Some(0);
    rs.remove_selected();
    rs.editor.edit_a = TextEdit::new("B");
    rs.commit_editor();
    let texts: Vec<String> = rs.rules.iter().map(|r| match &r.config {
        RuleConfig::Insert { text, .. } => text.clone(),
        _ => String::new(),
    }).collect();
    assert_eq!(texts, ["B", "c"]);
}

#[test]
fn a_short_avi_file_reads_no_tag_and_does_not_panic() {
    let dir = std::env::temp_dir().join(format!("oe-rules-avi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // "avih" 42 bytes from the end: past the old check, short of the 48 bytes read.
    let mut data = b"RIFF\0\0\0\0AVI ".to_vec();
    data.resize(64, 0);
    data.extend_from_slice(b"avih");
    data.resize(64 + 42, 0);
    std::fs::write(dir.join("v.avi"), &data).unwrap();
    let entry = Entry { name: "v.avi".into(), ..file("v.avi") };
    let got = rules_meta::resolve_tag_when_read("AVI_Width", &entry, &Location::Local(dir.clone()));
    assert_eq!(got.as_deref(), Some(""));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rule_stack_context_actions_and_export() {
    let mut rs = RulesState::new();
    rs.rules.push(rule(RuleConfig::Extension {
        set_new: true,
        new_ext: "mp4".into(),
        append_original: false,
        detect_binary: false,
        remove_duplicates: false,
        dup_case_sensitive: false,
    }));
    rs.selected = Some(0);
    rs.duplicate_selected();
    assert_eq!(rs.rules.len(), 2);

    rs.open_add_at(Some(1));
    rs.editor.edit_a = TextEdit::new("pre_");
    rs.commit_editor();
    assert_eq!(rs.rules.len(), 3);
    assert_eq!(rs.rules[1].config.kind(), RuleKind::Insert);

    rs.rules[1].comment = "prefix step".into();
    rs.set_all_enabled(false);
    assert!(rs.rules.iter().all(|r| !r.enabled));
    rs.set_all_enabled(true);
    assert!(rs.rules.iter().all(|r| r.enabled));

    let exported = rs.export_rules_text();
    assert!(exported.contains("// prefix step"));

    rs.select_all();
    assert!(rs.all_selected);
    rs.remove_selected();
    assert!(rs.rules.is_empty());
    assert!(!rs.all_selected);
}

fn folder(name: &str) -> Entry {
    Entry { is_dir: true, ..file(name) }
}

/// The new name and the error one rule gives one item.
fn one(config: RuleConfig, item: Entry) -> (String, Option<String>) {
    evaluate_rules(&[rule(config)], &[item], &[true], &Location::Local(PathBuf::from("C:/tmp"))).remove(0)
}

#[test]
fn sharepoint_clean_up_keeps_the_extension() {
    let mut cfg = RuleConfig::default_for(RuleKind::CleanUp);
    if let RuleConfig::CleanUp { replace_dot, prepare_sharepoint, .. } = &mut cfg {
        *replace_dot = true;
        *prepare_sharepoint = true;
    }
    assert_eq!(one(cfg.clone(), file("relatorio.final#v2.txt")).0, "relatorio finalv2.txt");
    // SharePoint's own characters go from the extension too, as its box says ("always
    // includes the extension"): the rest of the rule still leaves the extension alone.
    assert_eq!(one(cfg.clone(), file("relatorio.final#v2.t~t")).0, "relatorio finalv2.tt");
    assert_eq!(one(cfg, file("a.{v2}..txt")).0, "a (v2).txt");
}

#[test]
fn remove_fills_in_the_meta_tags_its_button_inserts() {
    let cfg = RuleConfig::Remove { text: "_:File_Extension:".into(), occurrences: Occurrences::All, case_sensitive: false, whole_words: false, skip_ext: true, wildcards: false };
    let items = [file("relatorio_pdf.pdf"), file("foto_jpg.jpg"), file("nota_pdf.txt")];
    let out = evaluate_rules(&[rule(cfg)], &items, &[true; 3], &Location::Local(PathBuf::from("C:/tmp")));
    assert_eq!(out.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["relatorio.pdf", "foto.jpg", "nota_pdf.txt"]);
}

#[test]
fn a_word_between_colons_that_is_no_meta_tag_stays_as_typed() {
    // A character class of a regex.
    let cfg = RuleConfig::Regex { pattern: "[[:digit:]]+".into(), replace: "#".into(), case_sensitive: false, skip_ext: true };
    assert_eq!(one(cfg, file("foto 123.jpg")), ("foto #.jpg".to_string(), None));
    // A text to remove, where names take a colon (a server, Google Drive).
    let cfg = RuleConfig::Remove { text: ":rascunho:".into(), occurrences: Occurrences::All, case_sensitive: false, whole_words: false, skip_ext: true, wildcards: false };
    assert_eq!(one(cfg, file("nota :rascunho: final.txt")).0, "nota  final.txt");
    // A real tag beside it is still filled in.
    let mut cfg = RuleConfig::default_for(RuleKind::Insert);
    if let RuleConfig::Insert { text, .. } = &mut cfg {
        *text = ":nada: :File_Extension: ".into();
    }
    assert_eq!(one(cfg, file("a.txt")).0, ":nada: txt a.txt");
}

#[test]
fn a_meta_tag_goes_where_the_caret_is() {
    let mut ed = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert));
    ed.edit_a = TextEdit::new("ab");
    ed.edit_a.set_caret(1);
    ed.insert_meta_tag(MetaTagTarget::InsertText, "File_Size");
    assert_eq!(ed.edit_a.text, "a:File_Size:b");
    // In a script it lands inside the program, not after its `end.`.
    let mut ed = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::PascalScript));
    ed.edit_a = TextEdit::new("begin\n  FileName := ;\nend.");
    ed.edit_a.set_caret("begin\n  FileName := ".len());
    ed.insert_meta_tag(MetaTagTarget::PascalScript, "File_Size");
    assert_eq!(ed.edit_a.text, "begin\n  FileName := MetaTag(':File_Size:');\nend.");
    // A field never touched takes it at its end, as before.
    let mut ed = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert));
    ed.edit_a = TextEdit::new("ab");
    ed.insert_meta_tag(MetaTagTarget::InsertText, "File_Size");
    assert_eq!(ed.edit_a.text, "ab:File_Size:");
}

#[test]
fn a_mapping_pair_typed_but_not_added_is_saved_with_the_rule() {
    let mut rs = RulesState::new();
    rs.open_add_at(None);
    rs.editor.switch_kind(RuleKind::Mapping);
    // A new mapping starts with no rows, not with an empty one.
    assert!(matches!(&rs.editor.config, RuleConfig::Mapping { entries, .. } if entries.is_empty()));
    rs.editor.map_key = TextEdit::new("antigo");
    rs.editor.map_val = TextEdit::new("novo");
    rs.commit_editor();
    let RuleConfig::Mapping { entries, .. } = &rs.rules[0].config else { panic!() };
    assert_eq!(entries, &[("antigo".to_string(), "novo".to_string())]);
    assert!(rs.editor.map_key.text.is_empty() && rs.editor.map_val.text.is_empty());
}

#[test]
fn each_new_random_rule_draws_its_own_names() {
    let seed_of = |ed: &RuleEditorState| match &ed.config {
        RuleConfig::Random { seed, .. } => *seed,
        _ => panic!(),
    };
    let mut a = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert));
    a.switch_kind(RuleKind::Random);
    let mut b = RuleEditorState::from_config(RuleConfig::default_for(RuleKind::Insert));
    b.switch_kind(RuleKind::Random);
    assert_ne!(seed_of(&a), seed_of(&b));
    // The rule keeps its seed: the preview shows the same names at every drawing.
    let rules = [rule(a.config.clone())];
    let items = [file("a.txt"), file("b.txt")];
    let loc = Location::Local(PathBuf::from("C:/tmp"));
    assert_eq!(evaluate_rules(&rules, &items, &[true; 2], &loc), evaluate_rules(&rules, &items, &[true; 2], &loc));
}

#[test]
fn the_extension_case_needs_no_skip_extension() {
    let case = |mode, ext_lower, ext_upper| RuleConfig::Case { mode, preserve_case: false, skip_ext: false, force_fragments: false, fragments: String::new(), ext_lower, ext_upper };
    assert_eq!(one(case(CaseMode::Upper, true, false), file("Foto.Jpg")).0, "FOTO.jpg");
    assert_eq!(one(case(CaseMode::None, false, true), file("foto.jpg")).0, "foto.JPG");
    // A folder has no extension: its dot is part of its name.
    assert_eq!(one(case(CaseMode::None, false, true), folder("pasta.abc")).0, "pasta.abc");
}

#[test]
fn the_extension_rule_leaves_folders_alone() {
    let mut cfg = RuleConfig::default_for(RuleKind::Extension);
    if let RuleConfig::Extension { new_ext, .. } = &mut cfg {
        *new_ext = "txt".into();
    }
    assert_eq!(one(cfg.clone(), file("notas.md")).0, "notas.txt");
    assert_eq!(one(cfg.clone(), folder("Fotos.2024")).0, "Fotos.2024");
    assert_eq!(one(cfg, folder("Fotos")).0, "Fotos");
}

#[test]
fn mapping_ignores_the_case_of_accented_letters() {
    let cfg = RuleConfig::Mapping { entries: vec![("école".into(), "school".into())], allow_reuse: true, partial_match: false, inverse: false, case_sensitive: false, skip_ext: true };
    assert_eq!(one(cfg, file("ÉCOLE.txt")).0, "school.txt");
}

#[test]
fn a_search_that_is_no_regex_marks_every_checked_item() {
    // `[z-a]` is a wildcard class that no regex takes.
    let cfg = RuleConfig::Replace { find: "[z-a]".into(), replace: "x".into(), occurrences: Occurrences::All, case_sensitive: false, whole_words: false, skip_ext: true, wildcards: true };
    let items = [file("a.txt"), file("b.txt"), file("c.txt")];
    let out = evaluate_rules(&[rule(cfg)], &items, &[true, false, true], &Location::Local(PathBuf::from("C:/tmp")));
    assert_eq!(out.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!(out.iter().map(|(_, error)| error.is_some()).collect::<Vec<_>>(), [true, false, true]);
}

#[test]
fn a_regex_with_a_meta_tag_reads_each_item() {
    let cfg = RuleConfig::Regex { pattern: "_:File_Extension:$".into(), replace: String::new(), case_sensitive: false, skip_ext: true };
    let items = [file("a_txt.txt"), file("b_pdf.pdf"), file("c_txt.pdf")];
    let out = evaluate_rules(&[rule(cfg)], &items, &[true; 3], &Location::Local(PathBuf::from("C:/tmp")));
    assert_eq!(out.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["a.txt", "b.pdf", "c_txt.pdf"]);
}

#[test]
fn a_script_that_never_ends_stops_the_whole_batch() {
    let cfg = RuleConfig::PascalScript { code: "begin while true do FileName := FileName; end.".into() };
    let items: Vec<Entry> = (0..2_000).map(|i| file(&format!("f{i}.txt"))).collect();
    let started = std::time::Instant::now();
    let out = evaluate_rules(&[rule(cfg)], &items, &vec![true; items.len()], &Location::Local(PathBuf::from("C:/tmp")));
    assert!(out.iter().all(|(_, error)| error.is_some()));
    // One item runs to the limit, not each of them (minutes, unoptimized).
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "{:?}", started.elapsed());
}

#[test]
fn script_arithmetic_never_panics() {
    for code in [
        "begin FileName := IntToStr((0 - 9223372036854775807 - 1) div (0 - 1)); end.",
        "begin FileName := IntToStr((0 - 9223372036854775807 - 1) mod (0 - 1)); end.",
        "begin FileName := IntToStr(9223372036854775807 + 1); end.",
        "begin FileName := IntToStr(9223372036854775807 * 2); end.",
        "begin FileName := IntToStr(-(0 - 9223372036854775807 - 1)); end.",
    ] {
        let (name, error) = one(RuleConfig::PascalScript { code: code.into() }, file("a.txt"));
        assert!(error.is_none() && !name.is_empty(), "{code}: {name:?} {error:?}");
    }
}

#[test]
fn a_script_error_names_the_accented_character() {
    let (_, error) = one(RuleConfig::PascalScript { code: "begin é end.".into() }, file("a.txt"));
    assert!(error.as_deref().is_some_and(|e| e.contains('é')), "{error:?}");
}
