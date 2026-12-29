use super::*;

/// A Drive name's `/` shows as `／` in the rename field, its stem selected by bytes, and
/// what's typed goes back to `/` for Drive.
#[test]
fn a_slash_in_a_name_is_edited_as_shown() {
    let e = Entry { id: "f1".into(), name: "a/b.txt".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let edit = name_field(&e);
    assert_eq!(edit.text, "a／b.txt");
    assert_eq!((edit.anchor.min(edit.focus), edit.anchor.max(edit.focus)), (0, "a／b".len()));
    assert_eq!(typed(&edit.text), "a/b.txt");
    assert_eq!(shown("Relatório 2025.pdf"), "Relatório 2025.pdf");
}

fn drive(space: Space, path: &[&str]) -> Location {
    Location::Drive { email: "a@b".into(), space, path: path.iter().map(|id| (id.to_string(), id.to_string())).collect() }
}

/// What each account's places allow, written down before the questions went through
/// `crate::accounts`: the top, an area, a folder in it, the bins, a search; and a plain
/// server beside them.
#[test]
fn each_accounts_places_allow_what_they_did() {
    const WAS: &str = r#"mega [] find=false: editable=0 items=0 trash=0 why="O topo da conta MEGA só tem Drive na nuv"
mega [] find=true: editable=0 items=0 trash=0 why="O topo da conta MEGA só tem Drive na nuv"
mega ["Drive na nuvem"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Drive na nuvem"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
mega ["Drive na nuvem", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Drive na nuvem", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
mega ["Lixeira"] find=false: editable=0 items=1 trash=1 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Lixeira"] find=true: editable=0 items=1 trash=0 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Lixeira", "x"] find=false: editable=0 items=1 trash=0 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Lixeira", "x"] find=true: editable=0 items=1 trash=0 why="A Lixeira do MEGA não recebe itens: excl"
mega ["Compartilhados comigo"] find=false: editable=0 items=0 trash=0 why="Compartilhados comigo lista as pastas qu"
mega ["Compartilhados comigo"] find=true: editable=0 items=0 trash=0 why="Compartilhados comigo lista as pastas qu"
mega ["Compartilhados comigo", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Compartilhados comigo", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
mega ["Compartilhados comigo", "x", "y"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
mega ["Compartilhados comigo", "x", "y"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
dropbox [] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
dropbox [] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
dropbox ["x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
dropbox ["x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
dropbox ["x", "y"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
dropbox ["x", "y"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
b2 [] find=false: editable=0 items=0 trash=0 why="O topo da conta B2 só lista os buckets: "
b2 [] find=true: editable=0 items=0 trash=0 why="O topo da conta B2 só lista os buckets: "
b2 ["bucket"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
b2 ["bucket"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
b2 ["bucket", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
b2 ["bucket", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
onedrive [] find=false: editable=0 items=0 trash=0 why="O topo da conta OneDrive só tem as pasta"
onedrive [] find=true: editable=0 items=0 trash=0 why="O topo da conta OneDrive só tem as pasta"
onedrive ["Meus arquivos"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
onedrive ["Meus arquivos"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
onedrive ["Meus arquivos", "x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
onedrive ["Meus arquivos", "x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
onedrive ["Lixeira"] find=false: editable=0 items=1 trash=1 why="A Lixeira do OneDrive não recebe itens n"
onedrive ["Lixeira"] find=true: editable=0 items=1 trash=0 why="A Lixeira do OneDrive não recebe itens n"
onedrive ["Lixeira", "x"] find=false: editable=0 items=1 trash=0 why="A Lixeira do OneDrive não recebe itens n"
onedrive ["Lixeira", "x"] find=true: editable=0 items=1 trash=0 why="A Lixeira do OneDrive não recebe itens n"
sftp [] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
sftp [] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
sftp ["x"] find=false: editable=1 items=1 trash=0 why="Não dá para fazer isso aqui."
sftp ["x"] find=true: editable=0 items=1 trash=0 why="Os resultados da pesquisa não são uma pa"
"#;
    use openexplorer_remote::Server;
    let servers = [
        ("mega", Server::mega("ana@exemplo.com"), vec![vec![], vec!["Drive na nuvem"], vec!["Drive na nuvem", "x"], vec!["Lixeira"], vec!["Lixeira", "x"], vec!["Compartilhados comigo"], vec!["Compartilhados comigo", "x"], vec!["Compartilhados comigo", "x", "y"]]),
        ("dropbox", Server::dropbox("ana@exemplo.com"), vec![vec![], vec!["x"], vec!["x", "y"]]),
        ("b2", Server::b2("000ab12cd", "chave"), vec![vec![], vec!["bucket"], vec!["bucket", "x"]]),
        ("onedrive", Server::onedrive("d1", "ana@exemplo.com"), vec![vec![], vec!["Meus arquivos"], vec!["Meus arquivos", "x"], vec!["Lixeira"], vec!["Lixeira", "x"]]),
        ("sftp", Server { id: "s1".into(), protocol: openexplorer_remote::Protocol::Sftp, host: "nas".into(), port: 22, ..Server::mega("x") }, vec![vec![], vec!["x"]]),
    ];
    let mut table = String::new();
    for (name, server, paths) in servers {
        for path in paths {
            for find in [false, true] {
                let path: Vec<String> = path.iter().map(|p| p.to_string()).collect();
                let mut loc = crate::servers::folder(&server, path.clone());
                if find && let Location::Server { find: f, .. } = &mut loc {
                    *f = Some("x".into());
                }
                let why: String = why_not(&loc).chars().take(40).collect();
                table.push_str(&format!("{name} {path:?} find={find}: editable={} items={} trash={} why={why:?}\n", editable(&loc) as u8, items_editable(&loc) as u8, in_trash(&loc) as u8));
            }
        }
    }
    assert_eq!(table, WAS);

    let s3 = Server::s3("s3-test", "https://s3.us-east-1.amazonaws.com", "Amazon S3");
    let s3_root = crate::servers::folder(&s3, vec![]);
    let s3_bkt = crate::servers::folder(&s3, vec!["bucket-a".into()]);
    let s = crate::init();
    assert!(!editable(&s3_root) && !items_editable(&s3_root));
    assert!(editable(&s3_bkt) && items_editable(&s3_bkt));
    assert!(deletes_for_good(&s, &s3_bkt));
}

/// A search looks where the pane is: under a folder (in its shared drive when it sits in
/// one), a whole shared drive, My Drive; from views and Lixeira, everywhere. Searching from
/// results keeps their scope; blank words search nothing.
#[test]
fn a_search_looks_where_the_pane_is() {
    use openexplorer_gdrive::search::Within;
    let scope = |loc: &Location, text: &str| match search_from(loc, text) {
        Some(Location::Drive { space: Space::Search(q), path, .. }) if path.is_empty() => Some((q.text, q.within, q.place)),
        other => panic!("not a search: {other:?}"),
    };
    let shared = Space::Shared { id: "0AA".into(), name: "Equipe".into() };
    assert_eq!(search_from(&drive(Space::MyDrive, &[]), "  "), None);
    assert_eq!(search_from(&Location::Local("C:\\".into()), "x"), None);
    assert_eq!(scope(&drive(Space::MyDrive, &[]), " relatório   2025 "), Some(("relatório 2025".into(), Within::MyDrive, "Meu Drive".into())));
    assert_eq!(scope(&drive(Space::MyDrive, &["f1", "f2"]), "x").map(|q| q.1), Some(Within::Folder { id: "f2".into(), shared_drive: None }));
    assert_eq!(scope(&drive(shared.clone(), &[]), "x").map(|q| q.1), Some(Within::SharedDrive("0AA".into())));
    assert_eq!(scope(&drive(shared, &["f1"]), "x").map(|q| q.1), Some(Within::Folder { id: "f1".into(), shared_drive: Some("0AA".into()) }));
    assert_eq!(scope(&drive(Space::Starred, &["f1"]), "x").map(|q| q.1), Some(Within::Folder { id: "f1".into(), shared_drive: None }));
    for everywhere in [drive(Space::Starred, &[]), drive(Space::SharedDrives, &[]), drive(Space::Trash, &[]), drive(Space::Trash, &["f1"])] {
        assert_eq!(scope(&everywhere, "x").map(|q| q.1), Some(Within::Everything));
    }
    let results = search_from(&drive(Space::MyDrive, &["f1"]), "a").unwrap();
    assert_eq!(scope(&results, "b"), Some(("b".into(), Within::Folder { id: "f1".into(), shared_drive: None }, "f1".into())));
    // A folder opened from the results searches under it.
    let Location::Drive { email, space, .. } = results else { unreachable!() };
    let inside = Location::Drive { email, space, path: vec![("f9".into(), "Nove".into())] };
    assert_eq!(scope(&inside, "c").map(|q| (q.1, q.2)), Some((Within::Folder { id: "f9".into(), shared_drive: None }, "Nove".into())));
}

#[test]
fn drive_folders_resolve_to_the_id_to_write_into() {
    assert_eq!(drive_folder(&drive(Space::MyDrive, &[])), Some(("a@b".into(), "root".into())));
    assert_eq!(drive_folder(&drive(Space::MyDrive, &["f1", "f2"])), Some(("a@b".into(), "f2".into())));
    let shared = Space::Shared { id: "0AA".into(), name: "Equipe".into() };
    assert_eq!(drive_folder(&drive(shared.clone(), &[])), Some(("a@b".into(), "0AA".into())));
    assert_eq!(drive_folder(&drive(Space::SharedDrives, &[])), None);
    // Drive's views aren't folders, but a folder opened from one is; nothing in Lixeira is.
    for view in [Space::SharedWithMe, Space::Starred, Space::Recent, Space::Trash] {
        assert_eq!(drive_folder(&drive(view, &[])), None);
    }
    assert_eq!(drive_folder(&drive(Space::Starred, &["f1"])), Some(("a@b".into(), "f1".into())));
    assert_eq!(drive_folder(&drive(Space::Trash, &["f1"])), None);
    // Items listed in a view download like any others; Lixeira's and the drives list don't.
    let local = Location::Local("C:\\".into());
    assert!(fits(&drive(Space::Starred, &[]), &local));
    assert!(fits(&drive(Space::SharedWithMe, &[]), &local));
    assert!(!fits(&drive(Space::Trash, &[]), &local));
    assert!(!fits(&drive(Space::SharedDrives, &[]), &local));
}

#[test]
fn views_take_no_paste_or_new_folder_and_say_why() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.panes[1].go(drive(Space::Starred, &[]));
    ask_new_folder(&mut s, 1, &mut Tx::default());
    assert!(s.dialog.is_none());
    assert!(s.status.starts_with("Com estrela é uma lista do Google Drive"), "{}", s.status);
    s.clip = Some(Clip { mode: ClipMode::Copy, from: drive(Space::MyDrive, &[]), items: vec![], picked_at: 0.0 });
    s.status.clear();
    paste(&mut s, 1);
    assert!(s.status.starts_with("Com estrela é uma lista"), "{}", s.status);
    assert!(s.transfers.is_empty());
    s.panes[1].go(drive(Space::Trash, &[]));
    paste(&mut s, 1);
    assert!(s.status.contains("Restaurar"), "{}", s.status);
    // Items in a view can still be copied, starred, renamed and trashed; in Lixeira not.
    assert!(items_editable(&drive(Space::Recent, &[])) && !editable(&drive(Space::Recent, &[])));
    assert!(!items_editable(&drive(Space::Trash, &[])));
    assert!(in_trash(&drive(Space::Trash, &[])) && !in_trash(&drive(Space::Trash, &["f1"])));
}

/// In a MEGA account, Excluir sends to its Rubbish Bin (no "for good" question), and in the
/// Rubbish Bin it asks before deleting for good; the bin's top offers Restaurar and Esvaziar.
/// The account's top and Compartilhados comigo take nothing new.
#[test]
fn mega_deletes_to_its_rubbish_bin() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    let sv = openexplorer_remote::Server::mega("ana@exemplo.com");
    let at = |path: &[&str]| crate::servers::folder(&sv, path.iter().map(|p| p.to_string()).collect());
    let e = |id: &str| Entry { id: id.into(), name: id.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    for (path, purge) in [(&["Drive na nuvem"][..], false), (&["Drive na nuvem", "Fotos"], false), (&["Lixeira"], true), (&["Lixeira", "Velha"], true), (&["Compartilhados comigo", "Deles"], true)] {
        s.dialog = None;
        s.panes[1].go(at(path));
        s.panes[1].set_entries(Ok(vec![e("a.txt")]));
        s.panes[1].selected = ["a.txt".to_string()].into();
        ask_delete(&mut s, 1);
        match &s.dialog {
            Some(Dialog::Purge { .. }) => assert!(purge, "{path:?} deletes for good"),
            Some(Dialog::Delete { .. }) => assert!(!purge, "{path:?} sends to the bin"),
            _ => panic!("no dialog at {path:?}"),
        }
    }
    assert!(in_trash(&at(&["Lixeira"])) && !in_trash(&at(&["Lixeira", "Velha"])));
    s.dialog = None;
    s.panes[1].go(at(&["Lixeira"]));
    ask_empty_trash(&mut s, 1);
    assert!(matches!(&s.dialog, Some(Dialog::EmptyTrash { email }) if email == "mega:ana@exemplo.com"));
    assert!(editable(&at(&["Drive na nuvem"])) && editable(&at(&["Compartilhados comigo", "Deles"])));
    assert!(!editable(&at(&[])) && !editable(&at(&["Compartilhados comigo"])) && !editable(&at(&["Lixeira"])));
    assert!(!items_editable(&at(&[])) && items_editable(&at(&["Drive na nuvem"])));
    assert!(why_not(&at(&["Lixeira"])).contains("Lixeira do MEGA"));
}

/// A work OneDrive account's Lixeira: Del asks before deleting for good, Esvaziar goes to
/// the account, and nothing is put in it.
#[test]
fn a_onedrive_lixeira_is_a_trash() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    let sv = openexplorer_remote::Server::onedrive("b!x", "ana@contoso.com");
    let at = |path: &[&str]| crate::servers::folder(&sv, path.iter().map(|p| p.to_string()).collect());
    assert!(in_trash(&at(&["Lixeira"])) && !in_trash(&at(&["Lixeira", "Velha"])) && !in_trash(&at(&["Meus arquivos"])));
    assert!(!editable(&at(&["Lixeira"])) && editable(&at(&["Meus arquivos"])));
    s.panes[1].go(at(&["Lixeira"]));
    let e = Entry { id: "a.txt".into(), name: "a.txt".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.panes[1].set_entries(Ok(vec![e]));
    s.panes[1].selected = ["a.txt".to_string()].into();
    ask_delete(&mut s, 1);
    assert!(matches!(&s.dialog, Some(Dialog::Purge { loc, .. }) if *loc == s.panes[1].loc));
    s.dialog = None;
    ask_empty_trash(&mut s, 1);
    assert!(matches!(&s.dialog, Some(Dialog::EmptyTrash { email }) if email == "onedrive:b!x"));
}

#[test]
fn lixeira_asks_before_deleting_for_good() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.panes[1].go(drive(Space::Trash, &[]));
    let e = |id: &str| Entry { id: id.into(), name: id.into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.panes[1].set_entries(Ok(vec![e("a"), e("b")]));
    s.panes[1].selected = ["a".to_string()].into();
    // Del in Lixeira opens Excluir permanentemente, not the move to the trash.
    ask_delete(&mut s, 1);
    assert!(matches!(&s.dialog, Some(Dialog::Purge { loc, items }) if items.len() == 1 && *loc == s.panes[1].loc));
    s.dialog = None;
    ask_empty_trash(&mut s, 1);
    assert!(matches!(&s.dialog, Some(Dialog::EmptyTrash { email }) if email == "a@b"));
    // Elsewhere neither applies.
    s.dialog = None;
    s.panes[1].go(drive(Space::MyDrive, &[]));
    ask_empty_trash(&mut s, 1);
    assert!(s.dialog.is_none());

    // On the computer's disks a folder's items, and a search's results there, go to the
    // Lixeira; on the network and in WSL (Windows' own) there's none: they are deleted for
    // good after asking.
    let found = |text: &str, at: PathBuf| Location::Found(Box::new(crate::finder::found(text, Some(at))));
    let fotos = crate::test_path("Fotos");
    let mut cases = vec![(Location::Local(fotos.clone()), "a.jpg".to_string(), false), (found("a", fotos.clone()), fotos.join("a.jpg").display().to_string(), false)];
    if cfg!(windows) {
        cases.extend([
            (Location::Local(r"\\nas\Fotos".into()), "a.jpg".to_string(), true),
            (found("a", r"\\wsl.localhost\Ubuntu\home".into()), r"\\wsl.localhost\Ubuntu\home\a.txt".to_string(), true),
        ]);
    }
    for (loc, id, purge) in cases {
        s.dialog = None;
        s.panes[0].go(loc);
        s.panes[0].set_entries(Ok(vec![e(&id)]));
        s.panes[0].selected = [id.clone()].into();
        ask_delete(&mut s, 0);
        assert_eq!(matches!(s.dialog, Some(Dialog::Purge { .. })), purge, "{id}");
        assert_eq!(matches!(s.dialog, Some(Dialog::Delete { .. })), !purge, "{id}");
    }
    // A shared folder or a distribution found by a search of its computer or of Linux is
    // neither deleted nor renamed.
    #[cfg(windows)]
    for (within, id) in [(r"\\nas", r"\\nas\Fotos"), (r"\\wsl.localhost", r"\\wsl.localhost\Ubuntu")] {
        s.dialog = None;
        s.panes[0].go(found("x", within.into()));
        s.panes[0].set_entries(Ok(vec![Entry { is_dir: true, ..e(id) }]));
        s.panes[0].selected = [id.to_string()].into();
        ask_delete(&mut s, 0);
        assert!(s.dialog.is_none() && s.status == share_stays(), "{id}");
        ask_rename(&mut s, 0, &mut Tx::default());
        assert!(s.renaming.is_none(), "{id}");
    }
}

/// The tree's menu works on the folder right-clicked, wherever the pane is, and leaves the
/// pane where it is.
#[test]
fn the_tree_menu_works_where_the_folder_is() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.settings.skip_recycle_bin = false;
    let local = |p: &str| Location::Local(crate::test_path(p));
    let here = local("A");
    s.panes[0].go(here.clone());
    let fotos = local("B/Fotos");
    let (parent, item) = parent_and_entry(&fotos).unwrap();
    assert_eq!(parent, local("B"));
    // Propriedades shows, and renames in, the folder's own place.
    properties_of(&mut s, 0, parent.clone(), vec![item.clone()]);
    assert!(matches!(&s.dialog, Some(Dialog::Properties(p)) if p.loc == parent));
    close_properties(&mut s);
    // Excluir and Nova pasta ask without moving the pane.
    ask_delete_item(&mut s, 0, parent.clone(), item.clone());
    assert!(matches!(&s.dialog, Some(Dialog::Delete { loc, .. } | Dialog::Purge { loc, .. }) if *loc == parent));
    assert_eq!(s.panes[0].loc, here);
    s.dialog = None;
    ask_new_folder_in(&mut s, 0, fotos.clone(), &mut Tx::default());
    assert!(matches!(&s.dialog, Some(Dialog::NewFolder { loc, .. }) if *loc == fotos));
    assert_eq!(s.panes[0].loc, here);
    s.dialog = None;
    // A pane in the folder being deleted goes up to the folder it was in.
    s.panes[1].go(local("B/Fotos/2024"));
    leave_deleted(&mut s, &parent, std::slice::from_ref(&item));
    assert_eq!(s.panes[1].loc, parent);
    assert_eq!(s.panes[0].loc, here);
    // Windows' folders for the user are special; their subfolders aren't.
    let documents = crate::test_path("Users/ana/Documents");
    s.places.user.push((documents.clone(), "Documentos".into()));
    assert!(s.places.is_special(&documents));
    assert!(!s.places.is_special(&documents.join("Notas")));
}

#[test]
fn the_star_item_adds_unless_all_have_one() {
    let mut s = crate::init();
    s.panes[1].go(drive(Space::MyDrive, &[]));
    let e = |id: &str, starred| Entry { id: id.into(), name: id.into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred, drive_origin: None };
    s.panes[1].set_entries(Ok(vec![e("a", true), e("b", false)]));
    s.panes[1].selected = ["a".to_string()].into();
    assert!(!stars_to_add(&s, 1));
    s.panes[1].selected.insert("b".into());
    assert!(stars_to_add(&s, 1));
}

#[test]
fn rename_selects_the_name_before_its_extension() {
    fn pick(name: &str, dir: bool) -> &str {
        &name[..stem_len(name, dir)]
    }
    assert_eq!(pick("Relatório.pdf", false), "Relatório");
    assert_eq!(pick("arquivo.tar.gz", false), "arquivo.tar");
    assert_eq!(pick(".bashrc", false), ".bashrc");
    assert_eq!(pick("Fotos 2.0", true), "Fotos 2.0");
    assert_eq!(pick("LEIAME", false), "LEIAME");
}

#[test]
fn drive_names_are_not_held_to_windows_rules() {
    assert!(name_problem(&drive(Space::MyDrive, &[]), "Reunião: pauta?").is_none());
    assert!(name_problem(&Location::Local("C:\\".into()), "Reunião: pauta?").is_some());
    assert!(name_problem(&drive(Space::MyDrive, &[]), "  ").is_some());
}

#[test]
fn only_real_folders_are_editable() {
    assert!(editable(&Location::Local("C:\\\\".into())));
    assert!(editable(&drive(Space::MyDrive, &[])));
    assert!(!editable(&drive(Space::SharedDrives, &[])));
    assert!(!editable(&Location::Mock(vec![])));
}

#[test]
fn arrows_copy_the_selection_across_and_keep_the_clip() {
    let root = std::env::temp_dir().join(format!("openexplorer-across-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = crate::init();
    s.panes[0] = crate::model::Pane::new(Location::Local(a.clone()));
    s.panes[1] = crate::model::Pane::new(Location::Local(b.clone()));
    for p in &mut s.panes {
        p.load_now(&s.mock, s.settings.show_hidden);
    }
    s.clip = Some(Clip { mode: ClipMode::Cut, from: Location::Local(b.clone()), items: Vec::new(), picked_at: 0.0 });

    copy_across(&mut s, 1, 0);
    assert!(s.status.contains("Selecione"), "nothing selected on the right: {}", s.status);

    s.panes[0].selected.insert("nota.txt".into());
    copy_across(&mut s, 0, 1);
    let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the copy answers");
    // Desfazer would send the copy to the Recycle Bin.
    let Msg::Undo(undo::Answer::Did { result: Ok(_), record: Some(record), .. }) = done else { panic!("the copy ends well, kept for Desfazer") };
    assert_eq!(record.steps, [Step::Recycle { path: b.join("nota.txt") }]);
    assert_eq!(record.what, "copiar 1 item");
    // Its row in the queue sized the file, filled up and is done.
    let [t] = s.transfers.as_slice() else { panic!("one transfer: {}", s.transfers.len()) };
    assert_eq!((t.op, &t.from, &t.to), (Op::Copy, &End::local(&a.join("nota.txt")), &End::local(&b)));
    let p = &t.progress;
    assert_eq!(p.stage(), crate::ops::Stage::Done);
    assert_eq!((p.bytes.load(Ordering::Relaxed), p.total.load(Ordering::Relaxed)), (2, 2));
    assert_eq!(std::fs::read_to_string(b.join("nota.txt")).unwrap(), "oi");
    assert!(a.join("nota.txt").exists(), "a copy leaves the original");
    assert!(matches!(&s.clip, Some(Clip { mode: ClipMode::Cut, .. })), "what Recortar picked up stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// A drag moves only within one place: Google Drive folders one account sees both of, one
/// server or cloud account. Between accounts that each see only their own, services or the
/// computer, the originals stay.
#[test]
fn drags_move_only_within_one_place() {
    let mut s = crate::init();
    let server = |s: openexplorer_remote::Server| Location::Server { server: Box::new(s), path: vec!["Fotos".into()], find: None };
    let (mega_a, mega_b) = (server(openexplorer_remote::Server::mega("a@b")), server(openexplorer_remote::Server::mega("c@d")));
    let dropbox_a = server(openexplorer_remote::Server::dropbox("a@b"));
    let in_account = |email: &str, space: Space| Location::Drive { email: email.into(), space, path: vec![("x".into(), "x".into())] };
    let filmes = || Space::Shared { id: "0AA".into(), name: "Filmes".into() };
    let series = || Space::Shared { id: "0BB".into(), name: "Séries".into() };
    let (mine, theirs) = (in_account("a@b", Space::MyDrive), in_account("c@d", Space::MyDrive));

    assert!(moves_in_place(&s, &mine, &drive(Space::MyDrive, &["y"])));
    assert!(moves_in_place(&s, &mine, &in_account("a@b", filmes())), "My Drive and a shared drive of one account");
    assert!(!moves_in_place(&s, &mine, &theirs), "each account's own: carried across, a copy");
    // Both accounts in one shared drive: Google moves it, as an account whose role there
    // lets it move items (a viewer's doesn't), else it's a copy.
    use openexplorer_gdrive::DriveCapabilities as Role;
    let (viewer, contributor) = (Role::default(), Role { can_add_children: true, ..Role::default() });
    let manager = Role { can_add_children: true, can_trash_children: true };
    let (a_filmes, c_filmes) = (in_account("a@b", filmes()), in_account("c@d", filmes()));
    assert!(!moves_in_place(&s, &a_filmes, &c_filmes), "no role known: a copy");
    s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), viewer.clone())].into());
    s.shared_drive_roles.insert("c@d".into(), [("0AA".to_string(), manager.clone())].into());
    assert_eq!(drive_acting(&s, &a_filmes, "a@b", &c_filmes, true).as_deref(), Some("c@d"), "a@b only views Filmes");
    s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), manager.clone()), ("0BB".to_string(), manager.clone())].into());
    assert_eq!(drive_acting(&s, &a_filmes, "a@b", &c_filmes, true).as_deref(), Some("a@b"));
    // One account that may move items in the other's shared drive: that account moves them.
    assert_eq!(drive_acting(&s, &mine, "a@b", &in_account("c@d", series()), true).as_deref(), Some("a@b"));
    assert_eq!(drive_acting(&s, &in_account("c@d", series()), "c@d", &mine, true).as_deref(), Some("a@b"));
    assert_eq!(drive_acting(&s, &theirs, "c@d", &in_account("a@b", series()), true).as_deref(), None, "c@d isn't in Séries");
    // A copy needs less: to read where the items are, and to add where they go.
    s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), viewer), ("0BB".to_string(), contributor)].into());
    assert_eq!(drive_acting(&s, &mine, "a@b", &in_account("c@d", series()), false).as_deref(), Some("a@b"), "a contributor adds");
    assert_eq!(drive_acting(&s, &mine, "a@b", &in_account("c@d", series()), true), None, "but takes nothing out");
    assert_eq!(drive_acting(&s, &c_filmes, "c@d", &mine, false).as_deref(), Some("a@b"), "a viewer reads");
    assert_eq!(drive_acting(&s, &mine, "a@b", &c_filmes, false), None, "a viewer adds nothing, and c@d can't read My Drive");
    assert_eq!(drive_acting(&s, &theirs, "c@d", &a_filmes, false).as_deref(), Some("c@d"), "c@d, a manager there, adds it");
    s.shared_drive_roles.insert("a@b".into(), [("0AA".to_string(), manager.clone()), ("0BB".to_string(), manager)].into());
    assert!(moves_in_place(&s, &a_filmes, &in_account("c@d", series())), "a@b may move in both shared drives");
    let novelas = Space::Shared { id: "0CC".into(), name: "Novelas".into() };
    assert!(!moves_in_place(&s, &in_account("c@d", novelas), &mine), "a@b isn't in Novelas");

    // Search results move too: Drive tells each item's folder as it moves. A view doesn't.
    let found = Location::Drive {
        email: "a@b".into(),
        space: Space::Search(Box::new(crate::model::Search { text: "nota".into(), within: openexplorer_gdrive::search::Within::Everything, place: all_of_drive() })),
        path: Vec::new(),
    };
    assert!(moves_in_place(&s, &found, &mine) && cuttable(&found) && !editable(&found));
    assert!(cuttable(&Location::DriveSearch(Box::new(crate::model::DriveSearch { text: "nota".into() }))));
    assert!(!cuttable(&Location::drive("a@b", Space::Starred)), "Starred lists, it holds nothing");
    assert!(cuttable(&mine));

    assert!(moves_in_place(&s, &mega_a, &server(openexplorer_remote::Server::mega("a@b"))));
    assert!(!moves_in_place(&s, &mega_a, &mega_b), "another MEGA account");
    assert!(!moves_in_place(&s, &mega_a, &dropbox_a), "another service");
    assert!(!moves_in_place(&s, &mine, &mega_a));
    assert!(!moves_in_place(&s, &mega_a, &mine));
    assert!(!moves_in_place(&s, &mine, &Location::Local("C:\\".into())));
    assert!(!moves_in_place(&s, &mega_a, &Location::Local("C:\\".into())));
}

/// Sending from the computer into a Drive or server folder a file a row is still taking
/// there queues nothing new, and the status line says it was left out. Every source here
/// is left out, so no job starts and no account is opened.
#[test]
fn a_second_send_into_a_folder_leaves_out_what_is_on_its_way() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    let file = crate::test_path("Episódio 01.mkv");
    let folder = drive(Space::MyDrive, &["f1"]);
    let mega = Location::Server { server: Box::new(openexplorer_remote::Server::mega("a@b")), path: vec!["Fotos".into()], find: None };
    for (to, dest) in [(folder.clone(), End::drive(&folder, None)), (mega.clone(), crate::servers::end(&mega, None))] {
        s.transfers.clear();
        std::mem::forget(crate::transfers::queue(&mut s.transfers, None, Op::Move, [(End::local(&file), dest)]));
        s.status.clear();
        if matches!(to, Location::Drive { .. }) {
            upload(&mut s, vec![file.clone()], &to, false, vec![]);
        } else {
            crate::servers::upload(&mut s, vec![file.clone()], &to, false, vec![]);
        }
        assert_eq!(s.transfers.len(), 1, "{to:?}");
        assert_eq!(s.status, "1 item já está a caminho desta pasta e ficou de fora.", "{to:?}");
    }
}

/// An upload into a Drive folder checks names against the pane's list, unless another send
/// into that folder is under way (running, even cancelled): the pane lacks what it put
/// there, so the job lists the folder itself.
#[test]
fn an_upload_lists_the_drive_folder_while_another_send_goes_there() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    let to = drive(Space::MyDrive, &["f1"]);
    let dest = End::drive(&to, None);
    s.panes[1].go(to.clone());
    let e = Entry { id: "e1".into(), name: "Episódio 01.mkv".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    s.panes[1].set_entries(Ok(vec![e]));
    let listed = |s: &State| known_listing(s, &to, &dest).map(|l| l.len());
    assert_eq!(listed(&s), Some(1));
    let elsewhere = crate::transfers::queue(&mut s.transfers, None, Op::Upload, [(End::local(&crate::test_path("Episódio 03.mkv")), End::drive(&drive(Space::MyDrive, &["f2"]), None))]);
    assert_eq!(listed(&s), Some(1), "a send into another folder doesn't count");
    drop(elsewhere);
    s.transfers.clear();

    let other = crate::transfers::queue(&mut s.transfers, None, Op::Upload, [(End::local(&crate::test_path("Episódio 02.mkv")), dest.clone())]);
    assert_eq!(listed(&s), None, "waiting");
    s.transfers[0].progress.begin();
    s.transfers[0].progress.cancel();
    assert_eq!(listed(&s), None, "cancelled while running, it may still arrive");
    drop(other);
    assert_eq!(listed(&s), Some(1), "over");
}

/// Jobs into one folder go one after another, in their order, whatever order their threads
/// start in; one dropped without running lets the next go.
#[test]
fn jobs_into_one_folder_take_turns() {
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut turns = Turn::queue(4).into_iter();
    let (first, second, third, fourth) = (turns.next().unwrap(), turns.next().unwrap(), turns.next().unwrap(), turns.next().unwrap());
    let job = |turn: Turn, n: usize| {
        let log = log.clone();
        std::thread::spawn(move || {
            assert!(turn.wait_unless(|| false));
            log.lock().unwrap().push(n);
            std::thread::sleep(std::time::Duration::from_millis(20));
        })
    };
    let last = job(fourth, 4);
    let later = job(second, 2);
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(log.lock().unwrap().is_empty(), "waiting for the first");
    let early = job(first, 1);
    drop(third);
    for t in [last, later, early] {
        t.join().unwrap();
    }
    assert_eq!(*log.lock().unwrap(), [1, 2, 4]);
}

#[test]
fn a_drag_across_moves_the_selection_and_keeps_the_clip() {
    let root = std::env::temp_dir().join(format!("openexplorer-move-across-{}", std::process::id()));
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("nota.txt"), "oi").unwrap();
    let mut s = crate::init();
    s.panes[0] = crate::model::Pane::new(Location::Local(a.clone()));
    s.panes[1] = crate::model::Pane::new(Location::Local(b.clone()));
    for p in &mut s.panes {
        p.load_now(&s.mock, s.settings.show_hidden);
    }
    s.clip = Some(Clip { mode: ClipMode::Copy, from: Location::Local(b.clone()), items: Vec::new(), picked_at: 0.0 });

    s.panes[0].selected.insert("nota.txt".into());
    move_across(&mut s, 0, 1);
    let done = s.inbox.recv_timeout(std::time::Duration::from_secs(10)).expect("the move answers");
    let Msg::Undo(undo::Answer::Did { result: Ok(_), record: Some(record), .. }) = done else { panic!("the move ends well, kept for Desfazer") };
    assert_eq!(record.what, "mover 1 item");
    let [t] = s.transfers.as_slice() else { panic!("one transfer: {}", s.transfers.len()) };
    assert_eq!((t.op, &t.from, &t.to), (Op::Move, &End::local(&a.join("nota.txt")), &End::local(&b)));
    assert_eq!(std::fs::read_to_string(b.join("nota.txt")).unwrap(), "oi");
    assert!(!a.join("nota.txt").exists(), "a move takes the original");
    assert!(matches!(&s.clip, Some(Clip { mode: ClipMode::Copy, .. })), "what Copiar picked up stays");
    let _ = std::fs::remove_dir_all(&root);
}

/// A search of the newest words, brought back with ↑, starts ↑ again: words typed after it
/// don't take the newest entry's place, and ↑ brings it back.
#[test]
fn a_search_starts_the_history_again() {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.panes[0].go(drive(Space::MyDrive, &["f1"]));
    s.history.add_search("dois");
    s.history.add_search("três");
    s.search[0] = TextEdit::new("x");
    let up = rune::KeyEvent { key: rune::Key::Up, mods: Default::default() };
    assert!(crate::history::search_key(&mut s, 0, &up));
    assert_eq!(s.search[0].text, "três");
    search(&mut s, 0);
    s.search[0].insert(" abc");
    assert!(crate::history::search_key(&mut s, 0, &up));
    assert_eq!(s.search[0].text, "três", "↑ after a search: the newest words");
}

#[test]
fn search_scopes_and_multi_account_search_operations() {
    use crate::model::{DriveOrigin, DriveSearch, DriveSearchScope};
    use openexplorer_gdrive::search::Within;
    use openexplorer_gdrive::store::StoredAccount;

    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.accounts = vec![
        StoredAccount { email: "a@b".into(), name: "A".into(), client_id: String::new() },
        StoredAccount { email: "c@d".into(), name: "C".into(), client_id: String::new() },
    ];
    s.panes[0].go(drive(Space::MyDrive, &[("f1")]));
    s.search[0] = TextEdit::new("serie");

    // Default scope searches only within current folder.
    search(&mut s, 0);
    assert!(matches!(
        &s.panes[0].loc,
        Location::Drive { email, space: Space::Search(q), path }
            if email == "a@b" && path.is_empty() && q.text == "serie" && matches!(&q.within, Within::Folder { id, .. } if id == "f1")
    ));

    // Switching scope to Account searches whole current account (`Within::Everything`).
    set_search_scope(&mut s, 0, DriveSearchScope::Account, &mut Tx::default());
    assert!(matches!(
        &s.panes[0].loc,
        Location::Drive { email, space: Space::Search(q), path }
            if email == "a@b" && path.is_empty() && q.text == "serie" && q.within == Within::Everything
    ));

    // Switching scope to AllAccounts navigates to Location::DriveSearch.
    set_search_scope(&mut s, 0, DriveSearchScope::AllAccounts, &mut Tx::default());
    assert_eq!(s.panes[0].loc, Location::DriveSearch(Box::new(DriveSearch { text: "serie".into() })));
    assert!(!editable(&s.panes[0].loc));
    assert!(items_editable(&s.panes[0].loc));
    assert!(shows_results(&s.panes[0].loc));

    // Narrowing from AllAccounts to one account switches to that account's general search.
    search_in_account(&mut s, 0, "c@d".into(), &mut Tx::default());
    assert!(matches!(
        &s.panes[0].loc,
        Location::Drive { email, space: Space::Search(q), .. }
            if email == "c@d" && q.text == "serie" && q.within == Within::Everything
    ));

    // Multi-account item origin, account grouping, and paste compatibility.
    let global = Location::DriveSearch(Box::new(DriveSearch { text: "serie".into() }));
    let item_a = Entry {
        id: "id1".into(),
        name: "ep1.mkv".into(),
        is_dir: false,
        size: Some(10),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: Some(Box::new(DriveOrigin {
            email: "a@b".into(),
            shared_drive: Some(("0AA".into(), "Séries".into())),
            owned_by_me: false,
            label: "a@b · Séries".into(),
        })),
    };
    let item_c = Entry {
        id: "id2".into(),
        name: "ep2.mkv".into(),
        is_dir: false,
        size: Some(10),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: Some(Box::new(DriveOrigin {
            email: "c@d".into(),
            shared_drive: None,
            owned_by_me: true,
            label: "c@d · Meu Drive".into(),
        })),
    };
    assert_eq!(item_account(&global, &item_a), Some("a@b"));
    assert_eq!(item_account(&global, &item_c), Some("c@d"));
    let groups = group_by_account(&global, vec![item_a.clone(), item_c.clone()]);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].0, "a@b");
    assert_eq!(groups[1].0, "c@d");

    let clip_a = Clip { mode: ClipMode::Copy, from: global.clone(), items: vec![item_a], picked_at: 0.0 };
    assert!(clip_fits(&clip_a, &Location::Local("C:\\".into())));
    assert!(clip_fits(&clip_a, &Location::drive("a@b", Space::MyDrive)));
    // Another account's folder takes it too: Google copies on its side when one account
    // sees both, else the app carries the files across.
    assert!(clip_fits(&clip_a, &Location::drive("c@d", Space::MyDrive)));
    assert!(!clip_fits(&clip_a, &Location::drive("c@d", Space::Trash)));
}

/// Enter on an emptied field over Drive's results goes back to where the searching started,
/// past every search and scope change made from there, which Avançar brings back. A folder
/// stays put; a folder opened from the results goes back to them first. With nothing behind
/// the results, the account's My Drive or the shared drive searched, or Este Computador with
/// no account left.
#[test]
fn an_emptied_field_leaves_drive_results() {
    use crate::model::{DriveSearch, DriveSearchScope};
    use openexplorer_gdrive::search::Within;
    use openexplorer_gdrive::store::StoredAccount;

    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.accounts = vec![
        StoredAccount { email: "a@b".into(), name: "A".into(), client_id: String::new() },
        StoredAccount { email: "c@d".into(), name: "C".into(), client_id: String::new() },
    ];
    let run = |s: &mut State, words: &str| {
        s.search[0] = TextEdit::new(words);
        search(s, 0);
    };
    let folder = drive(Space::MyDrive, &["f1"]);
    s.panes[0].go(folder.clone());
    run(&mut s, "  ");
    assert_eq!(s.panes[0].loc, folder);
    assert!(s.panes[0].back.is_empty());
    // One search, then the field emptied.
    run(&mut s, "a");
    assert!(s.panes[0].loc.is_drive_search());
    run(&mut s, "");
    assert_eq!(s.panes[0].loc, folder);
    // Two searches and a scope change: back to the folder, not to the earlier results.
    run(&mut s, "a");
    let first = s.panes[0].loc.clone();
    run(&mut s, "b");
    let second = s.panes[0].loc.clone();
    set_search_scope(&mut s, 0, DriveSearchScope::AllAccounts, &mut Tx::default());
    let all = s.panes[0].loc.clone();
    assert_eq!(all, Location::DriveSearch(Box::new(DriveSearch { text: "b".into() })));
    run(&mut s, " ");
    assert_eq!(s.panes[0].loc, folder);
    assert!(s.panes[0].back.is_empty());
    for next in [&first, &second, &all] {
        crate::go_forward(&mut s, 0);
        assert_eq!(&s.panes[0].loc, next);
    }
    // From a folder opened among the results, two deep, a step out as Explorer goes: back to
    // the results, their words in the field again, the folders in Avançar; then the folder.
    let Location::Drive { email, space, .. } = first else { unreachable!() };
    let inside = Location::Drive { email: email.clone(), space: space.clone(), path: vec![("f9".into(), "Nove".into())] };
    let deeper = Location::Drive { email, space, path: vec![("f9".into(), "Nove".into()), ("f10".into(), "Dez".into())] };
    crate::navigate(&mut s, 0, inside.clone());
    crate::navigate(&mut s, 0, deeper.clone());
    assert!(deeper.in_drive_search() && !deeper.is_drive_search());
    run(&mut s, "");
    assert_eq!((s.panes[0].loc.clone(), s.search[0].text.as_str()), (all.clone(), "b"));
    assert_eq!(s.panes[0].forward, vec![deeper.clone(), inside.clone()]);
    run(&mut s, "");
    assert_eq!(s.panes[0].loc, folder);
    // A tab that opened on such a folder: the results of the search it came from.
    s.panes[0].back.clear();
    s.panes[0].forward.clear();
    s.panes[0].go(inside.clone());
    clear_search(&mut s, 0);
    let Location::Drive { space: Space::Search(q), path, .. } = s.panes[0].loc.clone() else { panic!("results") };
    assert!(path.is_empty() && q.text == "a" && s.search[0].text == "a");
    assert_eq!(s.panes[0].forward, vec![inside]);
    // A tab that opened on the results has nothing behind them.
    let results = |within: Within, place: &str| Location::Drive {
        email: "a@b".into(),
        space: Space::Search(Box::new(crate::model::Search { text: "x".into(), within, place: place.into() })),
        path: Vec::new(),
    };
    for (from, to) in [
        (results(Within::Folder { id: "f1".into(), shared_drive: None }, "f1"), Location::drive("a@b", Space::MyDrive)),
        (results(Within::SharedDrive("0AA".into()), "Equipe"), Location::drive("a@b", Space::Shared { id: "0AA".into(), name: "Equipe".into() })),
        (Location::DriveSearch(Box::new(DriveSearch { text: "x".into() })), Location::drive("a@b", Space::MyDrive)),
    ] {
        s.panes[0].back.clear();
        s.panes[0].forward.clear();
        s.panes[0].go(from.clone());
        run(&mut s, "");
        assert_eq!(s.panes[0].loc, to);
        assert_eq!(s.panes[0].forward, vec![from]);
    }
    // Only results behind: past all of them to My Drive, not to the earlier ones.
    let earlier = results(Within::MyDrive, "Meu Drive");
    let later = results(Within::Everything, "todo o Drive");
    s.panes[0].back = vec![earlier.clone()];
    s.panes[0].forward.clear();
    s.panes[0].go(later.clone());
    run(&mut s, "");
    assert_eq!(s.panes[0].loc, Location::drive("a@b", Space::MyDrive));
    assert!(s.panes[0].back.is_empty());
    assert_eq!(s.panes[0].forward, vec![later, earlier]);
    // Every account's results with no account left: Este Computador.
    let accounts = std::mem::take(&mut s.accounts);
    s.panes[0].back.clear();
    s.panes[0].go(Location::DriveSearch(Box::new(DriveSearch { text: "x".into() })));
    run(&mut s, "");
    assert_eq!(s.panes[0].loc, Location::Computer);
    s.accounts = accounts;
    // The × in the field: emptied, and out of the results as with Enter.
    s.panes[0].back.clear();
    s.panes[0].go(folder.clone());
    run(&mut s, "a");
    clear_search(&mut s, 0);
    assert_eq!(s.panes[0].loc, folder);
    assert!(s.search[0].text.is_empty());
}

fn clean_test_state() -> State {
    let mut s = crate::init();
    s.cache = crate::cache::Cache::memory_only();
    s.bookmarks = crate::tree_bookmarks::TreeBookmarks::default();
    s.missing_bookmarks.clear();
    s
}

fn file_entry(name: &str) -> Entry {
    Entry {
        id: name.to_string(),
        name: name.to_string(),
        is_dir: false,
        size: Some(12),
        modified: None,
        target: None,
        mime: Some("text/plain".into()),
        md5: None,
        starred: false,
        drive_origin: None,
    }
}

fn dir_entry(name: &str) -> Entry {
    Entry {
        id: name.to_string(),
        name: name.to_string(),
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

#[test]
fn in_any_trash_covers_drive_mega_and_onedrive_bins() {
    use openexplorer_remote::{Protocol, Server};

    assert!(in_any_trash(&Location::drive("a@b", Space::Trash)));
    assert!(in_any_trash(&Location::Drive {
        email: "a@b".into(),
        space: Space::Trash,
        path: vec![("id1".into(), "Sub".into())],
    }));
    assert!(!in_any_trash(&Location::drive("a@b", Space::MyDrive)));
    assert!(!in_any_trash(&Location::Local(PathBuf::from("."))));

    let mega_sv = Server {
        id: "m1".into(),
        name: "MEGA".into(),
        protocol: Protocol::Mega,
        brand: None,
        host: String::new(),
        port: 0,
        user: "u@e".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        implicit: false,
        connections: 0,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    assert!(in_any_trash(&crate::servers::folder(
        &mega_sv,
        vec!["Rubbish Bin".into()]
    )));
    assert!(!in_any_trash(&crate::servers::folder(
        &mega_sv,
        vec!["Cloud Drive".into()]
    )));

    let box_sv = Server::box_cloud("ana@box.com");
    assert!(in_any_trash(&crate::servers::folder(&box_sv, vec!["Trash".into()])));
    assert!(in_any_trash(&crate::servers::folder(&box_sv, vec!["Lixeira".into()])));
    assert!(!in_any_trash(&crate::servers::folder(&box_sv, vec!["All Files".into()])));
}

#[test]
fn new_file_guards_validation_and_local_creation() {
    let dir = TempDirGuard::new("actions-newfile").unwrap();
    std::fs::write(dir.path().join("existing.txt"), b"hi").unwrap();

    assert!(!editable(&Location::Mock(vec![])));
    assert!(!can_new_file(&Location::Mock(vec![])));
    assert!(!can_new_file(&Location::Computer));
    assert!(!can_new_file(&Location::drive("a@b", Space::Trash)));
    assert!(!can_new_file(&Location::drive("a@b", Space::SharedWithMe)));
    assert!(can_new_file(&Location::Local(dir.path().to_path_buf())));
    assert!(can_new_file(&Location::drive("a@b", Space::MyDrive)));

    let mut s = clean_test_state();
    let loc = Location::Local(dir.path().to_path_buf());
    s.panes[0].go(loc.clone());
    s.panes[0].entries = vec![file_entry("existing.txt")];

    // Validation refuses empty and invalid names.
    assert!(new_file_problem(&s, 0, &loc, "   ").is_some());
    assert!(new_file_problem(&s, 0, &loc, "bad/name.txt").is_some());
    assert!(new_file_problem(&s, 0, &loc, "..").is_some());

    // Live collision hint shows when pane is at `loc`, not when pane is elsewhere.
    let expected_clash = tr!("actions.already_exists_name", name = "existing.txt");
    assert_eq!(
        new_file_problem(&s, 0, &loc, "existing.txt"),
        Some(expected_clash)
    );
    s.panes[0].go(Location::Computer);
    assert_eq!(new_file_problem(&s, 0, &loc, "existing.txt"), None);
    s.panes[0].go(loc.clone());

    // Creating a new local file succeeds atomically and leaves a 0-byte file.
    let mut tx = Tx::default();
    ask_new_file(&mut s, 0, &mut tx);
    assert!(matches!(s.dialog, Some(Dialog::NewFile { pane: 0, .. })));
    s.name_edit = TextEdit::new("notes.txt");
    submit_name(&mut s);
    assert!(s.dialog.is_none());
    assert!(dir.path().join("notes.txt").is_file());
    assert_eq!(std::fs::metadata(dir.path().join("notes.txt")).unwrap().len(), 0);

    // Submitting an existing name keeps dialog open with error and does not overwrite.
    std::fs::write(dir.path().join("existing.txt"), b"keep").unwrap();
    ask_new_file(&mut s, 0, &mut tx);
    s.name_edit = TextEdit::new("existing.txt");
    submit_name(&mut s);
    assert!(matches!(
        s.dialog,
        Some(Dialog::NewFile { error: Some(_), .. })
    ));
    assert_eq!(std::fs::read(dir.path().join("existing.txt")).unwrap(), b"keep");
}

#[test]
fn bookmarks_pin_recent_and_missing_target_behavior() {
    let dir = TempDirGuard::new("actions-bookmarks").unwrap();
    let pinned_dir = dir.path().join("Docs");
    let missing_dir = dir.path().join("GoneDir");
    let existing_file = dir.path().join("readme.txt");
    std::fs::create_dir_all(&pinned_dir).unwrap();
    std::fs::create_dir_all(&missing_dir).unwrap();
    std::fs::write(&existing_file, b"ok").unwrap();

    let mut s = clean_test_state();
    let mut tx = Tx::default();

    // Trash, Search, Computer, empty Local, network::is_server, empty SharedWithMe, Starred, and Server find cannot be pinned; Mock is allowed.
    assert!(!can_pin_location(&Location::drive("a@b", Space::Trash)));
    assert!(!can_pin_location(&Location::Computer));
    assert!(!can_pin_location(&Location::Local(PathBuf::new())));
    assert!(!can_pin_location(&Location::Local(PathBuf::from("\\\\server"))));
    assert!(!can_pin_location(&Location::drive("a@b", Space::SharedWithMe)));
    assert!(can_pin_location(&Location::Drive {
        email: "a@b".into(),
        space: Space::SharedWithMe,
        path: vec![("f1".into(), "SharedFolder".into())],
    }));
    assert!(!can_pin_location(&Location::drive("a@b", Space::Starred)));
    assert!(!can_pin_location(&Location::Drive {
        email: "a@b".into(),
        space: Space::Starred,
        path: vec![("f1".into(), "StarredFolder".into())],
    }));
    let srv = openexplorer_remote::Server {
        id: "s1".into(),
        name: "NAS".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "127.0.0.1".into(),
        port: 22,
        user: "u".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        implicit: false,
        connections: 0,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    assert!(can_pin_location(&Location::Server {
        server: Box::new(srv.clone()),
        path: vec!["Docs".into()],
        find: None,
    }));
    assert!(!can_pin_location(&Location::Server {
        server: Box::new(srv),
        path: vec!["Docs".into()],
        find: Some("q".into()),
    }));
    assert!(can_pin_location(&Location::Mock(vec!["Folder".into()])));

    let pin_loc = Location::Local(pinned_dir.clone());
    assert!(can_pin_location(&pin_loc));
    pin_folder(&mut s, &pin_loc);
    assert!(is_location_pinned(&s, &pin_loc));
    assert_eq!(s.bookmarks.pinned.len(), 1);
    let pin_id = s.bookmarks.pinned[0].id.clone();

    // Duplicate pin does not add a second entry.
    pin_folder(&mut s, &pin_loc);
    assert_eq!(s.bookmarks.pinned.len(), 1);

    // Missing pinned folder marks missing_bookmarks instead of panicking or navigating.
    let missing_loc = Location::Local(missing_dir.clone());
    pin_folder(&mut s, &missing_loc);
    let missing_pin_id = s.bookmarks.pinned[1].id.clone();
    std::fs::remove_dir_all(&missing_dir).unwrap();
    let prev_ver = s.tree.version;
    open_pinned(&mut s, 0, &missing_pin_id, &mut tx);
    assert!(s.missing_bookmarks.contains(&missing_pin_id));
    assert!(s.tree.version > prev_ver);
    assert_ne!(s.panes[0].loc, missing_loc);

    // Valid pinned folder navigates pane and clears missing marker.
    open_pinned(&mut s, 0, &pin_id, &mut tx);
    assert_eq!(s.panes[0].loc, pin_loc);
    assert!(!s.missing_bookmarks.contains(&pin_id));

    // Unpin removes bookmark and missing flag.
    unpin_location(&mut s, &missing_loc);
    assert!(!s.missing_bookmarks.contains(&missing_pin_id));
    unpin_folder(&mut s, &pin_id);
    assert!(s.bookmarks.pinned.is_empty());

    // Recent ignores directories and items in Trash.
    let local_root = Location::Local(dir.path().to_path_buf());
    record_recent_entry(&mut s, &local_root, &dir_entry("Docs"));
    assert!(s.bookmarks.recent.is_empty());
    record_recent_entry(
        &mut s,
        &Location::drive("a@b", Space::Trash),
        &file_entry("trashed.txt"),
    );
    assert!(s.bookmarks.recent.is_empty());

    // Recording an existing file works; missing recent file marks missing_bookmarks.
    record_recent_entry(&mut s, &local_root, &file_entry("readme.txt"));
    assert_eq!(s.bookmarks.recent.len(), 1);
    let rec_id = s.bookmarks.recent[0].id.clone();
    std::fs::remove_file(&existing_file).unwrap();
    open_recent(&mut s, 0, &rec_id, &mut tx);
    assert!(s.missing_bookmarks.contains(&rec_id));

    remove_recent_file(&mut s, &rec_id);
    assert!(s.bookmarks.recent.is_empty());
    assert!(!s.missing_bookmarks.contains(&rec_id));

    record_recent_entry(&mut s, &local_root, &file_entry("readme.txt"));
    clear_recent_files(&mut s);
    assert!(s.bookmarks.recent.is_empty());
}

#[test]
fn archive_guards_local_only_and_open_context_menu() {
    let local = Location::Local(crate::test_path("tmp"));
    let drive = Location::drive("a@b", Space::MyDrive);
    let trash = Location::drive("a@b", Space::Trash);

    assert!(can_extract_selected(&local, &[file_entry("a.zip")]));
    assert!(can_extract_selected(&local, &[file_entry("a.tar.gz")]));
    assert!(can_extract_selected(&local, &[file_entry("a.rar")]));
    assert!(can_extract_selected(&local, &[file_entry("a.7z")]));
    assert!(!can_extract_selected(&drive, &[file_entry("a.zip")]));
    assert!(!can_extract_selected(&local, &[file_entry("a.txt")]));
    assert!(!can_extract_selected(&local, &[dir_entry("folder")]));
    assert!(!can_extract_selected(
        &local,
        &[file_entry("a.zip"), file_entry("b.zip")]
    ));
    assert!(!can_extract_selected(&trash, &[file_entry("a.zip")]));

    assert_eq!(why_not_extract(&local, &[file_entry("a.rar")]), None);
    assert_eq!(
        why_not_extract(&local, &[file_entry("a.txt")]),
        Some(t!("archive.not_an_archive").into())
    );
    assert!(why_not_extract(&drive, &[file_entry("a.zip")]).is_some());

    assert!(can_compress_selected(&local, &[file_entry("a.txt")]));
    assert!(!can_compress_selected(&drive, &[file_entry("a.txt")]));
    assert!(!can_compress_selected(&local, &[]));
    assert!(!can_compress_selected(&trash, &[file_entry("a.txt")]));
    assert!(!can_compress_selected(
        &Location::Mock(vec![]),
        &[file_entry("a.txt")]
    ));

    assert_eq!(archive_zip_name(&local, &[file_entry("notes.txt")]), "notes.zip");
    assert_eq!(archive_zip_name(&local, &[dir_entry("Photos")]), "Photos.zip");
    assert_eq!(
        archive_zip_name(&local, &[file_entry("a.txt"), file_entry("b.txt")]),
        "tmp.zip"
    );

    let dir = TempDirGuard::new("actions-ctx-menu").unwrap();
    let file = dir.path().join("pack.zip");
    std::fs::write(&file, b"").unwrap();
    let mut s = clean_test_state();
    s.settings.archive_extractor = crate::settings::ArchiveExtractor::Custom;
    s.settings.custom_extractor_path = dir.path().join("missing.exe").display().to_string();
    s.panes[0].go(Location::Local(dir.path().to_path_buf()));
    s.panes[0].entries = vec![file_entry("pack.zip")];
    s.panes[0].selected.insert("pack.zip".into());
    open_context_menu(&mut s, 0, rune::PointerPress { x: 10.0, y: 20.0 });
    assert_eq!(
        s.menu_extract_disabled_reason.as_deref(),
        Some(t!("archive.custom_extractor_missing"))
    );
    close_context_menu(&mut s);
    assert!(s.menu.is_none());
    assert!(s.menu_extract_disabled_reason.is_none());
}

#[test]
fn copy_path_duplicate_terminal_reveal_and_selection_actions() {
    let dir = TempDirGuard::new("actions-r3").unwrap();
    let sub = dir.path().join("Sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();

    let mut s = clean_test_state();
    let mut tx = Tx::default();
    let loc = Location::Local(dir.path().to_path_buf());
    s.panes[0].go(loc.clone());
    s.panes[0].entries = vec![file_entry("a.txt"), dir_entry("Sub")];

    // CopyPath with 0 selection copies current folder path.
    copy_path(&mut s, 0, &mut tx);
    assert_eq!(s.last_copied.as_deref(), Some(dir.path().to_string_lossy().as_ref()));

    // SelectAll + CopyPath copies every item path joined by newline.
    select_all(&mut s, 0);
    assert_eq!(s.panes[0].selected.len(), 2);
    copy_path(&mut s, 0, &mut tx);
    let copied = s.last_copied.clone().unwrap();
    assert!(copied.contains(&dir.path().join("a.txt").to_string_lossy().to_string()));
    assert!(copied.contains(&sub.to_string_lossy().to_string()));

    // InvertSelection flips partial selection accurately.
    s.panes[0].selected.clear();
    s.panes[0].selected.insert("a.txt".into());
    invert_selection(&mut s, 0);
    assert!(!s.panes[0].selected.contains("a.txt"));
    assert!(s.panes[0].selected.contains("Sub"));

    // Duplicate preserves `s.clip` (does not overwrite clipboard state).
    let sentinel_clip = Clip {
        mode: ClipMode::Cut,
        from: Location::drive("a@b", Space::MyDrive),
        items: vec![file_entry("keep_me.txt")],
        picked_at: 1.0,
    };
    s.clip = Some(sentinel_clip);
    s.panes[0].selected.clear();
    s.panes[0].selected.insert("a.txt".into());
    duplicate(&mut s, 0);
    assert!(
        matches!(&s.clip, Some(c) if c.mode == ClipMode::Cut && c.items[0].name == "keep_me.txt"),
        "Ctrl+D duplicate must never modify s.clip"
    );

    // Terminal & Reveal refuse non-local locations with clear messages.
    s.panes[0].go(Location::drive("a@b", Space::MyDrive));
    open_in_terminal(&mut s, 0);
    assert_eq!(s.status, t!("actions.terminal_local_only"));
    reveal_in_os(&mut s, 0);
    assert_eq!(s.status, t!("actions.reveal_local_only"));

    // Terminal & Reveal also refuse network::is_server paths.
    s.panes[0].go(Location::Local(PathBuf::from("\\\\nas")));
    open_in_terminal(&mut s, 0);
    assert_eq!(s.status, t!("actions.terminal_local_only"));
    reveal_in_os(&mut s, 0);
    assert_eq!(s.status, t!("actions.reveal_local_only"));

    // CopyPath on empty Computer reports nothing_to_copy_path instead of copying "This PC".
    s.last_copied = None;
    s.panes[0].go(Location::Computer);
    copy_path(&mut s, 0, &mut tx);
    assert_eq!(s.last_copied, None);
    assert_eq!(s.status, t!("actions.nothing_to_copy_path"));
}

#[test]
fn next_copy_name_case_variant_and_local_unique_archive_resolution() {
    // Case-insensitive next_copy_name detects existing uppercase numbered collisions.
    let mut taken = std::collections::HashSet::new();
    let copy1 = tr!("actions.copy_of_name", name = "a.txt");
    taken.insert(copy1.to_lowercase());
    let numbered2 = copy1.replace(".txt", " (2).txt").to_lowercase();
    taken.insert(numbered2);
    let picked = next_copy_name("a.txt", false, true, &taken);
    assert!(picked.ends_with(" (3).txt"), "expected (3) avoiding case-variant (2), got {picked:?}");

    // Local compress_to_zip_local + extract_cli with unique destination folder.
    let dir = TempDirGuard::new("actions-unique-archive").unwrap();
    let src_file = dir.path().join("hello.txt");
    std::fs::write(&src_file, b"hi").unwrap();
    let zip_path = dir.path().join("pack.zip");
    crate::archive::compress_to_zip_local(&[src_file], &zip_path).unwrap();
    assert!(zip_path.is_file());

    std::fs::create_dir_all(dir.path().join("pack")).unwrap();
    let made_dir = crate::ops::unique_in(dir.path(), "pack");
    assert_ne!(made_dir, dir.path().join("pack"));
    let mut settings = crate::settings::Settings::default();
    settings.archive_extractor = crate::settings::ArchiveExtractor::System;
    crate::archive::extract_cli(&zip_path, dir.path(), Some("pack"), &settings).unwrap();
    assert!(made_dir.is_dir());
    assert_eq!(std::fs::read(made_dir.join("hello.txt")).unwrap(), b"hi");

    let unique_zip = crate::ops::unique_in(dir.path(), "pack.zip");
    assert_ne!(unique_zip, zip_path);
    crate::archive::compress_to_zip_local(&[made_dir.join("hello.txt")], &unique_zip).unwrap();
    assert!(unique_zip.is_file());
}
