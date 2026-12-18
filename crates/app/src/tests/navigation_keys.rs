use super::*;

/// The mouse's side buttons step through a pane's history as Voltar and Avançar do; the
/// wheel's press is left alone.
#[test]
fn side_buttons_go_back_and_forward() {
    let mut s = init();
    let start = s.panes[1].loc.clone();
    let there = Location::Mock(vec!["Documentos".into()]);
    navigate(&mut s, 1, there.clone());
    s.active = 0;
    assert!(side_button(&mut s, 1, rune::PointerButton::Back));
    assert_eq!((&s.panes[1].loc, s.active), (&start, 1));
    assert!(side_button(&mut s, 1, rune::PointerButton::Forward));
    assert_eq!(s.panes[1].loc, there);
    assert!(!side_button(&mut s, 1, rune::PointerButton::Middle));
    assert_eq!(s.panes[1].loc, there);
    // Over the transfer queue or the toolbar: the active pane; not while Contas shows.
    s.main_tab = MainTab::Accounts;
    assert!(!side_button_in_window(&mut s, rune::PointerButton::Back));
    s.main_tab = MainTab::Explore;
    assert!(side_button_in_window(&mut s, rune::PointerButton::Back));
    assert_eq!(s.panes[1].loc, start);
    // The keyboard's own Voltar and Avançar keys do the same.
    let mut tx = Tx::default();
    assert!(key(&mut s, 1, &KeyEvent { key: Key::BrowserForward, mods: Mods::default() }, &mut tx));
    assert_eq!(s.panes[1].loc, there);
    assert!(browser_key_in_window(&mut s, &Key::BrowserBack, &tx));
    assert_eq!(s.panes[1].loc, start);
    assert!(!browser_key_in_window(&mut s, &Key::Escape, &tx));
}

/// Alt+F4 is the window's close, not F4's address edit: Rune hands the keys to the pane
/// before it closes the window.
#[test]
fn alt_f4_is_left_to_the_window() {
    let mut s = init();
    let mut tx = Tx::default();
    let alt_f4 = KeyEvent { key: Key::Function(4), mods: Mods { alt: true, ..Mods::default() } };
    assert!(!key(&mut s, 0, &alt_f4, &mut tx), "the pane took Alt+F4");
}

/// Ctrl+T (and New tab) opens a new tab on the folder in view in both standard mode and file
/// explorer mode, keeping the old tab on it too; from a search, or on the "+" picker, it opens
/// or stays on the picker.
#[test]
fn new_tab_opens_the_folder_in_view() {
    let mut s = init();
    let ctrl_t = KeyEvent { key: Key::Command('t'), mods: Mods { ctrl: true, ..Mods::default() } };
    let mut tx = Tx::default();
    let downloads = Location::Mock(vec!["Downloads".into()]);
    navigate(&mut s, 0, downloads.clone());
    let (before, was) = (s.tabs[0].items.len(), s.tabs[0].active.expect("a tab"));
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(!s.tabs[0].is_picker(), "standard mode duplicates the folder in view");
    assert_eq!((s.tabs[0].items.len(), s.tabs[0].active), (before + 1, Some(before)));
    assert_eq!(s.panes[0].loc, downloads);
    assert_eq!(s.tabs[0].items[was].pane.as_ref().map(|p| &p.loc), Some(&downloads));

    s.settings.explorer_mode = true;
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(!s.tabs[0].is_picker());
    assert_eq!((s.tabs[0].items.len(), s.tabs[0].active), (before + 2, Some(before + 1)));
    assert_eq!(s.panes[0].loc, downloads);
    assert_eq!(s.tabs[0].items[before].pane.as_ref().map(|p| &p.loc), Some(&downloads));

    // A search's results are no folder to open again: the picker asks.
    s.panes[0].loc = Location::Found(Box::new(model::Found { text: "x".into(), within: None, place: String::new() }));
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(s.tabs[0].is_picker());
    assert_eq!(s.tabs[0].items.len(), before + 2);
    // On the picker it stays the picker, adding no tab.
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(s.tabs[0].is_picker());
    assert_eq!(s.tabs[0].items.len(), before + 2);

    // A search across every Drive account asks too.
    tabs::cancel_picker(&mut s, 0);
    s.panes[0].loc = Location::DriveSearch(Box::new(model::DriveSearch { text: "fotos".into() }));
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(s.tabs[0].is_picker());

    // A Drive search asks too, but a folder opened from its results opens again.
    let found = |path: Vec<(String, String)>| Location::Drive {
        email: "a@b.c".into(),
        space: Space::Search(Box::new(model::Search { text: "fotos".into(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() })),
        path,
    };
    tabs::cancel_picker(&mut s, 0);
    s.panes[0].loc = found(Vec::new());
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(s.tabs[0].is_picker());
    tabs::cancel_picker(&mut s, 0);
    let folder = found(vec![("id1".into(), "Fotos 2024".into())]);
    s.panes[0].loc = folder.clone();
    assert!(key(&mut s, 0, &ctrl_t, &mut tx));
    assert!(!s.tabs[0].is_picker());
    assert_eq!((s.tabs[0].items.len(), &s.panes[0].loc), (before + 3, &folder));
}

/// A click on a tab, on its close button or on "+" gives that pane the keys: Ctrl+T, Ctrl+W
/// and Esc work at once, with no click in the list first. Tabs take no focus themselves.
#[test]
fn a_click_on_a_tab_gives_the_pane_the_keys() {
    let mut s = init();
    tabs::open_new_tab(&mut s, 0, Location::Mock(vec!["B".into()]));
    tabs::open_new_tab(&mut s, 0, Location::Mock(vec!["C".into()]));
    let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    };
    let focused = |rt: &mut rune::Runtime<State>| {
        let mut on = None;
        rt.update(|_, tx| on = tx.focused().map(str::to_string));
        on
    };
    // The focus starts on the other pane before each click, so only the click can bring it.
    let away_from = |rt: &mut rune::Runtime<State>, p: usize| {
        rt.update(|_, tx| tx.focus(pane_key(1 - p), true));
        frames(rt);
        assert_eq!(focused(rt), Some(pane_key(1 - p)));
    };
    let ids = |rt: &rune::Runtime<State>, p: usize| rt.state.tabs[p].items.iter().map(|t| t.id).collect::<Vec<_>>();
    let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() };
    let chord = |c| KeyEvent { key: Key::Command(c), mods: ctrl };
    frames(&mut rt);
    assert_eq!(ids(&rt, 0).len(), 3);

    // A tab: it shows, and Ctrl+T duplicates that tab's folder.
    let tab0_loc = rt.state.tabs[0].location_of(&rt.state.panes[0], 0).clone();
    away_from(&mut rt, 0);
    rt.click(&format!("tab-sel-0-{}", ids(&rt, 0)[0]));
    frames(&mut rt);
    assert_eq!(rt.state.tabs[0].active, Some(0));
    assert_eq!(focused(&mut rt), Some(pane_key(0)));
    rt.key(chord('t'));
    frames(&mut rt);
    assert!(!rt.state.tabs[0].is_picker(), "Ctrl+T after a click on a tab");
    assert_eq!(ids(&rt, 0).len(), 4);
    assert_eq!(rt.state.tabs[0].active, Some(3));
    assert_eq!(rt.state.panes[0].loc, tab0_loc);

    // Ctrl+W closes the duplicate tab; a click on a tab again, and Ctrl+W closes just that one.
    rt.key(chord('w'));
    frames(&mut rt);
    assert_eq!(ids(&rt, 0).len(), 3);
    away_from(&mut rt, 0);
    let clicked = ids(&rt, 0)[1];
    rt.click(&format!("tab-sel-0-{clicked}"));
    frames(&mut rt);
    assert_eq!(focused(&mut rt), Some(pane_key(0)));
    rt.key(chord('w'));
    frames(&mut rt);
    assert_eq!(ids(&rt, 0).len(), 2, "Ctrl+W after a click on a tab closes one");
    assert!(!ids(&rt, 0).contains(&clicked), "the one clicked");
    assert!(!rt.state.tabs[0].is_picker());

    // "+": duplicates the active tab's folder with the keys on the pane, and Ctrl+W closes it.
    let before_count = ids(&rt, 0).len();
    let active_loc = rt.state.panes[0].loc.clone();
    away_from(&mut rt, 0);
    rt.click("tab-plus-0");
    frames(&mut rt);
    assert!(!rt.state.tabs[0].is_picker());
    assert_eq!(ids(&rt, 0).len(), before_count + 1);
    assert_eq!(rt.state.panes[0].loc, active_loc);
    assert_eq!(focused(&mut rt), Some(pane_key(0)));
    rt.key(chord('w'));
    frames(&mut rt);
    assert_eq!(ids(&rt, 0).len(), before_count);

    // A tab's close button.
    away_from(&mut rt, 0);
    rt.click(&format!("tab-close-0-{}", ids(&rt, 0)[0]));
    frames(&mut rt);
    assert_eq!(ids(&rt, 0).len(), 1);
    assert_eq!(focused(&mut rt), Some(pane_key(0)));
    // The last one's, which is the one shown: the pane turns to "+", keys still on it.
    away_from(&mut rt, 0);
    rt.click(&format!("tab-close-0-{}", ids(&rt, 0)[0]));
    frames(&mut rt);
    assert!(ids(&rt, 0).is_empty() && rt.state.tabs[0].is_picker());
    assert_eq!(focused(&mut rt), Some(pane_key(0)));
    // "+" again while the picker shows: keeps the picker and gives pane-0 the keys.
    away_from(&mut rt, 0);
    rt.click("tab-plus-0");
    frames(&mut rt);
    assert!(rt.state.tabs[0].is_picker());
    assert_eq!(focused(&mut rt), Some(pane_key(0)));

    // A tab of the other pane gives that pane the keys and makes it the active one.
    away_from(&mut rt, 1);
    assert_eq!(rt.state.active, 0);
    rt.click(&format!("tab-sel-1-{}", ids(&rt, 1)[0]));
    frames(&mut rt);
    assert_eq!(focused(&mut rt), Some(pane_key(1)));
    assert_eq!(rt.state.active, 1);
}

/// Shift+F10 and the Menu key open the list's context menu: on the folder at the top of
/// the rows with nothing selected, else under the cursor's row. F10 alone, or with Ctrl,
/// doesn't.
#[test]
fn the_keyboard_opens_the_context_menu() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.panes[1].set_entries(Ok(entries(0, 50)));
    s.panes[1].selected.clear();
    let h = lasso::HEADER_H + 10.0 * ROW_H;
    s.views[1].rect = [400.0, 100.0, 600.0, h];
    s.views[1].scroll.set(lasso::Scroll { x: 0.0, y: 0.0, max_x: 0.0, max_y: 40.0 * ROW_H + 2.0 * ROW_H, h, w: 400.0 });
    let mut tx = Tx::default();
    let ev = |key, mods| KeyEvent { key, mods };
    let shift = Mods { shift: true, ..Mods::default() };
    assert!(!key(&mut s, 1, &ev(Key::Function(10), Mods::default()), &mut tx));
    assert!(!key(&mut s, 1, &ev(Key::ContextMenu, Mods { cmd: true, ..Mods::default() }), &mut tx));
    assert!(s.menu.is_none());
    let top = 100.0 + lasso::HEADER_H;
    s.active = 0;
    assert!(key(&mut s, 1, &ev(Key::Function(10), shift), &mut tx));
    assert_eq!(s.menu, Some((1, rune::PointerPress { x: 424.0, y: top })));
    assert_eq!(s.active, 1);
    s.menu = None;
    click(&mut s, 1, "f2", Mods::default());
    click(&mut s, 1, "f4", Mods { cmd: true, ..Mods::default() });
    assert!(key(&mut s, 1, &ev(Key::ContextMenu, Mods::default()), &mut tx));
    assert_eq!(s.menu, Some((1, rune::PointerPress { x: 424.0, y: top + 5.0 * ROW_H })));
    // The cursor left the selection: the menu goes under the first selected row.
    s.panes[1].cursor = Some("f9".into());
    assert!(key(&mut s, 1, &ev(Key::ContextMenu, Mods::default()), &mut tx));
    assert_eq!(s.menu, Some((1, rune::PointerPress { x: 424.0, y: top + 3.0 * ROW_H })));
}

/// Explorer's tab keys, wherever the focus is (the window takes them first): Ctrl+Tab and
/// Ctrl+Shift+Tab go round the active pane's tabs (from the "+" picker to the first or the
/// last), Ctrl+1 to Ctrl+9 to that tab, one that isn't there nothing. Not with a dialog over
/// the panes, nor in Contas.
#[test]
fn ctrl_tab_and_ctrl_number_go_through_the_tabs() {
    let mut s = init();
    let first = s.panes[1].loc.clone();
    let (one, two) = (Location::Mock(vec!["1".into()]), Location::Mock(vec!["2".into()]));
    tabs::open_new_tab(&mut s, 1, one.clone());
    tabs::open_new_tab(&mut s, 1, two.clone());
    let ctrl = Mods { ctrl: true, cmd: !cfg!(target_os = "macos"), ..Mods::default() };
    let ctrl_shift = Mods { shift: true, ..ctrl };
    let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    let mut tx = Tx::default();
    let mut press = |s: &mut State, key: Key, mods: Mods| assert!(main_key_capture(s, &KeyEvent { key, mods }, &mut tx));
    let shown = |s: &State| (s.tabs[1].active, s.panes[1].loc.clone());
    assert_eq!(s.active, 1);
    press(&mut s, Key::Tab, ctrl);
    assert_eq!(shown(&s), (Some(0), first.clone()), "round from the last to the first");
    press(&mut s, Key::Tab, ctrl_shift);
    assert_eq!(shown(&s), (Some(2), two.clone()), "and back");
    press(&mut s, Key::Tab, ctrl_shift);
    assert_eq!(shown(&s), (Some(1), one.clone()));
    press(&mut s, Key::Command('3'), cmd);
    assert_eq!(shown(&s), (Some(2), two.clone()));
    press(&mut s, Key::Command('1'), cmd);
    assert_eq!(shown(&s), (Some(0), first.clone()));
    press(&mut s, Key::Command('9'), cmd);
    assert_eq!(shown(&s), (Some(0), first.clone()), "no ninth tab");
    // A name typed in place that can't be taken (empty) keeps its field, and the tab stays.
    let renamed = Entry { id: "x".into(), name: "x".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.renaming = Some((1, renamed));
    s.name_edit = rune::TextEdit::new("");
    press(&mut s, Key::Tab, ctrl);
    assert_eq!((shown(&s), s.renaming.is_some()), ((Some(0), first.clone()), true));
    s.renaming = None;
    tabs::open_picker(&mut s, 1);
    press(&mut s, Key::Tab, ctrl_shift);
    assert_eq!(shown(&s), (Some(2), two.clone()), "from the picker back to the last");
    tabs::open_picker(&mut s, 1);
    press(&mut s, Key::Tab, ctrl);
    assert_eq!(shown(&s), (Some(0), first.clone()), "from the picker on to the first");
    // Not under a dialog, nor in Contas; the other pane's tabs stay as they were.
    let mut tx = Tx::default();
    let ctrl_tab = KeyEvent { key: Key::Tab, mods: ctrl };
    s.dialog = Some(actions::Dialog::Purge { loc: first.clone(), items: Vec::new() });
    assert!(!main_key_capture(&mut s, &ctrl_tab, &mut tx));
    s.dialog = None;
    s.main_tab = MainTab::Accounts;
    assert!(!main_key_capture(&mut s, &ctrl_tab, &mut tx));
    s.main_tab = MainTab::Explore;
    // Nor under a menu or the quit question: what they do would land on another tab.
    let at = rune::PointerPress { x: 400.0, y: 240.0 };
    let covers: [fn(&mut State, rune::PointerPress); 7] = [
        |s, at| s.menu = Some((1, at)),
        |s, at| s.tree_menu = tree::node_of(s, &s.panes[1].loc.clone()).map(|node| (1, node, true, false, at)),
        |s, at| s.address_menu = Some((1, at)),
        |s, at| s.address_field_menu = Some((1, at)),
        |s, _| s.quit_asked = true,
        // A tab's menu, and its name being typed.
        |s, at| s.tab_menu = Some((0, 1, at)),
        |s, _| s.tab_rename = Some((0, 1, rune::TextEdit::new("Nome"))),
    ];
    for cover in covers {
        cover(&mut s, at);
        assert!(!main_key_capture(&mut s, &ctrl_tab, &mut tx));
        (s.menu, s.tree_menu, s.address_menu, s.address_field_menu, s.quit_asked) = (None, None, None, None, false);
        (s.tab_menu, s.tab_rename) = (None, None);
    }
    assert_eq!((shown(&s), s.tabs[0].items.len()), ((Some(0), first), 1));
}

/// The pane's keys with the focus outside the pane (a toolbar button, nothing), as in
/// Explorer: Ctrl+W closes the tab, Ctrl+T opens one, Ctrl+L, F4 and Alt+D the address,
/// Alt+Left goes back. A focused text field keeps what it types or moves with, the address
/// its half-typed text, and a name typed in place every key. Not under the queue's menu.
#[test]
fn the_pane_keys_work_with_the_focus_outside_the_pane() {
    let mut s = init();
    let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };
    let alt_gr = Mods { alt: true, ..cmd };
    let mut tx = Tx::default();
    let ev = |key: Key, mods: Mods| KeyEvent { key, mods };
    let (x, ab) = (Location::Mock(vec!["X".into()]), Location::Mock(vec!["A".into(), "B".into()]));
    navigate(&mut s, 1, x.clone());
    tabs::open_new_tab(&mut s, 1, ab.clone());
    assert_eq!((s.tabs[1].items.len(), s.active), (2, 1));
    assert!(main_key_capture(&mut s, &ev(Key::Command('w'), cmd), &mut tx));
    assert_eq!((s.tabs[1].items.len(), s.panes[1].loc.clone()), (1, x.clone()), "Ctrl+W closed the new tab");
    // Ctrl+Shift+T opens it again, where it was; Ctrl+W closes it once more.
    assert!(main_key_capture(&mut s, &ev(Key::Command('t'), Mods { shift: true, ..cmd }), &mut tx));
    assert_eq!((s.tabs[1].items.len(), s.tabs[1].active, s.panes[1].loc.clone()), (2, Some(1), ab.clone()), "Ctrl+Shift+T reopened it");
    assert!(main_key_capture(&mut s, &ev(Key::Command('w'), cmd), &mut tx));
    assert!(main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
    assert_eq!((s.tabs[1].items.len(), s.tabs[1].is_picker(), s.panes[1].loc.clone()), (2, false, x.clone()), "Ctrl+T duplicated the active tab");
    assert!(main_key_capture(&mut s, &ev(Key::Command('w'), cmd), &mut tx));
    assert_eq!(s.tabs[1].items.len(), 1);
    // Reload and the search box (which a mock folder has none of: a disk's here).
    for reload in [ev(Key::Function(5), Mods::default()), ev(Key::Command('r'), cmd)] {
        assert!(main_key_capture(&mut s, &reload, &mut tx), "{reload:?}");
    }
    s.panes[1].go(Location::Local(std::env::temp_dir()));
    for search in [ev(Key::Command('f'), cmd), ev(Key::Command('e'), cmd), ev(Key::Function(3), Mods::default())] {
        assert!(main_key_capture(&mut s, &search, &mut tx), "{search:?}");
    }
    s.panes[1].go(x.clone());
    // The address, from nothing focused; once open (and so focused), it keeps what was typed.
    let opens = [ev(Key::Command('l'), cmd), ev(Key::Function(4), Mods::default()), ev(Key::Text("d".into()), alt)];
    for open in &opens {
        s.address[1] = None;
        assert!(main_key_capture(&mut s, open, &mut tx), "{open:?}");
        assert!(s.address[1].is_some(), "{open:?} opens the address");
    }
    // Alt+F4 closes the window: the address stays shut.
    s.address[1] = None;
    assert!(!main_key_capture(&mut s, &ev(Key::Function(4), alt), &mut tx));
    assert!(s.address[1].is_none(), "Alt+F4");
    s.address[1] = Some(rune::TextEdit::new("C:\\half typ".to_string()));
    for open in &opens {
        assert!(!pane_keys_anywhere(&mut s, 1, open, &mut tx, true), "{open:?}");
        assert_eq!(s.address[1].as_ref().map(|a| a.text.as_str()), Some("C:\\half typ"), "{open:?} keeps the text");
    }
    s.address[1] = None;
    // Alt+Left goes back, but not from a text field (Option+Left moves by word on macOS);
    // Ctrl+Alt is AltGr, typing.
    navigate(&mut s, 1, ab.clone());
    assert!(!pane_keys_anywhere(&mut s, 1, &ev(Key::Left, alt), &mut tx, true));
    assert!(!pane_keys_anywhere(&mut s, 1, &ev(Key::Command('t'), alt_gr), &mut tx, false));
    assert_eq!((s.tabs[1].items.len(), s.panes[1].loc.clone(), s.tabs[1].is_picker()), (1, ab.clone(), false));
    assert!(main_key_capture(&mut s, &ev(Key::Left, alt), &mut tx));
    assert_eq!(s.panes[1].loc, x, "Alt+Left went back");
    // A name typed in place keeps every key while its field has the focus.
    let renamed = Entry { id: "x".into(), name: "x".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.renaming = Some((1, renamed));
    s.name_edit = rune::TextEdit::new("");
    assert!(!pane_keys_anywhere(&mut s, 1, &ev(Key::Command('t'), cmd), &mut tx, true));
    assert_eq!(s.tabs[1].items.len(), 1);
    // Elsewhere, Ctrl+T keeps a name that can't be taken (empty) and its field, as a click does.
    assert!(main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
    assert_eq!((s.renaming.is_some(), s.tabs[1].items.len(), s.tabs[1].is_picker()), (true, 1, false));
    s.renaming = None;
    // Not under the queue's menu, nor the title bar's ⋯: what they do would land on another tab.
    s.transfer_menu = Some((None, rune::PointerPress { x: 400.0, y: 700.0 }));
    assert!(!main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
    assert_eq!(s.tabs[1].items.len(), 1);
    s.transfer_menu = None;
    s.more_menu_open = true;
    assert!(!main_key_capture(&mut s, &ev(Key::Command('t'), cmd), &mut tx));
    s.more_menu_open = false;
    assert_eq!((s.tabs[1].items.len(), s.tabs[1].is_picker()), (1, false));
    assert_eq!(s.tabs[0].items.len(), 1, "the other pane's tabs stay");
}

/// Ctrl+T goes to the pane the focus is in, not only the active one: with the left pane
/// active, a click on the right pane's Atualizar (no focus of its own: the pane's card gets
/// it) or on the empty part of its tabs' strip opens the new tab on the right.
#[test]
fn the_pane_keys_go_to_the_pane_the_focus_is_in() {
    let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    let ctrl_t = KeyEvent { key: Key::Command('t'), mods: cmd };
    for target in ["reload-1", "tab-trail-1"] {
        let mut s = init();
        for p in 0..2 {
            navigate(&mut s, p, Location::Mock(vec!["A".into()]));
        }
        s.active = 0;
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let (x, y) = rt.find(target).unwrap_or_else(|| panic!("no {target}"));
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        assert!(rt.update_if(|s, tx| main_key_capture(s, &ctrl_t, tx)), "{target}");
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| {
            assert_eq!((s.tabs[0].items.len(), s.tabs[1].items.len()), (1, 2), "{target}");
            assert_eq!(s.panes[1].loc, Location::Mock(vec!["A".into()]), "{target}");
        });
    }
}

/// Alt+Up goes up a folder and Backspace back, as in Explorer; Ctrl+Shift+1 to 6 pick the view.
#[test]
fn alt_up_goes_up_backspace_goes_back_and_ctrl_shift_numbers_pick_the_view() {
    let mut s = init();
    navigate(&mut s, 1, Location::Mock(vec!["X".into()]));
    navigate(&mut s, 1, Location::Mock(vec!["A".into(), "B".into()]));
    let mut tx = Tx::default();
    let alt = Mods { alt: true, ..Mods::default() };
    assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Up, mods: alt }, &mut tx));
    assert_eq!(s.panes[1].loc, Location::Mock(vec!["A".into()]));
    assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Backspace, mods: Mods::default() }, &mut tx));
    assert_eq!(s.panes[1].loc, Location::Mock(vec!["A".into(), "B".into()]), "back where Alt+Up came from");
    assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Backspace, mods: Mods::default() }, &mut tx));
    assert_eq!(s.panes[1].loc, Location::Mock(vec!["X".into()]));
    // From the tree too.
    assert!(!tree::key(&mut s, 1, &KeyEvent { key: Key::Up, mods: alt }, &mut tx));
    // Ctrl+Shift+number, whatever the digit types with Shift: a script's key has no place,
    // so the digit stands for it.
    let cmd_shift = Mods { cmd: true, shift: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    for (digit, view) in [
        ('1', model::ViewMode::Grid(4)),
        ('2', model::ViewMode::Grid(2)),
        ('3', model::ViewMode::Grid(0)),
        ('5', model::ViewMode::List),
        ('6', model::ViewMode::Details),
        ('7', model::ViewMode::Details),
    ] {
        super::key(&mut s, 1, &KeyEvent { key: Key::Command(digit), mods: cmd_shift }, &mut tx);
        assert_eq!(s.panes[1].view_mode, view, "Ctrl+Shift+{digit}");
    }
}

/// Ctrl+D asks to send the selection to Lixeira as Del does; Shift+Del asks to delete it for
/// good, as in Explorer. From the tree, neither reaches the files beside it.
#[test]
fn ctrl_d_and_shift_delete_ask_as_explorer_does() {
    let mut s = init();
    let dir = std::env::temp_dir().join("openexplorer-shift-delete");
    s.panes[1].go(Location::Local(dir.clone()));
    let item = Entry { id: "a.txt".into(), name: "a.txt".into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.panes[1].set_entries(Ok(vec![item]));
    s.panes[1].selected = ["a.txt".to_string()].into();
    let mut tx = Tx::default();
    let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    let shift = Mods { shift: true, ..Mods::default() };
    assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Command('d'), mods: cmd }, &mut tx));
    assert!(matches!(&s.dialog, Some(actions::Dialog::Delete { items, .. }) if items.len() == 1), "Ctrl+D: to Lixeira");
    s.dialog = None;
    assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: shift }, &mut tx));
    assert!(matches!(&s.dialog, Some(actions::Dialog::Purge { loc, items }) if items.len() == 1 && *loc == Location::Local(dir.clone())), "Shift+Del: for good");
    s.dialog = None;
    assert!(super::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: Mods::default() }, &mut tx));
    assert!(matches!(&s.dialog, Some(actions::Dialog::Delete { .. })), "Del still to Lixeira");
    s.dialog = None;
    // Typing in the search box, neither reaches the files.
    s.search[1].focused = true;
    assert!(!super::key(&mut s, 1, &KeyEvent { key: Key::Command('d'), mods: cmd }, &mut tx));
    assert!(!super::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: shift }, &mut tx));
    assert!(s.dialog.is_none());
    s.search[1].focused = false;
    assert!(tree::key(&mut s, 1, &KeyEvent { key: Key::Command('d'), mods: cmd }, &mut tx));
    assert!(tree::key(&mut s, 1, &KeyEvent { key: Key::Delete, mods: shift }, &mut tx));
    assert!(s.dialog.is_none());
}

/// On screen: Ctrl+E and F3 take the keyboard to the search box, Ctrl+Shift+6 picks Details
/// by the key's place whatever Shift makes it type, and middle clicks open a folder of the
/// list or of the tree in a new tab behind the one in view, and close a tab.
#[test]
fn search_keys_view_keys_and_middle_clicks_on_screen() {
    let mut s = init();
    let photos = Entry { id: "Fotos".into(), name: "Fotos".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let notes = Entry { id: "notas.txt".into(), name: "notas.txt".into(), is_dir: false, size: Some(3), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let home = test_path("Casa");
    s.panes[1].go(Location::Local(home.clone()));
    s.panes[1].set_entries(Ok(vec![photos, notes]));
    let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(0.016);
        }
    };
    frames(&mut rt);
    let focus = |rt: &mut rune::Runtime<State>, key: String| {
        rt.update(|_, tx| tx.focus(key, false));
        frames(rt);
    };
    let focused = |rt: &mut rune::Runtime<State>| {
        let mut out = None;
        rt.update(|_, tx| out = tx.focused().map(str::to_string));
        out
    };
    let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    for ev in [KeyEvent { key: Key::Command('e'), mods: cmd }, KeyEvent { key: Key::Function(3), mods: Mods::default() }] {
        focus(&mut rt, pane_key(1));
        rt.key(ev.clone());
        frames(&mut rt);
        assert_eq!(focused(&mut rt), Some(ui::search_key(1)), "{ev:?}");
    }
    // Ctrl+Shift+6 types "^" on a US layout, a dead key on a Brazilian one: the place counts.
    focus(&mut rt, pane_key(1));
    rt.update(|s, _| s.panes[1].view_mode = model::ViewMode::List);
    rt.key_with(KeyEvent { key: Key::Command('^'), mods: Mods { shift: true, ..cmd } }, rune::PhysicalKeyCode::Digit6, Some('6'));
    frames(&mut rt);
    let mut view = None;
    rt.update(|s, _| view = Some(s.panes[1].view_mode));
    assert_eq!(view, Some(model::ViewMode::Details));

    let tabs_of = |rt: &mut rune::Runtime<State>| {
        let mut out = (0, None, Vec::new());
        rt.update(|s, _| out = (s.tabs[1].items.len(), s.tabs[1].active, (0..s.tabs[1].items.len()).map(|i| s.tabs[1].location_of(&s.panes[1], i).clone()).collect()));
        out
    };
    // The right pane's element keyed `key` (both trees key their rows alike).
    let middle = |rt: &mut rune::Runtime<State>, key: &str| {
        let r = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key) && e.rect[0] > 700.0).unwrap_or_else(|| panic!("{key}")).rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.button_down(x, y, rune::PointerButton::Middle);
        rt.button_up(x, y, rune::PointerButton::Middle);
        frames(rt);
    };
    // A folder of the list: a new tab behind; a file: nothing.
    middle(&mut rt, &row_key("Fotos"));
    assert_eq!(tabs_of(&mut rt), (2, Some(0), vec![Location::Local(home.clone()), Location::Local(home.join("Fotos"))]));
    middle(&mut rt, &row_key("notas.txt"));
    assert_eq!(tabs_of(&mut rt).0, 2);
    let mut shown = None;
    rt.update(|s, _| shown = Some(s.panes[1].loc.clone()));
    assert_eq!(shown, Some(Location::Local(home.clone())), "the tab in view stays");
    // A folder of the tree, whichever its row: the folder that row goes to.
    let tree_row = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref().is_some_and(|k| k.starts_with("t:") && !k.starts_with("t:sec:") && !k.starts_with("t:div:")) && e.rect[0] > 700.0).and_then(|e| e.key.clone()).expect("a row of the right pane's tree");
    let mut goes_to = None;
    rt.update(|s, _| {
        goes_to = tree::lines(s, 1).into_iter().find_map(|line| match &line {
            tree::Line::Node { node, .. } if format!("t:{}", line.key()) == tree_row => Some(node.to.clone()),
            _ => None,
        });
    });
    let goes_to = goes_to.flatten().map(|to| {
        let mut opened = None;
        rt.update(|s, _| opened = Some(encrypted::opened(s, to.clone())));
        opened.unwrap()
    });
    middle(&mut rt, &tree_row);
    let (n, active, locs) = tabs_of(&mut rt);
    match goes_to {
        Some(to) => assert_eq!((n, active, &locs[2]), (3, Some(0), &to), "{tree_row}"),
        None => assert_eq!((n, active), (2, Some(0)), "{tree_row} goes nowhere: no tab"),
    }
    // A middle click on a tab closes that tab.
    let ids = |rt: &mut rune::Runtime<State>| {
        let mut ids = Vec::new();
        rt.update(|s, _| ids = s.tabs[1].items.iter().map(|t| t.id).collect());
        ids
    };
    let before = ids(&mut rt);
    middle(&mut rt, &format!("tab-1-{}", before[1]));
    assert_eq!(ids(&mut rt), [before[0]].into_iter().chain(before[2..].iter().copied()).collect::<Vec<_>>());
}

/// Ctrl+N opens another window on the folder in view, as Explorer's does: a folder of this
/// computer goes along, a cloud's doesn't (the window opens where the app starts). Ctrl+Shift+N
/// is still New folder; Procurar pasta opens none.
#[test]
fn ctrl_n_opens_a_window_on_the_folder_in_view() {
    let mut s = init();
    let dir = test_path("Projetos");
    s.panes[1].go(Location::Local(dir.clone()));
    let opened = || OPENED_WINDOWS.with(|w| std::mem::take(&mut *w.borrow_mut()));
    let cmd = Mods { cmd: true, ctrl: !cfg!(target_os = "macos"), ..Mods::default() };
    let mut tx = Tx::default();
    s.active = 1;
    assert!(main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: cmd }, &mut tx));
    assert_eq!(opened(), [vec![std::ffi::OsString::from(NEW_WINDOW), dir.clone().into_os_string()]]);
    assert!(s.dialog.is_none(), "no New folder");
    s.panes[1].go(Location::Mock(vec!["Fotos".into()]));
    assert!(main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: cmd }, &mut tx));
    assert_eq!(opened(), [vec![std::ffi::OsString::from(NEW_WINDOW)]]);
    assert!(!main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: Mods { shift: true, ..cmd } }, &mut tx));
    assert!(opened().is_empty(), "Ctrl+Shift+N is left to New folder");
    // Procurar pasta opens none.
    s.active = PICKER_PANE;
    assert!(!main_key_capture(&mut s, &KeyEvent { key: Key::Command('n'), mods: cmd }, &mut tx));
    assert!(opened().is_empty());
}

/// The window Ctrl+N opened takes its folder off the command line, when it is one.
#[test]
fn a_new_windows_folder_comes_off_the_command_line() {
    let strings = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    let here = std::env::temp_dir();
    let here_s = here.to_string_lossy().into_owned();
    let missing = here.join("openexplorer-no-such-folder").to_string_lossy().into_owned();
    assert_eq!(take_new_window(strings(&["--scene", "x"])), (strings(&["--scene", "x"]), None));
    assert_eq!(take_new_window(strings(&[NEW_WINDOW, &here_s])), (Vec::new(), Some(Some(here.clone()))));
    assert_eq!(take_new_window(strings(&[NEW_WINDOW, &missing])), (Vec::new(), Some(None)), "not a folder: where the app starts");
    assert_eq!(take_new_window(strings(&[NEW_WINDOW, "--scroll-bars", "always"])), (strings(&["--scroll-bars", "always"]), Some(None)));
    assert_eq!(take_new_window(strings(&[NEW_WINDOW])), (Vec::new(), Some(None)));
}

/// A window opened by Ctrl+N shows its folder in every pane and keeps the first pane
/// active, one the layout always shows, so its keys don't act on a hidden one.
#[test]
fn a_new_window_opens_every_pane_on_its_folder_with_a_shown_pane_active() {
    let mut s = init();
    s.active = 0;
    let picker = s.panes[PICKER_PANE].loc.clone();
    let here = std::env::temp_dir();
    open_panes_on(&mut s, &here);
    assert_eq!(s.active, 0);
    for p in (0..MAX_PANES).filter(|&p| p != PICKER_PANE) {
        assert_eq!(s.panes[p].loc, Location::Local(here.clone()), "pane {p}");
    }
    assert_eq!(s.panes[PICKER_PANE].loc, picker);
}

#[test]
fn handle_open_url_validates_and_navigates_or_reports_localized_errors() {
    let dir = std::env::temp_dir().join(format!("oe-main-uri-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut s = init();
    s.main_tab = MainTab::Accounts;
    let mut tx = Tx::default();

    uri_scheme::handle_open_url(&mut s, "openexplorer://delete?path=C:/tmp", &mut tx);
    assert_eq!(s.status, t!("uri.invalid_link"));

    let missing = dir.join("missing-folder");
    uri_scheme::handle_open_url(&mut s, &format!("openexplorer://open?path={}", missing.display()), &mut tx);
    assert_eq!(s.main_tab, MainTab::Explore);
    assert_eq!(s.status, t!("uri.folder_not_found"));

    uri_scheme::handle_open_url(&mut s, &format!("openexplorer://open?path={}", dir.display()), &mut tx);
    assert_eq!(s.main_tab, MainTab::Explore);
    assert_eq!(s.panes[0].loc, Location::Local(dir.clone()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pane_tab_and_f6_traversal_visits_toolbar_and_address_bar() {
    let step_tab = |rt: &mut rune::Runtime<State>, shift: bool| -> String {
        rt.key(KeyEvent {
            key: Key::Tab,
            mods: Mods { shift, ..Mods::default() },
        });
        rt.frame(1.0 / 60.0);
        let mut focused = None;
        rt.update(|_, tx| focused = tx.focused().map(str::to_string));
        focused.expect("Tab/Shift+Tab must keep focus on a valid control (never None)")
    };

    // 1. Two-pane mode with tree hidden: Shift+Tab from pane-0 steps backward through
    // pane toolbar & address bar controls, and Tab steps forward back into pane-0, then pane-1.
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::Two;
    s.show_tree = [false; layout::MAX_PANES];
    let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|_, tx| tx.focus("pane-0", true));
    rt.frame(1.0 / 60.0);

    let mut visited_back = Vec::new();
    for _ in 0..16 {
        let f = step_tab(&mut rt, true);
        visited_back.push(f.clone());
        if f == "crumb-0-0" {
            break;
        }
    }
    assert!(visited_back.iter().any(|k| k == "view-mode-0"), "backward missed view-mode-0: {visited_back:?}");
    assert!(visited_back.iter().any(|k| k == "reload-0"), "backward missed reload-0: {visited_back:?}");
    assert!(visited_back.iter().any(|k| k == "address-edit-0"), "backward missed address-edit-0: {visited_back:?}");
    assert!(visited_back.iter().any(|k| k == "crumb-0-0"), "backward missed crumb-0-0: {visited_back:?}");

    let mut visited_fwd = Vec::new();
    for _ in 0..16 {
        let f = step_tab(&mut rt, false);
        visited_fwd.push(f.clone());
        if f == "pane-0" {
            break;
        }
    }
    assert!(visited_fwd.iter().any(|k| k == "address-edit-0"), "forward missed address-edit-0: {visited_fwd:?}");
    assert!(visited_fwd.iter().any(|k| k == "reload-0"), "forward missed reload-0: {visited_fwd:?}");
    assert_eq!(visited_fwd.last().map(String::as_str), Some("pane-0"), "forward did not return to pane-0: {visited_fwd:?}");

    let next_pane = step_tab(&mut rt, false);
    assert_eq!(next_pane, "pane-1", "Tab from pane-0 in 2-pane mode focuses pane-1");

    // F6 switches active pane between pane 1 and pane 0.
    rt.update(|s, tx| {
        assert!(main_key_capture(s, &KeyEvent::from(Key::Function(6)), tx));
        assert_eq!(s.active, 0);
    });
    rt.frame(1.0 / 60.0);
    let mut focused = None;
    rt.update(|_, tx| focused = tx.focused().map(str::to_string));
    assert_eq!(focused.as_deref(), Some("pane-0"));

    // 2. Tree visible (`show_tree = true`): Shift+Tab from pane-0 -> tree-scroll-0 -> toolbar/address,
    // and Tab from address bar reaches tree-scroll-0 then pane-0.
    rt.update(|s, tx| {
        s.show_tree[0] = true;
        tx.focus("pane-0", true);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(step_tab(&mut rt, true), ui::tree_key(0));
    assert_eq!(step_tab(&mut rt, false), "pane-0");

    let mut tree_visited_back = Vec::new();
    for _ in 0..16 {
        let f = step_tab(&mut rt, true);
        tree_visited_back.push(f.clone());
        if f == "address-edit-0" {
            break;
        }
    }
    assert!(tree_visited_back.contains(&ui::tree_key(0)), "tree key missing on Shift+Tab: {tree_visited_back:?}");
    assert!(tree_visited_back.contains(&"address-edit-0".to_string()), "address-edit-0 missing on Shift+Tab: {tree_visited_back:?}");

    let mut tree_visited_fwd = Vec::new();
    for _ in 0..16 {
        let f = step_tab(&mut rt, false);
        tree_visited_fwd.push(f.clone());
        if f == "pane-0" {
            break;
        }
    }
    assert!(tree_visited_fwd.contains(&ui::tree_key(0)), "tree key missing on Tab: {tree_visited_fwd:?}");
    assert_eq!(tree_visited_fwd.last().map(String::as_str), Some("pane-0"));
}

#[test]
fn shortcuts_dispatch_copy_path_new_file_and_duplicate() {
    let root = std::env::temp_dir().join("openexplorer-main-shortcuts");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("draft.txt");
    std::fs::write(&file, b"abc").unwrap();

    let mut s = init();
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].set_entries(Ok(vec![Entry {
        id: "draft.txt".into(),
        name: "draft.txt".into(),
        is_dir: false,
        size: Some(3),
        modified: None,
        target: None,
        mime: Some("text/plain".into()),
        md5: None,
        starred: false,
        drive_origin: None,
    }]));
    s.panes[0].selected = ["draft.txt".to_string()].into();
    s.panes[0].cursor = Some("draft.txt".to_string());

    let mut tx = Tx::default();
    let cmd_shift = Mods { ctrl: true, cmd: true, shift: true, ..Mods::default() };
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Command('c'), mods: cmd_shift }, &mut tx));
    assert!(s.clip.is_none(), "Ctrl+Shift+C must copy path, not pick up files for Ctrl+C");
    assert_eq!(s.status, openexplorer_i18n::tn!("actions.copied_paths", 1));

    let cmd_plain = Mods { ctrl: true, cmd: true, ..Mods::default() };
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Command('c'), mods: cmd_plain }, &mut tx));
    assert!(s.clip.is_some(), "Ctrl+C must still pick up selected files");

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Command('d'), mods: cmd_shift }, &mut tx));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut entries = Vec::new();
    while std::time::Instant::now() < deadline {
        poll(&mut s, 0.1, &mut tx);
        entries = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok().map(|de| de.file_name().to_string_lossy().into_owned()))
            .collect();
        if entries.len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(entries.len(), 2, "Ctrl+Shift+D must duplicate the selected file");

    let cmd_alt = Mods { ctrl: true, cmd: true, alt: true, ..Mods::default() };
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Command('n'), mods: cmd_alt }, &mut tx));
    assert!(matches!(s.dialog, Some(actions::Dialog::NewFile { pane: 0, .. })), "Ctrl+Alt+N must open NewFile dialog");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn opening_or_previewing_file_records_recent_entry() {
    let root = std::env::temp_dir().join("openexplorer-main-recent-record");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("notes.txt");
    std::fs::write(&file, b"hello").unwrap();

    let mut s = init();
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].set_entries(Ok(vec![Entry {
        id: "notes.txt".into(),
        name: "notes.txt".into(),
        is_dir: false,
        size: Some(5),
        modified: None,
        target: None,
        mime: Some("text/plain".into()),
        md5: None,
        starred: false,
        drive_origin: None,
    }]));
    s.panes[0].cursor = Some("notes.txt".to_string());
    s.panes[0].selected = ["notes.txt".to_string()].into();

    assert!(preview::open(&mut s, 0));
    assert_eq!(s.bookmarks.recent.len(), 1);
    assert_eq!(s.bookmarks.recent[0].name, "notes.txt");

    s.bookmarks.recent.clear();
    preview::close(&mut s, &mut Tx::default());

    let folder_only = root.join("Sub");
    std::fs::create_dir_all(&folder_only).unwrap();
    s.panes[0].set_entries(Ok(vec![
        Entry { id: "Sub".into(), name: "Sub".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
        Entry { id: "notes.txt".into(), name: "notes.txt".into(), is_dir: false, size: Some(5), modified: None, target: None, mime: Some("text/plain".into()), md5: None, starred: false, drive_origin: None },
    ]));
    open(&mut s, 0, "Sub");
    assert!(s.bookmarks.recent.is_empty(), "opening a directory must not record a recent file");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn details_inline_tree_arrows_and_nested_actions_use_real_parent_location() {
    let root = std::env::temp_dir().join(format!("openexplorer-expand-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let alpha = root.join("Alpha");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::write(alpha.join("nested.txt"), b"hello").unwrap();
    std::fs::write(root.join("top.txt"), b"top").unwrap();

    let mut s = init();
    s.settings.expandable_folders = true;
    s.panes[0] = Pane::new(Location::Local(root.clone()));
    s.panes[0].load_now(&s.mock, false);
    expand::rebuild_pane(&mut s, 0);
    s.panes[0].cursor = Some("Alpha".into());
    s.panes[0].selected = ["Alpha".into()].into();
    s.panes[0].anchor = Some("Alpha".into());

    let mut tx = Tx::default();
    let plain = Mods::default();
    let cmd = Mods { cmd: true, ctrl: true, ..Mods::default() };

    // First Right expands collapsed folder Alpha.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(s.panes[0].expand.expanded.contains("Alpha"));

    // Second Right moves cursor to its first child `Alpha\x1fnested.txt`.
    let nested_key = expand::child_key("Alpha", "nested.txt");
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].cursor.as_deref(), Some(nested_key.as_str()));
    assert!(s.panes[0].selected.contains(&nested_key));

    // Ctrl+C on nested item captures the nested parent folder, not pane root.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Command('c'), mods: cmd }, &mut tx));
    let clip = s.clip.as_ref().expect("Ctrl+C populated clipboard");
    assert_eq!(clip.from, Location::Local(alpha.clone()));
    assert_eq!(clip.items.len(), 1);
    assert_eq!(clip.items[0].name, "nested.txt");

    // F2 starts inline rename storing nested `renaming_loc` and `renaming_key`.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Function(2), mods: plain }, &mut tx));
    assert_eq!(s.renaming_loc, Some(Location::Local(alpha.clone())));
    assert_eq!(s.renaming_key.as_deref(), Some(nested_key.as_str()));
    actions::cancel_rename(&mut s);
    assert!(s.renaming.is_none() && s.renaming_loc.is_none() && s.renaming_key.is_none());

    // Delete targets the nested parent folder, not pane root.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Delete, mods: plain }, &mut tx));
    match &s.dialog {
        Some(actions::Dialog::Delete { loc, items, .. }) => {
            assert_eq!(loc, &Location::Local(alpha.clone()));
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].name, "nested.txt");
        }
        other => panic!("expected Delete dialog for nested item, got {:?}", other.is_some()),
    }
    s.dialog = None;

    // First Left jumps cursor from nested child back to parent Alpha; second Left collapses Alpha.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Left, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].cursor.as_deref(), Some("Alpha"));
    assert!(s.panes[0].expand.expanded.contains("Alpha"));

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Left, mods: plain }, &mut tx));
    assert!(!s.panes[0].expand.expanded.contains("Alpha"));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn miller_columns_keyboard_navigation_sibling_file_and_leaf_preview() {
    let dir = |name: &str| Entry {
        id: name.into(),
        name: name.into(),
        is_dir: true,
        size: None,
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };
    let file = |name: &str, size: u64| Entry {
        id: name.into(),
        name: name.into(),
        is_dir: false,
        size: Some(size),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };

    let mut s = init();
    s.mock = model::MockDrive::empty();
    s.mock.add(&[], dir("Docs"));
    s.mock.add(&[], file("other.txt", 10));
    s.mock.add(&["Docs".into()], dir("Sub"));
    s.mock.add(&["Docs".into()], file("sibling.txt", 25));
    s.mock.add(&["Docs".into(), "Sub".into()], file("leaf.txt", 99));

    s.panes[0] = Pane::new(Location::Mock(Vec::new()));
    s.panes[0].load_now(&s.mock, false);
    s.panes[0].view_mode = model::ViewMode::Details;
    s.panes[0].selected = ["Docs".into()].into();
    s.panes[0].cursor = Some("Docs".into());

    let mut tx = Tx::default();
    let plain = Mods::default();
    let alt = Mods { alt: true, ..Mods::default() };

    // Alt+Right on focused folder Docs opens col 1 orthogonally while preserving Details.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: alt }, &mut tx));
    assert!(s.panes[0].is_miller_split());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    assert_eq!(s.panes[0].miller.cols.len(), 2);
    assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Docs".into()]));

    // Right enters col 1 and focuses Sub (first entry, a folder); Right again opens & enters col 2.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].miller.active_col, 1);
    assert_eq!(s.panes[0].miller.cols[1].cursor.as_deref(), Some("Sub"));

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].miller.active_col, 2);
    assert_eq!(s.panes[0].miller.cols.len(), 3);
    assert_eq!(s.panes[0].miller.cols[2].loc, Location::Mock(vec!["Docs".into(), "Sub".into()]));

    // Selecting leaf file in last column keeps all column widths completely stable (no preview card resize).
    let widths_before = s.panes[0].miller.layout_widths(220.0, 960.0);
    miller::click_row(&mut s, &mut tx, 0, 2, "leaf.txt", false, false);
    assert_eq!(s.panes[0].miller.layout_widths(220.0, 960.0), widths_before);

    // Selecting sibling file in col 1 keeps col 2 open and preserves opened_child.
    miller::click_row(&mut s, &mut tx, 0, 1, "sibling.txt", false, false);
    assert_eq!(s.panes[0].miller.active_col, 1);
    assert_eq!(s.panes[0].miller.cols.len(), 3, "deeper column stays open on sibling file click");
    assert_eq!(s.panes[0].miller.cols[1].opened_child.as_deref(), Some("Sub"));

    // Left moves from col 1 to col 0 on Docs; Left in col 0 closes the split back to unsplit Details.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Left, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].miller.active_col, 0);
    assert_eq!(s.panes[0].miller.cols[0].cursor.as_deref(), Some("Docs"));

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Left, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split(), "Left in col 0 closes side columns");
    assert!(s.panes[0].miller.cols.is_empty());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    assert!(s.panes[0].selected.contains("Docs"));

    // Re-open with Alt+Right and verify Esc clears selection -> clears clip -> closes split cleanly.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: alt }, &mut tx));
    assert!(s.panes[0].is_miller_split());
    assert!(!s.panes[0].selected.is_empty());
    s.clip = Some(actions::Clip {
        mode: actions::ClipMode::Copy,
        from: Location::Mock(Vec::new()),
        items: vec![dir("Docs")],
        picked_at: s.now,
    });
    assert!(s.clip.is_some());

    // First Esc clears selection, keeping split and clip intact.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Escape, mods: plain }, &mut tx));
    assert!(s.panes[0].selected.is_empty());
    assert!(s.clip.is_some());
    assert!(s.panes[0].is_miller_split());

    // Second Esc clears clipboard, keeping split open.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Escape, mods: plain }, &mut tx));
    assert!(s.clip.is_none());
    assert!(s.panes[0].is_miller_split());

    // Third Esc (nothing selected, nothing clipped) closes the side columns cleanly.
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Escape, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split(), "Esc with empty selection and clip closes side columns");
    assert!(s.panes[0].miller.cols.is_empty());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);

    // Enter on Docs navigates into Docs unsplit.
    s.panes[0].selected = ["Docs".into()].into();
    s.panes[0].cursor = Some("Docs".into());
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Enter, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].loc, Location::Mock(vec!["Docs".into()]));
    assert!(!s.panes[0].is_miller_split());
}

#[test]
fn nested_rename_clears_renaming_loc_and_key_on_tab_switch_and_cancel() {
    let root = std::env::temp_dir().join(format!("oe-nested-rename-clear-{}", std::process::id()));
    let docs = root.join("Docs");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(docs.join("sibling.txt"), b"hello").unwrap();

    let mut s = init();
    s.settings.expandable_folders = true;
    s.panes[0] = Pane::new(Location::Local(root.clone()));
    s.panes[0].load_now(&s.mock, false);
    expand::rebuild_pane(&mut s, 0);

    let mut tx = Tx::default();
    expand::expand_node(&mut s, &mut tx, 0, "Docs");
    let nested = expand::child_key("Docs", "sibling.txt");
    s.panes[0].selected = [nested.clone()].into();
    s.panes[0].cursor = Some(nested.clone());

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Function(2), mods: Mods::default() }, &mut tx));
    assert!(s.renaming.is_some());
    assert_eq!(s.renaming_loc, Some(Location::Local(docs.clone())));
    assert_eq!(s.renaming_key.as_deref(), Some(nested.as_str()));

    // Opening a new tab cancels rename and clears renaming_loc + renaming_key cleanly.
    tabs::open_new_tab(&mut s, 0, Location::Local(root.clone()));
    assert!(s.renaming.is_none());
    assert!(s.renaming_loc.is_none(), "renaming_loc must clear on tab switch");
    assert!(s.renaming_key.is_none(), "renaming_key must clear on tab switch");

    // Re-enter nested rename and verify actions::cancel_rename clears all three fields.
    expand::expand_node(&mut s, &mut tx, 0, "Docs");
    s.panes[0].selected = [nested.clone()].into();
    s.panes[0].cursor = Some(nested.clone());
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Function(2), mods: Mods::default() }, &mut tx));
    assert!(s.renaming_loc.is_some());
    actions::cancel_rename(&mut s);
    assert!(s.renaming.is_none());
    assert!(s.renaming_loc.is_none());
    assert!(s.renaming_key.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn details_plain_right_arrow_splits_when_expandable_folders_off() {
    let mk = |name: &str, is_dir: bool| Entry {
        id: name.into(),
        name: name.into(),
        is_dir,
        size: (!is_dir).then_some(12),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };

    let mut s = init();
    s.mock = model::MockDrive::empty();
    s.mock.add(&[], mk("Projects", true));
    s.mock.add(&[], mk("readme.txt", false));
    s.mock.add(&["Projects".into()], mk("Drafts", true));
    s.mock.add(&["Projects".into()], mk("plan.md", false));

    let reset_details = |s: &mut State, focus: &str| {
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].load_now(&s.mock, false);
        s.panes[0].view_mode = model::ViewMode::Details;
        s.views[0].flow.set(lasso::Flow::default());
        s.panes[0].selected = [focus.into()].into();
        s.panes[0].cursor = Some(focus.into());
        s.panes[0].anchor = Some(focus.into());
    };

    let mut tx = Tx::default();
    let plain = Mods::default();
    let alt = Mods { alt: true, ..Mods::default() };

    // 1. Details with expandable_folders = false, side_columns = true:
    // plain Right opens col 1 AND enters it; two Left presses return cleanly to unsplit Details.
    s.settings.expandable_folders = false;
    s.settings.side_columns = true;
    reset_details(&mut s, "Projects");

    // Guarded when a dialog is open.
    s.dialog = Some(actions::Dialog::Purge { loc: Location::Mock(Vec::new()), items: Vec::new() });
    assert!(!key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split());
    s.dialog = None;

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(s.panes[0].is_miller_split(), "plain Right splits into side column when expandable_folders is off");
    assert_eq!(s.panes[0].miller.cols.len(), 2);
    assert_eq!(s.panes[0].miller.active_col, 1, "plain Right enters col 1 immediately");
    assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Projects".into()]));
    assert_eq!(s.panes[0].miller.cols[1].cursor.as_deref(), Some("Drafts"));
    assert!(s.panes[0].miller.cols[1].selected.contains("Drafts"));
    assert_eq!(s.panes[0].loc, Location::Mock(vec!["Projects".into()]));

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Left, mods: plain }, &mut tx));
    assert_eq!(s.panes[0].miller.active_col, 0);
    assert_eq!(s.panes[0].miller.cols[0].cursor.as_deref(), Some("Projects"));

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Left, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split(), "second Left closes split back to unsplit Details");
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()));
    assert!(s.panes[0].selected.contains("Projects"));

    // Plain Right on a file in Details does not split.
    reset_details(&mut s, "readme.txt");
    assert!(!key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split());

    // Sideways views (List/Cards/Grid) keep horizontal stepping on plain Right and do not split.
    reset_details(&mut s, "Projects");
    s.panes[0].view_mode = model::ViewMode::List;
    s.views[0].flow.set(lasso::Flow { per_line: 1, rows: false, ..Default::default() });
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split());
    assert_eq!(s.panes[0].cursor.as_deref(), Some("readme.txt"));

    // 2. Details with expandable_folders = false, side_columns = false: plain Right does NOT split.
    s.settings.expandable_folders = false;
    s.settings.side_columns = false;
    reset_details(&mut s, "Projects");
    assert!(!key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split());

    // 3. Details with expandable_folders = true, side_columns = true:
    // plain Right expands inline (no split), while Alt+Right opens the side column.
    s.settings.expandable_folders = true;
    s.settings.side_columns = true;
    reset_details(&mut s, "Projects");
    expand::rebuild_pane(&mut s, 0);
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: plain }, &mut tx));
    assert!(!s.panes[0].is_miller_split(), "plain Right expands inline when expandable_folders is on");
    assert!(s.panes[0].expand.expanded.contains("Projects"));

    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: alt }, &mut tx));
    assert!(s.panes[0].is_miller_split(), "Alt+Right still opens side column when expandable_folders is on");
    assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Projects".into()]));
}
