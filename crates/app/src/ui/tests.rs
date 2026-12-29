use super::*;

#[test]
fn update_dialog_opens_inline_code_web_links_and_wraps_long_tokens() {
    let mut s = crate::init();
    s.updater.release = Some(crate::updater::Release {
        version: "0.9.1".into(),
        url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.9.1".into(),
        notes: "`https://example.com/update`\n\n`file:///C:/Windows/calc.exe`\n\n`https://example.com/very-long-unbroken-release-notes-token-without-spaces-for-wrapping`".into(),
        asset_name: "OpenExplorer-0.9.1-windows-x64-setup.exe".into(),
        download_url: "https://example.invalid/setup.exe".into(),
        size: 18_400_000,
        sha256: None,
        signed: None,
        delta: None,
    });
    s.dialog = Some(Dialog::Update);
    let mut rt = rune::Runtime::new(s, view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let notes_box = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("update-notes"))
        .expect("update-notes box shows")
        .rect;
    let find_text = |rt: &rune::Runtime<State>, needle: &str| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.trim_matches(|c| matches!(c, '\u{202f}' | '\u{2066}' | '\u{2069}' | '\u{200b}')) == needle))
            .unwrap_or_else(|| panic!("{needle} shows in update-notes"))
            .rect
    };
    let web_rect = find_text(&rt, "https://example.com/update");
    rt.pointer_move(web_rect[0] + 12.0, web_rect[1] + web_rect[3] / 2.0);
    rt.pointer_down(web_rect[0] + 12.0, web_rect[1] + web_rect[3] / 2.0);
    rt.pointer_up(web_rect[0] + 12.0, web_rect[1] + web_rect[3] / 2.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.take_url_requests(), ["https://example.com/update"]);

    let file_rect = find_text(&rt, "file:///C:/Windows/calc.exe");
    rt.pointer_move(file_rect[0] + 12.0, file_rect[1] + file_rect[3] / 2.0);
    rt.pointer_down(file_rect[0] + 12.0, file_rect[1] + file_rect[3] / 2.0);
    rt.pointer_up(file_rect[0] + 12.0, file_rect[1] + file_rect[3] / 2.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.take_url_requests().is_empty(), "non-web link must not open");

    let long_rect = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref().is_some_and(|t| t.contains("very-long-unbroken")))
        .expect("long token shows")
        .rect;
    assert!(
        long_rect[2] <= notes_box[2] + 0.5 && long_rect[3] > 20.0,
        "long token wraps inside update-notes ({long_rect:?} in {notes_box:?})"
    );
}

#[test]
fn open_folders_in_tabs_requests_multi_folder_dialog_and_opens_subfolders_when_checked() {
    let root = std::env::temp_dir().join(format!("oe-open-folders-tabs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir_a = root.join("alpha");
    let dir_a_sub1 = dir_a.join("sub_1");
    let dir_a_sub2 = dir_a.join("sub_2");
    let dir_b = root.join("beta");
    std::fs::create_dir_all(&dir_a_sub1).unwrap();
    std::fs::create_dir_all(&dir_a_sub2).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("file.txt"), "x").unwrap();

    let mut s = crate::init();
    s.tabs[0].items.clear();
    s.tabs[0].active = None;
    let mut rt = rune::Runtime::new(s, view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);

    rt.update(|_, tx| open_folders_in_tabs(0, tx));
    let (kind, opts) = rt.file_dialog().expect("open_folders dialog is open");
    assert_eq!(kind, rune::FileDialogKind::Folder);
    assert_eq!(
        opts.checkboxes,
        vec![rune::FileDialogCheckbox {
            id: crate::batch_rename::CB_INCLUDE_SUBFOLDERS.into(),
            label: t!("dialog.include_subfolders").into(),
            checked: false,
        }]
    );

    rt.resolve_file_dialog_choice(Some(rune::FileDialogChoice::new(
        vec![dir_a.clone(), dir_b.clone()],
        None,
        vec![],
    )))
    .unwrap();
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        let locs: Vec<Location> = (0..s.tabs[0].items.len())
            .map(|i| s.tabs[0].location_of(&s.panes[0], i).clone())
            .collect();
        assert_eq!(locs, vec![Location::Local(dir_a.clone()), Location::Local(dir_b.clone())]);
        s.tabs[0].items.clear();
        s.tabs[0].active = None;
    });

    rt.update(|_, tx| open_folders_in_tabs(0, tx));
    rt.resolve_file_dialog_choice(Some(rune::FileDialogChoice::new(
        vec![dir_a.clone(), dir_b.clone()],
        None,
        vec![crate::batch_rename::CB_INCLUDE_SUBFOLDERS.into()],
    )))
    .unwrap();
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        let locs: Vec<Location> = (0..s.tabs[0].items.len())
            .map(|i| s.tabs[0].location_of(&s.panes[0], i).clone())
            .collect();
        assert_eq!(
            locs,
            vec![
                Location::Local(dir_a),
                Location::Local(dir_a_sub1),
                Location::Local(dir_a_sub2),
                Location::Local(dir_b),
            ]
        );
    });

    let _ = std::fs::remove_dir_all(&root);
}

use crate::model::Entry;

fn render_context_a11y(s: State, picker: bool) -> rune::rune_json::Value {
    let view_fn = if picker {
        |s: &State, _cx: &mut rune::Cx<State>| {
            let k = kit(false);
            let mut layer = Vec::new();
            let anchor = context(s, &k, true, &mut layer);
            let body = col().key("window").w_full().h_full().child(anchor);
            window_root(body, layer, k.c.page)
        }
    } else {
        |s: &State, _cx: &mut rune::Cx<State>| {
            let k = kit(false);
            let mut layer = Vec::new();
            let anchor = context(s, &k, false, &mut layer);
            let body = col().key("window").w_full().h_full().child(anchor);
            window_root(body, layer, k.c.page)
        }
    };
    let mut rt = rune::Runtime::new(s, view_fn, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.accessibility_json()
}

fn collect_menu_items(val: &rune::rune_json::Value, out: &mut Vec<(String, bool)>) {
    if val.get("role").and_then(|r| r.as_str()) == Some("menu-item") {
        let name = val.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
        let disabled = val
            .get("states")
            .and_then(|s| s.as_array())
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("disabled")));
        out.push((name, disabled));
    }
    if let Some(children) = val.get("children").and_then(|c| c.as_array()) {
        for child in children {
            collect_menu_items(child, out);
        }
    }
}

fn menu_items_for(s: State, picker: bool) -> Vec<(String, bool)> {
    let tree = render_context_a11y(s, picker);
    let mut items = Vec::new();
    collect_menu_items(&tree, &mut items);
    assert!(!items.is_empty(), "expected menu items in a11y tree: {tree}");
    items
}

#[test]
fn context_omits_open_in_new_tab_when_picker_is_true() {
    let root = std::env::temp_dir().join("openexplorer-ui-ctx-picker");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Folder")).unwrap();
    let entry = Entry {
        id: "Folder".into(),
        name: "Folder".into(),
        is_dir: true,
        size: None,
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };

    let mut s = crate::init();
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].set_entries(Ok(vec![entry.clone()]));
    s.panes[0].selected = ["Folder".to_string()].into();
    s.menu = Some((0, rune::PointerPress { x: 200.0, y: 200.0 }));
    let regular = menu_items_for(s, false);
    assert!(regular.iter().any(|(l, _)| l == Act::OpenInNewTab.label()));

    let mut s_pick = crate::init();
    s_pick.panes[layout::PICKER_PANE].go(Location::Local(root.clone()));
    s_pick.panes[layout::PICKER_PANE].set_entries(Ok(vec![entry]));
    s_pick.panes[layout::PICKER_PANE].selected = ["Folder".to_string()].into();
    s_pick.menu = Some((layout::PICKER_PANE, rune::PointerPress { x: 200.0, y: 200.0 }));
    let picker = menu_items_for(s_pick, true);
    assert!(!picker.iter().any(|(l, _)| l == Act::OpenInNewTab.label()));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn context_archive_supports_local_rar_7z_and_omits_cloud() {
    let root = std::env::temp_dir().join("openexplorer-ui-ctx-archive");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let file = |name: &str| Entry {
        id: name.into(),
        name: name.into(),
        is_dir: false,
        size: Some(10),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };

    for name in ["pack.rar", "pack.7z"] {
        let mut s = crate::init();
        s.panes[0].go(Location::Local(root.clone()));
        s.panes[0].set_entries(Ok(vec![file(name)]));
        s.panes[0].selected = [name.to_string()].into();
        actions::open_context_menu(&mut s, 0, rune::PointerPress { x: 200.0, y: 200.0 });
        s.menu_sub = Some(ContextSub::Extract);
        let items = menu_items_for(s, false);
        assert!(items.iter().any(|(l, dis)| l == t!("actions.extract") && !dis));
        let extract_here = items.iter().find(|(l, _)| l == Act::ExtractHere.label()).expect("ExtractHere shown");
        assert!(!extract_here.1, "{name} should enable ExtractHere locally");
        let extract_to = items.iter().find(|(l, _)| l.contains("pack")).expect("ExtractToFolder shown");
        assert!(!extract_to.1, "{name} should enable ExtractToFolder locally");
        assert!(items.iter().any(|(l, dis)| l == Act::CompressToZip.label() && !dis));
    }

    let mut s_zip = crate::init();
    s_zip.panes[0].go(Location::Local(root.clone()));
    s_zip.panes[0].set_entries(Ok(vec![file("archive.zip")]));
    s_zip.panes[0].selected = ["archive.zip".to_string()].into();
    actions::open_context_menu(&mut s_zip, 0, rune::PointerPress { x: 200.0, y: 200.0 });
    s_zip.menu_sub = Some(ContextSub::Extract);
    let zip_items = menu_items_for(s_zip, false);
    assert!(zip_items.iter().any(|(l, dis)| l == Act::ExtractHere.label() && !dis));
    assert!(!zip_items.iter().any(|(l, _)| l == Act::CompressToZip.label()));

    // Cloud panes omit local-only Extract/Compress actions.
    let mut s_cloud = crate::init();
    s_cloud.panes[0].go(Location::drive("a@b", Space::MyDrive));
    s_cloud.panes[0].set_entries(Ok(vec![file("archive.zip")]));
    s_cloud.panes[0].selected = ["archive.zip".to_string()].into();
    actions::open_context_menu(&mut s_cloud, 0, rune::PointerPress { x: 200.0, y: 200.0 });
    let cloud_items = menu_items_for(s_cloud, false);
    assert!(!cloud_items.iter().any(|(l, _)| l == t!("actions.extract")));
    assert!(!cloud_items.iter().any(|(l, _)| l == Act::ExtractHere.label()));
    assert!(!cloud_items.iter().any(|(l, _)| l == Act::CompressToZip.label()));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn context_mega_rubbish_subfolder_uses_trash_menu_without_editable_items() {
    let sv = openexplorer_remote::Server::mega("ana@exemplo.com");
    let rubbish_name = openexplorer_mega::Area::Rubbish.label().to_string();
    let loc = crate::servers::folder(&sv, vec![rubbish_name, "DeletedFolder".into()]);
    assert!(actions::in_any_trash(&loc));
    assert!(!actions::in_trash(&loc));

    let mut s = crate::init();
    s.servers.list.push(sv);
    s.panes[0].go(loc);
    s.panes[0].set_entries(Ok(vec![Entry {
        id: "item1".into(),
        name: "old.txt".into(),
        is_dir: false,
        size: Some(5),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    }]));
    s.panes[0].selected = ["item1".to_string()].into();
    s.menu = Some((0, rune::PointerPress { x: 200.0, y: 200.0 }));
    let items = menu_items_for(s, false);
    assert!(items.iter().any(|(l, _)| l == Act::CopyPath.label()));
    assert!(items.iter().any(|(l, _)| l == Act::Properties.label()));
    assert!(!items.iter().any(|(l, _)| l == Act::Copy.label()));
    assert!(!items.iter().any(|(l, _)| l == Act::Rename.label()));
    assert!(!items.iter().any(|(l, _)| l == Act::Restore.label()));
    assert!(!items.iter().any(|(l, _)| l == Act::EmptyTrash.label()));
}

#[test]
fn context_empty_space_includes_copy_path_enabled_when_addressable() {
    let root = std::env::temp_dir().join("openexplorer-ui-ctx-empty");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let mut s_local = crate::init();
    s_local.panes[0].go(Location::Local(root.clone()));
    s_local.panes[0].set_entries(Ok(Vec::new()));
    s_local.panes[0].selected.clear();
    s_local.menu = Some((0, rune::PointerPress { x: 200.0, y: 200.0 }));
    let local_items = menu_items_for(s_local, false);
    assert!(local_items.iter().any(|(l, dis)| l == Act::CopyPath.label() && !dis));

    let mut s_comp = crate::init();
    s_comp.panes[0].go(Location::Computer);
    s_comp.panes[0].set_entries(Ok(Vec::new()));
    s_comp.panes[0].selected.clear();
    s_comp.menu = Some((0, rune::PointerPress { x: 200.0, y: 200.0 }));
    let comp_items = menu_items_for(s_comp, false);
    assert!(comp_items.iter().any(|(l, dis)| l == Act::CopyPath.label() && *dis));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn normalize_entries_strips_leading_trailing_and_consecutive_separators() {
    let out = normalize_entries(vec![
        MenuEntry::Separator,
        MenuEntry::Separator,
        MenuEntry::item(MenuItem::new("A")),
        MenuEntry::Separator,
        MenuEntry::Separator,
        MenuEntry::item(MenuItem::new("B")),
        MenuEntry::Separator,
    ]);
    assert_eq!(out.len(), 3);
    assert!(matches!(out[0], MenuEntry::Item(_)));
    assert!(matches!(out[1], MenuEntry::Separator));
    assert!(matches!(out[2], MenuEntry::Item(_)));
    assert!(normalize_entries(vec![MenuEntry::Separator, MenuEntry::Separator]).is_empty());
}

#[test]
fn context_menu_honors_style_target_separation_and_modular_toggles() {
    let root = std::env::temp_dir().join("openexplorer-ui-ctx-modular");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let long_zip = "very-long-archive-name-exceeding-twenty-eight-characters.zip";
    let file = Entry {
        id: long_zip.into(),
        name: long_zip.into(),
        is_dir: false,
        size: Some(22),
        modified: None,
        target: None,
        mime: Some("application/zip".into()),
        md5: None,
        starred: false,
        drive_origin: None,
    };

    // 1) Compact (default): top icon bar (no Cut/Copy/Delete menu-items), hides Compare when no pair,
    //    hides New on items by default, truncates long archive stem in Extract › submenu.
    let mut s_compact = crate::init();
    s_compact.panes[0].go(Location::Local(root.clone()));
    s_compact.panes[0].set_entries(Ok(vec![file.clone()]));
    s_compact.panes[0].selected = [long_zip.to_string()].into();
    actions::open_context_menu(&mut s_compact, 0, rune::PointerPress { x: 200.0, y: 200.0 });
    s_compact.menu_sub = Some(ContextSub::Extract);
    let compact_items = menu_items_for(s_compact, false);
    assert!(!compact_items.iter().any(|(l, _)| l == Act::Cut.label()));
    assert!(!compact_items.iter().any(|(l, _)| l == Act::Copy.label()));
    assert!(!compact_items.iter().any(|(l, _)| l == Act::Compare.label()));
    assert!(!compact_items.iter().any(|(l, _)| l == t!("ui.new")));
    assert!(compact_items.iter().any(|(l, _)| l == Act::CustomizeMenu.label()));
    let extract_to = compact_items
        .iter()
        .find(|(l, _)| l.contains('…') && l.contains("very-long-archive-name"))
        .expect("truncated Extract to folder item");
    assert!(!extract_to.0.contains("characters"), "stem should be truncated: {}", extract_to.0);

    // 2) Classic: Cut / Copy / Rename / Delete appear as standard menu items, Paste omitted on files.
    let mut s_classic = crate::init();
    s_classic.settings.context_menu.style = crate::settings::ContextMenuStyle::Classic;
    s_classic.panes[0].go(Location::Local(root.clone()));
    s_classic.panes[0].set_entries(Ok(vec![file.clone()]));
    s_classic.panes[0].selected = [long_zip.to_string()].into();
    actions::open_context_menu(&mut s_classic, 0, rune::PointerPress { x: 200.0, y: 200.0 });
    let classic_items = menu_items_for(s_classic, false);
    assert!(classic_items.iter().any(|(l, _)| l == Act::Cut.label()));
    assert!(classic_items.iter().any(|(l, _)| l == Act::Copy.label()));
    assert!(classic_items.iter().any(|(l, _)| l == Act::Rename.label()));
    assert!(classic_items.iter().any(|(l, _)| l == Act::Delete.label()));
    assert!(!classic_items.iter().any(|(l, _)| l == Act::Paste.label()));

    // 3) Modular toggles hide disabled sections cleanly.
    let mut s_min = crate::init();
    s_min.settings.context_menu = crate::settings::ContextMenuConfig {
        show_new: false,
        show_duplicate: false,
        show_copy_path: false,
        show_archives: false,
        show_sort: false,
        show_refresh: false,
        show_selection_tools: false,
        show_terminal: false,
        show_reveal: false,
        show_properties: false,
        ..Default::default()
    };
    s_min.panes[0].go(Location::Local(root.clone()));
    s_min.panes[0].set_entries(Ok(vec![file]));
    s_min.panes[0].selected.clear();
    actions::open_context_menu(&mut s_min, 0, rune::PointerPress { x: 200.0, y: 200.0 });
    let min_empty = menu_items_for(s_min, false);
    assert!(!min_empty.iter().any(|(l, _)| l == t!("ui.new")));
    assert!(!min_empty.iter().any(|(l, _)| l == t!("ui.sort_by")));
    assert!(!min_empty.iter().any(|(l, _)| l == Act::CopyPath.label()));
    assert!(!min_empty.iter().any(|(l, _)| l == Act::Properties.label()));
    assert!(!min_empty.iter().any(|(l, _)| l == Act::Cut.label()));
    assert!(!min_empty.iter().any(|(l, _)| l == Act::Delete.label()));
    assert!(min_empty.iter().any(|(l, _)| l == Act::CustomizeMenu.label()));

    let _ = std::fs::remove_dir_all(&root);
}
