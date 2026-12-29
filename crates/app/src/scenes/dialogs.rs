use std::path::PathBuf;
use std::time::SystemTime;

use crate::model::{Entry, Location, MockDrive, Space};
use crate::{
    MainTab, State, actions, caches, conflict, encrypted, finder, licenses, model, mounts,
    navigate, onedrive, servers, set_view_mode, settings, sharing, showcase, switch, tabs,
    transfers, tree,
};

use super::{default_account, scene_account, scene_quota, view_sample};

/// Compartilhar on a file shared with a few people and the link, without a network.
pub(crate) fn share_scene(s: &mut State) {
    s.accounts.push(default_account());
    s.quotas.insert("voce@gmail.com".into(), scene_quota(None, 734_003_200, 600_000_000, 0 ));
    s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
    s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
    let item = s.panes[1].entries.iter().find(|e| !e.is_dir).cloned().unwrap_or_else(|| s.panes[1].entries[0].clone());
    let file = serde_json::json!({"webViewLink": "https://drive.google.com/file/d/x/view", "capabilities": {"canShare": true}});
    let perms = serde_json::json!({"permissions": [
        {"id": "1", "type": "user", "role": "owner", "emailAddress": "voce@gmail.com", "displayName": "Você"},
        {"id": "2", "type": "user", "role": "writer", "emailAddress": "ana@exemplo.com", "displayName": "Ana Souza"},
        {"id": "3", "type": "user", "role": "commenter", "emailAddress": "bruno@exemplo.com"},
        {"id": "4", "type": "group", "role": "reader", "emailAddress": "equipe@exemplo.com", "displayName": "Equipe"},
        {"id": "anyoneWithLink", "type": "anyone", "role": "reader"}
    ]});
    s.name_edit = rune::TextEdit::new("carla@exemplo.com");
    s.dialog = Some(actions::Dialog::Share(Box::new(sharing::Share {
        email: "voce@gmail.com".into(),
        item,
        sharing: Some(openexplorer_gdrive::Sharing::parse(&file, &perms)),
        busy: false,
        error: Some("Compartilhar: HTTP 403: Sharing is restricted to members of this organization.".into()),
        role: openexplorer_gdrive::Role::Writer,
        notify: true,
        menu: None,
        link_copy: rune_kit::CopyButtonState::new(),
    })));
}

pub(crate) fn found_scene(s: &mut State, installed: bool) {
    let f = finder::found("relatorio", Some(PathBuf::from(r"C:\Users\voce")));
    s.search[0] = rune::TextEdit::new("relatorio");
    s.typed[0] = ("relatorio".into(), 0.0);
    s.searched[0] = "relatorio".into();
    s.panes[0].go(Location::Found(Box::new(f)));
    if installed {
        s.panes[0].set_entries(Ok(finder::sample()));
        s.found[0] = Some(finder::Info { total: 1234, shown: 4, indexing: vec![r"D:\".into()], service: finder::Service::Running });
    } else {
        s.panes[0].set_entries(Err(finder::missing().into()));
        s.found[0] = Some(finder::Info { total: 0, shown: 0, indexing: Vec::new(), service: finder::Service::Missing });
    }
}

/// The conflict dialog over a Drive-to-local download of a video file, matching the Air Explorer layout.
pub(crate) fn clash_scene(s: &mut State, many: bool) {
    let dir = std::env::temp_dir().join("openexplorer-clash-scene");
    let _ = std::fs::create_dir_all(&dir);
    let local_file = dir.join("100.Code.S01E12.1080p.AMZN.WEB-DL.DD2.0.H.264.DUAL-alfaHD-Dinho.mp4");
    let _ = std::fs::write(&local_file, "video");
    let to = Location::Drive {
        email: "voce@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("x".into(), "SERIES 0-G".into()), ("y".into(), "S01".into())],
    };
    s.accounts.push(default_account());
    switch(s, 0, Location::Local(dir.clone()));
    s.panes[1].go(to);
    let now = SystemTime::now();
    let older = now - std::time::Duration::from_secs(3 * 3600);
    let name = "100.Code.S01E12.1080p.AMZN.WEB-DL.DD2.0.H.264.DUAL-alfaHD-Dinho.mp4";
    let bytes = 846_544_896; // 807,33 MB
    let src = conflict::FileInfo {
        name: name.into(),
        place: "Drive [SERIES 0-G]\\SERIES\\0-9\\100 Code (2015)\\S01".into(),
        is_dir: false,
        size: Some(bytes),
        modified: Some(now),
        kind: model::Kind::Video,
    };
    let dst = conflict::FileInfo {
        name: name.into(),
        place: dir.display().to_string(),
        is_dir: false,
        size: Some(bytes),
        modified: Some(older),
        kind: model::Kind::Video,
    };
    s.dialog = Some(actions::Dialog::Conflict(Box::new(conflict::Prompt {
        op: transfers::Op::Download,
        src,
        dst,
        src_ref: None,
        dst_ref: None,
        renamed: "100.Code.S01E12.1080p.AMZN.WEB-DL.DD2.0.H.264.DUAL-alfaHD-Dinho (2).mp4".into(),
        may_have_more: many,
        apply_all: false,
        reply: None,
        live: None,
    })));
}

/// Abrir on a server's file whose copy here was edited; with `original_changed`, the server's too.
pub(crate) fn edited_scene(s: &mut State, original_changed: bool) {
    let now = SystemTime::now();
    let hours = |n: u64| Some(now - std::time::Duration::from_secs(n * 3600));
    let loc = Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Projects".into()), ("y".into(), "House".into())] };
    let mut item = view_sample().into_iter().find(|e| !e.is_dir).expect("a file in the sample");
    (item.name, item.size, item.modified, item.mime) = ("Budget.docx".into(), Some(1_205_862), hours(if original_changed { 1 } else { 72 }), None);
    s.dialog = Some(actions::Dialog::Edited(Box::new(crate::opened::Edited {
        loc,
        item,
        copy: "Budget.docx".into(),
        here: crate::opened::Stamp { size: Some(1_321_206), modified: hours(0) },
        original_changed,
    })));
}

/// Opções open on Cache, its sizes fixed, then `then` applied to the page.
pub(crate) fn cache_scene(s: &mut State, then: fn(&mut caches::Page)) {
    let mut v = settings::OptionsView::open(settings::OptionsTab::Cache, &s.settings);
    v.cache.usage = Some(caches::Usage { drive: 3_565_158, mega: 48_211_968, dropbox: 1_204_224, b2: 1_204_224, onedrive: 1_310_720, box_cloud: 819_200, telegram: 524_288, s3: 786_432, seafile: 655_360 });
    then(&mut v.cache);
    s.dialog = Some(actions::Dialog::Options(Box::new(v)));
}

/// The view popover's scenes: the left pane on the simulated drive's top folder (a long name to
/// wrap), the right one on its photos, both in `mode`; never the user's Desktop.
pub(crate) fn view_scene(s: &mut State, mode: model::ViewMode) {
    switch(s, 1, Location::Mock(vec!["Fotos".into()]));
    switch(s, 0, Location::Mock(Vec::new()));
    set_view_mode(s, 1, mode);
    set_view_mode(s, 0, mode);
}

/// The scenes of file explorer mode: `layout`'s panes on mock folders, the first with a second
/// tab, so no real folder shows.
pub(crate) fn explorer_mode_scene(s: &mut State, layout: settings::PaneLayout) {
    s.settings.explorer_mode = true;
    s.settings.pane_layout = layout;
    for p in 0..layout.count() {
        switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
    }
    tabs::open_new_tab(s, 0, Location::Mock(vec!["Projetos".into()]));
}

/// A tab dragged in file explorer mode's title bar: the tabs of `tab_scene`, the third of the
/// left pane named "Relatórios", in `layout`. The drag itself is replayed with `--script` and
/// captured with `--at mark:mid`, as
/// `[{"t":0.5,"type":"drag","key":"tab-sel-0-3","to":"tab-plus-1","dur":2.0},{"t":2.45,"type":"mark","name":"mid"}]`
/// (to the other pane's "+"; `"to":"title-more"` toward the window's buttons, or `"dx":0,"dy":220`
/// down over the files).
pub(crate) fn tab_drag_scene(s: &mut State, layout: settings::PaneLayout) {
    tab_scene(s, true);
    s.settings.pane_layout = layout;
    s.tabs[0].items[2].name = Some("Relatórios".into());
}

/// The tabs' scenes: two panes on mock folders, three tabs on the left one and two on the right,
/// the second on the left in view; their strips in the title bar when `title` (file explorer
/// mode).
pub(crate) fn tab_scene(s: &mut State, title: bool) {
    s.settings.explorer_mode = title;
    s.settings.pane_layout = settings::PaneLayout::Two;
    for p in 0..2 {
        switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
    }
    tabs::open_new_tab(s, 0, Location::Mock(vec!["Projetos".into()]));
    tabs::open_new_tab(s, 0, Location::Mock(vec!["Fotos".into()]));
    tabs::open_new_tab(s, 1, Location::Mock(vec!["Documentos".into()]));
    tabs::select_tab(s, 0, 1);
}

/// The scenes' server: `rclone serve webdav <folder> --addr 127.0.0.1:28095`.
pub(crate) fn server_scene(s: &mut State, find: Option<&str>) {
    let server = openexplorer_remote::Server {
        id: "cena".into(),
        name: "NAS de teste".into(),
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
    s.servers.list = vec![server.clone()];
    let loc = Location::Server { server: Box::new(server), path: Vec::new(), find: find.map(str::to_string) };
    if let Some(text) = find {
        s.search[0] = rune::TextEdit::new(text);
        s.searched[0] = text.to_string();
        s.typed[0] = (text.to_string(), 0.0);
    }
    switch(s, 0, loc);
}

/// The encrypted folders' scenes: a made-up pCloud account (nothing read, nothing saved) in one
/// pane at its top folder, the tree open on its folders, in the language `OE_SHOT_LANG` names.
/// `holds`: its folder "Private" is an encrypted folder (returned), not a plain one.
pub(crate) fn crypt_scene(s: &mut State, holds: bool) -> openexplorer_remote::Server {
    showcase::language(s);
    let account = openexplorer_remote::Server {
        id: "scene-pcloud".into(),
        name: "pCloud (you@example.com)".into(),
        protocol: openexplorer_remote::Protocol::Davs,
        brand: Some(openexplorer_remote::Brand::PCloud),
        host: "webdav.pcloud.com".into(),
        port: 443,
        user: "you@example.com".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    let private = openexplorer_remote::Server { id: "scene-private".into(), ..encrypted::folder_on(&account, vec!["Private".into()], "Private".into()) };
    s.accounts.clear();
    s.servers.list = vec![account.clone()];
    if holds {
        s.servers.list.push(private.clone());
    }
    s.settings.pane_layout = settings::PaneLayout::One;
    let ago = |days: u64| Some(SystemTime::now() - std::time::Duration::from_secs(days * 86_400));
    let e = |name: &str, size: Option<u64>, days| Entry { id: name.into(), name: name.into(), is_dir: size.is_none(), size, modified: ago(days), target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let top = servers::folder(&account, Vec::new());
    s.panes[0].go(top.clone());
    let mut listed = vec![e("Photos", None, 20), e("Private", None, 1), e("Work", None, 4), e("Contract.pdf", Some(1_204_330), 60), e("Notes.docx", Some(18_120), 13)];
    if !holds {
        listed.remove(1);
    }
    s.panes[0].set_entries(Ok(listed));
    s.panes[0].free = None;
    s.active = 0;
    s.layout.tree[0] = 220.0;
    tree::stage_server(s, 0, &top, if holds { &["Photos", "Private", "Work"] } else { &["Photos", "Work"] });
    private
}

/// New encrypted folder over [`crypt_scene`]'s account, "Private" typed, the passwords `typed`.
pub(crate) fn crypt_create_scene(s: &mut State, typed: [&str; 2]) {
    crypt_scene(s, false);
    let loc = s.panes[0].loc.clone();
    encrypted::ask_create(s, 0, loc);
    if let Some(actions::Dialog::NewEncrypted(c)) = &mut s.dialog {
        c.name = rune::TextEdit::new("Private");
        c.password = rune::TextEdit::new(typed[0]).secure();
        c.repeat = rune::TextEdit::new(typed[1]).secure();
    }
}

/// Going into [`crypt_scene`]'s encrypted folder without its password: Open "Private" asks.
pub(crate) fn crypt_unlock_scene(s: &mut State) {
    let private = crypt_scene(s, true);
    if let Some(base) = private.base.as_deref() {
        navigate(s, 0, servers::folder(base, private.base_path.clone()));
    }
}

/// over it (`licenses`); in the dark theme when `dark`.
pub(crate) fn about_scene(s: &mut State, licenses: bool, dark: bool) {
    let mut view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
    view.at_end = !licenses;
    s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    if licenses {
        licenses::show(s);
    }
    if dark {
        s.settings.theme = settings::Theme::Dark;
    }
}

/// Central de Contas with connected cloud accounts and servers, without a network.
pub(crate) fn accounts_hub_scene(s: &mut State) {
    s.accounts = vec![
        scene_account("caua@gmail.com", "Cauã Silva"),
    ];
    s.quotas.insert(
        "caua@gmail.com".into(),
        scene_quota(Some(16_106_127_360), 3_113_851_289, 2_400_000_000, 18_000_000 ),
    );
    let od_acc = openexplorer_onedrive::StoredAccount {
        id: "b!exemplo".into(),
        email: "caua@outlook.com".into(),
        name: "Cauã Silva".into(),
        business: false,
    };
    let od_sv = onedrive::server_of(&od_acc);
    s.servers.onedrive.accounts = vec![od_acc];
    s.servers.onedrive.quotas.insert(
        od_sv.id.clone(),
        Some(openexplorer_onedrive::Quota {
            total: 1_099_511_627_776,
            used: 214_748_364_800,
            remaining: 884_763_262_976,
            deleted: 1_073_741_824,
            state: "normal".into(),
        }),
    );
    let mega_sv = openexplorer_remote::Server::mega("caua@mega.nz");
    s.servers.mega_quotas.insert(
        mega_sv.id.clone(),
        Some(openexplorer_mega::Quota { total: 21_474_836_480, used: 5_798_205_849, in_rubbish: 536_870_912 }),
    );
    let sftp_sv = openexplorer_remote::Server {
        id: "nas-home".into(),
        name: "NAS de Casa".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "192.168.0.10".into(),
        port: 22,
        user: "caua".into(),
        root: "/mnt/storage".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(), base_path: Vec::new(), base: None,
    };
    s.servers.list = vec![od_sv, mega_sv, sftp_sv];
    s.panes[1].go(Location::drive("caua@gmail.com", Space::MyDrive));
    s.main_tab = MainTab::Accounts;
}

/// Unidades in the tree and Este Computador's tiles, with disks and accounts of the scene's own,
/// never the computer's or the user's: a nearly full disk (red), a network disk, a card reader
/// whose space isn't known, and the clouds of [`accounts_hub_scene`].
pub(crate) fn drives_scene(s: &mut State) {
    accounts_hub_scene(s);
    s.main_tab = MainTab::Explore;
    let disk = |l: &str| if cfg!(windows) { PathBuf::from(format!("{l}:\\")) } else { PathBuf::from(format!("/mnt/{}", l.to_lowercase())) };
    let gib = 1u64 << 30;
    s.local_drives = vec![(disk("C"), model::DriveKind::Fixed), (disk("D"), model::DriveKind::Fixed), (disk("X"), model::DriveKind::Network), (disk("E"), model::DriveKind::Removable)];
    s.drive_names = [
        (disk("C"), "Local Disk (C:)".to_string()),
        (disk("D"), "Local Disk (D:)".to_string()),
        (disk("X"), r"AltMount (\server) (X:)".to_string()),
        (disk("E"), "SD Card (E:)".to_string()),
    ]
    .into();
    s.disk_space = [
        (disk("C"), mounts::DiskSpace { total: 930 * gib, free: 41 * gib }),
        (disk("D"), mounts::DiskSpace { total: 237 * gib, free: 130 * gib }),
        (disk("X"), mounts::DiskSpace { total: 1 << 50, free: 1 << 50 }),
    ]
    .into();
    // The left pane's tree would open the real Desktop down to Este Computador: it stays
    // hidden, and the right one shows Unidades beside the simulated drive.
    s.show_tree[0] = false;
    s.layout.tree[1] = 240.0;
    switch(s, 0, Location::Computer);
    switch(s, 1, Location::Mock(Vec::new()));
}

/// Unidades and Contas in a tree too narrow for its rows: the bars shrink to it, and the folder
/// shown (Drive simulado) is lit. Following at start puts the keyboard on that row, which has no
/// ring: for the ring around a row with a bar, a `--script` taps `t:m:` and presses ArrowUp four
/// times (an account's row).
pub(crate) fn drives_ring_scene(s: &mut State) {
    drives_scene(s);
    s.layout.tree[1] = 150.0;
}
