use super::*;

/// Este Computador lists the disks by letter, by the names the system gave once they come;
/// a disk opens at its root, Up from it lands back on it, and a disk mounted shows there.
/// The disks themselves can't be deleted, renamed or pasted into.
#[test]
fn this_pc_lists_the_disks() {
    let mut s = init();
    // The disks as each system has them: by letter on Windows; elsewhere `/` and the
    // folders others are mounted in.
    let disk = |l: &str| match l {
        _ if cfg!(windows) => PathBuf::from(format!("{l}:\\")),
        "C" => PathBuf::from("/"),
        _ => PathBuf::from(format!("/mnt/{}", l.to_lowercase())),
    };
    let id = |l: &str| disk(l).display().to_string();
    let ids = |l: &[&str]| l.iter().map(|l| id(l)).collect::<Vec<_>>();
    s.local_drives = vec![(disk("C"), model::DriveKind::Fixed), (disk("W"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Network)];
    let alt = r"AltMount (\\server) (X:)";
    s.drive_names = [(disk("X"), alt.to_string())].into();
    navigate(&mut s, 0, Location::Computer);
    let rows = |s: &State| s.panes[0].entries.iter().map(|e| (e.id.clone(), e.name.clone())).collect::<Vec<_>>();
    let (c, w) = if cfg!(windows) { ("Disco local (C:)", "Disco local (W:)") } else { ("Disco local (/)", "w") };
    assert_eq!(rows(&s), [(id("C"), c.into()), (id("W"), w.into()), (id("X"), alt.into())]);
    // The names come: the rows take them, still by letter.
    tree::drive_names(&mut s, vec![(disk("C"), "Disco Local (C:)".into()), (disk("W"), "Zeta (W:)".into()), (disk("X"), alt.into())]);
    assert_eq!(rows(&s).into_iter().map(|(_, n)| n).collect::<Vec<_>>(), ["Disco Local (C:)", "Zeta (W:)", alt]);
    // Nothing to change on the disks themselves.
    assert!(!actions::editable(&Location::Computer) && !actions::items_editable(&Location::Computer));
    s.panes[0].selected = [id("C")].into();
    actions::ask_delete(&mut s, 0);
    assert!(s.dialog.is_none());
    // A disk mounted joins the list.
    tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (disk("E"), model::DriveKind::Removable), (disk("W"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Network)]);
    assert_eq!(rows(&s).into_iter().map(|(id, _)| id).collect::<Vec<_>>(), ids(&["C", "E", "W", "X"]));
    // One names job at a time: asked while one runs, it runs again after.
    assert!(s.names_asking);
    tree::read_drive_names(&mut s);
    assert!(s.names_again);
    // Names read before E: came are left for the newer reading, which starts now.
    tree::drive_names(&mut s, vec![(disk("C"), "Antigo (C:)".into()), (disk("W"), "Zeta (W:)".into()), (disk("X"), alt.into())]);
    assert_eq!(rows(&s)[0].1, "Disco Local (C:)");
    assert!(s.names_asking && !s.names_again);
    // A letter taken by another disk loses the old disk's name.
    tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (disk("E"), model::DriveKind::Removable), (disk("W"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Removable)]);
    assert_eq!(rows(&s)[3].1, if cfg!(windows) { "Unidade removível (X:)" } else { "x" });
    // A tab left on Este Computador lists the disks as they are when it comes back.
    tabs::open_new_tab(&mut s, 0, Location::Mock(Vec::new()));
    tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (disk("W"), model::DriveKind::Fixed)]);
    tabs::select_tab(&mut s, 0, 0);
    assert_eq!(s.panes[0].loc, Location::Computer);
    assert_eq!(rows(&s).into_iter().map(|(id, _)| id).collect::<Vec<_>>(), ids(&["C", "W"]));
    // A disk opens at its root; Up comes back to it.
    let w = s.panes[0].entries.iter().find(|e| e.id == id("W")).cloned().unwrap();
    assert_eq!(folder_in(&Location::Computer, &w), Location::Local(disk("W")));
    navigate(&mut s, 0, Location::Local(disk("W")));
    go_up(&mut s, 0);
    assert_eq!(s.panes[0].loc, Location::Computer);
    assert_eq!(s.panes[0].cursor, Some(id("W")));
    assert!(s.panes[0].selected.contains(&id("W")));
    // A search from here looks through the whole computer.
    s.search[0] = rune::TextEdit::new("notas");
    actions::search_computer(&mut s, 0);
    assert!(matches!(&s.panes[0].loc, Location::Found(f) if f.within.is_none() && f.text == "notas"));
    // Emptied, the field takes the pane back to Este Computador.
    s.search[0] = rune::TextEdit::new("");
    actions::search_computer(&mut s, 0);
    assert_eq!(s.panes[0].loc, Location::Computer);
    // The × in the field does the same.
    s.search[0] = rune::TextEdit::new("notas");
    actions::search_computer(&mut s, 0);
    actions::clear_search(&mut s, 0);
    assert_eq!(s.panes[0].loc, Location::Computer);
    assert!(s.search[0].text.is_empty());
    // A volume mounted in a folder (/media/ana/PEN) goes up to Este Computador too.
    let pen = disk("C").join("media").join("PEN");
    tree::drives_changed(&mut s, vec![(disk("C"), model::DriveKind::Fixed), (pen.clone(), model::DriveKind::Removable)]);
    navigate(&mut s, 0, Location::Local(pen.clone()));
    go_up(&mut s, 0);
    assert_eq!(s.panes[0].loc, Location::Computer);
    assert_eq!(s.panes[0].cursor.as_deref(), Some(mounts::disk_id(&pen).as_str()));
    // A folder in it goes up as any folder does.
    navigate(&mut s, 0, Location::Local(pen.join("Fotos")));
    go_up(&mut s, 0);
    assert_eq!(s.panes[0].loc, Location::Local(pen));
}

/// Unidades lists each disk with its free space in a bar under its name, right after
/// Área de Trabalho; a press on it shows Este Computador as tiles, the disks first, then the
/// cloud accounts shown in Drives, which open on a press. A cloud account under Contas has
/// its quota's bar where its service reports one; one without (a server) has none.
#[test]
fn drives_show_free_space_in_the_tree_and_este_computador() {
    let mut s = init();
    accounts_hub_scene(&mut s);
    s.main_tab = MainTab::Explore;
    let disk = |l: &str| if cfg!(windows) { PathBuf::from(format!("{l}:\\")) } else { PathBuf::from(format!("/mnt/{}", l.to_lowercase())) };
    let gib = 1u64 << 30;
    s.local_drives = vec![(disk("C"), model::DriveKind::Fixed), (disk("D"), model::DriveKind::Fixed), (disk("E"), model::DriveKind::Removable)];
    s.disk_space = [(disk("C"), mounts::DiskSpace { total: 100 * gib, free: 5 * gib }), (disk("D"), mounts::DiskSpace { total: 100 * gib, free: 60 * gib })].into();
    s.tree.version += 1;

    // Storage section header and its disks, one row each, which go to the disk but don't open.
    let lines = tree::lines(&s, 0);
    let at = lines.iter().position(|l| matches!(l, tree::Line::Section { section: sidebar::SidebarSection::Storage, .. })).expect("Storage");
    let disks: Vec<&tree::Node> = lines[at + 1..at + 4].iter().map(|l| match l { tree::Line::Node { node, depth: 0, .. } => &**node, _ => panic!("a disk under Storage") }).collect();
    assert_eq!(disks.iter().map(|n| n.id.clone()).collect::<Vec<_>>(), ["C", "D", "E"].map(|l| tree::NodeId::Disk(disk(l))));
    assert!(disks.iter().all(|n| !n.opens), "a disk under Storage doesn't open");
    // A row with a bar is taller, and a point down the tree finds its row past them.
    assert!(lines[at + 1..at + 4].iter().all(|l| l.height() == tree::METER_ROW_H));
    let top: f32 = lines[..at + 2].iter().map(tree::Line::height).sum();
    assert_eq!(tree::line_at(&lines, top - 1.0).map(tree::Line::key), Some(tree::NodeId::Disk(disk("C")).key()));
    assert_eq!(tree::line_at(&lines, top).map(tree::Line::key), Some(tree::NodeId::Disk(disk("D")).key()));
    assert!(tree::line_at(&lines, lines.iter().map(tree::Line::height).sum()).is_none());
    assert_eq!(model::format_size(1 << 50), openexplorer_i18n::decimal("1.0 PB".to_string()));
    assert_eq!(disks[1].to, Some(Location::Local(disk("D"))));
    assert!(matches!(&lines[at + 4], tree::Line::Node { node, .. } if node.id == tree::NodeId::CloudsGroup), "CloudsGroup follows");
    // Their bars: the share used, red past nine tenths; empty while a disk's space is unknown.
    assert_eq!(ui::tree_meter(&s, &tree::NodeId::Disk(disk("C"))).map(|m| m.0), Some(Some(0.95)));
    assert_eq!(ui::tree_meter(&s, &tree::NodeId::Disk(disk("E"))), Some((None, String::new())));
    let (_, help) = ui::tree_meter(&s, &tree::NodeId::Disk(disk("D"))).unwrap();
    assert_eq!(help, tr!("common.free_free_of_total", free = model::format_size(60 * gib), total = ui::whole_size(100 * gib)));
    // The accounts' bars: Google's and OneDrive's quotas, none for the SFTP server.
    assert!(ui::tree_meter(&s, &tree::NodeId::Account("caua@gmail.com".into())).is_some_and(|m| m.0.is_some()));
    let od = s.servers.list.iter().find(|sv| sv.protocol == openexplorer_remote::Protocol::OneDrive).unwrap().id.clone();
    assert!(ui::tree_meter(&s, &tree::NodeId::Server(od, Vec::new())).is_some_and(|m| m.0.is_some()));
    assert_eq!(ui::tree_meter(&s, &tree::NodeId::Server("nas-home".into(), Vec::new())), None);
    // Pressing a disk under Storage lights its row there, keeps the cursor, and leaves
    // Este Computador collapsed.
    s.places = Default::default();
    let opened = |s: &State| tree::lines(s, 0).iter().filter_map(|l| match l { tree::Line::Node { node, open: true, .. } => Some(node.id.key()), _ => None }).collect::<Vec<_>>();
    let open = opened(&s);
    let d_row = tree::NodeId::Disk(disk("D")).key();
    tree::set_cursor(&mut s, 0, d_row.clone());
    navigate(&mut s, 0, Location::Local(disk("D")));
    assert_eq!(opened(&s), open);
    let lines = tree::lines(&s, 0);
    assert!(lines.iter().any(|l| matches!(l, tree::Line::Node { node, on: true, .. } if node.id == tree::NodeId::Disk(disk("D")))));
    assert_eq!(lines.iter().filter(|l| matches!(l, tree::Line::Node { on: true, .. })).count(), 1, "D: under Storage only while This PC stays collapsed");
    assert_eq!(tree::to_reveal(&mut s, 0, &lines), Some(d_row.clone()));
    assert_eq!(tree::cursor(&s, 0), Some(d_row.as_str()));
    // Pressing Este Computador lights it without expanding it.
    tree::set_cursor(&mut s, 0, tree::NodeId::Computer.key());
    navigate(&mut s, 0, Location::Computer);
    assert_eq!(opened(&s), open);
    let lines = tree::lines(&s, 0);
    assert_eq!(tree::to_reveal(&mut s, 0, &lines), Some(tree::NodeId::Computer.key()));
    navigate(&mut s, 0, Location::Local(disk("D")));
    // Storage section collapses and expands like any section.
    s.settings.sidebar.toggle_collapsed(sidebar::SidebarSection::Storage);
    assert!(!tree::lines(&s, 0).iter().any(|l| matches!(l, tree::Line::Node { node, .. } if matches!(node.id, tree::NodeId::Disk(_)))));
    s.settings.sidebar.toggle_collapsed(sidebar::SidebarSection::Storage);

    // Este Computador: tiles whatever the pane's mode, the disks then the clouds.
    navigate(&mut s, 0, Location::Computer);
    assert_eq!((s.panes[0].view_mode, s.panes[0].shown_mode()), (model::ViewMode::Details, model::ViewMode::Tiles));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    // The first layout tells how many tiles a line holds.
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("drives-head").is_some() && rt.find("clouds-head").is_some());
    // A server shows too, its address where a quota would be.
    assert!(rt.find("cloud:gdrive:caua@gmail.com").is_some() && rt.find("cloud:srv:nas-home").is_some());
    // A cloud tile opens the account.
    let (x, y) = rt.find("cloud:gdrive:caua@gmail.com").unwrap();
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| assert_eq!(s.panes[0].loc, Location::drive("caua@gmail.com", Space::MyDrive)));
    // Unticked on the account, Show in Drives takes it out of the Clouds; ticked, it's back.
    rt.update(|s, _| {
        assert_eq!(tree::account_key(s, &tree::NodeId::Account("caua@gmail.com".into())).as_deref(), Some("gdrive:caua@gmail.com"));
        s.drives_shown.flip("gdrive:caua@gmail.com");
        navigate(s, 0, Location::Computer);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.find("cloud:gdrive:caua@gmail.com").is_none() && rt.find("cloud:srv:nas-home").is_some());
    rt.update(|s, _| s.drives_shown.flip("gdrive:caua@gmail.com"));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("cloud:gdrive:caua@gmail.com").is_some());
}

/// A disk's space is read on a thread of its own, once at a time however often it's asked,
/// and shows when it arrives; a job that changed a local folder reads it again, and an answer
/// for a disk removed meanwhile is dropped.
#[test]
fn disk_space_is_read_in_the_background_once_at_a_time() {
    let mut s = init();
    let disk = std::env::temp_dir();
    s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
    s.disk_space.clear();
    tree::read_space(&mut s);
    tree::read_space(&mut s);
    // One answer only: the second ask waits for the first.
    let mut answers = Vec::new();
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(10) {
        let wait = if answers.is_empty() { 10_000 } else { 500 };
        match s.inbox.recv_timeout(std::time::Duration::from_millis(wait)) {
            Ok(Msg::DiskSpace(d, space)) => answers.push((d, space)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(answers.len(), 1, "asked once: {answers:?}");
    let (d, space) = answers.pop().unwrap();
    assert!(tree::space_read(&mut s, d, space));
    assert!(s.space_asking.is_empty());
    let space = s.disk_space.get(&disk).copied().expect("the temp folder's disk answers");
    assert!(space.total > 0 && space.free <= space.total, "{space:?}");
    // A copy into a local folder reads the disks again.
    s.disk_space.clear();
    s.outbox.send(Msg::Done { reload: vec![Location::Local(disk.join("x"))], result: Ok(String::new()) }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(s.space_asking.contains(&disk) || s.disk_space.contains_key(&disk));
    // The answer for a disk no longer there is dropped, and so is what it had.
    let version = s.tree.version;
    s.local_drives.clear();
    assert!(!tree::space_read(&mut s, PathBuf::from("Z:\\gone"), Some(mounts::DiskSpace { total: 1, free: 1 })));
    assert_eq!(s.tree.version, version);
    s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
    s.disk_space.insert(disk.clone(), space);
    assert!(tree::space_read(&mut s, disk.clone(), None), "a disk that stops answering loses its bar");
    assert!(!s.disk_space.contains_key(&disk) && s.tree.version > version);
}

/// A file another program adds, renames or deletes in the folder a pane shows appears there
/// at the next check, a second later at most, without Atualizar.
#[test]
fn a_local_folder_shows_what_another_program_changes_in_it() {
    let (mut s, dir) = local_pane("refresh-changes");
    let mut now = 10.0;
    let mut step = |s: &mut State| {
        now += 1.1;
        poll(s, now, &mut Tx::default());
    };
    std::fs::write(dir.join("b.txt"), "b").unwrap();
    step(&mut s);
    assert!(s.panes[0].entry("b.txt").is_some(), "a new file shows");
    // Read once for the change, not again at the next check.
    let version = s.panes[0].version;
    step(&mut s);
    assert_eq!(s.panes[0].version, version, "once per change");
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::rename(dir.join("b.txt"), dir.join("c.txt")).unwrap();
    step(&mut s);
    assert!(s.panes[0].entry("b.txt").is_none() && s.panes[0].entry("c.txt").is_some(), "a rename shows");
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::remove_file(dir.join("c.txt")).unwrap();
    step(&mut s);
    let names: Vec<&str> = s.panes[0].entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a.txt"], "a delete shows");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A folder no one changes isn't read again however often the panes check it, nor before
/// its second is up; once something changes, it is.
#[test]
fn an_unchanged_local_folder_is_not_read_again() {
    let (mut s, dir) = local_pane("refresh-still");
    let version = s.panes[0].version;
    for i in 0..20 {
        poll(&mut s, 10.0 + f64::from(i) * 1.5, &mut Tx::default());
    }
    assert_eq!(s.panes[0].version, version, "no change, no reload");
    // A change, polled within the second of the last check: not yet.
    std::fs::write(dir.join("b.txt"), "b").unwrap();
    poll(&mut s, 10.0 + 19.0 * 1.5 + 0.5, &mut Tx::default());
    assert_eq!(s.panes[0].version, version, "the next check is a second after the last");
    poll(&mut s, 10.0 + 20.0 * 1.5, &mut Tx::default());
    assert!(s.panes[0].entry("b.txt").is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A rename typed in the pane stays open when another program adds a file beside its item.
#[test]
fn a_rename_under_way_survives_a_change_made_elsewhere() {
    let (mut s, dir) = local_pane("refresh-rename");
    let item = s.panes[0].entry("a.txt").cloned().unwrap();
    s.name_edit = rune::TextEdit::new("typed so far");
    s.renaming = Some((0, item));
    std::fs::write(dir.join("b.txt"), "b").unwrap();
    poll(&mut s, 10.0, &mut Tx::default());
    assert!(s.panes[0].entry("b.txt").is_some(), "the new file shows");
    assert!(s.renaming.as_ref().is_some_and(|(p, e)| *p == 0 && e.id == "a.txt"), "the rename goes on");
    assert_eq!(s.name_edit.text, "typed so far");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The folder shown deleted by another program: the pane is read once and shows the error,
/// then isn't read again every second.
#[test]
fn a_local_folder_deleted_while_shown_is_read_once() {
    let (mut s, dir) = local_pane("refresh-gone");
    let version = s.panes[0].version;
    // Deleted while shown: the pane holds nothing open on it.
    std::fs::remove_dir_all(&dir).unwrap();
    poll(&mut s, 10.0, &mut Tx::default());
    assert_eq!(s.panes[0].version, version + 1, "read once");
    assert!(s.panes[0].error.is_some() && s.panes[0].entries.is_empty());
    for i in 1..10 {
        poll(&mut s, 10.0 + f64::from(i) * 1.5, &mut Tx::default());
    }
    assert_eq!(s.panes[0].version, version + 1, "not again");
}

/// A folder listed with no time recorded (one a server answers for: see
/// `mounts::on_local_disk`) is never asked its time, so a change there waits for Atualizar.
#[test]
fn a_folder_with_no_time_recorded_is_not_checked() {
    let (mut s, dir) = local_pane("refresh-untimed");
    assert!(s.panes[0].folder_time.is_some(), "a folder in %TEMP% is on a local disk");
    s.panes[0].folder_time = None;
    let version = s.panes[0].version;
    std::fs::write(dir.join("b.txt"), "b").unwrap();
    for i in 0..5 {
        poll(&mut s, 10.0 + f64::from(i) * 1.5, &mut Tx::default());
    }
    assert!(s.panes[0].entry("b.txt").is_none(), "not read again");
    assert_eq!(s.panes[0].version, version);
    let _ = std::fs::remove_dir_all(&dir);
}

/// With a local folder shown the window wakes a second after each check to make the next;
/// with none, the check doesn't keep it awake.
#[test]
fn a_shown_local_folder_wakes_the_window_each_second() {
    let wakes = |tx: &Tx| {
        let debug = format!("{tx:?}");
        let list = debug.split_once("wakes: [").and_then(|(_, rest)| rest.split_once(']')).map_or("", |(list, _)| list);
        list.split(", ").map(str::to_owned).collect::<Vec<_>>()
    };
    let (mut s, dir) = local_pane("refresh-wake");
    let mut tx = Tx::default();
    assert_eq!(tx.clock(), 0.0, "a wake reads as its time from 0");
    poll(&mut s, 500.0, &mut tx);
    assert_eq!(s.local_check_at, 501.0);
    assert!(wakes(&tx).iter().any(|w| w == "501s"), "{:?}", wakes(&tx));
    // Before the check is due, the wake stays at its time.
    let mut tx = Tx::default();
    poll(&mut s, 500.5, &mut tx);
    assert!(wakes(&tx).iter().any(|w| w == "501s"), "{:?}", wakes(&tx));
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::One;
    navigate(&mut s, 0, Location::Mock(Vec::new()));
    let mut tx = Tx::default();
    poll(&mut s, 500.0, &mut tx);
    assert!(!wakes(&tx).iter().any(|w| w == "501s"), "{:?}", wakes(&tx));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Going to a disk under Storage, or to Este Computador, leaves Este Computador collapsed.
#[test]
fn following_a_disk_under_drives_leaves_the_desktop_closed() {
    let mut s = init();
    let tmp = std::env::temp_dir().join(format!("openexplorer-follow-drives-{}", std::process::id()));
    let desk = tmp.join("Desk");
    std::fs::create_dir_all(&desk).unwrap();
    s.places = places::Places { desktop: Some((desk, "Desk".into())), desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
    let disk = PathBuf::from(if cfg!(windows) { "Q:\\" } else { "/mnt/q" });
    s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
    let comp_open = |s: &State| tree::lines(s, 0).iter().any(|l| matches!(l, tree::Line::Node { node, open: true, .. } if node.id == tree::NodeId::Computer));
    assert!(!comp_open(&s));
    navigate(&mut s, 0, Location::Local(disk));
    let by_disk = comp_open(&s);
    navigate(&mut s, 0, Location::Computer);
    let by_computer = comp_open(&s);
    let _ = std::fs::remove_dir_all(&tmp);
    assert!(!by_disk && !by_computer, "This PC opened by the disk: {by_disk}, by Este Computador: {by_computer}");
}

/// A disk the system didn't tell about shows once the window gets the focus back.
#[test]
fn the_disks_are_read_again_when_the_window_gets_the_focus() {
    let mut s = init();
    s.local_drives.clear();
    main_focus(&mut s, false, &mut Tx::default());
    assert!(s.local_drives.is_empty());
    main_focus(&mut s, true, &mut Tx::default());
    assert_eq!(s.local_drives, mounts::list());
    assert!(s.main_dirty);
}

/// A tree's keyboard ring comes on when the tree takes focus, stays while another window is in
/// front, and goes when focus moves on inside the window.
#[test]
fn the_tree_ring_follows_focus_not_the_window() {
    let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt);
    let ring = |rt: &mut rune::Runtime<State>| {
        let mut on = false;
        rt.update(|s, _| on = s.tree.focused[0]);
        on
    };
    assert!(!ring(&mut rt));
    rt.update(|_, tx| tx.focus(ui::tree_key(0), true));
    frames(&mut rt);
    assert!(ring(&mut rt), "focus came to the tree");
    rt.window_focus(false);
    frames(&mut rt);
    assert!(ring(&mut rt), "another window in front keeps it");
    rt.window_focus(true);
    frames(&mut rt);
    assert!(ring(&mut rt), "back to the front, still on");
    rt.update(|_, tx| tx.focus(pane_key(0), true));
    frames(&mut rt);
    assert!(!ring(&mut rt), "focus moved on to the list");
    // Shift+Tab from the list with the tree hidden: focus can't go there, so no ring.
    rt.update(|s, _| s.show_tree[0] = false);
    frames(&mut rt);
    let shift_tab = KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } };
    rt.update(|s, tx| {
        key(s, 0, &shift_tab, tx);
    });
    frames(&mut rt);
    assert!(!ring(&mut rt), "the hidden tree never took focus");
}

/// Screen readers hear a tree folder's place among its siblings, not among every row of the
/// tree: the simulated drive is 1 of 1 under its heading, and headings are no item.
#[test]
fn tree_folders_are_counted_among_their_siblings() {
    fn find<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find(c, key))
    }
    // An account, so the Contas section comes before the last one on every machine.
    let mut s = init();
    s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana Souza".into(), client_id: String::new() }];
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut lines = Vec::new();
    rt.update(|s, _| lines = tree::lines(s, 0));
    let json = rt.accessibility_json();
    let tests = lines.iter().rposition(|l| matches!(l, tree::Line::Section { section: sidebar::SidebarSection::Tests, .. })).expect("the Tests section");
    assert!(tests > 1, "rows come before the last section: {}", lines.len());
    let mock = find(&json, &format!("t:{}", lines[tests + 1].key())).expect("the simulated drive's row");
    assert_eq!((mock["position"].as_u64(), mock["setSize"].as_u64()), (Some(1), Some(1)), "{mock}");
    for line in &lines {
        let Some(row) = find(&json, &format!("t:{}", line.key())) else { continue };
        match line {
            tree::Line::Section { .. } | tree::Line::Divider { .. } => assert!(row["position"].is_null(), "a section/divider counted: {row}"),
            tree::Line::Node { .. } => {
                let (at, of) = (row["position"].as_u64(), row["setSize"].as_u64());
                assert!(at.is_some_and(|at| at >= 1 && of.is_some_and(|of| at <= of)), "a folder without its place: {row}");
            }
            tree::Line::Note { .. } => {}
        }
    }
}

/// Sincronizar's Procurar pasta is a pane of the explorer in a window of its own: it opens
/// where it's asked, the one folder selected in its list is the one chosen, its tree's menu
/// and a dialog opened from it draw in its window, Selecionar sets the pair, and closing
/// parks the pane on Este Computador and gives the main window its active pane back.
#[test]
fn procurar_pasta_is_a_pane_in_its_own_window() {
    let root = std::env::temp_dir().join("openexplorer-picker-ui");
    let _ = std::fs::remove_dir_all(&root);
    let disco = root.join("Disco");
    let dados = disco.join("Dados");
    std::fs::create_dir_all(dados.join("2024")).unwrap();
    for i in 0..10 {
        std::fs::create_dir_all(dados.join(format!("Pasta {i}"))).unwrap();
    }
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
    s.local_drives = vec![(disco.clone(), model::DriveKind::Fixed)];
    s.main_tab = MainTab::Sync;
    s.active = 1;
    s.sync.pairs[0].left = Some(sync::SyncLocation::Local(dados.clone()));
    let pair = s.sync.pairs[0].id;
    sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Local(dados.clone()));
    // The main window's pane stays active until the picker's window comes to the front.
    assert_eq!((s.panes[PICKER_PANE].loc.clone(), s.active, s.main_active), (Location::Local(dados.clone()), 1, 1));
    let mut rt = rune::Runtime::new(s, sync_ui::picker_window_view, (900.0, 640.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let mut frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..3 {
            now += 1.0 / 60.0;
            let at = now;
            rt.update_if(|s, tx| poll(s, at, tx) | poll_picker_window(s, at, tx));
            rt.frame(1.0 / 60.0);
        }
    };
    // The folder and the tree's way down to it are read on threads.
    let row = format!("t:{}", tree::NodeId::Local(dados.clone()).key());
    for _ in 0..300 {
        frames(&mut rt);
        if rt.find(&row_key("2024")).is_some() && rt.find(&row).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let at = |rt: &rune::Runtime<State>, key: &str| rt.find(key).unwrap_or_else(|| panic!("{key} not shown"));
    // A frame between each step, as a hand gives: a menu takes a press only once hovered.
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = at(rt, key);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };
    let read = |rt: &mut rune::Runtime<State>, f: &mut dyn FnMut(&mut State)| rt.update(|s, _| f(s));
    assert!(rt.find("picker-select").is_some() && rt.find("pane-tabs-4").is_none());
    // The pane fills the window across, between the title and the buttons.
    let rect = |rt: &rune::Runtime<State>, key: &str| rt.presented(key).unwrap_or_else(|| panic!("{key} not drawn")).0;
    let (card, list, footer) = (rect(&rt, "pane-card-4"), rect(&rt, "pane-4"), rect(&rt, "picker-footer"));
    assert!(card[2] > 850.0 && card[1] + card[3] <= footer[1] + 0.5 && footer[1] + footer[3] <= 640.5, "{card:?} {footer:?}");
    assert!(rt.elements_at(list[0] + list[2] / 2.0, list[1] + list[3] / 2.0).iter().any(|e| e.key() == Some("pane-4")), "the pane takes clicks");
    // A tree row's highlight reaches across the tree.
    let (tree, computer) = (rect(&rt, "tree-scroll-4"), rect(&rt, "t:computer"));
    assert!(computer[2] >= tree[2] - crate::scrollbars::GUTTER - 0.5, "{computer:?} in {tree:?}");

    // With nothing selected the folder shown is chosen; a folder selected in the list (as
    // the explorer selects) is.
    read(&mut rt, &mut |s| assert_eq!(sync::browse_chosen(s), Location::Local(dados.clone())));
    read(&mut rt, &mut |s| s.panes[PICKER_PANE].selected = ["2024".to_string()].into());
    frames(&mut rt);
    read(&mut rt, &mut |s| assert_eq!(sync::browse_chosen(s), Location::Local(dados.join("2024"))));

    // The tree's menu draws in this window; Propriedades from it too (the window whose turn
    // opened a dialog draws it).
    // On its name, at the tree's left: a long row reaches past the tree's right edge.
    let [x, y, _, h] = rt.presented(&row).unwrap().0;
    let (x, y) = (x + 40.0, y + h / 2.0);
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    frames(&mut rt);
    read(&mut rt, &mut |s| assert!(s.tree_menu.as_ref().is_some_and(|m| m.0 == PICKER_PANE)));
    click(&mut rt, "tree-menu-properties");
    read(&mut rt, &mut |s| note_dialog_host(s, true));
    frames(&mut rt);
    read(&mut rt, &mut |s| assert!(matches!(&s.dialog, Some(actions::Dialog::Properties(_))) && s.dialog_in_picker));
    assert!(rt.find("props-dialog").is_some(), "Propriedades draws in Procurar pasta's window");
    read(&mut rt, &mut |s| {
        actions::close_properties(s);
        note_dialog_host(s, false);
        assert!(!s.dialog_in_picker);
    });

    // Selecionar sets the pair's side and closes; the pane parks, the main pane is active again.
    read(&mut rt, &mut |s| s.panes[PICKER_PANE].selected = ["2024".to_string()].into());
    frames(&mut rt);
    click(&mut rt, "picker-select");
    frames(&mut rt);
    read(&mut rt, &mut |s| {
        assert_eq!(s.sync.pairs[0].left, Some(sync::SyncLocation::Local(dados.join("2024"))));
        assert!(s.sync.browse.is_none());
        assert_eq!((s.panes[PICKER_PANE].loc.clone(), s.active), (Location::Computer, 1));
    });

    // Open again: every control of its pane works there as in the main window's.
    read(&mut rt, &mut |s| sync::open_browse_at(s, pair, sync::Side::Left, Location::Local(dados.join("2024"))));
    for _ in 0..300 {
        frames(&mut rt);
        if rt.find("picker-select").is_some() && rt.find("pane-new-folder-4").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    read(&mut rt, &mut |s| assert_eq!(s.panes[PICKER_PANE].loc, Location::Local(dados.join("2024"))));
    let mode = |rt: &mut rune::Runtime<State>| {
        let mut m = model::ViewMode::Details;
        rt.update(|s, _| m = s.panes[PICKER_PANE].view_mode);
        m
    };
    // The view popover opens under its button; its tiles change the layout and it stays open.
    click(&mut rt, "view-mode-4");
    frames(&mut rt);
    read(&mut rt, &mut |s| assert_eq!(s.view_mode_menu, Some(PICKER_PANE)));
    click(&mut rt, "vm-tile-4-Grid");
    frames(&mut rt);
    assert!(mode(&mut rt).is_grid(), "Grid chosen: {:?}", mode(&mut rt));
    click(&mut rt, "vm-tile-4-Details");
    frames(&mut rt);
    assert_eq!(mode(&mut rt), model::ViewMode::Details);
    click(&mut rt, "view-mode-4");
    frames(&mut rt);
    read(&mut rt, &mut |s| assert_eq!(s.view_mode_menu, None, "its button closes it again"));
    click(&mut rt, "toggle-tree-4");
    frames(&mut rt);
    click(&mut rt, "toggle-tree-4");
    frames(&mut rt);
    click(&mut rt, "up-4");
    frames(&mut rt);
    read(&mut rt, &mut |s| assert_eq!(s.panes[PICKER_PANE].loc, Location::Local(dados.clone())));
    click(&mut rt, "back-4");
    frames(&mut rt);
    read(&mut rt, &mut |s| assert_eq!(s.panes[PICKER_PANE].loc, Location::Local(dados.join("2024"))));
    click(&mut rt, "reload-4");
    frames(&mut rt);
    // Nova pasta opens its dialog for the pane's folder, drawn in this window.
    click(&mut rt, "pane-new-folder-4");
    read(&mut rt, &mut |s| note_dialog_host(s, true));
    frames(&mut rt);
    read(&mut rt, &mut |s| assert!(matches!(&s.dialog, Some(actions::Dialog::NewFolder { pane, loc, .. }) if *pane == PICKER_PANE && *loc == Location::Local(dados.join("2024")))));
    assert!(rt.find("name-dialog").is_some());
    read(&mut rt, &mut |s| {
        s.dialog = None;
        note_dialog_host(s, false);
    });
    // The address to type in, and a search of the folder.
    read(&mut rt, &mut |s| actions::edit_address(s, PICKER_PANE));
    frames(&mut rt);
    read(&mut rt, &mut |s| {
        assert!(s.address[PICKER_PANE].is_some());
        s.address[PICKER_PANE] = None;
        s.search[PICKER_PANE] = rune::TextEdit::new("Pasta");
    });
    for _ in 0..20 {
        frames(&mut rt);
    }
    read(&mut rt, &mut |s| assert!(matches!(s.panes[PICKER_PANE].loc, Location::Found(_)), "{:?}", s.panes[PICKER_PANE].loc));
    // Cancelar leaves the pair as it was.
    click(&mut rt, "picker-cancel");
    frames(&mut rt);
    read(&mut rt, &mut |s| {
        assert!(s.sync.browse.is_none() && s.active == 1);
        assert_eq!(s.sync.pairs[0].left, Some(sync::SyncLocation::Local(dados.join("2024"))));
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// Nova pasta pressed in Procurar pasta shows its box at the next frame. Rune runs the press
/// and draws the window in one turn, and only the turn's end says the dialog is that
/// window's: the window must draw again then, not wait for something else to wake it.
#[test]
fn nova_pasta_in_procurar_pasta_shows_at_once() {
    let root = std::env::temp_dir().join("openexplorer-picker-new-folder");
    let _ = std::fs::remove_dir_all(&root);
    let dados = root.join("Disco").join("Dados");
    std::fs::create_dir_all(dados.join("2024")).unwrap();
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
    s.local_drives = vec![(root.join("Disco"), model::DriveKind::Fixed)];
    s.main_tab = MainTab::Sync;
    let pair = s.sync.pairs[0].id;
    sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Local(dados.clone()));
    let mut rt = rune::Runtime::new(s, sync_ui::picker_window_view, (900.0, 640.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    for _ in 0..300 {
        now += 1.0 / 60.0;
        let at = now;
        rt.update_if(|s, tx| poll(s, at, tx) | poll_picker_window(s, at, tx));
        rt.frame(1.0 / 60.0);
        if rt.find(&row_key("2024")).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(rt.find(&row_key("2024")).is_some(), "the folder never listed");
    // The picker's turn starts with no dialog open.
    rt.update_if(|s, _| {
        DIALOG_BEFORE_TURN.with(|c| c.set(s.dialog.is_some()));
        false
    });
    let (x, y) = rt.find(&format!("pane-new-folder-{PICKER_PANE}")).expect("Nova pasta's button");
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    // The frame of the press drew no box: the dialog wasn't the picker's yet.
    assert!(rt.find("name-input").is_none(), "the press's own frame already shows the box");
    // The turn ends (`leave_picker_turn`), without itself drawing.
    rt.update_if(|s, _| {
        assert!(matches!(s.dialog, Some(actions::Dialog::NewFolder { .. })));
        note_dialog_host(s, true);
        false
    });
    // The very next frame draws the box: only the picker's own poll runs, nothing else.
    now += 1.0 / 60.0;
    let at = now;
    rt.update_if(|s, tx| poll_picker_window(s, at, tx));
    rt.frame(1.0 / 60.0);
    assert!(rt.find("name-input").is_some(), "Nova pasta's box waits for something else to wake the window");
    let _ = std::fs::remove_dir_all(&root);
}

/// A tree's rows are as wide as the tree shows, so a highlight reaches across it, at any
/// scale and tree width, without making a sideways scroll bar where every name fits.
#[test]
fn tree_rows_fill_the_tree_without_a_sideways_bar() {
    // The last: a name too long for the tree makes the bar, so the check can fail.
    for (scale, width, name) in [(1.0, 400.0, "C:"), (1.25, 233.3, "C:"), (1.5, 301.7, "C:"), (1.0, 140.0, "Um disco de nome bem comprido demais (C:)")] {
        let mut s = init();
        s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        s.accounts.clear();
        s.servers.list.clear();
        s.local_drives = vec![(PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }), model::DriveKind::Fixed)];
        s.drive_names = [(s.local_drives[0].0.clone(), name.to_string())].into();
        s.layout.tree[0] = width;
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, scale));
        // As the window does: a bar that comes or goes wakes `poll`, which builds it.
        for i in 0..6 {
            rt.update_if(|s, tx| poll(s, f64::from(i), tx));
            rt.frame(1.0 / 60.0);
        }
        let view = rt.presented("tree-scroll-0").unwrap().0;
        let row = rt.presented("t:computer").unwrap().0;
        assert!(row[2] >= view[2] - crate::scrollbars::GUTTER - 1.5, "scale {scale}: row {row:?} in {view:?}");
        let bar = rt.presented("bars-tree-scroll-0/h-gutter").is_some();
        assert_eq!(bar, name.len() > 2, "scale {scale}, {width} wide: a sideways bar only for a name that doesn't fit");
    }
}

/// The keyboard's row is outlined only off the folder shown, whose fill already says where it
/// is, as a selected row of the list. The ring is as wide as the tree shows and stays there
/// when the tree scrolls sideways: a name too long for the tree makes every row wider than
/// it, and a ring around the row would have its right end out of view.
#[test]
fn the_keyboards_ring_stays_in_view_in_a_tree_scrolled_sideways() {
    let mut s = init();
    s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
    s.accounts.clear();
    s.servers.list.clear();
    s.local_drives = vec![(PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" }), model::DriveKind::Fixed)];
    s.drive_names = [(s.local_drives[0].0.clone(), "Um disco de nome bem comprido demais (C:)".to_string())].into();
    s.layout.tree[0] = 140.0;
    let disk = s.local_drives[0].0.clone();
    switch(&mut s, 0, Location::Local(disk));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for i in 0..6 {
            rt.update_if(|s, tx| poll(s, f64::from(i), tx));
            rt.frame(1.0 / 60.0);
        }
    };
    rt.update(|_, tx| tx.focus(ui::tree_key(0), true));
    frames(&mut rt);
    let lit = |s: &State, on: bool| tree::lines(s, 0).iter().find(|l| matches!(l, tree::Line::Node { on: o, .. } if *o == on)).map(tree::Line::key);
    assert_eq!(tree::cursor(&rt.state, 0).map(str::to_string), lit(&rt.state, true), "the keyboard came in on the disk shown");
    assert!(rt.presented("ring").is_none(), "the folder shown has no ring");
    rt.update(|s, _| {
        let other = lit(s, false).expect("a row not shown");
        tree::set_cursor(s, 0, other);
    });
    frames(&mut rt);
    let view = rt.presented("tree-scroll-0").unwrap().0;
    let inside = |ring: [f32; 4]| ring[0] >= view[0] - 0.5 && ring[0] + ring[2] <= view[0] + view[2] + 0.5 && ring[2] > view[2] - 2.0;
    let (ring, row) = (rt.presented("ring").expect("the keyboard's row has a ring").0, rt.presented("t:computer").unwrap().0);
    assert!(row[2] > view[2], "the long name makes the rows wider than the tree: {row:?} in {view:?}");
    assert!(inside(ring), "{ring:?} in {view:?}");
    rt.update(|_, tx| tx.scroll_to_instant(ui::tree_key(0), 40.0, 0.0));
    frames(&mut rt);
    let (after, row_after) = (rt.presented("ring").unwrap().0, rt.presented("t:computer").unwrap().0);
    assert!((row[0] - row_after[0] - 40.0).abs() < 0.5, "the rows scrolled 40 points: {row:?} to {row_after:?}");
    assert!(inside(after) && (after[0] - ring[0]).abs() < 0.5, "the ring stayed: {ring:?} to {after:?}");
}

/// A disk's bar is its full width in a wide tree and shrinks with the tree, never cut by its
/// right edge, as the user drags the splitter.
#[test]
fn a_disks_bar_shrinks_with_a_narrow_tree() {
    let mut s = init();
    s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
    s.accounts.clear();
    s.servers.list.clear();
    let disk = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
    s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
    s.drive_names = [(disk.clone(), "C:".to_string())].into();
    s.disk_space = [(disk, mounts::DiskSpace { total: 100, free: 40 })].into();
    s.layout.tree[0] = 300.0;
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for i in 0..6 {
            rt.update_if(|s, tx| poll(s, f64::from(i), tx));
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt);
    let wide = rt.presented("meter").expect("the disk's bar").0;
    assert!((wide[2] - 124.0).abs() < 0.5, "full width in a wide tree: {wide:?}");
    // Frames alone after the drag: nothing else rebuilds the rows meanwhile.
    rt.update(|s, _| s.layout.tree[0] = 110.0);
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (view, bar) = (rt.presented("tree-scroll-0").unwrap().0, rt.presented("meter").unwrap().0);
    assert!(bar[2] < wide[2] - 30.0 && bar[2] >= 12.0, "it shrank: {bar:?}");
    assert!(bar[0] + bar[2] <= view[0] + view[2] + 0.5, "not cut by the tree's edge: {bar:?} in {view:?}");
}

/// Procurar pasta's tree leaves out the simulated drive, which can't be synchronized; the
/// panes' trees keep it.
#[test]
fn procurar_pasta_tree_leaves_out_the_simulated_drive() {
    let s = init();
    let tests = |p: usize| tree::lines(&s, p).iter().any(|l| matches!(l, tree::Line::Section { section: sidebar::SidebarSection::Tests, .. }));
    assert!(tests(0) && !tests(PICKER_PANE));
}

/// Sincronizar's folder field takes a path pasted in it and Enter, as Air Explorer's; the
/// toolbar and the foot fit the window, the foot telling the items and the size.
#[test]
fn a_path_pasted_in_sincronizar_sets_the_side() {
    let root = std::env::temp_dir().join("openexplorer-sync-paste");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Fotos")).unwrap();
    let mut s = init();
    s.main_tab = MainTab::Sync;
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt);
    let (x, y) = rt.find("sync-path-1-l").expect("the left folder field");
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    frames(&mut rt);
    rt.paste(format!("\"{}\"", root.join("Fotos").display()));
    frames(&mut rt);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    frames(&mut rt);
    rt.update(|s, _| assert_eq!(s.sync.pairs[0].left, Some(sync::SyncLocation::Local(root.join("Fotos")))));
    // The search ends the toolbar inside the window, and the foot shows the items and the
    // size whole, at 1280 and at the window's narrowest.
    let rect = |rt: &rune::Runtime<State>, key: &str| rt.presented(key).unwrap_or_else(|| panic!("{key} not drawn")).0;
    for (w, h) in [(1280.0, 800.0), (900.0, 700.0)] {
        rt.set_viewport((w, h), 1.0);
        frames(&mut rt);
        let (bar, search) = (rect(&rt, "sync-toolbar"), rect(&rt, "sync-search"));
        assert!(search[0] + search[2] <= bar[0] + bar[2] + 0.5 && bar[0] + bar[2] <= w, "{search:?} in {bar:?} at {w}");
        let head = rect(&rt, "sync-header");
        assert!(head[0] + head[2] <= w, "{head:?} at {w}");
        for key in ["sync-footer-items", "sync-footer-size"] {
            let r = rect(&rt, key);
            assert!(r[2] >= 120.0 && r[0] + r[2] <= w, "{key} {r:?} at {w}");
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Procurar's menu starts from Este Computador or an account connected, named as Air
/// Explorer names them ("name - service"); picking one opens Procurar pasta's window there.
#[test]
fn procurar_menu_starts_from_the_computer_or_an_account() {
    let mut s = init();
    s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana Souza".into(), client_id: String::new() }];
    let od = onedrive::server_of(&openexplorer_onedrive::StoredAccount { id: "b!x".into(), email: "ana@outlook.com".into(), name: "Ana".into(), business: false });
    s.servers.list = vec![od.clone()];
    let starts = sync::browse_starts(&s);
    let labels: Vec<&str> = starts.iter().map(|(label, ..)| label.as_str()).collect();
    assert_eq!(labels, ["Este Computador", "Ana Souza - Google Drive", &format!("{} - OneDrive", od.name)]);
    assert_eq!((starts[0].1.clone(), starts[0].3.clone()), (Some(sysicons::IconKey::Computer), Location::Computer), "Windows' own icon for it");
    assert_eq!(starts[1].3, Location::drive("ana@gmail.com", Space::MyDrive));
    assert_eq!(starts[2].3, servers::folder(&od, Vec::new()));
    // From the menu, as clicked.
    s.main_tab = MainTab::Sync;
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} not shown"));
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };
    click(&mut rt, "sync-browse-btn-1-r");
    click(&mut rt, "sb-start-1-r-0");
    rt.update(|s, _| {
        assert!(s.sync.browse.as_ref().is_some_and(|b| b.side == sync::Side::Right));
        assert_eq!(s.panes[PICKER_PANE].loc, Location::Computer);
    });
}

/// Closing Procurar pasta drops a search typed in its pane and not run yet (the keys' pause):
/// it would else run on the hidden pane and make it the active one again.
#[test]
fn closing_the_picker_drops_its_pending_search() {
    let mut s = init();
    s.active = 1;
    let pair = s.sync.pairs[0].id;
    sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Computer);
    s.search[PICKER_PANE] = rune::TextEdit::new("relatorio");
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.update_if(|s, tx| poll(s, 10.0, tx));
    rt.update(|s, _| sync::browse_close(s));
    rt.update_if(|s, tx| poll(s, 11.0, tx));
    rt.update(|s, _| assert_eq!((s.panes[PICKER_PANE].loc.clone(), s.active), (Location::Computer, 1)));
}

#[test]
fn msg_bookmark_status_new_file_done_and_silent_tree_drop_map() {
    let root = std::env::temp_dir().join("openexplorer-main-msg-repair");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("Box")).unwrap();

    let mut s = init();
    let mut tx = Tx::default();
    let loc = Location::Local(root.join("Box"));
    s.panes[0].go(loc.clone());
    s.panes[0].loading = false;

    // BookmarkMissing / BookmarkOk update missing_bookmarks & status.
    s.outbox.send(Msg::BookmarkMissing { id: "pin-1".into(), message: "Missing!".into() }).unwrap();
    poll(&mut s, 0.1, &mut tx);
    assert!(s.missing_bookmarks.contains("pin-1"));
    assert_eq!(s.status, "Missing!");

    s.outbox.send(Msg::BookmarkOk { id: "pin-1".into() }).unwrap();
    poll(&mut s, 0.1, &mut tx);
    assert!(!s.missing_bookmarks.contains("pin-1"));

    // NewFileDone on an async Drive pane sets reveal AFTER starting reload (`loading == true`),
    // and on Local reloads synchronously so `hello.txt` appears in entries ready to reveal.
    s.accounts.push(StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() });
    let drive_loc = Location::drive("ana@gmail.com", Space::MyDrive);
    s.panes[0].go(drive_loc.clone());
    s.panes[0].loading = false;
    s.outbox
        .send(Msg::NewFileDone {
            pane: 0,
            loc: drive_loc,
            entry_id: "f-new".into(),
            name: "hello.txt".into(),
            res: Ok(()),
        })
        .unwrap();
    // The listing fails at once on a computer with no Google setup, and its answer would end the
    // loading within this same poll: it goes to a channel nobody reads.
    let (unread, _unread_inbox) = std::sync::mpsc::channel();
    let outbox = std::mem::replace(&mut s.outbox, unread);
    poll(&mut s, 0.1, &mut tx);
    s.outbox = outbox;
    assert!(s.panes[0].loading, "NewFileDone must start reload so bring_into_view does not drop reveal");
    assert_eq!(s.panes[0].reveal, Some(("f-new".into(), "hello.txt".into())));

    s.panes[0].go(loc.clone());
    s.panes[0].loading = false;
    std::fs::write(root.join("Box/hello.txt"), b"").unwrap();
    s.outbox
        .send(Msg::NewFileDone {
            pane: 0,
            loc: loc.clone(),
            entry_id: String::new(),
            name: "hello.txt".into(),
            res: Ok(()),
        })
        .unwrap();
    poll(&mut s, 0.1, &mut tx);
    assert!(s.panes[0].entries.iter().any(|e| e.name == "hello.txt"));
    assert_eq!(s.panes[0].cursor.as_deref(), Some("hello.txt"));
    assert!(s.panes[0].selected.contains("hello.txt"));
    assert_eq!(s.panes[0].reveal, None);

    s.outbox
        .send(Msg::NewFileDone {
            pane: 0,
            loc: loc.clone(),
            entry_id: String::new(),
            name: "bad.txt".into(),
            res: Err("create failed".into()),
        })
        .unwrap();
    poll(&mut s, 0.1, &mut tx);
    assert_eq!(s.status, "create failed");

    // drop_map must silently refuse CloudsGroup, RecentGroup, Recent, and non-editable Pinned.
    s.show_tree[0] = true;
    s.accounts.push(StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() });
    s.panes[1].go(Location::Local(root.clone()));
    s.panes[1].set_entries(Ok(vec![Entry {
        id: "Box".into(),
        name: "Box".into(),
        is_dir: true,
        size: None,
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    }]));
    s.bookmarks.pin(
        "MockPin".into(),
        tree_bookmarks::BookmarkLocation::Mock { path: vec!["Docs".into()] },
        100,
    );
    s.bookmarks.record_recent(
        "recent.txt".into(),
        tree_bookmarks::BookmarkLocation::Local { path: root.join("Box/recent.txt") },
        None,
        Some(0),
        100,
    );
    s.bookmarks.recent_collapsed = false;
    let map = drop_map(&s, 1, &["Box".into()]);
    let tree_lines = tree::lines(&s, 0);
    let (_, spots) = &map.panes[0].tree.as_ref().unwrap();
    let mut seen_recent = 0;
    for (line, (_, spot)) in tree_lines.iter().zip(spots.iter()) {
        if let tree::Line::Node { node, .. } = line
            && matches!(
                node.id,
                tree::NodeId::CloudsGroup | tree::NodeId::RecentGroup | tree::NodeId::Recent(_) | tree::NodeId::Pinned(_)
            )
        {
            if matches!(node.id, tree::NodeId::Recent(_)) {
                seen_recent += 1;
            }
            assert!(matches!(spot, Spot::Refused(None)), "expected silent Refused(None) for {:?}", node.id);
        }
    }
    assert_eq!(seen_recent, 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn customize_sidebar_popover_toggles_space_bars_and_closes_on_escape() {
    let mut s = init();
    s.places = places::Places::default();
    s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() }];
    s.servers.list.clear();
    let disk = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
    s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
    s.disk_space = [(disk, mounts::DiskSpace { total: 100, free: 40 })].into();
    s.quotas.insert(
        "ana@gmail.com".into(),
        Some(Quota { limit: Some(100), usage: 25, in_drive: 25, in_trash: 0 }),
    );
    s.tree.open[0].insert(tree::NodeId::CloudsGroup);
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt);

    // Both local and cloud space bars start ON -> 2 meter elements in pane 0 tree.
    let meter_count = |rt: &rune::Runtime<State>| {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.key.as_deref() == Some("meter") && e.rect[0] < 600.0)
            .count()
    };
    assert_eq!(meter_count(&rt), 2);

    // Click the Customize sidebar button on pane 0.
    assert!(rt.presented("sidebar-customize-btn-0").is_some(), "customize button");
    rt.click("sidebar-customize-btn-0");
    frames(&mut rt);
    assert!(rt.presented("sidebar-customize-popover-0").is_some(), "popover opens");

    // Toggle Cloud account space bars OFF -> only local drive meter remains.
    assert!(rt.presented("sw-sb-opt-cloud-bars-0").is_some(), "cloud switch");
    rt.click("sw-sb-opt-cloud-bars-0");
    frames(&mut rt);
    assert!(!rt.state.settings.sidebar.cloud_account_bars);
    assert!(rt.state.settings.sidebar.local_drive_bars);
    assert_eq!(meter_count(&rt), 1);

    // Escape closes the floating customize panel.
    rt.key(rune::KeyEvent::from(rune::Key::Escape));
    frames(&mut rt);
    assert!(rt.state.sidebar_customize.is_none());
    assert!(!rt.elements().into_iter().any(|e| !e.exiting && e.key.as_deref() == Some("sidebar-customize-popover-0")));
}

#[test]
fn sidebar_customize_panel_is_floating_draggable_modeless_and_live_reorders() {
    let mut s = init();
    let root = std::env::temp_dir().join("openexplorer-customize-floating");
    let _ = std::fs::remove_dir_all(&root);
    let desk = root.join("Desktop");
    let dl = root.join("Downloads");
    let docs = root.join("Documents");
    let pics = root.join("Pictures");
    for p in [&desk, &dl, &docs, &pics] {
        std::fs::create_dir_all(p).unwrap();
    }
    s.places = places::Places {
        desktop: Some((desk, "Desktop".into())),
        desktop_also: Vec::new(),
        documents: Some((docs, "Documents".into())),
        pictures: Some((pics, "Pictures".into())),
        user: vec![(dl, "Downloads".into()), (root.join("Documents"), "Documents".into()), (root.join("Pictures"), "Pictures".into())],
        wsl: Vec::new(),
    };
    s.accounts = vec![StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() }];
    s.servers.list.clear();
    let disk = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
    s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed)];
    s.disk_space = [(disk, mounts::DiskSpace { total: 100 * 1024, free: 40 * 1024 })].into();
    s.tree.open[1].insert(tree::NodeId::CloudsGroup);
    set_pane_layout(&mut s, settings::PaneLayout::Two);
    s.show_tree = [true, true, false, false, false];
    s.tree.version += 1;

    let mut rt = rune::Runtime::new(s, ui::view, (1440.0, 900.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    };
    let click_rect = |rt: &mut rune::Runtime<State>, r: [f32; 4]| {
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        frames(rt);
    };
    let right_click_rect = |rt: &mut rune::Runtime<State>, r: [f32; 4]| {
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        frames(rt);
    };
    frames(&mut rt);

    // Make pane 1's sidebar tall enough to scroll while Customize is open.
    rt.update(|s, _| {
        for i in 0..38 {
            let d = root.join(format!("Pin{i:02}"));
            std::fs::create_dir_all(&d).unwrap();
            s.bookmarks.pin(format!("Pin {i:02}"), tree_bookmarks::BookmarkLocation::Local { path: d }, i as i64);
        }
        s.tree.version += 1;
    });
    frames(&mut rt);

    // Right-clicking pane 1's Places section and choosing Customize opens floating panel on pane 1 side.
    let hdr = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sb-sec-hdr-1-places")).expect("pane 1 places header").rect;
    right_click_rect(&mut rt, hdr);
    let cust_r = rt.elements().into_iter().find(|e| !e.exiting && e.text.as_deref() == Some(actions::Act::CustomizeSidebar.label())).expect("Customize item").rect;
    click_rect(&mut rt, cust_r);
    let pop_before = rt.presented("sidebar-customize-popover-1").expect("pane 1 floating panel").0;

    // Toggling Places OFF and ON NEVER moves the floating panel!
    rt.click("sw-sb-sec-1-places");
    frames(&mut rt);
    let pop_after_off = rt.presented("sidebar-customize-popover-1").expect("stays visible without Places").0;
    assert!((pop_after_off[0] - pop_before[0]).abs() < 0.5 && (pop_after_off[1] - pop_before[1]).abs() < 0.5, "panel must stay fixed: before={pop_before:?} off={pop_after_off:?}");
    rt.click("sw-sb-sec-1-places");
    frames(&mut rt);
    let pop_after_on = rt.presented("sidebar-customize-popover-1").expect("stays visible with Places back").0;
    assert!((pop_after_on[0] - pop_before[0]).abs() < 0.5 && (pop_after_on[1] - pop_before[1]).abs() < 0.5);

    // Dragging the panel's title bar moves it freely.
    let title_r = rt.presented("sidebar-customize-drag-1").expect("panel drag title").0;
    let (tx, ty) = (title_r[0] + title_r[2] * 0.5, title_r[1] + title_r[3] * 0.5);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 40.0, ty + 45.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(tx + 40.0, ty + 45.0);
    frames(&mut rt);
    let pop_moved = rt.presented("sidebar-customize-popover-1").expect("moved panel").0;
    assert!((pop_moved[0] - (pop_before[0] + 40.0)).abs() < 1.5 && (pop_moved[1] - (pop_before[1] + 45.0)).abs() < 1.5, "expected moved panel: before={pop_before:?} moved={pop_moved:?}");

    // Modeless: mouse wheel over pane 1's sidebar scrolls the tree while Customize stays open!
    let tree1 = rt.presented(&ui::tree_key(1)).expect("pane 1 tree").0;
    let hdr_before = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sb-sec-hdr-1-places")).expect("places hdr").rect[1];
    let wheel_dy = if hdr_before < tree1[1] - 10.0 { 160.0 } else { -160.0 };
    rt.wheel_event(rune::WheelEvent::new(0.0, wheel_dy).at(tree1[0] + 40.0, tree1[1] + 80.0).notch(true));
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    let hdr_after = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sb-sec-hdr-1-places")).map(|e| e.rect[1]);
    assert!(rt.state.settings.sidebar.is_visible(crate::sidebar::SidebarSection::Places) && !rt.state.settings.sidebar.is_collapsed(crate::sidebar::SidebarSection::Places));
    assert_ne!(hdr_after, Some(hdr_before), "Places header must move out of its pre-wheel position");
    assert!(hdr_after.is_none_or(|y| (y - hdr_before).abs() > 10.0), "sidebar must scroll while Customize is open: before={hdr_before} after={hdr_after:?}");
    assert!(rt.presented("sidebar-customize-popover-1").is_some(), "Customize stays open while scrolling sidebar");

    // Live sliding drag inside Customize reorders Storage up 1 slot; ghost mounts mid-drag; release commits.
    let drag_r = rt.presented("sb-sec-drag-1-storage").expect("Storage drag handle").0;
    let (dx, dy) = (drag_r[0] + drag_r[2] * 0.5, drag_r[1] + drag_r[3] * 0.5);
    rt.pointer_move(dx, dy);
    rt.pointer_down(dx, dy);
    rt.pointer_move(dx, dy - 31.0);
    frames(&mut rt);
    assert!(rt.presented("sb-sec-ghost-1").is_some(), "browser-style floating ghost shows while dragging");
    rt.pointer_up(dx, dy - 31.0);
    frames(&mut rt);
    assert_eq!(rt.state.settings.sidebar.order[1], crate::sidebar::SidebarSection::Storage);

    // Close button X closes panel cleanly.
    rt.click("sidebar-customize-close-1");
    frames(&mut rt);
    assert!(rt.state.sidebar_customize.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn sidebar_direct_drag_reorders_places_and_sections_and_escape_cancels() {
    let root = std::env::temp_dir().join("openexplorer-direct-drag-ui");
    let _ = std::fs::remove_dir_all(&root);
    let a = root.join("Alpha");
    let b = root.join("Beta");
    let desk = root.join("Desktop");
    let dl = root.join("Downloads");
    for p in [&a, &b, &desk, &dl] {
        std::fs::create_dir_all(p).unwrap();
    }

    let mut s = init();
    s.places = places::Places {
        desktop: Some((desk.clone(), "Desktop".into())),
        desktop_also: Vec::new(),
        documents: None,
        pictures: None,
        user: vec![(dl.clone(), "Downloads".into())],
        wsl: Vec::new(),
    };
    s.bookmarks.pin("Alpha".into(), tree_bookmarks::BookmarkLocation::Local { path: a }, 10);
    s.bookmarks.pin("Beta".into(), tree_bookmarks::BookmarkLocation::Local { path: b }, 20);
    let disk = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
    s.local_drives = vec![(disk, model::DriveKind::Fixed)];
    s.tree.version += 1;

    let mut rt = rune::Runtime::new(s, ui::view, (1200.0, 800.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>| {
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt);

    // 1) Directly drag an OS Place folder (`Downloads`) above pinned `Alpha` in Places!
    let dl_key = format!("t:{}", tree::NodeId::Place(dl.clone()).key());
    let dl_r = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(&dl_key) && e.rect[0] < 600.0).expect("Downloads row").rect;
    let (x, y) = (dl_r[0] + 40.0, dl_r[1] + dl_r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y - 3.0 * ROW_H);
    frames(&mut rt);
    assert!(rt.presented("sidebar-place-ghost").is_some(), "floating place ghost visible while dragging");
    rt.pointer_up(x, y - 3.0 * ROW_H);
    frames(&mut rt);
    let ordered_labels: Vec<String> = tree::ordered_place_nodes(&rt.state).into_iter().map(|(_, n)| n.label).collect();
    assert_eq!(ordered_labels[0], "Downloads", "Downloads dragged to top of Places: {ordered_labels:?}");

    // 2) Starting a place drag then pressing Escape cancels it cleanly without changing order.
    let alpha_key = format!("t:{}", tree::NodeId::Pinned(rt.state.bookmarks.pinned[0].id.clone()).key());
    let ar = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(&alpha_key) && e.rect[0] < 600.0).expect("Alpha row").rect;
    let (x2, y2) = (ar[0] + 40.0, ar[1] + ar[3] * 0.5);
    rt.pointer_move(x2, y2);
    rt.pointer_down(x2, y2);
    rt.pointer_move(x2, y2 + ROW_H);
    rt.frame(1.0 / 60.0);
    rt.key(rune::KeyEvent::from(rune::Key::Escape));
    rt.pointer_up(x2, y2 + ROW_H);
    frames(&mut rt);
    let after_cancel: Vec<String> = tree::ordered_place_nodes(&rt.state).into_iter().map(|(_, n)| n.label).collect();
    assert_eq!(after_cancel, ordered_labels);
    assert!(rt.state.place_drag.is_none());

    // 3) Small 8 px downward section drag (> 5 px deadzone, no drop indicator) stays a no-op even with unheaded `System` below `Storage`.
    let places_hdr = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sb-sec-hdr-0-places") && e.rect[0] < 600.0).expect("Places header").rect;
    let storage_hdr = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sb-sec-hdr-0-storage") && e.rect[0] < 600.0).expect("Storage header").rect;
    let sx = storage_hdr[0] + 35.0;
    let sy = storage_hdr[1] + storage_hdr[3] * 0.5;
    let order_before_noop = rt.state.settings.sidebar.order.clone();
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, sy + 8.0);
    frames(&mut rt);
    rt.pointer_up(sx, sy + 8.0);
    frames(&mut rt);
    assert_eq!(rt.state.settings.sidebar.order, order_before_noop, "small 8 px downward drag with no indicator must not reorder past unheaded sections");

    // 4) Directly drag Storage section header above Places header right on the sidebar!
    let target_y = places_hdr[1] - 10.0;
    rt.pointer_move(sx, sy);
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx, target_y);
    frames(&mut rt);
    assert!(rt.presented("sidebar-section-ghost").is_some(), "floating section ghost visible while dragging");
    rt.pointer_up(sx, target_y);
    frames(&mut rt);
    let s_idx = rt.state.settings.sidebar.order.iter().position(|&s| s == crate::sidebar::SidebarSection::Storage).unwrap();
    let p_idx = rt.state.settings.sidebar.order.iter().position(|&s| s == crate::sidebar::SidebarSection::Places).unwrap();
    assert!(s_idx < p_idx, "Storage moved above Places: {:?}", rt.state.settings.sidebar.order);

    // 5) Stale/missing virtualized section rects still compute monotonic section_ys and track
    // trailing row end keys for the bottom drop indicator (even below Storage's child rows).
    rt.state.sidebar_drag_rects.clear();
    let storage_hdr2 = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sb-sec-hdr-0-storage") && e.rect[0] < 600.0).expect("Storage header after reorder").rect;
    // Inject a stale non-monotonic rect for Places to prove Phase::Down uses cumulative `lines` layout instead.
    rt.state.sidebar_drag_rects.insert((0, "sec:places".into()), [0.0, 9999.0, 200.0, 24.0]);
    let sx2 = storage_hdr2[0] + 35.0;
    let sy2 = storage_hdr2[1] + storage_hdr2[3] * 0.5;
    rt.pointer_move(sx2, sy2);
    rt.pointer_down(sx2, sy2);
    rt.pointer_move(sx2, sy2 + 300.0);
    frames(&mut rt);
    let drag_state = rt.state.sidebar_section_drag.as_ref().expect("active sidebar_section_drag");
    assert!(
        drag_state.section_ys.windows(2).all(|w| w[0] < w[1]),
        "section_ys must stay strictly monotonic even with missing/stale rects: {:?}",
        drag_state.section_ys
    );
    assert!(drag_state.target_vis_idx >= drag_state.visible_sections.len());
    let expected_end = drag_state.last_section_end_key.as_ref().expect("trailing section end key");
    assert!(expected_end.starts_with("m:") || expected_end.starts_with("dr:") || expected_end.starts_with("a:"), "trailing row key should belong to last section's items: {expected_end}");
    rt.pointer_up(sx2, sy2 + 300.0);
    frames(&mut rt);
    let p_idx2 = rt.state.settings.sidebar.order.iter().position(|&s| s == crate::sidebar::SidebarSection::Places).unwrap();
    let s_idx2 = rt.state.settings.sidebar.order.iter().position(|&s| s == crate::sidebar::SidebarSection::Storage).unwrap();
    assert!(s_idx2 > p_idx2, "Storage moved below Places/end cleanly: {:?}", rt.state.settings.sidebar.order);

    // 6) Floating Customize panel shrinks gracefully (clamps pos on drag) and clears on tab switch away from Explore.
    rt.click("sidebar-customize-btn-0");
    frames(&mut rt);
    rt.state.sidebar_customize.as_mut().unwrap().pos = [1100.0, 760.0];
    frames(&mut rt);
    let small_hdr = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("sidebar-customize-drag-0")).expect("Customize header").rect;
    let hx = small_hdr[0] + small_hdr[2] * 0.5;
    let hy = small_hdr[1] + small_hdr[3] * 0.5;
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.pointer_move(hx - 40.0, hy - 20.0);
    frames(&mut rt);
    let clamped_origin_x = 1200.0 - 380.0 - 8.0;
    let dragged_pos = rt.state.sidebar_customize.as_ref().unwrap().pos;
    assert!(dragged_pos[0] < clamped_origin_x - 20.0, "dragging inward moves immediately from clamped edge: {dragged_pos:?}");
    rt.pointer_up(hx - 40.0, hy - 20.0);
    frames(&mut rt);

    set_main_tab(&mut rt.state, MainTab::Accounts);
    assert!(rt.state.sidebar_customize.is_none(), "switching main tab away from Explore clears hidden Customize panel");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn instant_new_folder_creates_unique_and_enters_inline_rename() {
    let root = std::env::temp_dir().join("openexplorer-main-instant-new-folder");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let mut s = init();
    let mut tx = Tx::default();
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].load_now(&s.mock, false);

    actions::ask_new_folder(&mut s, 0, &mut tx);
    assert!(s.dialog.is_none(), "local pane should create folder inline without modal dialog");
    let first_name = t!("common.new_folder").to_string();
    assert!(root.join(&first_name).is_dir());
    assert!(s.panes[0].rename_after_reveal);

    assert!(bring_into_view(&mut s, 0, &mut tx));
    assert!(!s.panes[0].rename_after_reveal);
    assert_eq!(s.panes[0].cursor.as_deref(), Some(first_name.as_str()));
    assert!(matches!(&s.renaming, Some((0, e)) if e.name == first_name && e.is_dir));
    assert_eq!(s.name_edit.text, first_name);
    s.renaming = None;

    // Second call avoids collision using `ops::unique_in` without overwriting the first folder.
    let expected_second = ops::unique_in(&root, &first_name)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_ne!(expected_second, first_name);
    actions::ask_new_folder(&mut s, 0, &mut tx);
    assert!(root.join(&expected_second).is_dir());
    assert!(bring_into_view(&mut s, 0, &mut tx));
    assert!(matches!(&s.renaming, Some((0, e)) if e.name == expected_second));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn template_created_message_reveals_and_honors_should_rename() {
    let root = std::env::temp_dir().join("openexplorer-main-template-created");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let mut s = init();
    let mut tx = Tx::default();
    let loc = Location::Local(root.clone());
    s.panes[0].go(loc.clone());
    s.panes[0].load_now(&s.mock, false);

    let f1 = root.join("New Text Document.txt");
    std::fs::write(&f1, b"").unwrap();
    s.outbox
        .send(Msg::TemplateCreated {
            pane: 0,
            loc: loc.clone(),
            result: Ok(shell_new::CreatedTemplate {
                path: Some(f1),
                name: Some("New Text Document.txt".into()),
                should_rename: true,
            }),
        })
        .unwrap();
    poll(&mut s, 0.1, &mut tx);
    assert!(matches!(&s.renaming, Some((0, e)) if e.name == "New Text Document.txt"));
    assert_eq!(s.name_edit.text, "New Text Document.txt");
    // Only the stem before `.txt` is selected.
    assert_eq!(s.name_edit.selected(), "New Text Document");
    s.renaming = None;

    let f2 = root.join("KeepName.zip");
    std::fs::write(&f2, b"").unwrap();
    s.outbox
        .send(Msg::TemplateCreated {
            pane: 0,
            loc,
            result: Ok(shell_new::CreatedTemplate {
                path: Some(f2),
                name: Some("KeepName.zip".into()),
                should_rename: false,
            }),
        })
        .unwrap();
    poll(&mut s, 0.1, &mut tx);
    assert!(s.renaming.is_none(), "dont_rename template should select without inline rename");
    assert_eq!(s.panes[0].cursor.as_deref(), Some("KeepName.zip"));

    let _ = std::fs::remove_dir_all(&root);
}

fn dir_entry(id: &str, name: &str) -> Entry {
    Entry {
        id: id.into(),
        name: name.into(),
        is_dir: true,
        size: None,
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    }
}

fn inside_rect(inner: [f32; 4], outer: [f32; 4], margin_top: f32) -> bool {
    let top = outer[1] + margin_top;
    let bottom = outer[1] + outer[3];
    let left = outer[0];
    let right = outer[0] + outer[2];
    inner[1] >= top - 1.5
        && inner[1] + inner[3] <= bottom + 1.5
        && inner[0] >= left - 1.5
        && inner[0] + inner[2] <= right + 1.5
}

#[test]
fn new_folder_and_rename_auto_select_and_scroll_in_details_grid_and_list() {
    let root = std::env::temp_dir().join(format!("oe-auto-sel-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for i in 0..100 {
        std::fs::create_dir(root.join(format!("{i:03}_dir"))).unwrap();
    }

    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.active = 0;
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].load_now(&s.mock, false);
    assert_eq!(s.panes[0].entries.len(), 100);

    let mut rt = rune::Runtime::new(s, ui::view, (900.0, 520.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let step = |rt: &mut rune::Runtime<State>, now: &mut f64| {
        *now += 1.0 / 60.0;
        let at = *now;
        rt.update_if(|s, tx| poll(s, at, tx));
        rt.frame(1.0 / 60.0);
    };
    for _ in 0..6 {
        step(&mut rt, &mut now);
    }

    // 1. Details: instant inline new folder appears selected, enters rename, and is visible.
    let new_name = t!("common.new_folder").to_string();
    rt.update(|s, tx| actions::ask_new_folder(s, 0, tx));
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert!(root.join(&new_name).is_dir());
    assert_eq!(rt.state.panes[0].selected, [new_name.clone()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some(new_name.as_str()));
    assert_eq!(rt.state.panes[0].anchor.as_deref(), Some(new_name.as_str()));
    assert!(matches!(&rt.state.renaming, Some((0, e)) if e.name == new_name && e.is_dir));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let created_row = rt.presented(&format!("viewport-0/table/rows/{}", row_key(&new_name))).expect("new folder row").0;
    assert!(inside_rect(created_row, vp, ui::HEADER_H), "new folder row {created_row:?} outside viewport {vp:?}");

    // Commit inline rename to `zzz_created`: sorts to the very bottom below the fold.
    rt.update(|s, tx| {
        s.name_edit = rune::TextEdit::new("zzz_created");
        actions::commit_rename(s);
        // As Enter in the name field does.
        tx.focus(crate::pane_key(0), false);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        step(&mut rt, &mut now);
        if rt.state.panes[0].entries.iter().any(|e| e.id == "zzz_created")
            && rt.state.panes[0].reveal.is_none()
            && rt.state.pending_reveals.is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[0].selected, ["zzz_created".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("zzz_created"));
    assert_eq!(rt.state.panes[0].anchor.as_deref(), Some("zzz_created"));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let zzz_row = rt.presented("viewport-0/table/rows/r:zzz_created").expect("zzz_created row in Details").0;
    assert!(inside_rect(zzz_row, vp, ui::HEADER_H), "Details zzz_created {zzz_row:?} outside viewport {vp:?}");
    let mut focused = None;
    rt.update(|_, tx| focused = tx.focused().map(str::to_string));
    assert_eq!(focused.as_deref(), Some("pane-0"));

    // 2. Grid: rename back to `zzz_grid` while scrolled to top; reveals in Grid viewport.
    rt.update(|s, tx| {
        s.panes[0].view_mode = model::ViewMode::Grid(0);
        tx.scroll_to_instant("viewport-0", 0.0, 0.0);
    });
    for _ in 0..6 {
        step(&mut rt, &mut now);
    }
    rt.update(|s, tx| {
        s.panes[0].selected = ["zzz_created".to_string()].into();
        s.panes[0].cursor = Some("zzz_created".into());
        s.panes[0].anchor = Some("zzz_created".into());
        actions::ask_rename(s, 0, tx);
        s.name_edit = rune::TextEdit::new("zzz_grid");
        actions::commit_rename(s);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        step(&mut rt, &mut now);
        if rt.state.panes[0].entries.iter().any(|e| e.id == "zzz_grid")
            && rt.state.panes[0].reveal.is_none()
            && rt.state.pending_reveals.is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[0].selected, ["zzz_grid".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("zzz_grid"));
    assert_eq!(rt.state.panes[0].anchor.as_deref(), Some("zzz_grid"));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let grid_row = rt.presented("viewport-0/table/rows-grid/r:zzz_grid").expect("zzz_grid tile in Grid").0;
    assert!(inside_rect(grid_row, vp, 0.0), "Grid zzz_grid {grid_row:?} outside viewport {vp:?}");

    // 3. Horizontal List: add enough folders to overflow horizontally and scroll to a brand-new
    // rightmost column when `zzz_list` is created via modal Dialog::NewFolder.
    for i in 100..140 {
        std::fs::create_dir(root.join(format!("{i:03}_dir"))).unwrap();
    }
    rt.update(|s, tx| {
        s.panes[0].view_mode = model::ViewMode::List;
        s.panes[0].load_now(&s.mock, false);
        tx.scroll_to_instant("viewport-0", 0.0, 0.0);
    });
    for _ in 0..6 {
        step(&mut rt, &mut now);
    }
    rt.update(|s, _| {
        s.name_edit = rune::TextEdit::new("zzz_list");
        s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc: Location::Local(root.clone()), error: None });
        actions::submit_name(s);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        step(&mut rt, &mut now);
        if rt.state.panes[0].entries.iter().any(|e| e.id == "zzz_list")
            && rt.state.panes[0].reveal.is_none()
            && rt.state.pending_reveals.is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[0].selected, ["zzz_list".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("zzz_list"));
    assert_eq!(rt.state.panes[0].anchor.as_deref(), Some("zzz_list"));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let list_item = rt.presented("r:zzz_list").expect("zzz_list item in horizontal List").0;
    assert!(inside_rect(list_item, vp, 0.0), "List zzz_list {list_item:?} outside viewport {vp:?}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn modal_new_folder_in_picker_auto_selects_and_scrolls() {
    let root = std::env::temp_dir().join(format!("oe-auto-sel-picker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for i in 0..80 {
        std::fs::create_dir(root.join(format!("{i:03}_dir"))).unwrap();
    }

    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.main_tab = MainTab::Sync;
    let pair = s.sync.pairs[0].id;
    sync::open_browse_at(&mut s, pair, sync::Side::Left, Location::Local(root.clone()));

    let mut rt = rune::Runtime::new(s, sync_ui::picker_window_view, (900.0, 520.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let step = |rt: &mut rune::Runtime<State>, now: &mut f64| {
        *now += 1.0 / 60.0;
        let at = *now;
        rt.update_if(|s, tx| poll(s, at, tx) | poll_picker_window(s, at, tx));
        rt.frame(1.0 / 60.0);
    };
    for _ in 0..10 {
        step(&mut rt, &mut now);
    }

    rt.update(|s, tx| {
        actions::ask_new_folder(s, PICKER_PANE, tx);
        s.name_edit = rune::TextEdit::new("zzz_picker");
        actions::submit_name(s);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        step(&mut rt, &mut now);
        if rt.state.panes[PICKER_PANE].entries.iter().any(|e| e.id == "zzz_picker")
            && rt.state.panes[PICKER_PANE].reveal.is_none()
            && rt.state.pending_reveals.is_empty()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[PICKER_PANE].selected, ["zzz_picker".to_string()].into());
    assert_eq!(rt.state.panes[PICKER_PANE].cursor.as_deref(), Some("zzz_picker"));
    assert_eq!(rt.state.panes[PICKER_PANE].anchor.as_deref(), Some("zzz_picker"));
    let vp = rt.presented(&format!("viewport-{PICKER_PANE}")).expect("picker viewport").0;
    let row = rt.presented(&format!("viewport-{PICKER_PANE}/table/rows/r:zzz_picker")).expect("zzz_picker row").0;
    assert!(inside_rect(row, vp, ui::HEADER_H), "Picker zzz_picker {row:?} outside viewport {vp:?}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn drive_new_folder_places_without_relist_and_auto_selects() {
    let loc = Location::Drive { email: "ana@gmail.com".into(), space: Space::MyDrive, path: Vec::new() };
    let other_loc = Location::Drive { email: "ana@gmail.com".into(), space: Space::Starred, path: Vec::new() };

    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.active = 0;
    s.accounts.push(StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() });
    s.panes[0].go(loc.clone());
    s.panes[0].set_entries(Ok((0..100).map(|i| dir_entry(&format!("id-{i:03}"), &format!("{i:03}_dir"))).collect()));

    let mut rt = rune::Runtime::new(s, ui::view, (900.0, 520.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let step = |rt: &mut rune::Runtime<State>, now: &mut f64| {
        *now += 1.0 / 60.0;
        let at = *now;
        rt.update_if(|s, tx| poll(s, at, tx));
        rt.frame(1.0 / 60.0);
    };
    for _ in 0..6 {
        step(&mut rt, &mut now);
    }

    let req_before = rt.state.live[0].load(Ordering::Relaxed);
    let created = dir_entry("id-zzz", "zzz_drive");
    rt.update(|s, _| {
        s.outbox.send(Msg::RevealOnDone(PendingReveal { pane: 0, loc: loc.clone(), id: "id-zzz".into(), name: "zzz_drive".into() })).unwrap();
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: None, arrived: Some((loc.clone(), created.clone())) }))).unwrap();
        s.outbox.send(Msg::Settled(vec![loc.clone()])).unwrap();
        s.outbox.send(Msg::Done { reload: vec![loc.clone()], result: Ok("Created".into()) }).unwrap();
    });
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.live[0].load(Ordering::Relaxed), req_before, "Drive create must not trigger a full re-list");
    assert!(rt.state.panes[0].entries.iter().any(|e| e.id == "id-zzz"));
    assert_eq!(rt.state.panes[0].selected, ["id-zzz".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("id-zzz"));
    assert_eq!(rt.state.panes[0].anchor.as_deref(), Some("id-zzz"));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let row = rt.presented("viewport-0/table/rows/r:id-zzz").expect("zzz_drive row").0;
    assert!(inside_rect(row, vp, ui::HEADER_H), "Drive zzz_drive {row:?} outside viewport {vp:?}");

    // Mid-scrolled pane: a new folder sorting above the fold (`000_top`) must not be overridden
    // by `pane::placed`'s synchronous scroll anchor (`capture_sync` / `restore_sync`).
    rt.update(|_, tx| {
        tx.scroll_to_instant(ui::list_key(0), 0.0, 500.0);
    });
    for _ in 0..6 {
        step(&mut rt, &mut now);
    }
    rt.update(|s, _| {
        s.outbox.send(Msg::RevealOnDone(PendingReveal { pane: 0, loc: loc.clone(), id: "id-top".into(), name: "000_top".into() })).unwrap();
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: None, arrived: Some((loc.clone(), dir_entry("id-top", "000_top"))) }))).unwrap();
        s.outbox.send(Msg::Settled(vec![loc.clone()])).unwrap();
        s.outbox.send(Msg::Done { reload: vec![loc.clone()], result: Ok("Created top".into()) }).unwrap();
    });
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[0].selected, ["id-top".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("id-top"));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let top_row = rt.presented("viewport-0/table/rows/r:id-top").expect("000_top row").0;
    assert!(inside_rect(top_row, vp, ui::HEADER_H), "Drive 000_top {top_row:?} outside viewport {vp:?}");

    // Split-poll case: RevealOnDone arrives before Done; status must not say "no longer in".
    rt.update(|s, _| {
        s.outbox.send(Msg::RevealOnDone(PendingReveal { pane: 0, loc: loc.clone(), id: "id-late".into(), name: "zzz_late".into() })).unwrap();
    });
    step(&mut rt, &mut now);
    assert!(rt.state.panes[0].reveal.is_none());
    assert_eq!(rt.state.pending_reveals.len(), 1);
    assert!(!rt.state.status.contains("zzz_late"));
    rt.update(|s, _| {
        s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: None, arrived: Some((loc.clone(), dir_entry("id-late", "zzz_late"))) }))).unwrap();
        s.outbox.send(Msg::Settled(vec![loc.clone()])).unwrap();
        s.outbox.send(Msg::Done { reload: vec![loc.clone()], result: Ok("Created late".into()) }).unwrap();
    });
    for _ in 0..8 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[0].selected, ["id-late".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("id-late"));

    // Navigated-away case: Done for old folder must not touch selection in new folder.
    rt.update(|s, _| {
        s.panes[0].go(other_loc.clone());
        s.panes[0].set_entries(Ok(vec![dir_entry("stay", "Stay")]));
        s.panes[0].selected = ["stay".to_string()].into();
        s.panes[0].cursor = Some("stay".into());
        s.outbox.send(Msg::RevealOnDone(PendingReveal { pane: 0, loc: loc.clone(), id: "id-other".into(), name: "Other".into() })).unwrap();
        s.outbox.send(Msg::Done { reload: vec![loc.clone()], result: Ok("Created old".into()) }).unwrap();
    });
    step(&mut rt, &mut now);
    assert!(rt.state.panes[0].reveal.is_none());
    assert!(rt.state.pending_reveals.is_empty());
    assert_eq!(rt.state.panes[0].selected, ["stay".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("stay"));
}

#[test]
fn server_and_encrypted_new_folder_arm_reveal_and_select_after_reload() {
    // Keep a local silent listener open so the reload triggered by `Msg::Done` stays pending
    // (instead of failing immediately with ECONNREFUSED and racing the synthetic `Msg::Listed`),
    // and hold an empty in-memory secret so the test never queries the OS credential store.
    let hold = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let nas = openexplorer_remote::Server {
        id: "srv-auto-sel".into(),
        name: "NAS".into(),
        protocol: openexplorer_remote::Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port: hold.local_addr().unwrap().port(),
        user: String::new(),
        root: "/srv".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 2,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    openexplorer_remote::store::hold(&nas.id, "");
    let loc = Location::Server { server: Box::new(nas.clone()), path: Vec::new(), find: None };
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.servers.list = vec![nas.clone()];
    s.panes[0].go(loc.clone());
    s.panes[0].set_entries(Ok((0..100).map(|i| dir_entry(&format!("{i:03}_dir"), &format!("{i:03}_dir"))).collect()));

    let mut rt = rune::Runtime::new(s, ui::view, (900.0, 520.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let step = |rt: &mut rune::Runtime<State>, now: &mut f64| {
        *now += 1.0 / 60.0;
        let at = *now;
        rt.update_if(|s, tx| poll(s, at, tx));
        rt.frame(1.0 / 60.0);
    };
    for _ in 0..6 {
        step(&mut rt, &mut now);
    }

    let req_before = rt.state.live[0].load(Ordering::Relaxed);
    rt.update(|s, _| {
        s.outbox.send(Msg::RevealOnDone(PendingReveal { pane: 0, loc: loc.clone(), id: "zzz_srv".into(), name: "zzz_srv".into() })).unwrap();
        s.outbox.send(Msg::Done { reload: vec![loc.clone()], result: Ok("Created".into()) }).unwrap();
    });
    step(&mut rt, &mut now);
    assert_eq!(rt.state.live[0].load(Ordering::Relaxed), req_before + 1, "server create reloads the pane");
    assert_eq!(rt.state.panes[0].reveal, Some(("zzz_srv".into(), "zzz_srv".into())));
    assert!(!rt.state.panes[0].pending_scroll_restore);

    // Bump `live[0]` so any later answer from the background `servers::load` thread is ignored.
    let req = rt.state.live[0].fetch_add(1, Ordering::Relaxed) + 1;
    let mut entries: Vec<Entry> = (0..100).map(|i| dir_entry(&format!("{i:03}_dir"), &format!("{i:03}_dir"))).collect();
    entries.push(dir_entry("zzz_srv", "zzz_srv"));
    rt.update(|s, _| {
        s.outbox.send(Msg::Listed { pane: 0, request: req, part: Part::WHOLE, result: Ok(entries), at: None }).unwrap();
    });
    for _ in 0..12 {
        step(&mut rt, &mut now);
    }
    assert_eq!(rt.state.panes[0].selected, ["zzz_srv".to_string()].into());
    assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("zzz_srv"));
    assert_eq!(rt.state.panes[0].anchor.as_deref(), Some("zzz_srv"));
    let vp = rt.presented("viewport-0").expect("viewport-0").0;
    let row = rt.presented("viewport-0/table/rows/r:zzz_srv").expect("zzz_srv row").0;
    assert!(inside_rect(row, vp, ui::HEADER_H), "Server zzz_srv {row:?} outside viewport {vp:?}");

    // Encrypted folder creation arms pending_reveals and promotes it in Msg::Done.
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let dir_path = std::env::temp_dir().join(format!("oe-auto-sel-crypt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir_path);
    std::fs::create_dir_all(&dir_path).unwrap();
    s.servers.store = openexplorer_remote::Store::at(dir_path.join("servers.json"));
    s.servers.store.save(nas.clone(), None).unwrap();
    s.servers.list = vec![nas.clone()];
    s.panes[0].go(loc.clone());
    let crypt = encrypted::folder_on(&nas, vec!["Cofre".into()], "Cofre".into());
    encrypted::arrived(
        &mut s,
        encrypted::Answer::Made {
            pane: 0,
            folder: Box::new(crypt),
            secret: "pw".into(),
            remember: false,
            reload: vec![loc.clone()],
            said: "Created crypt".into(),
        },
    );
    assert_eq!(s.pending_reveals.len(), 1);
    poll(&mut s, 0.1, &mut Tx::default());
    assert_eq!(s.panes[0].reveal, Some(("Cofre".into(), "Cofre".into())));
    drop(hold);
    let _ = std::fs::remove_dir_all(&dir_path);
}

#[test]
fn hidden_dot_folder_skips_reveal_when_hidden_off() {
    let root = std::env::temp_dir().join(format!("oe-auto-sel-hidden-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.settings.show_hidden = false;
    let loc = Location::Local(root.clone());
    s.panes[0].go(loc.clone());
    s.panes[0].load_now(&s.mock, false);

    s.name_edit = rune::TextEdit::new(".hidden_dir");
    s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc: loc.clone(), error: None });
    actions::submit_name(&mut s);

    let mut tx = Tx::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        poll(&mut s, 0.1, &mut tx);
        if root.join(".hidden_dir").is_dir() && s.pending_reveals.is_empty() && !s.status.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(root.join(".hidden_dir").is_dir());
    assert!(s.panes[0].reveal.is_none());
    let expected = tr!("common.folder_name_created", name = ".hidden_dir");
    assert_eq!(s.status, expected);
    assert_ne!(s.status, tr!("main.name_is_no_longer_in", name = ".hidden_dir"));

    let _ = std::fs::remove_dir_all(&root);
}
