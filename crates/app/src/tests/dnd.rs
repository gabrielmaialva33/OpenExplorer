use super::*;
use crate::dnd::{drop_place_name, into_itself, row_at, shown_key};

/// A file drag over a pane: Explorer's rule for this app's own drags (the same disk moves,
/// another disk or a cloud copies, Shift moves, Ctrl copies), always a copy for another
/// app's, and no drop where it can't land.
#[test]
fn drops_copy_or_move_as_explorer_does() {
    use rune::{DragOperation as Op, DragOperations as Ops};
    let root = std::env::temp_dir().join(format!("openexplorer-drop-plan-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(a.clone()));
    s.panes[1] = Pane::new(Location::Local(b.clone()));
    let files = vec![a.join("nota.txt")];
    let both = Ops::COPY.with(Op::Move);
    let (plain, shift, ctrl) = (Mods::default(), Mods { shift: true, ..Mods::default() }, Mods { ctrl: true, ..Mods::default() });

    // Another app's files only copy, Shift or not: it might delete them on a "moved".
    assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Copy);
    assert_eq!(drop_plan(&s, 1, &files, shift, both), DropPlan::Copy);
    assert_eq!(drop_plan(&s, 1, &files, plain, Ops::NONE), DropPlan::Refuse(None));

    // This app's own drag: the same disk moves, Ctrl copies.
    s.last_drag = Some((0, files.clone()));
    assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Move);
    assert_eq!(drop_plan(&s, 1, &files, ctrl, both), DropPlan::Copy);
    assert_eq!(drop_plan(&s, 1, &files, shift, Ops::COPY), DropPlan::Copy, "a drag that offers no move copies");
    // Back onto the pane it came from: nothing.
    assert_eq!(drop_plan(&s, 0, &files, plain, both), DropPlan::Refuse(None));
    assert_eq!(drop_place_name(&s, 1), "b");
    // Onto a folder of that pane's tree it goes, but not into the folder it's in, and Rede
    // lists computers.
    assert_eq!(folder_drop_plan(&s, Some(&Location::Local(b.clone())), &files, plain, both), DropPlan::Move);
    assert_eq!(folder_drop_plan(&s, Some(&Location::Local(a.clone())), &files, plain, both), DropPlan::Refuse(None));
    assert!(matches!(folder_drop_plan(&s, None, &files, plain, both), DropPlan::Refuse(Some(_))));

    // Another disk copies, Shift moves.
    let elsewhere = if cfg!(windows) { PathBuf::from(r"Q:\pasta") } else { PathBuf::from("/openexplorer-no-such-disk/pasta") };
    s.panes[1] = Pane::new(Location::Local(elsewhere));
    assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Copy);
    assert_eq!(drop_plan(&s, 1, &files, shift, both), DropPlan::Move);

    // Up to a cloud folder: Enviar, and with Shift the originals go once they're there.
    s.panes[1] = Pane::new(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("id".into(), "Fotos".into())] });
    assert_eq!(drop_plan(&s, 1, &files, plain, both), DropPlan::Upload { remove: false });
    assert_eq!(drop_plan(&s, 1, &files, shift, both), DropPlan::Upload { remove: true });
    assert_eq!(drop_place_name(&s, 1), "Fotos");

    // Where nothing can land, the words say why: This PC, a Drive view that isn't a folder,
    // a folder dropped into itself.
    s.panes[1] = Pane::new(Location::Computer);
    assert!(matches!(drop_plan(&s, 1, &files, plain, both), DropPlan::Refuse(Some(_))));
    s.panes[1] = Pane::new(Location::Drive { email: "voce@gmail.com".into(), space: Space::Trash, path: Vec::new() });
    assert!(matches!(drop_plan(&s, 1, &files, plain, both), DropPlan::Refuse(Some(_))));
    s.panes[1] = Pane::new(Location::Local(a.join("dentro")));
    assert!(matches!(drop_plan(&s, 1, std::slice::from_ref(&a), plain, both), DropPlan::Refuse(Some(_))));
    let _ = std::fs::remove_dir_all(&root);
}

/// The same through Rune's own drop routing over the drawn window: what the pane offers
/// while a drag hovers it, what its drop does, and the reason shown where it can't land.
#[test]
fn a_file_drag_over_a_pane_says_what_its_drop_will_do() {
    use rune::{DragOperation as Op, DragOperations as Ops};
    let root = std::env::temp_dir().join(format!("openexplorer-drop-wiring-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::Two;
    s.panes[0] = Pane::new(Location::Local(a.clone()));
    s.panes[1] = Pane::new(Location::Local(b.clone()));
    for p in &mut s.panes {
        p.load_now(&s.mock, s.settings.show_hidden);
    }
    let files = vec![a.join("nota.txt")];
    let both = Ops::COPY.with(Op::Move);
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let at = rt.find(&pane_key(1)).expect("the right pane is drawn");
    // A drag of Drive items, which this routing doesn't see, finds the same pane there, and
    // nothing to do back over its own.
    let left = rt.find(&pane_key(0)).expect("the left pane is drawn");
    let mut hit = None;
    rt.update(|s, _| {
        let map = drop_map(s, 0, &["nota.txt".into()]);
        hit = Some((map.at(at, false), map.at(left, false)));
    });
    assert_eq!(hit, Some((Landing::Into { pane: 1, to: Location::Local(b.clone()), moves: false }, Landing::Stay)));
    rt.frame(1.0 / 60.0);
    let offer = |rt: &rune::Runtime<State>| {
        let f = rt.drop_feedback();
        (f.and_then(|f| f.operation()), f.and_then(|f| f.drop_description()).map(|d| (d.message().to_string(), d.insert_text().to_string())))
    };

    // Another app's drag copies, Shift or not.
    rt.drag_files_with(files.clone(), Some(at), Mods { shift: true, ..Mods::default() }, both);
    rt.frame(1.0 / 60.0);
    assert_eq!(offer(&rt), (Some(Op::Copy), Some(("Copiar para %1".into(), "b".into()))));
    rt.drag_files_leave();
    rt.frame(1.0 / 60.0);

    // This app's own, from the left pane on the same disk: a move.
    rt.update(|s, _| s.last_drag = Some((0, files.clone())));
    rt.drag_files_with(files.clone(), Some(at), Mods::default(), both);
    rt.frame(1.0 / 60.0);
    // A new drag over the same point enters the pane once it moves there.
    assert!(rt.drag_files_to_with(Some(at), Mods::default(), both));
    rt.frame(1.0 / 60.0);
    assert_eq!(offer(&rt), (Some(Op::Move), Some(("Mover para %1".into(), "b".into()))));
    rt.drop_files_with(files.clone(), Some(at), Mods::default(), both, Some(Op::Move));
    rt.frame(1.0 / 60.0);
    let mut ended = None;
    rt.update(|s, _| ended = Some(s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers")));
    assert!(matches!(ended, Some(Msg::Undo(undo::Answer::Did { result: Ok(_), .. }))), "the move ends well");
    assert!(b.join("nota.txt").exists() && !a.join("nota.txt").exists(), "moved");

    // Este Computador takes no files: no drop, and the status bar says why.
    rt.update(|s, _| s.panes[1] = Pane::new(Location::Computer));
    rt.frame(1.0 / 60.0);
    let files = vec![b.join("nota.txt")];
    rt.drag_files_with(files, Some(at), Mods::default(), both);
    rt.drag_files_to_with(Some(at), Mods::default(), both);
    rt.frame(1.0 / 60.0);
    assert_eq!(offer(&rt).0, None);
    let mut status = String::new();
    rt.update(|s, _| status = s.status.clone());
    assert!(status.starts_with("Solte numa pasta"), "{status}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A window with one pane on `Disco\Dados\a`, which holds nota.txt, outra.txt and the folder
/// `sub`, beside its sibling `b` and `more` folders "Pasta NN": the folder and the tree's way
/// down to it read (on threads), as a hand would find them.
struct DropScene {
    rt: rune::Runtime<State>,
    root: PathBuf,
    a: PathBuf,
    b: PathBuf,
    now: f64,
}

impl Drop for DropScene {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl DropScene {
    fn new(name: &str, more: usize) -> DropScene {
        let root = std::env::temp_dir().join(format!("openexplorer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let disco = root.join("Disco");
        let dados = disco.join("Dados");
        let (a, b) = (dados.join("a"), dados.join("b"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        for i in 0..more {
            std::fs::create_dir_all(dados.join(format!("Pasta {i:02}"))).unwrap();
        }
        std::fs::write(a.join("nota.txt"), "oi").unwrap();
        std::fs::write(a.join("outra.txt"), "olá").unwrap();
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.places = places::Places { desktop: None, desktop_also: Vec::new(), documents: None, pictures: None, user: Vec::new(), wsl: Vec::new() };
        s.local_drives = vec![(disco.clone(), model::DriveKind::Fixed)];
        s.settings.pane_layout = settings::PaneLayout::One;
        s.active = 0;
        switch(&mut s, 0, Location::Local(a.clone()));
        let rt = rune::Runtime::new(s, ui::view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        let mut scene = DropScene { rt, root, a, b, now: 0.0 };
        let b_row = scene.tree_row(&scene.b.clone());
        for _ in 0..300 {
            scene.frames();
            if scene.rt.find(&row_key("nota.txt")).is_some() && scene.rt.find(&b_row).is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        scene
    }

    fn frames(&mut self) {
        for _ in 0..3 {
            self.now += 1.0 / 60.0;
            let at = self.now;
            self.rt.update_if(|s, tx| poll(s, at, tx));
            self.rt.frame(1.0 / 60.0);
        }
    }

    /// The key of the tree's row for `folder`.
    fn tree_row(&self, folder: &std::path::Path) -> String {
        format!("t:{}", tree::NodeId::Local(folder.to_path_buf()).key())
    }

    fn rect(&self, key: &str) -> [f32; 4] {
        self.rt.presented(key).unwrap_or_else(|| panic!("{key} not drawn")).0
    }

    /// Across the tree's middle, on the height of the row keyed `key`.
    fn on_tree(&self, key: &str) -> (f32, f32) {
        let (tree, r) = (self.rect(&ui::tree_key(0)), self.rect(key));
        (tree[0] + tree[2] / 2.0, r[1] + r[3] / 2.0)
    }

    /// What a drop would do, by the drag's badge and words.
    fn offer(&self) -> (Option<rune::DragOperation>, Option<(String, String)>) {
        let f = self.rt.drop_feedback();
        (f.and_then(|f| f.operation()), f.and_then(|f| f.drop_description()).map(|d| (d.message().to_string(), d.insert_text().to_string())))
    }

    /// Starts a drag of `files` from this pane's list, as its rows do, over `at`.
    fn start(&mut self, files: &[PathBuf], at: (f32, f32)) {
        let ours = files.to_vec();
        self.rt.update(|s, _| s.last_drag = Some((0, ours)));
        self.rt.drag_files_with(files.to_vec(), Some(at), Mods::default(), both());
        self.rt.frame(1.0 / 60.0);
        self.drag_to(at);
    }

    /// The drag moved to `at`: it takes its new target on the frame after.
    fn drag_to(&mut self, at: (f32, f32)) {
        self.rt.drag_files_to_with(Some(at), Mods::default(), both());
        self.rt.frame(1.0 / 60.0);
        self.rt.frame(1.0 / 60.0);
    }

    fn read<T>(&mut self, f: impl FnOnce(&State) -> T) -> T {
        let mut out = None;
        self.rt.update(|s, _| out = Some(f(s)));
        out.unwrap()
    }

    /// Waits for the transfer the drop started: whether it ended well.
    fn transfer_ends_well(&mut self) -> bool {
        self.read(|s| loop {
            if let Msg::Undo(undo::Answer::Did { result, .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the transfer answers") {
                break result.is_ok();
            }
        })
    }
}

/// The tree's folders take drops of their own, as Explorer's navigation pane does: files
/// of a pane's list dragged onto a folder of its own tree move there, the row lit while the
/// drag is on it and the tree still scrolling under it. Where nothing can land (Este
/// Computador, below the rows) the drag is refused, rather than landing in the pane's folder.
#[test]
fn files_dragged_onto_a_tree_folder_go_there() {
    use rune::DragOperation as Op;
    let mut scene = DropScene::new("tree-drop", 0);
    let (a, b) = (scene.a.clone(), scene.b.clone());
    let b_row = scene.tree_row(&b);
    let b_key = tree::NodeId::Local(b.clone()).key();
    let files = vec![a.join("nota.txt")];

    // Over b's row: a move into b, the row lit and not the pane, the tree following the drag.
    let at = scene.on_tree(&b_row);
    scene.start(&files, at);
    assert_eq!(scene.offer(), (Some(Op::Move), Some(("Mover para %1".into(), "b".into()))));
    let seen = scene.read(|s| (s.drop_row.clone(), s.panes[0].drop_over, s.autoscroll.as_ref().map(|d| d.pane)));
    assert_eq!(seen, (Some(DropRow::Tree(0, b_key)), false, Some(0)));
    // Ctrl held over it: a copy, the row still lit.
    scene.rt.drag_files_to_with(Some(at), Mods { ctrl: true, ..Mods::default() }, both());
    scene.rt.frame(1.0 / 60.0);
    scene.rt.frame(1.0 / 60.0);
    assert_eq!(scene.offer().0, Some(Op::Copy));
    assert!(matches!(scene.read(|s| s.drop_row.clone()), Some(DropRow::Tree(0, _))));

    // Este Computador takes nothing: refused, with the reason, and the row isn't lit.
    let computer = scene.on_tree("t:computer");
    scene.drag_to(computer);
    assert_eq!(scene.rt.drop_hovered().as_deref(), Some("t:computer"));
    assert_eq!(scene.offer().0, None);
    let (lit, status) = scene.read(|s| (s.drop_row.clone(), s.status.clone()));
    assert!(lit.is_none() && status.starts_with("Solte numa pasta"), "{lit:?} {status}");
    // Nor below the rows, where the pane's folder doesn't take it either.
    let tree = scene.rect(&ui::tree_key(0));
    scene.drag_to((computer.0, tree[1] + tree[3] - 4.0));
    assert_eq!(scene.rt.drop_hovered().as_deref(), Some("tree-wrap-0"));
    assert_eq!(scene.offer().0, None);

    // Let go over b: the file moves there.
    scene.drag_to(at);
    assert_eq!(scene.offer().0, Some(Op::Move));
    scene.rt.drop_files_with(files.clone(), Some(at), Mods::default(), both(), Some(Op::Move));
    scene.rt.frame(1.0 / 60.0);
    assert!(scene.transfer_ends_well(), "the move ends well");
    assert!(b.join("nota.txt").exists() && !a.join("nota.txt").exists(), "moved");
    assert_eq!(scene.read(|s| (s.drop_row.clone(), s.autoscroll.is_none())), (None, true), "the drag is over");
}

/// The mouse wheel turned during a drag scrolls the tree under it. The folder lit before is
/// unlit, as it's no longer under the pointer; the drag's next move lights and names the one
/// that is (on Windows the app moves the pointer a point for that). Let go with the pointer
/// still, the files go to the folder under it, as its own plan says. Windows only: elsewhere
/// nothing takes the wheel during a drag (see `dragwheel`).
#[cfg(windows)]
#[test]
fn the_wheel_scrolls_the_tree_under_a_drag() {
    use rune::DragOperation as Op;
    let mut scene = DropScene::new("tree-wheel", 60);
    let dados = scene.a.parent().unwrap().to_path_buf();
    let (r06, r09) = (scene.tree_row(&dados.join("Pasta 06")), scene.tree_row(&dados.join("Pasta 09")));
    let at = scene.on_tree(&r06);
    let files = vec![scene.a.join("nota.txt")];
    scene.start(&files, at);
    assert_eq!(scene.offer().1.map(|d| d.1).as_deref(), Some("Pasta 06"));
    let before = scene.rect(&r06)[1];

    // A notch toward the user: three rows down, the pointer held still.
    scene.read(|s| s.outbox.send(Msg::DragWheel { delta: -120 }).unwrap());
    scene.frames();
    assert_eq!(scene.rect(&r06)[1], before - 3.0 * ROW_H, "the tree scrolled three rows");
    assert_eq!(scene.read(|s| s.drop_row.clone()), None, "Pasta 06 isn't lit any more");
    // Let go there: the files go to Pasta 09, under the pointer now.
    scene.rt.drop_files_with(files.clone(), Some(at), Mods::default(), both(), Some(Op::Move));
    // Rune holds a drop on a view that just changed until it's drawn again.
    scene.rt.frame(1.0 / 60.0);
    scene.rt.frame(1.0 / 60.0);
    assert!(scene.transfer_ends_well(), "the move ends well");
    assert!(dados.join("Pasta 09").join("nota.txt").exists(), "moved into Pasta 09");

    // Another drag, scrolled the same way: its next move lights Pasta 12 and names it.
    let files = vec![scene.a.join("outra.txt")];
    scene.frames();
    let at = scene.on_tree(&r09);
    scene.start(&files, at);
    scene.read(|s| s.outbox.send(Msg::DragWheel { delta: -120 }).unwrap());
    scene.frames();
    scene.drag_to(at);
    let key12 = scene.tree_row(&dados.join("Pasta 12")).trim_start_matches("t:").to_string();
    assert_eq!(scene.read(|s| s.drop_row.clone()), Some(DropRow::Tree(0, key12)), "the row under the pointer is lit");
    assert_eq!(scene.offer().1.map(|d| d.1).as_deref(), Some("Pasta 12"), "and named");
    scene.rt.drag_files_leave();
}

/// The list's folders take drops too, in every view: files let go on a folder go into it,
/// lit while the drag is on it; on a file or between the items the drag is the pane's. A
/// folder being dragged doesn't take its own drag.
#[test]
fn files_dragged_onto_a_folder_of_the_list_go_into_it() {
    use rune::DragOperation as Op;
    for mode in [model::ViewMode::Details, model::ViewMode::List, model::ViewMode::Cards(2), model::ViewMode::Grid(0)] {
        let mut scene = DropScene::new(&format!("list-drop-{mode:?}"), 0);
        let a = scene.a.clone();
        scene.rt.update(|s, _| set_view_mode(s, 0, mode));
        scene.frames();
        let sub = scene.rt.find(&row_key("sub")).unwrap_or_else(|| panic!("{mode:?}: sub not drawn"));
        let files = vec![a.join("nota.txt")];

        scene.start(&files, sub);
        assert_eq!(scene.offer(), (Some(Op::Move), Some(("Mover para %1".into(), "sub".into()))), "{mode:?}");
        assert_eq!(scene.read(|s| s.drop_row.clone()), Some(DropRow::List(0, "sub".into())), "{mode:?}");
        // On a file: the pane's, where these files are already.
        let other = scene.rt.find(&row_key("outra.txt")).unwrap();
        scene.drag_to(other);
        assert_eq!((scene.rt.drop_hovered().as_deref(), scene.offer().0), (Some("pane-0"), None), "{mode:?}");
        assert_eq!(scene.read(|s| s.drop_row.clone()), None, "{mode:?}");

        scene.drag_to(sub);
        scene.rt.drop_files_with(files.clone(), Some(sub), Mods::default(), both(), Some(Op::Move));
        scene.rt.frame(1.0 / 60.0);
        assert!(scene.transfer_ends_well(), "{mode:?}: the move ends well");
        assert!(a.join("sub").join("nota.txt").exists() && !a.join("nota.txt").exists(), "{mode:?}: moved into sub");
        scene.rt.drag_files_leave();
        scene.frames();

        // The folder itself, dragged: its row passes the drag on to the pane.
        let sub = scene.rt.find(&row_key("sub")).unwrap();
        scene.start(&[a.join("sub")], sub);
        assert_eq!(scene.rt.drop_hovered().as_deref(), Some("pane-0"), "{mode:?}");
        assert_eq!(scene.offer().0, None, "{mode:?}");
        scene.rt.drag_files_leave();
    }
}

/// A drag of Drive or server items, which Rune's routing doesn't see, lands by the app's
/// own map of the window: on each folder of the list, in every view, the folder; on a file
/// or back on the list it came from, nothing; on the tree's folders, the folder; on Este
/// Computador or below the rows, nowhere. On Windows the drop goes there, as the pointer said.
#[test]
fn a_drive_drag_lands_where_the_map_says() {
    for mode in [model::ViewMode::Details, model::ViewMode::List, model::ViewMode::Cards(2), model::ViewMode::Grid(0)] {
        let mut scene = DropScene::new(&format!("drive-map-{mode:?}"), 0);
        let (a, b) = (scene.a.clone(), scene.b.clone());
        scene.rt.update(|s, _| set_view_mode(s, 0, mode));
        scene.frames();
        let points: Vec<(String, (f32, f32))> = ["sub", "nota.txt", "outra.txt"].iter().map(|id| (id.to_string(), scene.rt.find(&row_key(id)).unwrap())).collect();
        let (b_row, computer) = (scene.on_tree(&scene.tree_row(&b)), scene.on_tree("t:computer"));
        let tree = scene.rect(&ui::tree_key(0));
        let below = (computer.0, tree[1] + tree[3] - 4.0);
        let ids = vec!["nota.txt".to_string()];
        let seen = scene.read(|s| {
            let map = drop_map(s, 0, &ids);
            let rows: Vec<(String, Landing)> = points.iter().map(|(id, at)| (id.clone(), map.at(*at, false))).collect();
            (rows, map.at(b_row, false), map.at(b_row, true), map.at(computer, false), map.at(below, false))
        });
        let into = |to: PathBuf| Landing::Into { pane: 0, to: Location::Local(to), moves: false };
        let (rows, on_b, on_b_ctrl, on_computer, under) = seen;
        assert_eq!(rows, vec![("sub".into(), into(a.join("sub"))), ("nota.txt".into(), Landing::Stay), ("outra.txt".into(), Landing::Stay)], "{mode:?}");
        assert_eq!((on_b, on_b_ctrl), (into(b.clone()), into(b.clone())), "{mode:?}");
        assert!(matches!(on_computer, Landing::Refused(Some(_))), "{mode:?}: {on_computer:?}");
        assert_eq!(under, Landing::Refused(None), "{mode:?}");
        // The folder dragged leaves its own row to the pane: nothing.
        let sub = points[0].1;
        assert_eq!(scene.read(|s| drop_map(s, 0, &["sub".into()]).at(sub, false)), Landing::Stay, "{mode:?}");

        #[cfg(windows)]
        {
            // Two folders on disk aren't one place to it (see `actions::moves_in_place`): copies.
            scene.rt.update(|s, _| drive_drag_ended(s, 0, vec!["outra.txt".into()], dragout::Ended::InApp { at: sub, copy: false }));
            assert!(scene.transfer_ends_well(), "{mode:?}: the copy into sub ends well");
            scene.rt.update(|s, _| drive_drag_ended(s, 0, vec!["outra.txt".into()], dragout::Ended::InApp { at: b_row, copy: false }));
            assert!(scene.transfer_ends_well(), "{mode:?}: the copy into b ends well");
            assert!(a.join("sub").join("outra.txt").exists() && b.join("outra.txt").exists() && a.join("outra.txt").exists(), "{mode:?}: copied");
            let before = scene.read(|s| s.transfers.len());
            scene.rt.update(|s, _| drive_drag_ended(s, 0, vec!["outra.txt".into()], dragout::Ended::InApp { at: computer, copy: false }));
            assert_eq!(scene.read(|s| (s.transfers.len(), s.status.clone())).0, before, "{mode:?}: nothing on Este Computador");
        }
    }
}

/// The drop can arrive after the drag's end forgot whose drag it was (`State::last_drag`):
/// a move the drag reported is still this app's own, the only kind offered one, and moves,
/// on another pane, a folder of the tree and a folder of the list alike.
#[test]
fn a_move_still_moves_when_the_drag_ended_first() {
    use rune::DragOperation as Op;
    // On another pane.
    let root = std::env::temp_dir().join(format!("openexplorer-drop-after-end-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(a.clone()));
    s.panes[1] = Pane::new(Location::Local(b.clone()));
    let files = vec![a.join("nota.txt")];
    dropped(&mut s, 1, &files, Mods::default(), both(), Some(Op::Move));
    let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers");
    assert!(matches!(done, Msg::Undo(undo::Answer::Did { result: Ok(_), .. })), "the move ends well");
    assert!(b.join("nota.txt").exists() && !a.join("nota.txt").exists(), "moved, not copied");
    let _ = std::fs::remove_dir_all(&root);

    // On a folder of the tree, then on a folder of the list.
    let mut scene = DropScene::new("drop-after-end", 0);
    let (a, b) = (scene.a.clone(), scene.b.clone());
    let to_b = scene.on_tree(&scene.tree_row(&b));
    let to_sub = scene.rt.find(&row_key("sub")).unwrap();
    for (name, at, into) in [("nota.txt", to_b, b.clone()), ("outra.txt", to_sub, a.join("sub"))] {
        let files = vec![a.join(name)];
        scene.start(&files, at);
        scene.rt.update(|s, _| s.last_drag = None);
        scene.rt.drop_files_with(files.clone(), Some(at), Mods::default(), both(), Some(Op::Move));
        scene.rt.frame(1.0 / 60.0);
        scene.rt.frame(1.0 / 60.0);
        assert!(scene.transfer_ends_well(), "{name}: the move ends well");
        assert!(into.join(name).exists() && !a.join(name).exists(), "{name}: moved, not copied");
        scene.frames();
    }
}

/// Rows with a bar are taller: a drop near the top of a row below several of them lands
/// on that row, the one lit, not on the row the old one-height count would find.
#[test]
fn a_drop_below_rows_with_bars_lands_on_the_row_under_the_pointer() {
    let mut scene = DropScene::new("meter-rows", 0);
    let disk = scene.a.parent().unwrap().parent().unwrap().to_path_buf();
    let other = |l: &str| if cfg!(windows) { PathBuf::from(format!("{l}:\\")) } else { PathBuf::from(format!("/mnt/{l}")) };
    scene.rt.update(|s, _| {
        s.local_drives = vec![(disk.clone(), model::DriveKind::Fixed), (other("Q"), model::DriveKind::Fixed), (other("R"), model::DriveKind::Fixed), (other("S"), model::DriveKind::Fixed)];
        s.tree.version += 1;
    });
    scene.frames();
    let target = format!("t:{}", tree::NodeId::Mock(Vec::new()).key());
    assert!(scene.read(|s| tree::lines(s, 0)).iter().filter(|l| l.height() > ROW_H).count() >= 4, "bar rows above the target");
    let (r, tree_r) = (scene.rect(&target), scene.rect(&ui::tree_key(0)));
    let ids = vec!["nota.txt".to_string()];
    let map = scene.read(|s| drop_map(s, 0, &ids));
    // The simulated drive refuses a drop with its own words: the drop reached it.
    let its_refusal = t!("actions.the_simulated_drive_is_only");
    for dy in [2.0f32, r[3] / 2.0, r[3] - 2.0] {
        let at = (tree_r[0] + tree_r[2] / 2.0, r[1] + dy);
        let landing = format!("{:?}", map.at(at, false));
        assert!(landing.contains(its_refusal), "{dy} points into the row: {landing}");
        let row = scene.read(|s| row_at(s, 0, at));
        assert!(matches!(&row, Some(DropRow::Tree(0, k)) if format!("t:{k}") == target), "{dy} points into the row: {row:?}");
    }
}

/// A drag of Drive or server items tells the app where it goes over the window: the wheel
/// then scrolls the tree under it, as for a drag of files, and the pointer and the drop
/// follow the folder that comes under it, from the map made as the drag started. Off the
/// window, or once it ends, nothing scrolls.
#[cfg(windows)]
#[test]
fn the_wheel_scrolls_under_a_drive_drag() {
    let mut scene = DropScene::new("drive-wheel", 60);
    let dados = scene.a.parent().unwrap().to_path_buf();
    let at = scene.on_tree(&scene.tree_row(&dados.join("Pasta 10")));
    let ids = vec!["nota.txt".to_string()];
    let map = scene.read(|s| drop_map(s, 0, &ids));
    let into = |n: &str| Landing::Into { pane: 0, to: Location::Local(dados.join(n)), moves: false };
    assert_eq!(map.at(at, false), into("Pasta 10"));

    scene.read(|s| s.outbox.send(Msg::DriveDragAt { at: Some(at) }).unwrap());
    scene.frames();
    assert_eq!(scene.read(|s| s.autoscroll.as_ref().map(|d| (d.pane, d.at))), Some((0, at)), "the drag is heard");
    scene.read(|s| s.outbox.send(Msg::DragWheel { delta: -120 }).unwrap());
    scene.frames();
    assert_eq!(map.at(at, false), into("Pasta 13"), "three rows on, under the pointer");

    scene.read(|s| s.outbox.send(Msg::DriveDragAt { at: None }).unwrap());
    scene.frames();
    assert!(scene.read(|s| s.autoscroll.is_none()), "off the window");
    scene.read(|s| s.outbox.send(Msg::DriveDragAt { at: Some(at) }).unwrap());
    scene.frames();
    scene.rt.update(|s, _| drive_drag_ended(s, 0, ids.clone(), dragout::Ended::Cancelled));
    assert!(scene.read(|s| s.autoscroll.is_none()), "ended");
}

/// The map a drag of Drive or server items reads is made again once a pane shows something
/// else during the drag: a folder that arrives in the list takes the drop and says so.
#[test]
fn a_drive_drag_map_follows_what_the_panes_show() {
    let mut scene = DropScene::new("drive-map-live", 0);
    let a = scene.a.clone();
    scene.rt.update(|s, _| {
        *s.drive_map.borrow_mut() = Some(DriveMap { from: 0, ids: vec!["nota.txt".into()], shown: shown_key(s), map: drop_map(s, 0, &["nota.txt".into()]) });
    });
    std::fs::create_dir_all(a.join("nova")).unwrap();
    scene.rt.update(|s, _| load(s, 0));
    for _ in 0..100 {
        scene.frames();
        if scene.rt.find(&row_key("nova")).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let at = scene.rt.find(&row_key("nova")).expect("the new folder is listed");
    let landing = scene.read(|s| s.drive_map.borrow().as_ref().map(|d| d.map.at(at, false)));
    assert_eq!(landing, Some(Landing::Into { pane: 0, to: Location::Local(a.join("nova")), moves: false }));
}

/// A drop that does nothing after the drag's end said the files moved takes those words
/// back: nothing moved.
#[test]
fn a_refused_drop_takes_back_what_the_drag_end_said() {
    let mut s = init();
    s.status = t!("common.drag_ended_moved").into();
    dropped_into(&mut s, 0, Location::Computer, &[PathBuf::from("nota.txt")], DropPlan::Refuse(None));
    assert_eq!(s.status, "");
    s.status = "Outra coisa".into();
    dropped_into(&mut s, 0, Location::Computer, &[PathBuf::from("nota.txt")], DropPlan::Refuse(None));
    assert_eq!(s.status, "Outra coisa", "anything else stays");
}

/// Files dragged out of a pane are looked for a while; once one is gone (Explorer moved it,
/// saying nothing moved) the pane is read again, and after a while they aren't looked for.
#[test]
fn a_pane_rereads_once_its_dragged_files_are_gone() {
    let mut s = init();
    let mut tx = Tx::default();
    let here = std::env::temp_dir().join(format!("openexplorer-drag-left-{}", std::process::id()));
    std::fs::write(&here, "oi").unwrap();
    s.drag_left = Some((1, vec![here.clone()], 10.0));
    assert!(!dragged_away(&mut s, 1.0, &mut tx), "still there");
    assert!(s.drag_left.is_some());
    std::fs::remove_file(&here).unwrap();
    assert!(dragged_away(&mut s, 2.0, &mut tx), "gone: read again");
    assert!(s.drag_left.is_none() && s.status.contains("movido"), "{}", s.status);
    s.drag_left = Some((1, vec![std::env::temp_dir()], 10.0));
    assert!(!dragged_away(&mut s, 11.0, &mut tx));
    assert!(s.drag_left.is_none(), "given up after a while");
}

/// This app's own files let go on another pane on the same disk move, and both folders
/// are read again.
#[test]
fn a_dropped_move_moves_the_files() {
    let root = std::env::temp_dir().join(format!("openexplorer-drop-move-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = init();
    s.panes[0] = Pane::new(Location::Local(a.clone()));
    s.panes[1] = Pane::new(Location::Local(b.clone()));
    let files = vec![a.join("nota.txt")];
    s.last_drag = Some((0, files.clone()));
    dropped(&mut s, 1, &files, Mods::default(), rune::DragOperations::COPY.with(rune::DragOperation::Move), Some(rune::DragOperation::Move));
    assert!(s.last_drag.is_none(), "the drag is over");
    let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers");
    assert!(matches!(done, Msg::Undo(undo::Answer::Did { result: Ok(_), .. })), "the move ends well");
    assert_eq!(std::fs::read_to_string(b.join("nota.txt")).unwrap(), "oi");
    assert!(!a.join("nota.txt").exists(), "a move takes the original");
    let [t] = s.transfers.as_slice() else { panic!("one transfer: {}", s.transfers.len()) };
    assert_eq!(t.op, transfers::Op::Move);
    let _ = std::fs::remove_dir_all(&root);
}

/// A drag of Drive or server items let go over another pane lands in the pane under it, and
/// nowhere over a pane the layout doesn't show, the "+" picker or Procurar pasta's window.
/// Two folders on disk aren't one place to it (see `actions::moves_in_place`): a copy.
#[cfg(windows)]
#[test]
fn a_drive_drag_lands_in_the_pane_under_it() {
    let root = std::env::temp_dir().join(format!("openexplorer-drive-drag-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.panes[0] = Pane::new(Location::Local(a.clone()));
    s.panes[1] = Pane::new(Location::Local(b.clone()));
    for p in &mut s.panes {
        p.load_now(&s.mock, s.settings.show_hidden);
    }
    s.pane_rects[0] = [0.0, 0.0, 800.0, 1000.0];
    s.pane_rects[1] = [800.0, 0.0, 800.0, 1000.0];
    let over_right = |copy| dragout::Ended::InApp { at: (1200.0, 500.0), copy };
    let ended_well = |s: &State| loop {
        if let Msg::Undo(undo::Answer::Did { result, .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the transfer answers") {
            break result.is_ok();
        }
    };

    // One pane shown: the right one's old place takes nothing.
    drive_drag_ended(&mut s, 0, vec!["nota.txt".into()], over_right(false));
    assert!(s.transfers.is_empty() && a.join("nota.txt").exists());

    // Nor a pane on the "+" picker, nor a drag in Procurar pasta's window.
    s.settings.pane_layout = settings::PaneLayout::Two;
    tabs::open_picker(&mut s, 1);
    drive_drag_ended(&mut s, 0, vec!["nota.txt".into()], over_right(false));
    tabs::cancel_picker(&mut s, 1);
    s.panes[PICKER_PANE] = Pane::new(Location::Local(a.clone()));
    s.panes[PICKER_PANE].load_now(&s.mock, s.settings.show_hidden);
    drive_drag_ended(&mut s, PICKER_PANE, vec!["nota.txt".into()], over_right(false));
    assert!(s.transfers.is_empty() && a.join("nota.txt").exists());
    assert_eq!(s.panes[1].loc, Location::Local(b.clone()), "back from the picker");

    drive_drag_ended(&mut s, 0, vec!["nota.txt".into()], over_right(false));
    assert!(ended_well(&s), "the copy ends well");
    assert!(b.join("nota.txt").exists() && a.join("nota.txt").exists(), "copied");
    assert_eq!(s.active, 1);
    let ops: Vec<_> = s.transfers.iter().map(|t| t.op).collect();
    assert_eq!(ops, [transfers::Op::Copy]);
    let _ = std::fs::remove_dir_all(&root);
}

/// A Drive or server folder dragged onto its own row of the tree, or a row under it, stays:
/// a folder doesn't go into itself. Its siblings, and a name that only starts the same, do.
#[test]
fn a_dragged_folder_doesnt_go_into_itself() {
    let folder = |id: &str, name: &str| Entry {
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
    };
    let mut s = init();
    let drive = |path: &[(&str, &str)]| Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: path.iter().map(|(i, n)| (i.to_string(), n.to_string())).collect() };
    s.panes[0] = Pane::new(drive(&[]));
    s.panes[0].set_entries(Ok(vec![folder("x", "Fotos"), folder("w", "Música")]));
    let ids = std::collections::HashSet::from(["x"]);
    assert!(into_itself(&s, 0, &ids, &drive(&[("x", "Fotos")])));
    assert!(into_itself(&s, 0, &ids, &drive(&[("x", "Fotos"), ("y", "2024")])));
    assert!(!into_itself(&s, 0, &ids, &drive(&[("w", "Música")])));

    let server = openexplorer_remote::Server {
        id: "nas".into(),
        name: "NAS".into(),
        protocol: openexplorer_remote::Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port: 28095,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    let at = |path: &[&str]| Location::Server { server: Box::new(server.clone()), path: path.iter().map(|p| p.to_string()).collect(), find: None };
    s.panes[0] = Pane::new(at(&["Casa"]));
    s.panes[0].set_entries(Ok(vec![folder("Fotos", "Fotos")]));
    let ids = std::collections::HashSet::from(["Fotos"]);
    assert!(into_itself(&s, 0, &ids, &at(&["Casa", "Fotos", "2024"])));
    assert!(!into_itself(&s, 0, &ids, &at(&["Casa", "Fotos antigas"])));
    assert!(!into_itself(&s, 0, &ids, &at(&["Casa"])));
}
