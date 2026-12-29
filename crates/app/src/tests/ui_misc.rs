use super::*;

/// A close the app asked for, whose `on_close` comes after Adicionar conta opened a new
/// form, keeps that form; the window's own close button drops it.
#[test]
fn account_close_keeps_a_form_opened_since() {
    let mut s = init();
    s.account_aux.closes = 1;
    s.account_form = Some(Box::new(servers::Form::new()));
    s.account_window_closed();
    assert!(s.account_form.is_some() && s.account_aux.closes == 0);
    s.account_window_closed();
    assert!(s.account_form.is_none());
}

/// Closing the window asks only while a transfer runs, over the dialog open, which stays;
/// a second close goes through and stops the transfers, and the question goes away by
/// itself once they end.
#[test]
fn closing_asks_only_while_transfers_run() {
    let mut s = init();
    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
    let end = || transfers::End::local(std::path::Path::new(r"C:\x"));
    let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
    s.dialog = Some(actions::Dialog::EmptyTrash { email: "ana@gmail.com".into() });
    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Defer);
    assert!(s.quit_asked && matches!(s.dialog, Some(actions::Dialog::EmptyTrash { .. })));
    assert!(!actions::quit_question_done(&mut s) && s.quit_asked);
    actions::keep_running(&mut s);
    assert!(!s.quit_asked && matches!(s.dialog, Some(actions::Dialog::EmptyTrash { .. })));

    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Defer);
    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
    assert!(!s.quit_asked && !actions::transfers_running(&s));
    drop(batch);

    let other = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Defer);
    drop(other);
    assert!(actions::quit_question_done(&mut s) && !s.quit_asked);
    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
}

#[test]
fn quitting_the_app_asks_like_closing() {
    let mut s = init();
    let mut tx = Tx::default();
    assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Quit);
    let end = || transfers::End::local(std::path::Path::new(r"C:\x"));
    let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
    assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
    assert!(s.quit_asked && s.quit_app);
    actions::keep_running(&mut s);
    assert!(!s.quit_asked && !s.quit_app);

    // Asked by a quit, answered with Fechar mesmo assim: the transfers stop.
    assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
    actions::quit_anyway(&mut s, &mut tx);
    assert!(!s.quit_asked && !s.quit_app && !actions::transfers_running(&s));
    drop(batch);

    // A quit asked again while the question shows quits; a window's close asking after a
    // quit did is a close again.
    let other = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
    assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
    assert_eq!(actions::close_requested(&mut s), rune::CloseResponse::Close);
    assert!(!s.quit_app);
    drop(other);
    let last = transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(end(), end())]);
    assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Defer);
    assert_eq!(actions::quit_requested(&mut s, &mut tx), rune::QuitResponse::Quit);
    assert!(!s.quit_asked && !s.quit_app && !actions::transfers_running(&s));
    drop(last);
}

#[test]
fn runes_words_in_portuguese() {
    // Tests run in Portuguese (`openexplorer_i18n`); English keeps Rune's own words.
    assert_eq!(rune_labels(rune::Label::Cut).as_deref(), Some("Recortar"));
    assert_eq!(rune_labels_on(rune::Label::SelectAll, false).as_deref(), Some("Selecionar tudo"));
    // macOS writes its menu items in title case.
    assert_eq!(rune_labels_on(rune::Label::SelectAll, true).as_deref(), Some("Selecionar Tudo"));
    assert_eq!(rune_labels_on(rune::Label::HideOthers, true).as_deref(), Some("Ocultar Outros"));
    assert_eq!(rune_labels(rune::Label::Quit("Open Explorer")).as_deref(), Some("Encerrar Open Explorer"));
    assert_eq!(rune_labels(rune::Label::MoreNestedLines(3)).as_deref(), Some("mais 3 linhas aninhadas"));
    assert_eq!(rune_labels(rune::Label::Language("pt-BR")), None);
    assert_eq!(rune_labels(rune::Label::Clear).as_deref(), Some("Limpar"));
    assert_eq!(rune_labels(rune::Label::Search(Some("Downloads"))).as_deref(), Some("Pesquisar em Downloads"));
    assert_eq!(rune_labels(rune::Label::Key("Space")).as_deref(), Some("Espaço"));
    // Words printed on the keys themselves stay.
    assert_eq!(rune_labels(rune::Label::Key("Ctrl")), None);
    assert_eq!(rune_labels(rune::Label::Key("Page Up")), None);
}

/// New folder on this computer's disks stops a name at Windows' 255 characters; a Google
/// Drive folder keeps what's typed, for Drive to judge.
#[test]
fn a_new_folders_name_stops_at_windows_limit_on_disk() {
    let typed = |loc: Location| {
        let mut s = init();
        s.name_edit = rune::TextEdit::new("");
        s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc, error: None });
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
        rt.window_focus(true);
        for _ in 0..4 {
            rt.frame(0.016);
        }
        rt.key(rune::KeyEvent::from(Key::Text("a".repeat(300))));
        rt.frame(0.016);
        let mut n = 0;
        rt.update(|s, _| n = s.name_edit.text.chars().count());
        n
    };
    let disk = typed(Location::Local(PathBuf::from(r"C:\")));
    assert_eq!(disk, if cfg!(windows) { 255 } else { 300 });
    assert_eq!(typed(Location::Drive { email: "a@example.com".into(), space: Space::MyDrive, path: Vec::new() }), 300);
}

/// Tab to Cancel in Delete and Enter cancels: Enter presses the focused button, as on
/// Windows, and not the dialog's default one (Delete).
#[test]
fn enter_on_cancel_in_delete_cancels() {
    let mut s = init();
    let loc = Location::Local(PathBuf::from(r"C:\no-such-folder-of-open-explorer-tests"));
    let item = Entry { id: "a.txt".into(), name: "a.txt".into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.panes[0].loc = loc.clone();
    s.panes[0].entries = vec![item.clone()];
    s.dialog = Some(actions::Dialog::Delete { pane: 0, loc, items: vec![item] });
    let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
    rt.window_focus(true);
    for _ in 0..4 {
        rt.frame(0.016);
    }
    let cancel = t!("common.cancel");
    let focused = |rt: &rune::Runtime<State>| rt.elements().iter().find(|e| e.focused && !e.exiting).and_then(|e| e.label.clone());
    for _ in 0..8 {
        if focused(&rt).as_deref() == Some(cancel) {
            break;
        }
        rt.key(rune::KeyEvent::from(Key::Tab));
        rt.frame(0.016);
    }
    assert_eq!(focused(&rt).as_deref(), Some(cancel));
    let mut before = String::new();
    rt.update(|s, _| before = s.status.clone());
    rt.key(rune::KeyEvent::from(Key::Enter));
    for _ in 0..4 {
        rt.frame(0.016);
    }
    let (mut open, mut after) = (true, String::new());
    rt.update(|s, _| {
        open = s.dialog.is_some();
        after = s.status.clone();
    });
    assert!(!open, "Cancel closes the dialog");
    // Delete would say the items are going to the Recycle Bin.
    assert_eq!(after, before, "nothing was deleted");
}

/// Opções lists the languages in a drop-down that opens over the dialog: Automático, then
/// each language in its own words, the current one checked. (Choosing one saves settings.json,
/// so it isn't pressed here.)
#[test]
fn options_list_the_languages() {
    let mut s = init();
    let view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(false, 1.0));
    rt.frame(0.016);
    let place = |rt: &rune::Runtime<State>, key: &str| rt.elements().iter().position(|e| !e.exiting && e.key.as_deref() == Some(key));
    assert!(place(&rt, "language-menu").is_none());
    let r = rt.elements()[place(&rt, "language-trigger").expect("the language field")].rect;
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for _ in 0..4 {
        rt.frame(0.016);
    }
    let all = rt.elements();
    let menu = place(&rt, "language-menu").expect("the open list");
    let offers: Vec<&str> = all.iter().filter(|e| e.parent.and_then(|option| all[option].parent) == Some(menu)).filter_map(|e| e.text.as_deref()).collect();
    assert_eq!(offers, ["Automático", "English", "Português"]);
    // Each option is found by its label, so no two languages may share one.
    let labels: Vec<&str> = settings::Language::all().map(settings::Language::label).collect();
    assert!(labels.iter().enumerate().all(|(i, l)| !labels[..i].contains(l)), "{labels:?}");
}

/// The address field's right-click menu is the app's own while it is edited, not the
/// system's: Recortar and Copiar only with a selection, Selecionar tudo; the field keeps
/// what was typed while it shows, and gets the keyboard back once it closes, by a pick or
/// by Esc.
#[test]
fn the_address_fields_menu_is_the_apps() {
    let mut s = init();
    actions::edit_address(&mut s, 1);
    let mut edit = rune::TextEdit::new(r"C:\Windows\Fonts");
    edit.focused = true;
    s.address[1] = Some(edit);
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(0.016);
        }
    };
    frames(&mut rt);
    let open = |rt: &mut rune::Runtime<State>| {
        let (x, y) = rt.find(&ui::address_key(1)).expect("the address field");
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        frames(rt);
    };
    // What the field and its menu are: the menu open, the field still there after the
    // check that closes it once the keyboard leaves, its text, what is selected, and
    // whether it has the keyboard.
    let state = |rt: &mut rune::Runtime<State>| {
        let mut out = (false, None);
        rt.update(|s, tx| {
            super::bring_into_view(s, 1, tx);
            out = (s.address_field_menu.is_some(), s.address[1].as_ref().map(|e| (e.text.clone(), e.selected().to_string(), e.focused)));
        });
        out
    };
    let row = |rt: &rune::Runtime<State>, label: &str| -> Option<(f32, f32)> {
        let r = rt.elements().into_iter().find(|e| !e.exiting && e.text.as_deref() == Some(label))?.rect;
        Some((r[0] + r[2] / 2.0, r[1] + r[3] / 2.0))
    };
    let path = r"C:\Windows\Fonts".to_string();

    // Nothing selected: the menu is the app's, its rows drawn in the window.
    rt.update(|s, _| s.address[1].as_mut().unwrap().set_selection(0, 0));
    open(&mut rt);
    assert_eq!(state(&mut rt), (true, Some((path.clone(), String::new(), false))));
    for label in [t!("ui.cut"), t!("common.copy"), t!("ui.paste"), t!("ui.paste_and_go"), t!("ui.select_all")] {
        assert!(row(&rt, label).is_some(), "{label}");
    }

    // Selecionar tudo selects the address and hands the keyboard back.
    let (x, y) = row(&rt, t!("ui.select_all")).unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    frames(&mut rt);
    assert_eq!(state(&mut rt), (false, Some((path.clone(), path.clone(), true))));

    // Esc closes the menu and leaves the field as it was, with the keyboard.
    open(&mut rt);
    assert!(state(&mut rt).0);
    rt.key(rune::KeyEvent::from(Key::Escape));
    frames(&mut rt);
    assert_eq!(state(&mut rt), (false, Some((path.clone(), path, true))));
}

/// The menus Windows draws (a text field's Recortar, Copiar, Colar) take the app's
/// theme, not Windows' app mode: Rune draws them as dark as the window's root fill, the
/// colour it also clears the window with. Without one, the light theme on a dark Windows
/// got dark menus.
#[test]
fn the_systems_menus_take_the_apps_theme() {
    let luma = |c: [f32; 4]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    for (theme, windows_dark) in [(settings::Theme::Light, true), (settings::Theme::Dark, false)] {
        let mut s = init();
        s.settings.theme = theme;
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(windows_dark, 1.0));
        rt.frame(0.016);
        rt.frame(0.016);
        let fill = rt.clear_color();
        let windows = if windows_dark { "dark" } else { "light" };
        // An unfilled root clears to black, which Rune doesn't read as the app's theme.
        assert_ne!(fill, [0.0, 0.0, 0.0, 1.0], "{theme:?} on a {windows} Windows: the root has no fill");
        assert_eq!(luma(fill) < 0.25, theme == settings::Theme::Dark, "{theme:?} on a {windows} Windows: {fill:?}");
    }
}

#[test]
fn accounts_hub_lists_filters_opens_panes_and_removes() {
    let mut s = init();
    s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana Souza".into(), client_id: String::new() }];
    s.quotas.insert(
        "ana@gmail.com".into(),
        Some(Quota { limit: Some(15_000_000_000), usage: 5_000_000_000, in_drive: 4_000_000_000, in_trash: 0 }),
    );
    let sftp = openexplorer_remote::Server {
        id: "s1".into(),
        name: "NAS Escritório".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "10.0.0.5".into(),
        port: 22,
        user: "ana".into(),
        root: "/dados".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    s.servers.list = vec![sftp];
    set_main_tab(&mut s, MainTab::Accounts);

    let cards = ui::hub_cards(&s);
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[0].drive_name, "GoogleDrive");
    assert_eq!(cards[0].user_name.as_deref(), Some("Ana Souza"));
    assert_eq!(cards[0].email_or_addr, "ana@gmail.com");
    assert!(matches!(cards[0].quota, ui::HubQuota::Known { total: 15_000_000_000, free: 10_000_000_000, .. }));
    assert!(cards[0].matches_search("souza"));
    assert!(!cards[0].matches_search("10.0.0.5"));

    assert_eq!(cards[1].drive_name, "SFTP");
    assert_eq!(cards[1].user_name.as_deref(), Some("NAS Escritório"));
    assert_eq!(cards[1].email_or_addr, "ana@10.0.0.5");
    assert!(cards[1].edit_id.is_some());

    // Opening in left pane switches back to Explorar and navigates pane 0.
    open_account_in_pane(&mut s, 0, cards[0].open_loc.clone());
    assert_eq!(s.main_tab, MainTab::Explore);
    assert_eq!(s.active, 0);
    assert_eq!(s.panes[0].loc, Location::drive("ana@gmail.com", Space::MyDrive));
}

/// F2, then a click on another row: the rename ends (the name kept as it was) and the click
/// selects, so the keys aren't left with a field no one is typing in. Before, the rename
/// stayed open and both panes' arrows went to it.
#[test]
fn a_click_on_another_row_ends_a_rename() {
    let mut s = init();
    s.panes[0].go(Location::Mock(Vec::new()));
    s.panes[0].set_entries(Ok(MockDrive::new().list(&[])));
    let ids: Vec<String> = s.panes[0].entries.iter().map(|e| e.id.clone()).collect();
    let (a, b) = (&ids[0], &ids[1]);
    let item = s.panes[0].entry(a).cloned().unwrap();
    s.name_edit = actions::name_field(&item);
    s.renaming = Some((0, item));
    click(&mut s, 0, b, Mods::default());
    assert!(s.renaming.is_none());
    assert_eq!(s.panes[0].selected.iter().collect::<Vec<_>>(), [b]);
    // A name that can't be taken keeps the field, and the click waits.
    let item = s.panes[0].entry(a).cloned().unwrap();
    s.name_edit = rune::TextEdit::new("");
    s.renaming = Some((0, item));
    click(&mut s, 0, a, Mods::default());
    assert!(s.renaming.is_some());
    assert_eq!(s.panes[0].selected.iter().collect::<Vec<_>>(), [b]);
    assert!(rename_focused("rename-input") && !rename_focused("pane-0"));
}

/// A name on Windows' own disks holds 255 UTF-16 units, as Windows counts: a pasted name of
/// emoji is cut to fit at a whole emoji, and typing past it adds nothing.
#[cfg(windows)]
#[test]
fn a_name_here_holds_what_windows_takes() {
    struct Field {
        edit: rune::TextEdit,
    }
    fn view(s: &Field, _: &mut rune::Cx<Field>) -> rune::El {
        let field = rune::text_input(&s.edit, rune_kit::Kit::neutral(false).ty.ui_compact);
        ui::name_limit(field, &Location::Local(PathBuf::from("C:\\"))).single_line().key("name").on_edit(|s: &mut Field| &mut s.edit).autofocus()
    }
    let mut edit = rune::TextEdit::new("");
    edit.focused = true;
    let mut rt = rune::Runtime::new(Field { edit }, view, (400.0, 60.0), rune::Env::new(false, 1.0));
    rt.frame(0.0);
    rt.paste("\u{1F600}".repeat(130));
    rt.frame(0.0);
    let name = rt.state.edit.text.clone();
    assert_eq!(name.encode_utf16().count(), 254, "127 whole emoji, the 128th doesn't fit: {} chars", name.chars().count());
    assert!(name.chars().all(|c| c == '\u{1F600}'));
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text.encode_utf16().count(), 255, "one unit is still free");
    rt.key(KeyEvent::from(Key::Text("b".into())));
    rt.frame(0.0);
    assert!(rt.state.edit.text.ends_with('a') && rt.state.edit.text.encode_utf16().count() == 255);
}

/// Rune gets the command line as given (so --snap and --script still work), and on Windows
/// always-shown scroll bars unless the command line picks its own.
#[test]
fn rune_gets_the_command_line_and_shown_scroll_bars() {
    let args = |given: &[&str]| rune_args(given.iter().map(|a| a.to_string()));
    let shown: &[&str] = if cfg!(windows) { &["--scroll-bars", "always"] } else { &[] };
    assert_eq!(args(&["--snap", "a.png"]), [shown, &["--snap", "a.png"][..]].concat());
    assert_eq!(args(&["--scroll-bars", "when-scrolling"]), ["--scroll-bars", "when-scrolling"]);
    assert_eq!(args(&["--scroll-bars=when-scrolling"]), ["--scroll-bars=when-scrolling"]);
    assert_eq!(args(&["--rune-scroll-bars", "when-scrolling"]), ["--rune-scroll-bars", "when-scrolling"]);
    assert_eq!(args(&["--rune-scroll-bars=when-scrolling"]), ["--rune-scroll-bars=when-scrolling"]);
    assert_eq!(args(&["--", "--scroll-bars", "when-scrolling"]), [shown, &["--", "--scroll-bars", "when-scrolling"][..]].concat());
}

/// A right-click elsewhere while the context menu is open, or still fading, opens a menu
/// right at that spot, while the old one fades where it was: never the same menu brought back
/// and slid across, nor, on the same spot, faded out and back in.
#[test]
fn a_menu_opened_elsewhere_starts_there() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.panes[1].set_entries(Ok(entries(0, 60)));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>, n: usize| {
        for _ in 0..n {
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt, 4);
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[1].rect);
    // Each menu: whether it's fading out, its rect, and how much it shows.
    let menus = |rt: &mut rune::Runtime<State>| -> Vec<(bool, [f32; 4], f32)> {
        rt.elements().into_iter().filter(|e| e.role == "menu" && e.key.as_deref().is_some_and(|k| k.starts_with("menu-"))).map(|e| (e.exiting, e.rect, e.opacity)).collect()
    };
    // Opened at `p`: its corner there, or its opposite edge where it turns up/left for want of room.
    let opened_at = |r: [f32; 4], p: [f32; 2]| {
        ((r[0] - p[0]).abs() < 0.5 || (r[0] + r[2] - p[0]).abs() < 0.5)
            && ((r[1] - p[1]).abs() < 0.5 || (r[1] + r[3] - p[1]).abs() < 0.5)
    };
    // A press held for a tenth of a second, as a hand does. Where a press outside a menu only
    // closes it (not Windows), a second one opens the next.
    let click = |rt: &mut rune::Runtime<State>, [x, y]: [f32; 2]| {
        for _ in 0..2 {
            rt.pointer_move(x, y);
            rt.secondary_down(x, y);
            frames(rt, 6);
            rt.secondary_up(x, y);
            frames(rt, 1);
            if menus(rt).iter().any(|m| !m.0) {
                break;
            }
        }
    };
    // Near the bottom, the menu turns up: its point is outside it, to right-click again.
    let (a, b, c) = ([rect[0] + 250.0, rect[1] + 250.0], [rect[0] + 100.0, rect[1] + 100.0], [rect[0] + 200.0, rect[1] + rect[3] - 60.0]);
    click(&mut rt, a);
    frames(&mut rt, 6);
    assert!(matches!(menus(&mut rt)[..], [(false, r, 1.0)] if opened_at(r, a)));
    for (old, new) in [(a, b), (b, c), (c, c)] {
        click(&mut rt, new);
        for f in 0..12 {
            let shown = menus(&mut rt);
            assert_eq!(shown.iter().filter(|m| !m.0).count(), 1, "{new:?}, frame {f}: {shown:?}");
            for (exiting, at, opacity) in shown {
                let want = if exiting { old } else { new };
                assert!(opened_at(at, want), "{new:?}, frame {f}: a menu at {at:?}, exiting {exiting}, belongs at {want:?}");
                assert!(exiting || opacity > 0.99, "{new:?}, frame {f}: the new menu shows {opacity}");
            }
            frames(&mut rt, 1);
        }
    }
    // Once the old one is gone, Esc closes the new one, the focus back on the pane.
    frames(&mut rt, 30);
    let focus = |rt: &mut rune::Runtime<State>| {
        let (mut open, mut on) = (false, None);
        rt.update(|s, tx| (open, on) = (s.menu.is_some(), tx.focused().map(str::to_string)));
        (open, on)
    };
    assert!(focus(&mut rt).0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    frames(&mut rt, 2);
    assert_eq!(focus(&mut rt), (false, Some(pane_key(1))));
    assert!(menus(&mut rt).iter().all(|m| m.0));
}

/// The list's thumb dragged: a nudge after a rest moves the list exactly as far as a pixel of
/// thumb is worth; in a running drag every step reads as a quarter of a row the way the thumb
/// went, and the list stays within half a row of where the thumb puts it.
#[test]
fn a_thumb_drag_steps_the_way_the_thumb_goes() {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 2272)));
    s.panes[0].view_mode = model::ViewMode::Grid(4);
    let scroll = s.views[0].scroll.clone();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    let thumb = rt.elements().into_iter().find(|e| e.path.contains("bars-viewport-0") && e.path.contains("/scroll-bar/") && e.key.as_deref() == Some("thumb")).expect("the list's thumb").rect;
    let (x, mut y) = (thumb[0] + thumb[2] / 2.0, thumb[1] + thumb[3] / 2.0);
    rt.pointer_move(x, y);
    rt.frame(1.0 / 240.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 240.0);
    let pitch = 268.0 + 8.0;
    let mut step = |rt: &mut rune::Runtime<State>, rest: f64| {
        rt.frame(rest);
        let before = scroll.get().y;
        y += 1.0;
        rt.pointer_move(x, y);
        rt.frame(1.0 / 240.0);
        scroll.get().y - before
    };
    // A nudge: what a pixel of thumb is worth here, past half a row so the drag steers.
    let pixel = step(&mut rt, 0.3);
    assert!(pixel > pitch / 2.0, "{pixel}");
    let start = scroll.get().y;
    for n in 1..=20 {
        let moved = step(&mut rt, 1.0 / 240.0);
        let reads = (moved / pitch).rem_euclid(1.0);
        assert!((reads - 0.25).abs() < 0.01, "step {n}: {moved} reads {reads}");
        let off = scroll.get().y - (start + n as f32 * pixel);
        assert!(off.abs() <= pitch / 2.0 + 0.5, "step {n}: {off} from the thumb");
    }
    let nudged = step(&mut rt, 0.3);
    assert!((nudged - pixel).abs() < 0.01, "a nudge after the drag moved {nudged}, a pixel is {pixel}");
    rt.pointer_up(x, y);
}

/// A click on Details' track below the thumb pages by the rows in view, not counting the
/// column header's height as rows (rune#3202): the next page starts right where it should.
#[test]
fn a_track_click_pages_by_the_rows_under_the_header() {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 2272)));
    s.panes[0].view_mode = model::ViewMode::Details;
    let pitch = s.zoom[0].row_height();
    let scroll = s.views[0].scroll.clone();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    let all = rt.elements();
    let in_bars = |key: &str| all.iter().find(|e| !e.exiting && e.path.contains("bars-viewport-0") && e.key.as_deref() == Some(key)).map(|e| e.rect);
    let thumb = all.iter().find(|e| !e.exiting && e.path.contains("bars-viewport-0") && e.path.contains("/scroll-bar/") && e.key.as_deref() == Some("thumb")).expect("the vertical thumb").rect;
    let (head, viewport) = (in_bars("v-head").expect("the header's gutter"), in_bars("viewport-0").expect("the viewport"));
    let visible = viewport[3] - head[3];
    // The kit's page over evenly spaced rows: 90% of what's in view, in whole rows plus a quarter.
    let page = |seen: f32| ((seen * 0.9 / pitch - 0.25).round() + 0.25) * pitch;
    assert!(head[3] > 0.0 && page(visible) != page(viewport[3]), "the header must change the page: {head:?} {viewport:?}");
    let (x, y) = (thumb[0] + thumb[2] / 2.0, thumb[1] + thumb[3] + 40.0);
    let before = scroll.get().y;
    rt.pointer_move(x, y);
    rt.frame(1.0 / 240.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 240.0);
    rt.pointer_up(x, y);
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let moved = scroll.get().y - before;
    assert!((moved - page(visible)).abs() < 0.5, "paged {moved}, the rows in view make {} (with the header {})", page(visible), page(viewport[3]));
}

/// Pesquisar opções keeps the sections that hold what is typed, in their name or a setting's,
/// whatever the case and accents; nothing typed keeps them all.
#[test]
fn options_search_finds_the_sections_that_hold_it() {
    use settings::OptionsTab::*;
    assert_eq!(ui::found_tabs(""), settings::OptionsTab::ALL.to_vec());
    assert_eq!(ui::found_tabs("  ZEBRA "), vec![Animations]);
    assert_eq!(ui::found_tabs("mega"), vec![Cache]);
    assert_eq!(ui::found_tabs(&t!("ui.third_party_licenses").to_uppercase()), vec![General], "Sobre's Licenças de terceiros");
    assert_eq!(ui::found_tabs("Ctrl+C"), vec![Animations]);
    assert!(ui::found_tabs("xyzzy").is_empty());
    let on_windows = |tab| if cfg!(windows) { vec![tab] } else { Vec::new() };
    assert_eq!(ui::found_tabs(t!("ui.windows_11_translucent_background")), on_windows(Experimental));
    assert_eq!(ui::found_tabs(t!("ui.open_minimized_in_the_tray")), on_windows(General));
    assert_eq!(ui::fold("Ação Rápida Ç"), "acao rapida c");
}

/// Opções grows with the window, 62 % of its width and 80 % of its height, never under the
/// old 840 × 608 points, and stays whole inside a window too small for that.
#[test]
fn options_grow_with_the_window() {
    for (w, h, want_w, want_h) in [
        (2560.0_f32, 1440.0_f32, 2560.0 * 0.62, 1440.0_f32 * 0.8),
        (1920.0, 1080.0, 1920.0 * 0.62, 1080.0 * 0.8),
        (1280.0, 800.0, 840.0, 800.0 * 0.8),
        (1000.0, 700.0, 840.0, 608.0),
        (900.0, 600.0, 840.0, 600.0 - 32.0),
        (860.0, 600.0, 860.0 - 32.0, 600.0 - 32.0),
    ] {
        let mut s = init();
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
        let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        let d = rt.presented("options-dialog").expect("Opções").0;
        // rune_kit::Dialog's border is paint-only; the layer around it pads 16 on each side.
        let want_h = want_h.min(h - 32.0);
        assert!((d[2] - want_w).abs() < 1.0, "{w}×{h}: Opções {d:?} is {want_w} wide");
        assert!((d[3] - want_h).abs() < 1.0, "{w}×{h}: Opções {d:?} is {want_h} tall");
        assert!(d[0] >= 0.0 && d[1] >= 0.0 && d[0] + d[2] <= w && d[1] + d[3] <= h, "{w}×{h}: Opções {d:?} inside the window");
        // Concluído's footer whole, inside the dialog's edge.
        let f = rt.presented("opt-footer").expect("the footer").0;
        assert!(f[1] + f[3] <= d[1] + d[3] + 0.01, "{w}×{h}: the footer {f:?} inside Opções {d:?}");
    }
}

/// Opções' choices among a few open in a menu under their field: choosing one takes it and
/// closes the menu, and Esc or a press outside closes the menu alone, leaving Opções open.
/// With the field focused, ↑ and ↓ choose too.
#[test]
fn options_choices_open_in_a_menu() {
    let mut s = init();
    s.settings = settings::Settings::default();
    s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
    };
    let shown = |rt: &mut rune::Runtime<State>| {
        let mut out = (None, settings::TextFont::System, settings::OptionsTab::Logs);
        rt.update(|s, _| {
            let Some(actions::Dialog::Options(opt)) = &s.dialog else { panic!("Opções closed") };
            out = (opt.menu, s.settings.font, opt.tab);
        });
        out
    };
    use settings::{OptionsTab::General, TextFont::*};
    assert!(rt.find("font-Inter").is_none());

    // Opened, then Inter chosen.
    click(&mut rt, "font-trigger");
    assert_eq!(shown(&mut rt), (Some("font"), System, General));
    click(&mut rt, "font-Inter");
    assert_eq!(shown(&mut rt), (None, Inter, General));
    assert!(rt.find("font-Inter").is_none());

    // Esc closes the menu, not Opções.
    click(&mut rt, "font-trigger");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(shown(&mut rt), (None, Inter, General));

    // So does a press outside it, on another section, which stays as it was.
    click(&mut rt, "font-trigger");
    click(&mut rt, "opt-tab-Animations");
    assert_eq!(shown(&mut rt), (None, Inter, General));

    // With the field focused, ↑ and ↓ choose, without opening the menu; Esc, closing the
    // menu, leaves the focus on the field.
    click(&mut rt, "font-trigger");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    for (key, font) in [(Key::Up, System), (Key::Up, System), (Key::Down, Inter)] {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert_eq!(shown(&mut rt), (None, font, General));
    }
}

#[test]
fn context_menu_includes_compare_enabled_only_when_pair_is_valid() {
    let dir = std::env::temp_dir().join(format!("oe-ctx-compare-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("Pasta")).unwrap();
    std::fs::write(dir.join("a.txt"), "one\n").unwrap();
    std::fs::write(dir.join("b.txt"), "two\n").unwrap();

    let mk_entry = |name: &str, is_dir: bool| Entry {
        id: name.into(),
        name: name.into(),
        is_dir,
        size: (!is_dir).then_some(4),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };

    let mut s = init();
    s.panes[0].go(Location::Local(dir.clone()));
    s.panes[0].set_entries(Ok(vec![
        mk_entry("Pasta", true),
        mk_entry("a.txt", false),
        mk_entry("b.txt", false),
    ]));
    s.panes[0].selected = ["a.txt".to_string(), "b.txt".to_string()].into();
    s.menu = Some((0, rune::PointerPress { x: 140.0, y: 180.0 }));

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let compare_label = actions::Act::Compare.label();
    let find_compare = |els: &[rune::ElementInfo]| {
        els.iter()
            .find(|e| {
                !e.exiting
                    && (e.text.as_deref() == Some(compare_label) || e.label.as_deref() == Some(compare_label))
            })
            .cloned()
    };
    let enabled_item = find_compare(&rt.elements()).expect("Compare item in context menu");
    assert!(!enabled_item.disabled, "Compare must be enabled for two comparable files");

    // Switch selection to a folder -> Compare is omitted when no valid pair exists.
    rt.update(|s, _| {
        s.panes[0].selected = ["Pasta".to_string()].into();
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(find_compare(&rt.elements()).is_none(), "Compare must be omitted for a folder selection");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn conflict_compare_opens_above_conflict_and_esc_keeps_conflict_open() {
    for (w, h) in [(1280.0_f32, 800.0_f32), (900.0, 700.0)] {
        let mut s = init();
        clash_compare_scene(&mut s);
        let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        for key in ["conflict-compare", "conflict-cancel", "conflict-replace", "sw-conflict-all"] {
            let el = rt
                .elements()
                .into_iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key} at {w}x{h}"));
            assert!(el.rect[2] > 0.0 && el.rect[3] > 0.0, "{key} empty at {w}x{h}: {:?}", el.rect);
            assert!(
                el.rect[0] >= 0.0 && el.rect[1] >= 0.0 && el.rect[0] + el.rect[2] <= w + 0.5 && el.rect[1] + el.rect[3] <= h + 0.5,
                "{key} clipped at {w}x{h}: {:?}",
                el.rect
            );
        }

        // Opening Compare from conflict keeps Dialog::Conflict open underneath, and Esc closes only Compare.
        rt.update(|s, _| {
            compare::open_from_conflict(s);
            assert!(s.compare.is_some());
            assert!(matches!(s.dialog, Some(actions::Dialog::Conflict(_))));
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.presented("compare-dialog").is_some(), "compare-dialog shown above conflict");

        rt.update(|s, tx| {
            assert!(main_key_capture(
                s,
                &KeyEvent { key: Key::Escape, mods: Mods::default() },
                tx,
            ));
            assert!(s.compare.is_none(), "Esc closes only compare modal");
            assert!(matches!(s.dialog, Some(actions::Dialog::Conflict(_))), "Conflict dialog stays open");
        });
    }

    // A conflict without comparable refs (folders) hides conflict-compare.
    let mut s = init();
    clash_scene(&mut s, false);
    let mut rt = rune::Runtime::new(s, ui::view, (900.0, 700.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.presented("conflict-compare").is_none(), "folder conflict must not show Compare button");
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("openexplorer-clash-compare-scene"));
}

#[test]
fn compare_modal_images_and_text_lay_out_at_desktop_and_narrow_sizes() {
    for (w, h) in [(1280.0_f32, 800.0_f32), (900.0, 700.0)] {
        for dark in [false, true] {
            let mut s = init();
            s.settings.theme = if dark { settings::Theme::Dark } else { settings::Theme::Light };
            compare_images_scene(&mut s, false);
            let cache = rune::ImageCache::new(Arc::new(|| {}));
            if let Some(cmp) = &mut s.compare
                && let compare::CompareRef::Mock { bytes: l } = cmp.left.target.clone()
                && let compare::CompareRef::Mock { bytes: r } = cmp.right.target.clone()
            {
                cmp.apply_images(&cache, l, r);
                let _ = cmp.left.image.as_ref().unwrap().wait();
                let _ = cmp.right.image.as_ref().unwrap().wait();
                cmp.tick();
            }

            let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(dark, 1.0));
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            for key in ["compare-dialog", "compare-image-mode", "compare-side-before", "compare-side-after", "dialog-close"] {
                let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key} ({w}x{h}, dark={dark})"));
                assert!(rect[2] > 0.0 && rect[3] > 0.0, "{key} empty: {rect:?}");
                assert!(rect[0] >= 0.0 && rect[1] >= 0.0 && rect[0] + rect[2] <= w + 0.5 && rect[1] + rect[3] <= h + 0.5, "{key} clipped at {w}x{h}: {rect:?}");
            }

            // Switch to Swipe mode and verify divider/handle/pills & split step width change.
            rt.update(|s, _| {
                s.compare.as_mut().unwrap().set_image_mode(compare::ImageCompareMode::Swipe);
            });
            for _ in 0..3 {
                rt.frame(1.0 / 60.0);
            }
            for key in [
                "compare-swipe-stage",
                "compare-swipe-before-clip",
                "compare-swipe-divider",
                "compare-swipe-handle",
                "compare-swipe-before-pill",
                "compare-swipe-after-pill",
            ] {
                let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key} in swipe ({w}x{h}, dark={dark})"));
                assert!(rect[2] > 0.0 && rect[3] > 0.0, "{key} empty: {rect:?}");
            }
            let before_w = rt.presented("compare-swipe-before-clip").unwrap().0[2];
            rt.update(|s, _| s.compare.as_mut().unwrap().step_swipe(0.15));
            rt.frame(1.0 / 60.0);
            let after_w = rt.presented("compare-swipe-before-clip").unwrap().0[2];
            assert!(after_w > before_w + 20.0, "step_swipe widened clip: {before_w} -> {after_w}");
        }
    }

    // Text diff (changed + identical) at narrow 900x700 and desktop 1280x800.
    for (w, h) in [(1280.0_f32, 800.0_f32), (900.0, 700.0)] {
        let mut s = init();
        compare_text_scene(&mut s);
        let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        for key in ["compare-dialog", "compare-text-bar", "compare-text-mode", "compare-added-pill", "compare-removed-pill", "compare-diff-frame"] {
            let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key} ({w}x{h})"));
            assert!(rect[2] > 0.0 && rect[3] > 0.0 && rect[0] + rect[2] <= w + 0.5 && rect[1] + rect[3] <= h + 0.5, "{key} out of bounds at {w}x{h}: {rect:?}");
        }

        // Identical files show the blue identical pill instead of +/- chips.
        rt.update(|s, _| {
            let left = compare::CompareSide::new("same.txt".into(), String::new(), Some(4), compare::CompareRef::Mock { bytes: Arc::from(b"same".as_slice()) });
            let right = compare::CompareSide::new("same.txt".into(), String::new(), Some(4), compare::CompareRef::Mock { bytes: Arc::from(b"same".as_slice()) });
            let diff = rune_kit::diff::FileDiff::between_with(Some("same.txt".into()), Some("same.txt".into()), "same", "same", rune_kit::diff::DiffOptions::new());
            let mut modal = compare::CompareModal::new(9, compare::ComparePair { kind: compare::CompareKind::Text, left, right });
            modal.apply_text_diff(diff, 4, 4);
            s.compare = Some(modal);
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.presented("compare-identical-pill").is_some());
        assert!(
            !rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("compare-added-pill")),
            "active tree must not show +N pill when files are identical"
        );
    }
}

#[test]
fn options_transfers_shows_desktop_notifications_toggle_and_searches_it() {
    for (w, h) in [(1280.0_f32, 800.0_f32), (900.0, 700.0)] {
        let mut s = init();
        let mut view = settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings);
        view.search = rune::TextEdit::new("notific");
        view.at_end = true;
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
        let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
        for _ in 0..5 {
            rt.frame(1.0 / 60.0);
        }
        let (sw_rect, _) = rt
            .presented("opt-system-notifications")
            .unwrap_or_else(|| panic!("opt-system-notifications missing at {w}x{h}"));
        assert!(sw_rect[2] > 0.0 && sw_rect[3] > 0.0, "empty switch rect: {sw_rect:?}");
        assert!(
            sw_rect[0] >= 0.0 && sw_rect[1] >= 0.0 && sw_rect[0] + sw_rect[2] <= w + 0.5 && sw_rect[1] + sw_rect[3] <= h + 0.5,
            "opt-system-notifications clipped at {w}x{h}: {sw_rect:?}"
        );
        assert!(
            rt.presented("opt-tab-Transfers").is_some(),
            "Transfers tab must match 'notific' search query at {w}x{h}"
        );
    }
}

#[test]
fn account_window_is_non_resizable_and_titlebar_double_click_does_not_maximize() {
    let opts = account_window_options();
    assert!(!opts.resizable);
    let mut s = init();
    servers::ask_add(&mut s);
    let mut rt = rune::Runtime::new(s, ui::account_window_view, (980.0, 640.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (win_before, _) = rt.presented("account-window").expect("account-window");
    assert!(
        (win_before[2] - 980.0).abs() < 0.5 && (win_before[3] - 640.0).abs() < 0.5,
        "initial window bounds are (980, 640): {win_before:?}"
    );
    let (bar, _) = rt.presented("account-titlebar").expect("account-titlebar");
    let cx = bar[0] + bar[2] * 0.5;
    let cy = bar[1] + bar[3] * 0.5;
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_titlebar_action(), Some(rune::TitlebarAction::DoubleClick));
    let (win_after, _) = rt.presented("account-window").expect("account-window after double-click");
    assert_eq!(win_after, win_before, "window bounds stayed (980, 640) after titlebar double-click");
}

#[test]
fn runtime_mica_switches_live_without_restart() {
    use runtime::MicaSync;
    use settings::{Material, Theme};

    windows::MICA_ASKED.with(|a| a.set(None));
    windows::MICA_OFF_AT.with(|t| t.set(None));

    // Off-Windows (want == false) does nothing.
    assert_eq!(runtime::sync_mica_backdrop(false, Material::Mica, Theme::Dark, 1.0), None);
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), None);

    // Turning Mica on at runtime applies color scheme alongside backdrop so the promoted HWND
    // gets the right dark/light tint immediately.
    assert_eq!(
        runtime::sync_mica_backdrop(true, Material::Mica, Theme::Dark, 1.0),
        Some(MicaSync::Apply { scheme: rune::ColorScheme::Dark, backdrop: rune::WindowBackdrop::Mica })
    );
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), Some(Material::Mica));

    // Unchanged material does not re-emit.
    assert_eq!(runtime::sync_mica_backdrop(true, Material::Mica, Theme::Dark, 1.1), None);

    // Switching Mica -> MicaAlt -> Acrylic updates immediately.
    assert_eq!(
        runtime::sync_mica_backdrop(true, Material::MicaAlt, Theme::Dark, 1.2),
        Some(MicaSync::Apply { scheme: rune::ColorScheme::Dark, backdrop: rune::WindowBackdrop::MicaAlt })
    );
    assert_eq!(
        runtime::sync_mica_backdrop(true, Material::Acrylic, Theme::Light, 1.3),
        Some(MicaSync::Apply { scheme: rune::ColorScheme::Light, backdrop: rune::WindowBackdrop::Acrylic })
    );

    // Turning off waits MICA_FADE before clearing so the solid page fill fades in cleanly.
    let fade_end = 10.0 + windows::MICA_FADE;
    assert_eq!(runtime::sync_mica_backdrop(false, Material::Acrylic, Theme::Light, 10.0), Some(MicaSync::WakeAt(fade_end)));
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), Some(Material::Acrylic));
    assert_eq!(runtime::sync_mica_backdrop(false, Material::Acrylic, Theme::Light, 10.2), Some(MicaSync::WakeAt(fade_end)));
    assert_eq!(runtime::sync_mica_backdrop(false, Material::Acrylic, Theme::Light, fade_end), Some(MicaSync::Clear));
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), None);

    // End-to-end through poll(): enabling Mica at runtime without starting with it works on
    // Windows and stays a no-op off Windows.
    let mut s = init();
    s.settings.mica = true;
    s.settings.material = Material::Mica;
    poll(&mut s, 20.0, &mut Tx::default());
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), cfg!(windows).then_some(Material::Mica));
    s.settings.material = Material::Acrylic;
    poll(&mut s, 20.1, &mut Tx::default());
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), cfg!(windows).then_some(Material::Acrylic));
    s.settings.mica = false;
    poll(&mut s, 20.2, &mut Tx::default());
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), cfg!(windows).then_some(Material::Acrylic));
    poll(&mut s, 20.2 + windows::MICA_FADE, &mut Tx::default());
    assert_eq!(windows::MICA_ASKED.with(std::cell::Cell::get), None);

    windows::MICA_ASKED.with(|a| a.set(None));
    windows::MICA_OFF_AT.with(|t| t.set(None));
}

#[cfg(not(windows))]
#[test]
fn the_windows_background_isnt_offered_elsewhere() {
    let mut s = init();
    s.settings.mica = true;
    let view = settings::OptionsView::open(settings::OptionsTab::Experimental, &s.settings);
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("opt-acrylic").is_some());
    assert!(rt.find("opt-mica").is_none() && rt.find("row-material").is_none());
}

#[cfg(windows)]
#[test]
fn options_experimental_mica_badges_and_no_restart_button() {
    crate::MICA_SEEN.store(false, Ordering::Relaxed);

    let mut s = init();
    s.settings.mica = true;
    s.settings.material = settings::Material::Mica;
    let view = settings::OptionsView::open(settings::OptionsTab::Experimental, &s.settings);
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    // Promoting state: Mica enabled and supported, backdrop not active yet.
    rt.set_window_backdrop_supported(rune::WindowBackdrop::Mica, true);
    rt.set_window_backdrop(rune::WindowBackdrop::None);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    let footer_buttons = |rt: &rune::Runtime<State>| -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.path.contains("opt-footer") && e.role == "button")
            .filter_map(|e| e.label.or(e.text))
            .collect()
    };
    let mica_texts = |rt: &rune::Runtime<State>| -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.path.contains("opt-mica"))
            .filter_map(|e| e.text)
            .collect()
    };

    // Footer has only Done (no Restart button).
    assert_eq!(footer_buttons(&rt), vec![t!("common.done").to_string()]);
    // While promoting (supported == true, active == false): neither "On" nor "Not accepted".
    let promoting = mica_texts(&rt);
    assert!(!promoting.iter().any(|txt| txt == t!("ui.on_badge")), "unexpected On badge while promoting: {promoting:?}");
    assert!(!promoting.iter().any(|txt| txt == t!("ui.not_accepted_by_windows")), "false refusal while promoting: {promoting:?}");
    assert!(rt.presented("row-material").is_some(), "effect selector shows when Mica is enabled");

    // Active state: shows "On" badge.
    rt.set_window_backdrop(rune::WindowBackdrop::Mica);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    let active = mica_texts(&rt);
    assert!(active.iter().any(|txt| txt == t!("ui.on_badge")), "expected On badge when active: {active:?}");
    assert!(!active.iter().any(|txt| txt == t!("ui.not_accepted_by_windows")));
    assert!(crate::MICA_SEEN.load(Ordering::Relaxed));

    // Unsupported state (never seen on this window): shows "Not accepted by Windows" on Windows only.
    crate::MICA_SEEN.store(false, Ordering::Relaxed);
    rt.set_window_backdrop(rune::WindowBackdrop::None);
    rt.set_window_backdrop_supported(rune::WindowBackdrop::Mica, false);
    for _ in 0..2 {
        rt.frame(1.0 / 60.0);
    }
    let refused = mica_texts(&rt);
    assert_eq!(
        refused.iter().any(|txt| txt == t!("ui.not_accepted_by_windows")),
        cfg!(windows),
        "refusal badge mismatch: {refused:?}"
    );
    assert_eq!(
        refused.iter().any(|txt| txt.contains(t!("ui.windows_didnt_turn_the_effect"))),
        cfg!(windows),
        "refusal note mismatch: {refused:?}"
    );

    crate::MICA_SEEN.store(false, Ordering::Relaxed);
}

fn anim_test_runtime(with_poll: bool) -> rune::Runtime<State> {
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.settings.animations = true;
    s.settings.animate_zoom = true;
    s.settings.animate_selection = true;
    s.settings.animate_clipboard = true;
    for p in 0..MAX_PANES {
        s.panes[p].go(Location::Mock(Vec::new()));
        s.panes[p].folder_time = None;
        s.panes[p].set_entries(Ok(entries(0, 10)));
        s.panes[p].view_mode = model::ViewMode::Details;
    }
    s.panes[0].cursor = Some("f0".into());
    s.panes[0].selected = ["f0".to_string()].into();
    s.panes[0].anchor = Some("f0".into());
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    if with_poll {
        rt.poll = Some(crate::poll);
    }
    rt.window_focus(true);
    rt.frame(1.0 / 240.0);
    rt
}

#[test]
fn active_ui_animations_request_zero_wake_until_settled() {
    // Handler-initiated wakes (zoom and keyboard selection in pane_keys) request Duration::ZERO.
    let mut handler_rt = anim_test_runtime(false);
    handler_rt.poll = Some(|s, now, _| {
        s.now = now;
        false
    });
    handler_rt.update(|s, tx| {
        s.now = tx.clock();
        tx.focus(pane_key(0), true);
    });
    handler_rt.frame(1.0 / 240.0);
    assert_ne!(handler_rt.next_wake(), Some(std::time::Duration::ZERO));

    let ctrl = Mods { ctrl: !cfg!(target_os = "macos"), cmd: cfg!(target_os = "macos"), ..Mods::default() };
    handler_rt.key(KeyEvent { key: Key::Command('='), mods: ctrl });
    handler_rt.frame(1.0 / 240.0);
    assert!(handler_rt.state.zoom[0].is_animating());
    assert_eq!(handler_rt.next_wake(), Some(std::time::Duration::ZERO), "Ctrl+= handler wake");

    handler_rt.key(KeyEvent::from(Key::Down));
    handler_rt.frame(1.0 / 240.0);
    assert!(handler_rt.state.kbd_sel[0].is_active());
    assert_eq!(handler_rt.next_wake(), Some(std::time::Duration::ZERO), "Arrow handler wake");

    // Poll-driven continuation wakes for all five UI animation tracks request Duration::ZERO
    // while active and stop requesting Duration::ZERO once settled.
    let mut rt = anim_test_runtime(true);
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO));

    // 1. Zoom
    rt.update(|s, _| assert!(s.zoom[0].step_by(1.0, s.now, true)));
    rt.frame(1.0 / 240.0);
    assert!(rt.state.zoom[0].is_animating());
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO), "zoom active wake");
    rt.frame(anim::ZOOM_DURATION + 0.01);
    assert!(!rt.state.zoom[0].is_animating());
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO), "zoom settled wake");

    // 2. Keyboard selection glide
    rt.update(|s, _| s.kbd_sel[0].start(0, 5, s.now));
    rt.frame(1.0 / 240.0);
    assert!(rt.state.kbd_sel[0].is_active());
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO), "kbd_sel active wake");
    rt.frame(anim::ZOOM_DURATION + 0.01);
    assert!(!rt.state.kbd_sel[0].is_active());
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO), "kbd_sel settled wake");

    // 3. Sort row reorder
    rt.update(|s, _| {
        let mut off = std::collections::HashMap::new();
        off.insert("f0".to_string(), 2.0);
        s.row_reorder[0].start(off, s.now);
    });
    rt.frame(1.0 / 240.0);
    assert!(rt.state.row_reorder[0].is_active());
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO), "row_reorder active wake");
    rt.frame(anim::ZOOM_DURATION + 0.01);
    assert!(!rt.state.row_reorder[0].is_active());
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO), "row_reorder settled wake");

    // 4. Lasso fade
    rt.update(|s, _| {
        s.lasso_fade = Some(anim::LassoFade { pane: 0, rect: [10.0, 40.0, 80.0, 60.0], started: s.now });
    });
    rt.frame(1.0 / 240.0);
    assert!(rt.state.lasso_fade.is_some());
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO), "lasso_fade active wake");
    rt.frame(anim::LASSO_FADE_DURATION + 0.01);
    assert!(rt.state.lasso_fade.is_none());
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO), "lasso_fade settled wake");

    // 5. Clipboard wiggle
    rt.update(|s, _| {
        let item = s.panes[0].entries[0].clone();
        s.clip = Some(actions::Clip {
            mode: actions::ClipMode::Copy,
            from: s.panes[0].loc.clone(),
            items: vec![item],
            picked_at: s.now,
        });
    });
    rt.frame(1.0 / 240.0);
    assert_eq!(rt.next_wake(), Some(std::time::Duration::ZERO), "clipboard wiggle active wake");
    rt.frame(anim::WIGGLE_TOTAL + 0.01);
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO), "clipboard wiggle settled wake");
}

#[test]
fn zoom_steps_at_240hz_without_stalling_near_end() {
    let mut rt = anim_test_runtime(true);
    let dt = 1.0 / 240.0;
    rt.update(|s, _| assert!(s.zoom[0].step_by(1.0, s.now, true)));
    let target = rt.state.zoom[0].target;
    let mut prev = rt.state.zoom[0].row_height();
    let mut advances = 0usize;
    let mut steps = 0usize;

    // 180 ms at 240 Hz is ~44 frames; allow a small margin and fail if it stalls.
    while rt.state.zoom[0].is_animating() && steps < 80 {
        rt.frame(dt);
        steps += 1;
        let cur = rt.state.zoom[0].row_height();
        assert!(cur >= prev, "zoom row_height must be monotonic: {prev} -> {cur}");
        if cur > prev {
            advances += 1;
        }
        prev = cur;
        if rt.state.zoom[0].is_animating() {
            assert_eq!(
                rt.next_wake(),
                Some(std::time::Duration::ZERO),
                "active zoom must keep requesting Duration::ZERO at step {steps} (row_height={cur}, target={target})",
            );
        }
    }

    assert!(!rt.state.zoom[0].is_animating(), "zoom must finish within {steps} frames at 240 Hz");
    assert!((rt.state.zoom[0].row_height() - target).abs() < 1e-6, "zoom must reach exact target");
    assert!(advances >= 35, "expected smooth 240 Hz progression across 180 ms, got {advances} advancing frames");
    assert_ne!(rt.next_wake(), Some(std::time::Duration::ZERO), "settled zoom must stop requesting Duration::ZERO");
}

#[test]
fn options_switch_stretches_on_hover_and_restores_on_leave() {
    let mut s = init();
    let view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    let thumb_rect = |rt: &rune::Runtime<State>| -> [f32; 4] {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.path.ends_with("sw-opt-open-at-login/thumb"))
            .expect("opt-open-at-login switch thumb")
            .rect
    };

    let [sx, sy, sw, sh] = rt.presented("sw-opt-open-at-login").expect("sw-opt-open-at-login").0;
    let r0 = thumb_rect(&rt);
    assert!((r0[2] - 16.0).abs() < 0.1, "resting knob width should be 16 pt, got {}", r0[2]);
    assert!(((r0[0] - sx) - 2.0).abs() < 0.2, "OFF knob should sit 2 pt from left edge, got {}", r0[0] - sx);
    assert!(((r0[1] - sy) - 2.0).abs() < 0.2, "knob should sit 2 pt from top edge, got {}", r0[1] - sy);

    rt.pointer_move(sx + sw * 0.5, sy + sh * 0.5);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let rh = thumb_rect(&rt);
    assert!(rh[2] > 16.5 && rh[2] <= 19.2, "hovered knob should stretch toward 19 pt, got {}", rh[2]);

    rt.pointer_move(10.0, 10.0);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let rl = thumb_rect(&rt);
    assert!((rl[2] - 16.0).abs() < 0.2, "knob should return to 16 pt after leave, got {}", rl[2]);

    // Turned on: resting 16 pt knob pins 2 pt from the right edge of the 36 pt track (`x = 18`).
    rt.update(|s, _| s.settings.open_at_login = true);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let r_on = thumb_rect(&rt);
    assert!(((r_on[0] - sx) - 18.0).abs() < 0.2, "ON knob should sit 2 pt from right edge, got {}", r_on[0] - sx);
}

#[test]
fn options_cache_renders_bar_chart_and_callouts() {
    let mut s = init();
    cache_scene(&mut s, |p| {
        p.usage = Some(caches::Usage {
            drive: 3_565_158,
            mega: 48_211_968,
            dropbox: 0,
            b2: 0,
            box_cloud: 0,
            onedrive: 0,
            telegram: 0,
            s3: 0,
            seafile: 0,
        });
        p.confirming = true;
        p.error = Some("Erro de teste ao limpar cache".into());
    });
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.presented("cache-chart").is_some(), "BarChart should render when cache usage > 0");
    let chart_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains("cache-chart"))
        .filter_map(|e| e.text)
        .collect();
    let mega_pos = chart_texts.iter().position(|x| x == t!("ui.mega_accounts")).expect("MEGA bar label");
    let drive_pos = chart_texts.iter().position(|x| x == t!("ui.google_drive_listings")).expect("Drive bar label");
    assert!(mega_pos < drive_pos, "bars should be sorted descending: {chart_texts:?}");
    assert!(!chart_texts.iter().any(|x| x == t!("ui.dropbox_accounts")), "zero-byte providers should be omitted");

    let confirm_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains("cache-confirm"))
        .filter_map(|e| e.text)
        .collect();
    assert!(confirm_texts.iter().any(|x| x == t!("ui.clear_the_cache")), "confirm Callout title missing: {confirm_texts:?}");
    let err_texts: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains("cache-error"))
        .filter_map(|e| e.text)
        .collect();
    assert!(err_texts.iter().any(|x| x == "Erro de teste ao limpar cache"), "error Callout text missing: {err_texts:?}");
}

#[test]
fn options_logs_sanitizes_untrusted_ansi_and_control_sequences() {
    let s = init();
    let mut view = settings::OptionsView::open(settings::OptionsTab::Logs, &s.settings);
    view.set_logs(
        vec![
            "10:00:01.000 \x1b[2Kerro: \x1b[8msegredo\x1b[0m \x1bPpayload-swallow".into(),
            "10:00:02.000 aviso: HTTP 429 retry\rspoof".into(),
            "10:00:03.000 erro: falha após tentativa 3".into(),
        ],
        200,
    );
    assert_eq!(view.log_ansi.line_count(), 3, "DCS/StringSeq must not swallow later lines");
    let plain = view.log_ansi.plain_text();
    assert!(!plain.contains('\x1b'), "plain text must not contain ESC");
    assert!(!plain.contains('\r'), "plain text must not contain CR");
    assert!(plain.contains("10:00:01.000"), "CSI 2K must not erase timestamp");
    assert!(plain.contains("segredo"), "SGR 8 must not hide text");
    assert!(plain.contains("10:00:02.000"), "second line must survive");
    assert!(plain.contains("10:00:03.000"), "third line must survive");
    // Error line containing "tentativa" must still be styled red (31/error, bold), not yellow warning.
    // The first run is the dim timestamp; check the styled message run.
    let err_line = view.log_ansi.line(2).unwrap();
    assert!(
        err_line.runs().first().is_some_and(|r| r.style.dim),
        "timestamp run should be dim"
    );
    assert!(
        err_line
            .runs()
            .iter()
            .any(|r| r.style.fg == Some(rune_kit::AnsiColor::Indexed(1)) && r.style.bold),
        "error containing tentativa should stay bold red: {:?}",
        err_line.runs()
    );
    let warn_line = view.log_ansi.line(1).unwrap();
    assert!(
        warn_line
            .runs()
            .iter()
            .any(|r| r.style.fg == Some(rune_kit::AnsiColor::Indexed(3))),
        "HTTP 429 warning should be amber/yellow: {:?}",
        warn_line.runs()
    );
}

#[test]
fn options_logs_uses_log_view_find_bar_and_copy_button() {
    let mut s = init();
    let mut view = settings::OptionsView::open(settings::OptionsTab::Logs, &s.settings);
    view.set_logs(
        vec![
            "10:00:01.000 conta Google conectada: voce@gmail.com".into(),
            "10:00:02.000 aviso: HTTP 429 recebido; tentativa 2".into(),
            "10:00:03.000 erro: HTTP 500 falha no servidor".into(),
        ],
        200,
    );
    view.log_filter = rune::TextEdit::new("HTTP");
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    assert!(rt.presented("log-box").is_some(), "LogView should mount");
    assert!(rt.presented("log-find").is_some(), "FindBar should mount");
    assert!(rt.presented("log-copy").is_some(), "CopyButton should mount");

    let [nx, ny, nw, nh] = rt.presented("log-toggle-numbers").expect("line numbers toggle").0;
    press_at(&mut rt, nx + nw * 0.5, ny + nh * 0.5);
    assert!(matches!(&rt.state.dialog, Some(actions::Dialog::Options(opt)) if !opt.log_line_numbers));

    let [wx, wy, ww, wh] = rt.presented("log-toggle-wrap").expect("wrap toggle").0;
    press_at(&mut rt, wx + ww * 0.5, wy + wh * 0.5);
    assert!(matches!(&rt.state.dialog, Some(actions::Dialog::Options(opt)) if !opt.log_wrap));

    // Step to next FindBar match.
    let next = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with("log-find/next"))
        .expect("FindBar next button");
    let [bx, by, bw, bh] = next.rect;
    press_at(&mut rt, bx + bw * 0.5, by + bh * 0.5);
    assert!(matches!(&rt.state.dialog, Some(actions::Dialog::Options(opt)) if opt.log_match_idx == 1));

    // Copy button captures trimmed plain text via tx.copy_then, flips CopyButtonState in the Ok(()) callback, and resets through runtime::poll.
    let expected = "10:00:01.000 conta Google conectada: voce@gmail.com\n10:00:02.000 aviso: HTTP 429 recebido; tentativa 2\n10:00:03.000 erro: HTTP 500 falha no servidor";
    let [cx, cy, cw, ch] = rt.presented("log-copy").expect("log-copy").0;
    press_at(&mut rt, cx + cw * 0.5, cy + ch * 0.5);
    rt.frame(0.0);
    assert_eq!(clip.content().map(|c| c.text().to_owned()).as_deref(), Some(expected));
    assert_eq!(rt.state.last_copied.as_deref(), Some(expected));
    assert!(
        matches!(&rt.state.dialog, Some(actions::Dialog::Options(opt)) if opt.log_copy.is_copied()),
        "tx.copy_then Ok(()) callback should mark CopyButton copied"
    );
    rt.update(|s, tx| {
        let now = s.now + rune_kit::CopyButton::DEFAULT_DURATION + 0.5;
        assert!(runtime::poll(s, now, tx), "runtime::poll should expire CopyButtonState");
        assert!(matches!(&s.dialog, Some(actions::Dialog::Options(opt)) if !opt.log_copy.is_copied()));
    });
}

#[test]
fn toast_stack_caps_at_three_evicts_oldest_and_sets_roles_and_countdown() {
    let mut s = init();
    let mut said = Vec::new();
    let mut push = |s: &mut State, msg: &str, err: bool, t: f64| {
        if err {
            fail(s, msg.into());
        } else {
            s.status = msg.into();
        }
        runtime::notice(s, t, &mut |text, how| said.push((text, how)));
    };
    push(&mut s, "Aviso 1", false, 0.0);
    push(&mut s, "Falha 2", true, 0.5);
    push(&mut s, "Aviso 3", false, 1.0);
    push(&mut s, "Aviso 4", false, 1.5);

    assert_eq!(s.notices.entries().len(), 3, "stack must stay bounded at VISIBLE (3)");
    let msgs: Vec<&str> = s.notices.entries().iter().map(|e| e.options.message.as_str()).collect();
    assert_eq!(msgs, vec!["Falha 2", "Aviso 3", "Aviso 4"], "oldest toast should be evicted");
    assert_eq!(said.len(), 4, "each of the 4 distinct notices should be announced once");
    assert_eq!(said[1], ("Falha 2".to_string(), LiveRegion::Assertive));
    assert_eq!(said[2], ("Aviso 3".to_string(), LiveRegion::Polite));

    let ids: Vec<u64> = s.notices.entries().iter().map(|e| e.id).collect();
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let elems = rt.elements();
    let region = elems
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("toast-region"))
        .expect("toast-region mounted");
    assert_eq!(region.label.as_deref(), Some(t!("notify.group_label")));
    for (i, id) in ids.iter().enumerate() {
        let key = format!("notice-{id}");
        let toast_el = elems
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("missing toast {key}"));
        let expected_role = if i == 0 { "alert" } else { "status" };
        assert_eq!(toast_el.role, expected_role, "wrong role on {key}");
        assert!(
            elems.iter().any(|e| !e.exiting && e.path.contains(&key) && e.key.as_deref() == Some("progress-fill")),
            "toast {key} should render its countdown bar fill"
        );
    }
}

#[test]
fn toast_stack_pauses_on_hover_and_focus_and_resumes_cleanly() {
    let mut s = init();
    s.status = "Primeiro aviso".into();
    runtime::notice(&mut s, 0.0, &mut |_, _| {});
    s.status = "Segundo aviso".into();
    runtime::notice(&mut s, 1.0, &mut |_, _| {});
    let first_id = s.notices.entries()[0].id;
    let second_id = s.notices.entries()[1].id;

    let mut tx = Tx::default();
    let main = runtime::NoticeWindow::Main;
    runtime::set_notice_hovered(&mut s, main, true, &mut tx);
    assert!(s.notices.is_paused());
    assert!(
        s.notices.entries().iter().all(|e| matches!(e.timer, rune_kit::ToastTimer::Paused { .. })),
        "hovering must pause every running timer"
    );
    // Past NOTICE_SECS while hovered: nothing expires.
    assert!(!runtime::notice(&mut s, 20.0, &mut |_, _| {}));
    assert_eq!(s.notices.entries().len(), 2);

    // Dismissing 1 of 2 while hovered must keep the remaining toast paused.
    runtime::dismiss_notice(&mut s, main, first_id);
    assert_eq!(s.notices.entries().len(), 1);
    assert!(s.notices.is_paused(), "last toast must stay paused while pointer remains inside");
    assert!(!runtime::notice(&mut s, 30.0, &mut |_, _| {}));

    // Focus-within also keeps timers paused after pointer leaves.
    runtime::set_notice_focused(&mut s, main, true, &mut tx);
    runtime::set_notice_hovered(&mut s, main, false, &mut tx);
    assert!(s.notices.is_paused(), "focus within must keep timer paused");
    assert!(!runtime::notice(&mut s, 40.0, &mut |_, _| {}));

    // Leaving focus resumes the timer with remaining time (Segundo aviso was due at 6.0 and
    // bare Tx::default() has clock()=0.0, so pausing stored left=6.0 and leaving sets due=6.0).
    runtime::set_notice_focused(&mut s, main, false, &mut tx);
    assert!(!s.notices.is_paused());
    let due = s.notices.next_due().expect("resumed toast must have a due time");
    assert!((due - 6.0).abs() < 0.01, "expected ~6 s remaining from tx.clock()=0, got due={due}");
    assert!(runtime::notice(&mut s, due, &mut |_, _| {}));
    assert!(s.notices.entries().is_empty());

    // Dismissing the last toast while hovered resets hover state so the next toast runs normally.
    s.status = "Terceiro aviso".into();
    runtime::notice(&mut s, 50.0, &mut |_, _| {});
    let third_id = s.notices.entries()[0].id;
    assert_ne!(third_id, second_id);
    runtime::set_notice_hovered(&mut s, main, true, &mut tx);
    runtime::dismiss_notice(&mut s, main, third_id);
    assert!(!s.notices.is_paused());
    s.status = "Quarto aviso".into();
    runtime::notice(&mut s, 51.0, &mut |_, _| {});
    assert!(!s.notices.is_paused(), "new toast after empty stack must run normally");
    assert!(s.notices.next_due().is_some());

    // Drive hover/leave through rune::Runtime without pre-calling notice() so stale s.now cannot
    // reset or immediately expire the toast (L1/D3), and confirm a wake deadline is scheduled.
    let mut s_rt = init();
    s_rt.status = "Hover via Runtime".into();
    let mut rt = rune::Runtime::new(s_rt, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.update(|s, _| {
        runtime::notice(s, 0.0, &mut |_, _| {});
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let [rx, ry, rw, rh] = rt.presented("toast-region").expect("toast-region").0;
    rt.frame(2.0);
    rt.pointer_move(rx + rw * 0.5, ry + rh * 0.5);
    rt.frame(0.0);
    assert!(rt.state.notices.is_paused(), "pointer entering toast-region must pause timer");
    rt.frame(3.0);
    rt.pointer_move(10.0, 10.0);
    rt.frame(0.0);
    assert!(!rt.state.notices.is_paused(), "pointer leaving toast-region must resume timer");
    // Hover entered at t=2.05 (left=2.95 s), left at t=5.05 (due=~8.0 s, wake=~2.95 s).
    // If stale s.now (0.0) were used, left would reset to 5.0 s and wake would be ~5.0 s.
    let due = rt.state.notices.next_due().expect("resumed toast must keep a valid future due time");
    assert!((due - 8.0).abs() < 0.15, "expected resumed due near 8.0 s, got {due}");
    assert!(
        rt.next_wake().is_some_and(|d| d > std::time::Duration::from_secs(2) && d < std::time::Duration::from_secs(4)),
        "leaving hover must schedule ~2.95 s wake, got {:?}",
        rt.next_wake()
    );
}

#[test]
fn toast_stack_close_and_undo_act_per_toast_and_clear_status_dismisses_front() {
    let mut s = init();
    let dir = std::env::temp_dir().join(format!("oe-toast-undo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let renamed = dir.join("nota.txt");
    std::fs::write(&renamed, "ok").unwrap();
    let steps = vec![undo::Step::Move { from: dir.join("notas.txt"), to: renamed }];
    let record = undo::Record { what: "renomear".into(), steps, reload: vec![Location::Local(dir.clone())] };
    let said = "Renomeado para \"nota.txt\".".to_string();
    undo::arrived(&mut s, undo::Answer::Did { record: Some(record), reload: Vec::new(), result: Ok(said.clone()) });
    s.status = said.clone();
    runtime::notice(&mut s, 0.0, &mut |_, _| {});
    s.status = "Outro aviso".into();
    runtime::notice(&mut s, 0.5, &mut |_, _| {});
    s.status = "Terceiro aviso".into();
    runtime::notice(&mut s, 1.0, &mut |_, _| {});
    assert_eq!(s.notices.entries().len(), 3);
    let mid_id = s.notices.entries()[1].id;
    let front_id = s.notices.entries()[2].id;

    // Clearing s.status dismisses only the matching front toast ("Terceiro aviso") and must
    // NOT resurrect an older stacked toast back into s.status / s.status_seen.
    s.status.clear();
    runtime::notice(&mut s, 1.1, &mut |_, _| {});
    assert!(s.status.is_empty(), "clearing s.status must not resurrect older stacked toasts");
    assert!(s.status_seen.is_empty(), "clearing s.status must leave s.status_seen empty");
    assert_eq!(s.notices.entries().len(), 2);
    assert_ne!(s.notices.front().unwrap().id, front_id);
    assert_eq!(s.notices.front().map(|e| e.options.message.as_str()), Some("Outro aviso"));

    let undo_id = s.notices.entries()[0].id;
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    // Click the close (×) button on the second toast ("Outro aviso") and confirm the undo toast stays.
    let mid_key = format!("notice-{mid_id}");
    let close_btn = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.contains(&mid_key) && e.key.as_deref() == Some("close"))
        .expect("close button on non-undo toast");
    let [cx, cy, cw, ch] = close_btn.rect;
    press_at(&mut rt, cx + cw * 0.5, cy + ch * 0.5);
    assert_eq!(rt.state.notices.entries().len(), 1);
    assert_eq!(rt.state.notices.front().map(|e| e.id), Some(undo_id));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    let undo_key = format!("notice-{undo_id}");
    let undo_btn = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.contains(&undo_key) && e.role == "button" && e.label.as_deref() == Some(t!("common.undo")))
        .or_else(|| {
            let elems = rt.elements();
            let text_el = elems.iter().find(|e| !e.exiting && e.path.contains(&undo_key) && e.text.as_deref() == Some(t!("common.undo")))?;
            elems.iter().find(|e| !e.exiting && e.role == "button" && text_el.path.starts_with(&e.path)).cloned()
        })
        .expect("undo button on toast");
    let [ux, uy, uw, uh] = undo_btn.rect;
    press_at(&mut rt, ux + uw * 0.5, uy + uh * 0.5);
    assert!(
        !rt.state.notices.entries().iter().any(|e| e.id == undo_id),
        "pressing Undo should dismiss its toast"
    );
    assert_eq!(rt.state.status, tr!("undo.undoing_what", what = "renomear"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn toast_stack_new_folder_clears_earlier_toast_undo_offer() {
    let mut s = init();
    let dir = std::env::temp_dir().join(format!("oe-toast-x1-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let renamed = dir.join("b.txt");
    std::fs::write(&renamed, "ok").unwrap();
    let r1 = undo::Record {
        what: "renomear".into(),
        steps: vec![undo::Step::Move { from: dir.join("a.txt"), to: renamed }],
        reload: vec![Location::Local(dir.clone())],
    };
    let rename_msg = "Renomeado para \"b.txt\".".to_string();
    undo::arrived(&mut s, undo::Answer::Did { record: Some(r1), reload: Vec::new(), result: Ok(rename_msg.clone()) });
    s.status = rename_msg.clone();
    runtime::notice(&mut s, 0.0, &mut |_, _| {});
    assert_eq!(s.undo.offers(&rename_msg), Some(false));

    // Direct push (same path as actions::mutate::new_folder) must clear the earlier toast's offer.
    let folder = dir.join("Nova pasta");
    std::fs::create_dir(&folder).unwrap();
    s.undo.push(undo::Record {
        what: "criar pasta".into(),
        steps: vec![undo::Step::RemoveDir { path: folder }],
        reload: vec![Location::Local(dir.clone())],
    });
    s.status = "Pasta \"Nova pasta\" criada.".into();
    runtime::notice(&mut s, 0.5, &mut |_, _| {});

    assert_eq!(s.undo.offers(&rename_msg), None, "earlier toast must not keep stale Desfazer offer");
    let first_id = s.notices.entries()[0].id;
    let first_key = format!("notice-{first_id}");
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        !rt.elements().iter().any(|e| !e.exiting && e.path.contains(&first_key) && e.text.as_deref() == Some(t!("common.undo"))),
        "earlier stacked toast must not render a Desfazer button after a newer direct undo push"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn toast_stack_poll_preserves_status_alert_after_handle_msg() {
    let mut s = init();
    s.outbox
        .send(Msg::Reached { pane: 0, moves: s.panes[0].moves, result: Err("Falha ao abrir pasta.".into()) })
        .unwrap();
    let mut tx = Tx::default();
    runtime::poll(&mut s, 1.0, &mut tx);
    assert_eq!(s.status_alert, "Falha ao abrir pasta.", "non-headless poll() callers read status_alert after poll()");
    assert_eq!(s.notices.front().map(|e| e.options.alert), Some(true), "alert toast should appear immediately");

    // A later non-error status clears status_alert.
    s.status = "Pasta aberta.".into();
    runtime::notice(&mut s, 1.5, &mut |_, _| {});
    assert!(s.status_alert.is_empty());
}

#[test]
fn toast_stack_picker_clock_and_close_preserve_main_deadlines() {
    let mut s = init();
    s.notices.record_main_clock(60.0);
    s.now = 60.0;
    s.status = "Aviso no seletor".into();
    let (changed, notice_now) = runtime::notice_picker(&mut s, 0.0, &mut |_, _| {});
    assert!(changed);
    assert!(notice_now >= 60.0, "picker notice must use main timeline, got {notice_now}");
    assert_eq!(s.now, 60.0, "picker poll must not overwrite main s.now");
    let due = s.notices.next_due().expect("picker toast deadline");
    assert!(due >= 64.9, "deadline must be on main timeline (~65 s), got {due}");
    assert!(!runtime::notice(&mut s, 60.5, &mut |_, _| {}));
    assert_eq!(s.notices.entries().len(), 1);

    let mut tx = Tx::default();
    s.notices.set_hovered(runtime::NoticeWindow::Picker, true, 0.5, &mut tx);
    assert!(s.notices.is_paused());
    assert!(s.notices.clear_window(runtime::NoticeWindow::Picker, 60.5));
    assert!(!s.notices.is_paused(), "closing picker must resume pause held only by picker");

    // When Main still holds hover, closing Picker must keep the stack paused until Main releases.
    s.notices.set_hovered(runtime::NoticeWindow::Picker, true, 0.6, &mut tx);
    s.notices.set_hovered(runtime::NoticeWindow::Main, true, 60.6, &mut tx);
    assert!(!s.notices.clear_window(runtime::NoticeWindow::Picker, 60.7));
    assert!(s.notices.is_paused(), "pause held by main must survive picker close");
    s.notices.set_hovered(runtime::NoticeWindow::Main, false, 60.8, &mut tx);
    assert!(!s.notices.is_paused(), "releasing main must resume pause");
}

#[test]
fn toast_stack_wakes_sibling_window_on_notice_updates() {
    let mut s = init();
    s.picker_shown = true;
    let mut tx = Tx::default();

    // Main poll pushing a new notice wakes the open picker window.
    s.status = "Aviso inicial".into();
    assert!(runtime::poll(&mut s, 10.0, &mut tx));
    assert!(s.picker_dirty, "runtime::poll must mark picker dirty when a notice starts");
    s.picker_dirty = false;
    s.main_dirty = false;

    // Hovering in picker pauses the stack and wakes main.
    runtime::set_notice_hovered(&mut s, runtime::NoticeWindow::Picker, true, &mut tx);
    assert!(s.main_dirty, "picker hover must mark main dirty");
    s.main_dirty = false;

    // Focus in main while picker already holds hover does not toggle held state.
    runtime::set_notice_focused(&mut s, runtime::NoticeWindow::Main, true, &mut tx);
    assert!(!s.picker_dirty, "already-paused focus change must not spuriously dirty picker");

    // Releasing picker while main still holds focus keeps it paused without waking main.
    runtime::set_notice_hovered(&mut s, runtime::NoticeWindow::Picker, false, &mut tx);
    assert!(!s.main_dirty, "releasing picker while main still holds focus must not dirty main");

    // Releasing main resumes the stack and wakes picker.
    runtime::set_notice_focused(&mut s, runtime::NoticeWindow::Main, false, &mut tx);
    assert!(s.picker_dirty, "resuming from main focus must mark picker dirty");
    s.picker_dirty = false;

    // Picker poll expiring the toast wakes main so it clears the expired toast too.
    let due = s.notices.next_due().expect("running toast deadline");
    s.notices.record_main_clock(due + 0.1);
    assert!(windows::poll_picker_window(&mut s, 0.0, &mut tx));
    assert!(s.notices.entries().is_empty());
    assert!(s.main_dirty, "poll_picker_window must mark main dirty when a notice expires");
    s.main_dirty = false;

    // Dismissing in picker wakes main, and dismissing in main wakes picker (only while shown).
    s.status = "Outro aviso".into();
    runtime::notice(&mut s, due + 1.0, &mut |_, _| {});
    let id = s.notices.entries()[0].id;
    runtime::dismiss_notice(&mut s, runtime::NoticeWindow::Picker, id);
    assert!(s.main_dirty, "dismissing in picker must mark main dirty");
    s.main_dirty = false;

    s.status = "Terceiro aviso".into();
    runtime::notice(&mut s, due + 2.0, &mut |_, _| {});
    let id = s.notices.entries()[0].id;
    runtime::dismiss_notice(&mut s, runtime::NoticeWindow::Main, id);
    assert!(s.picker_dirty, "dismissing in main must mark picker dirty while picker is open");
    s.picker_dirty = false;

    s.picker_shown = false;
    s.status = "Sem seletor".into();
    runtime::notice(&mut s, due + 3.0, &mut |_, _| {});
    let id = s.notices.entries()[0].id;
    runtime::dismiss_notice(&mut s, runtime::NoticeWindow::Main, id);
    assert!(!s.picker_dirty, "dismissing in main must not dirty closed picker");
}

#[test]
fn alert_dialogs_use_alertdialog_role_and_ignore_outside_click() {
    // 1. Purge (small_alert_dialog) uses role="alertdialog" and ignores outside clicks.
    let mut s = init();
    s.dialog = Some(actions::Dialog::Purge {
        loc: Location::Local(std::path::PathBuf::from(".")),
        items: vec![Entry {
            id: "a".into(),
            name: "arquivo.txt".into(),
            is_dir: false,
            size: Some(12),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }],
    });
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let purge_el = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("purge-dialog"))
        .expect("purge-dialog mounted");
    assert_eq!(purge_el.role, "alertdialog");
    press_at(&mut rt, 10.0, 10.0);
    assert!(rt.state.dialog.is_some(), "outside click must NOT dismiss Purge alertdialog");
    let [cx, cy, cw, ch] = rt.presented("cancel").expect("cancel button").0;
    press_at(&mut rt, cx + cw * 0.5, cy + ch * 0.5);
    assert!(rt.state.dialog.is_none(), "Cancel must close Purge alertdialog");

    // 2. Conflict (alert_page_dialog) uses role="alertdialog" and ignores outside clicks.
    let mut s2 = init();
    clash_scene(&mut s2, true);
    let mut rt2 = rune::Runtime::new(s2, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt2.frame(1.0 / 60.0);
    }
    let conflict_el = rt2
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("conflict-dialog"))
        .expect("conflict-dialog mounted");
    assert_eq!(conflict_el.role, "alertdialog");
    press_at(&mut rt2, 10.0, 10.0);
    assert!(rt2.state.dialog.is_some(), "outside click must NOT dismiss Conflict alertdialog");
    let [kx, ky, kw, kh] = rt2.presented("conflict-cancel").expect("conflict-cancel").0;
    press_at(&mut rt2, kx + kw * 0.5, ky + kh * 0.5);
    assert!(rt2.state.dialog.is_none(), "Cancel must close Conflict alertdialog");

    // 3. Non-alert Rename (small_dialog) keeps role="dialog" and DOES close on outside click.
    let mut s3 = init();
    s3.dialog = Some(actions::Dialog::Rename {
        pane: 0,
        loc: Location::Local(std::path::PathBuf::from(".")),
        item: Entry {
            id: "a".into(),
            name: "arquivo.txt".into(),
            is_dir: false,
            size: Some(12),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        },
        error: None,
    });
    let mut rt3 = rune::Runtime::new(s3, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt3.frame(1.0 / 60.0);
    }
    let name_el = rt3
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("name-dialog"))
        .expect("name-dialog mounted");
    assert_eq!(name_el.role, "dialog");
    press_at(&mut rt3, 10.0, 10.0);
    assert!(rt3.state.dialog.is_none(), "outside click should still dismiss non-alert Rename dialog");
}

#[test]
fn share_dialog_copy_link_uses_copy_button_with_clipboard_ack() {
    let mut s = init();
    share_scene(&mut s);
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let [bx, by, bw, bh] = rt.presented("copy-link").expect("copy-link CopyButton").0;
    press_at(&mut rt, bx + bw * 0.5, by + bh * 0.5);
    rt.frame(0.0);
    let expected = "https://drive.google.com/file/d/x/view";
    assert_eq!(clip.content().map(|c| c.text().to_owned()).as_deref(), Some(expected));
    assert_eq!(rt.state.last_copied.as_deref(), Some(expected));
    assert_eq!(rt.state.status, t!("sharing.link_copied"));
    assert!(
        matches!(&rt.state.dialog, Some(actions::Dialog::Share(sh)) if sh.link_copy.is_copied()),
        "tx.copy_then Ok(()) callback should mark Share copy-link button as copied"
    );
    rt.update(|s, tx| {
        let now = s.now + rune_kit::CopyButton::DEFAULT_DURATION + 0.5;
        assert!(runtime::poll(s, now, tx), "runtime::poll should expire Share link_copy");
        assert!(matches!(&s.dialog, Some(actions::Dialog::Share(sh)) if !sh.link_copy.is_copied()));
    });

    // When Share is hosted inside the picker window, runtime::poll must not consume its expiry;
    // poll_picker_window owns it on the picker's clock.
    press_at(&mut rt, bx + bw * 0.5, by + bh * 0.5);
    rt.frame(0.0);
    assert!(matches!(&rt.state.dialog, Some(actions::Dialog::Share(sh)) if sh.link_copy.is_copied()));
    rt.state.dialog_in_picker = true;
    rt.update(|s, tx| {
        let now = s.now + rune_kit::CopyButton::DEFAULT_DURATION + 0.5;
        let _ = runtime::poll(s, now, tx);
        assert!(
            matches!(&s.dialog, Some(actions::Dialog::Share(sh)) if sh.link_copy.is_copied()),
            "runtime::poll must leave picker-hosted Share link_copy to poll_picker_window"
        );
        assert!(
            windows::poll_picker_window(s, now, tx),
            "poll_picker_window should expire picker-hosted Share link_copy"
        );
        assert!(matches!(&s.dialog, Some(actions::Dialog::Share(sh)) if !sh.link_copy.is_copied()));
    });
}

#[test]
fn account_cert_copy_button_copies_fingerprint_and_expires() {
    let fp = "75:25:66:B8:60:50:B3:6B:5E:1A:58:FE:38:DE:1A:DB:F5:D6:86:41:DC:8C:9F:50:75:A6:E5:33:69:5A:A6:36";
    let mut s = init();
    let mut f = servers::Form::for_provider(servers::Provider::WebDav);
    f.protocol = openexplorer_remote::Protocol::Davs;
    f.host = rune::TextEdit::new("nas.local");
    f.user = rune::TextEdit::new("ana");
    f.untrusted = Some(openexplorer_remote::Rejected {
        fingerprint: fp.into(),
        why: "certificado próprio".into(),
    });
    s.open_account_form(f);

    let mut rt = rune::Runtime::new(s, ui::account_window_view, (980.0, 900.0), rune::Env::new(false, 1.0));
    let clip = rune::clipboard::memory();
    rt.use_clipboard(&clip);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.presented("untrusted").is_some(), "untrusted Callout should mount");
    let [cx, cy, cw, ch] = rt.presented("cert-copy").expect("cert-copy CopyButton").0;
    press_at(&mut rt, cx + cw * 0.5, cy + ch * 0.5);
    rt.frame(0.0);
    assert_eq!(clip.content().map(|c| c.text().to_owned()).as_deref(), Some(fp));
    assert_eq!(rt.state.last_copied.as_deref(), Some(fp));
    assert!(
        rt.state.account_form.as_ref().is_some_and(|f| f.cert_copy.is_copied()),
        "tx.copy_then Ok(()) callback should mark cert-copy button as copied"
    );
    rt.update(|s, tx| {
        let now = s.now + rune_kit::CopyButton::DEFAULT_DURATION + 0.5;
        assert!(
            windows::poll_account_window(s, now, tx),
            "poll_account_window should expire cert_copy"
        );
        assert!(s.account_form.as_ref().is_some_and(|f| !f.cert_copy.is_copied()));
    });
}

#[test]
fn non_oauth_hover_tip_uses_hover_card_and_closes_on_pin_x() {
    // 1. Task log date tip uses HoverCard overlay, stays on pin, and closes via X.
    let mut s = init();
    tasks_ui::scene_editor(&mut s, "sample-copy", tasks_ui::Section::Log);
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let [tx, ty, tw, th] = rt.presented("tip-task-log-date").expect("tip-task-log-date trigger").0;
    let (px, py) = (tx + tw * 0.5, ty + th * 0.5);
    rt.pointer_move(px, py);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| {
        tips::tick(&mut s.tasks.tip, 0.0);
        tips::tick(&mut s.tasks.tip, tips::OPEN_DELAY);
    });
    rt.frame(1.0 / 60.0);
    let card_title = t!("tasks_ui.one_file_a_day");
    let card_el = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.role == "dialog" && e.label.as_deref() == Some(card_title));
    assert!(card_el.is_some(), "HoverCard overlay should mount with dialog role after OPEN_DELAY");

    // Pin by clicking the (i) icon, move away, then close via X.
    press_at(&mut rt, px, py);
    rt.pointer_move(10.0, 10.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.tasks.tip.as_ref().is_some_and(|t| t.pinned && t.shown));
    let [cx, cy, cw, ch] = rt.presented("tip-task-log-date-close").expect("close button").0;
    press_at(&mut rt, cx + cw * 0.5, cy + ch * 0.5);
    assert!(rt.state.tasks.tip.is_none(), "X must close pinned HoverCard tip");

    // 2. Account window "about" tip also mounts HoverCard overlay.
    let mut s2 = init();
    let mut f = servers::Form::for_provider(servers::Provider::GoogleDrive);
    f.custom_oauth = false;
    f.tip = Some(tips::Tip::hovered("about"));
    s2.open_account_form(f);
    let mut rt2 = rune::Runtime::new(s2, ui::account_window_view, (980.0, 640.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt2.frame(1.0 / 60.0);
    }
    let about_title = t!("ui.how_it_works");
    assert!(
        rt2.elements().into_iter().any(|e| !e.exiting && e.role == "dialog" && e.label.as_deref() == Some(about_title)),
        "account window about HoverCard should mount"
    );
}
