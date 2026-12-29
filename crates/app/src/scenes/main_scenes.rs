use std::path::PathBuf;
use std::time::SystemTime;

use openexplorer_i18n::{t, tr};
use rune::Tx;

use crate::model::{Entry, Location, MockDrive, Space};
use crate::{
    ContextSub, MainTab, State, actions, adapt_shown, b2, caches, dropbox, encrypted, expand,
    layout, mega, miller, model, network, onedrive, ops, places, plugin_catalog, preview, seafile,
    servers, set_main_tab, settings, sharing, shell_new, showcase, switch, sync, tabs, tasks_ui,
    transfers, tree, tree_bookmarks, undo, updater,
};

use super::dialogs::*;
use super::media::*;
use super::plugins::*;
use super::{SCENE_RELEASE_BODY, Scene, default_account, scene_quota, view_sample};

pub(crate) const MAIN: &[Scene] = &[
    ("stress", |s| switch(s, 1, Location::Mock(vec!["Teste 50.000 arquivos".into()]))),
    // One pane on the same folder: its columns end short of the right edge, and the header's
    // rule runs on to it.
    ("stress-one", |s| {
        s.settings.pane_layout = settings::PaneLayout::One;
        switch(s, 0, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
    }),
    // The panes against the window's left, right and bottom edges, all on mock folders
    // (no real disk in the picture): two, four, and two over a queued copy.
    ("edges", |s| {
        for p in 0..2 {
            switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
        }
    }),
    ("edges-four", |s| {
        s.settings.pane_layout = settings::PaneLayout::Four;
        for p in 0..4 {
            switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
        }
    }),
    ("edges-queue", |s| {
        for p in 0..2 {
            switch(s, p, Location::Mock(vec!["Teste 50.000 arquivos".into()]));
        }
        let (from, to) = (std::path::Path::new(r"C:\Photos\beach.jpg"), std::path::Path::new(r"D:\Backup"));
        // Held for good, as a running job would: dropped, the row would read Interrompido.
        std::mem::forget(transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(transfers::End::local(from), transfers::End::local(to))]));
    }),
    // File explorer mode (Opções, Experimental): the panes' tabs in the title bar, two
    // panes and two tabs on the left one, all on mock folders.
    ("explorer-mode", |s| explorer_mode_scene(s, settings::PaneLayout::Two)),
    ("explorer-mode-one", |s| explorer_mode_scene(s, settings::PaneLayout::One)),
    ("explorer-mode-four", |s| explorer_mode_scene(s, settings::PaneLayout::Four)),
    // A tab's right-click menu, on the left pane's second tab, in the panes' own strips
    // and in the title bar; its name typed (Rename tab); and the name kept.
    ("tabs", |s| tab_scene(s, false)),
    ("tabs-title", |s| tab_scene(s, true)),
    ("tab-drag-title", |s| tab_drag_scene(s, settings::PaneLayout::Two)),
    ("tab-drag-title-one", |s| tab_drag_scene(s, settings::PaneLayout::One)),
    ("tab-menu", |s| {
        tab_scene(s, false);
        s.tab_menu = Some((0, s.tabs[0].items[1].id, rune::PointerPress { x: 190.0, y: 112.0 }));
    }),
    ("tab-menu-title", |s| {
        tab_scene(s, true);
        s.tab_menu = Some((0, s.tabs[0].items[1].id, rune::PointerPress { x: 190.0, y: 24.0 }));
    }),
    ("tab-rename", |s| {
        tab_scene(s, false);
        tabs::start_rename(s, 0, s.tabs[0].items[1].id);
        if let Some((_, _, edit)) = &mut s.tab_rename {
            *edit = rune::TextEdit::new("Relatórios 2026");
        }
    }),
    ("tab-named", |s| {
        tab_scene(s, true);
        tabs::rename_tab(s, 0, 1, "Relatórios 2026");
    }),
    // Its ⋯ menu open.
    ("explorer-mode-more", |s| {
        explorer_mode_scene(s, settings::PaneLayout::Two);
        s.more_menu_open = true;
    }),
    // Contas reached from that menu: the title bar leads back to Explorar.
    ("explorer-mode-accounts", |s| {
        explorer_mode_scene(s, settings::PaneLayout::Two);
        set_main_tab(s, MainTab::Accounts);
    }),
    // How a connected account looks, without a network: a fake account and a listing.
    ("account", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Projetos".into())] });
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.status = "Conta conectada: voce@gmail.com".into();
    }),
    // A scratch folder of sample files in %TEMP%, for trying file operations headless
    // without touching real files.
    ("ops", |s| {
        let dir = std::env::temp_dir().join("openexplorer-ops-scene");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(dir.join("Projetos"));
        for (name, body) in [("Relatório.pdf", "pdf"), ("foto.jpg", "jpg"), ("notas.txt", "txt")] {
            let _ = std::fs::write(dir.join(name), body);
        }
        switch(s, 0, Location::Local(dir.clone()));
        switch(s, 1, Location::Local(dir.join("Projetos")));
    }),
    // Right after a rename in a scratch folder: the notice offers Desfazer.
    ("undo", |s| {
        let dir = std::env::temp_dir().join("openexplorer-undo-scene");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("notas.txt"), "txt");
        switch(s, 0, Location::Local(dir.clone()));
        let steps = vec![undo::Step::Move { from: dir.join("notas.txt"), to: dir.join("nota.txt") }];
        let record = undo::Record { what: "renomear “nota.txt” para “notas.txt”".into(), steps, reload: vec![Location::Local(dir)] };
        let said = "Renomeado para \"notas.txt\".".to_string();
        undo::arrived(s, undo::Answer::Did { record: Some(record), reload: Vec::new(), result: Ok(said.clone()) });
        // Said at once, as the one frame drawn may come before `poll` reads the inbox.
        s.status = said;
    }),
    // A 3-toast stack paused at distinct remaining fractions (error, info, undoable rename).
    ("toasts", |s| {
        let dir = std::env::temp_dir().join("openexplorer-toasts-scene");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("notas.txt"), "txt");
        switch(s, 0, Location::Local(dir.clone()));
        let steps = vec![undo::Step::Move { from: dir.join("notas.txt"), to: dir.join("nota.txt") }];
        let record = undo::Record { what: "renomear “nota.txt” para “notas.txt”".into(), steps, reload: vec![Location::Local(dir)] };
        let said = "Renomeado para \"notas.txt\".".to_string();
        undo::arrived(s, undo::Answer::Did { record: Some(record), reload: Vec::new(), result: Ok(said.clone()) });
        let now = s.now;
        s.notices.push_scene_paused("Falha no SFTP: nas.local recusou a conexão.".into(), true, crate::runtime::NOTICE_SECS, 1.6, now);
        s.notices.push_scene_paused("4 arquivos movidos para Projetos.".into(), false, crate::runtime::NOTICE_SECS, 3.0, now);
        s.notices.push_scene_paused(said.clone(), false, crate::runtime::NOTICE_SECS, 4.3, now);
        s.status = said.clone();
        s.status_seen = said;
    }),
    // This computer's own shared folders (as the network shows them) and WSL's
    // distributions, read only.
    ("network", |s| {
        switch(s, 0, Location::Local(network::server_path("localhost")));
        switch(s, 1, Location::Local(network::server_path(network::WSL)));
    }),
    // A WebDAV server on this computer (`rclone serve webdav` on 127.0.0.1:28095, no
    // login) in the left pane, its tree open; nothing is saved to the user's list.
    ("server", |s| server_scene(s, None)),
    // The same server searched for "praia".
    ("server-search", |s| server_scene(s, Some("praia"))),
    // Encrypted folders, on a made-up account: its folder holding one, selected.
    ("crypt-list", |s| {
        crypt_scene(s, true);
        s.panes[0].selected = ["Private".to_string()].into();
    }),
    // The menu over the folder's empty space, with Nova pasta criptografada.
    ("crypt-menu", |s| {
        crypt_scene(s, false);
        s.menu = Some((0, rune::PointerPress { x: 640.0, y: 260.0 }));
    }),
    // The menu on a plain folder: Abrir como pasta criptografada.
    ("crypt-open-as", |s| {
        crypt_scene(s, false);
        s.panes[0].selected = ["Work".to_string()].into();
        s.menu = Some((0, rune::PointerPress { x: 400.0, y: 240.0 }));
    }),
    // Nova pasta criptografada, typed in; then with the passwords told apart.
    ("crypt-create", |s| crypt_create_scene(s, ["correct horse", "correct horse"])),
    ("crypt-mismatch", |s| {
        crypt_create_scene(s, ["correct horse", "correct hors"]);
        encrypted::submit_create(s);
    }),
    // Inside the encrypted folder: its padlock in the path, the tab and the tree.
    ("crypt-inside", |s| {
        let private = crypt_scene(s, true);
        let top = servers::folder(&private, Vec::new());
        let ago = |days: u64| Some(SystemTime::now() - std::time::Duration::from_secs(days * 86_400));
        let e = |name: &str, size: Option<u64>| Entry { id: name.into(), name: name.into(), is_dir: size.is_none(), size, modified: ago(1), target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[0].go(top.clone());
        s.panes[0].set_entries(Ok(vec![e("Taxes", None), e("Passport.pdf", Some(2_516_582)), e("ID card.jpg", Some(901_120))]));
        tree::stage_server(s, 0, &top, &["Taxes"]);
    }),
    // Going in without its password: Open "Private"; then a wrong one typed.
    ("crypt-unlock", crypt_unlock_scene),
    ("crypt-wrong", |s| {
        crypt_unlock_scene(s);
        if let Some(actions::Dialog::Unlock(u)) = &mut s.dialog {
            u.password = rune::TextEdit::new("hunter22").secure();
            u.checking = Some(7);
        }
        encrypted::arrived(s, encrypted::Answer::Checked { attempt: 7, result: Err(t!("remote.crypt_wrong_password").into()) });
    }),
    // An empty one: nothing to check the password against, so it's asked again.
    ("crypt-empty", |s| {
        crypt_unlock_scene(s);
        if let Some(actions::Dialog::Unlock(u)) = &mut s.dialog {
            u.password = rune::TextEdit::new("hunter22").secure();
            u.checking = Some(7);
        }
        encrypted::arrived(s, encrypted::Answer::Checked { attempt: 7, result: Ok(true) });
    }),
    // Today's Nova pasta there.
    ("crypt-new-folder", |s| {
        crypt_scene(s, false);
        s.name_edit = rune::TextEdit::new("Private");
        s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc: s.panes[0].loc.clone(), error: None });
    }),
    // The tree's menu on the account.
    ("crypt-tree-menu", |s| {
        crypt_scene(s, false);
        if let Some(node) = tree::node_of(s, &s.panes[0].loc.clone()) {
            s.tree_menu = Some((0, node, true, false, rune::PointerPress { x: 120.0, y: 170.0 }));
        }
    }),
    // That server in the left pane and, in the right, a scratch folder in %TEMP% holding
    // one small file: for trying an upload and a download headless.
    ("transfer", |s| {
        let dir = std::env::temp_dir().join("openexplorer-transfer-scene");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("enviar.txt"), "Um arquivo pequeno para enviar ao servidor.\n");
        server_scene(s, None);
        switch(s, 1, Location::Local(dir));
    }),
    // The view popover of the first pane, open on Details, both panes on the simulated
    // drive (never the user's Desktop).
    ("view-menu", |s| {
        view_scene(s, model::ViewMode::Details);
        s.view_mode_menu = Some(0);
    }),
    // The same on Grid at its middle size.
    ("view-menu-grid", |s| {
        view_scene(s, model::ViewMode::Grid(2));
        s.view_mode_menu = Some(0);
    }),
    // Grid's in-between sizes, closed.
    ("view-grid-1", |s| view_scene(s, model::ViewMode::Grid(1))),
    ("view-grid-3", |s| view_scene(s, model::ViewMode::Grid(3))),
    // Cards at their smallest, middle and largest sizes, and the popover open on them.
    ("view-cards-0", |s| view_scene(s, model::ViewMode::Cards(0))),
    ("view-cards-2", |s| view_scene(s, model::ViewMode::Cards(2))),
    ("view-cards-4", |s| view_scene(s, model::ViewMode::Cards(4))),
    ("view-menu-cards", |s| {
        view_scene(s, model::ViewMode::Cards(2));
        s.view_mode_menu = Some(0);
    }),
    // File extensions off: the popover open over Details, and Cards closed.
    ("view-menu-no-ext", |s| {
        view_scene(s, model::ViewMode::Details);
        s.settings.show_extensions = false;
        s.view_mode_menu = Some(0);
    }),
    ("view-cards-no-ext", |s| {
        view_scene(s, model::ViewMode::Cards(2));
        s.settings.show_extensions = false;
    }),
    // Adaptive layout on: the photos in Grid, the top folder in Details, the popover open.
    ("view-menu-adaptive", |s| {
        view_scene(s, model::ViewMode::Details);
        s.settings.adaptive_layout = true;
        adapt_shown(s);
        s.view_mode_menu = Some(0);
    }),
    // The largest, Windows Explorer's Extra large icons, to compare the icons' art with.
    ("view-grid-4", |s| view_scene(s, model::ViewMode::Grid(4))),
    // Four panes, the popover open on a lower one: it has to fit under or over its button.
    ("view-menu-four", |s| {
        s.settings.pane_layout = settings::PaneLayout::Four;
        for p in 0..4 {
            switch(s, p, Location::Mock(vec!["Fotos".into()]));
        }
        switch(s, 2, Location::Mock(Vec::new()));
        s.view_mode_menu = Some(2);
    }),
    // Opções open on each sidebar tab.
    ("options", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))))),
    // Opções › Geral with Ao iniciar e fechar all on, over the sample tasks (never the
    // user's panes or accounts).
    ("options-startup", |s| {
        tasks_ui::scene_list(s);
        s.login_item = Some(rune::LoginItemStatus::Enabled);
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
    }),
    ("options-animations", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings))))),
    // With the language list open.
    ("options-language", |s| {
        let mut v = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
        v.language_open = true;
        s.dialog = Some(actions::Dialog::Options(Box::new(v)));
    }),
    ("options-search", |s| {
        let mut view = settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings);
        view.search = rune::TextEdit::new("zebra");
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    ("options-menu", |s| {
        let mut view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
        view.menu = Some("theme");
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    // Animações with the mouse wheel's choices open.
    ("options-wheel-menu", |s| {
        let mut view = settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings);
        view.menu = Some("wheel");
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    ("options-transfers", |s| {
        let mut view = settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings);
        view.at_end = true;
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    ("options-extractor", |s| {
        s.settings.archive_extractor = settings::ArchiveExtractor::Custom;
        s.settings.custom_extractor_path = r"C:\Tools\hatchzip-gui.exe".into();
        s.settings.custom_extractor_here_args = r#"--extract-here "{archive}""#.into();
        s.settings.custom_extractor_folder_args = r#"--extract-to "{archive}""#.into();
        let mut view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
        view.at_end = true;
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    ("options-context-menu", |s| {
        let view = settings::OptionsView::open(settings::OptionsTab::ContextMenu, &s.settings);
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    // Geral scrolled to its end with the extractor found by itself: its row in full.
    ("options-extractor-auto", |s| {
        s.settings.archive_extractor = settings::ArchiveExtractor::Auto;
        let mut view = settings::OptionsView::open(settings::OptionsTab::General, &s.settings);
        view.at_end = true;
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    // Scrolled to its switches, two of them off.
    ("options-context-menu-toggles", |s| {
        s.settings.context_menu.show_compare = false;
        s.settings.context_menu.show_terminal = false;
        let mut view = settings::OptionsView::open(settings::OptionsTab::ContextMenu, &s.settings);
        view.at_end = true;
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    ("options-context-menu-classic", |s| {
        s.settings.context_menu.style = settings::ContextMenuStyle::Classic;
        s.settings.context_menu.show_duplicate = false;
        s.settings.context_menu.show_sort = false;
        let view = settings::OptionsView::open(settings::OptionsTab::ContextMenu, &s.settings);
        s.dialog = Some(actions::Dialog::Options(Box::new(view)));
    }),
    ("options-experimental", |s| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Experimental, &s.settings))))),
    // Opções › Geral at its end, where Sobre holds Licenças de terceiros.
    ("options-about", |s| about_scene(s, false, false)),
    ("options-about-dark", |s| about_scene(s, false, true)),
    // Licenças de terceiros open over Opções.
    ("licenses", |s| about_scene(s, true, false)),
    ("licenses-dark", |s| about_scene(s, true, true)),
    // Sincronizar › Opções, its list of modes drawn as Opções' list of sections.
    ("sync-options", |s| {
        s.main_tab = MainTab::Sync;
        sync::open_options(s);
    }),
    ("sync-filter", |s| {
        s.main_tab = MainTab::Sync;
        sync::open_options(s);
        sync::open_filter(s);
    }),
    ("sync", |s| s.main_tab = MainTab::Sync),
    // Agendar, with sample tasks only (never the user's tasks.json): empty, with three
    // tasks, and the editor on each of its sections.
    ("tasks-empty", tasks_ui::scene_empty),
    ("tasks", tasks_ui::scene_list),
    ("tasks-delete", tasks_ui::scene_delete),
    ("tasks-menu", tasks_ui::scene_row_menu),
    ("tasks-running", tasks_ui::scene_running),
    // The toolbar's Agendar tab says a task runs.
    ("tasks-running-tab", tasks_ui::scene_running_tab),
    // A second copy of the app open: the other one runs the tasks.
    ("tasks-elsewhere", tasks_ui::scene_elsewhere),
    // A run with no window holds the lock and runs a task: Parar stays, the rest is read only.
    ("tasks-background", tasks_ui::scene_background),
    // A copy that registers its jobs: the tasks run even with the app closed.
    ("tasks-closed", tasks_ui::scene_closed),
    // The system's scheduler refused the tasks: they run only while the app is open.
    ("tasks-refused", tasks_ui::scene_refused),
    // tasks.json couldn't be read: where its copy is, and nothing saved.
    ("tasks-unreadable", tasks_ui::scene_unreadable),
    ("task-what", |s| tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::What)),
    ("task-what-sync", |s| tasks_ui::scene_editor(s, "sample-sync", tasks_ui::Section::What)),
    ("task-schedule", |s| tasks_ui::scene_editor(s, "sample-sync", tasks_ui::Section::Schedule)),
    ("task-schedule-menu", tasks_ui::scene_start_menu),
    ("task-schedule-monthly", tasks_ui::scene_monthly),
    // A task at sign-in: as a copy with no jobs runs it, and as one that registers them does.
    ("task-schedule-sign-in", |s| tasks_ui::scene_sign_in(s, false)),
    ("task-schedule-sign-in-closed", |s| tasks_ui::scene_sign_in(s, true)),
    ("task-log", |s| tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::Log)),
    ("task-log-tip", |s| {
        tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::Log);
        s.tasks.tip = Some(crate::tips::Tip::hovered("task-log-date"));
    }),
    ("task-status", |s| tasks_ui::scene_editor(s, "sample-copy", tasks_ui::Section::Status)),
    // A folder chosen on the left, and where to browse from open on the right.
    ("sync-browse-menu", |s| {
        s.main_tab = MainTab::Sync;
        s.sync.pairs[0].left = Some(sync::SyncLocation::Local(std::env::temp_dir()));
        s.sync.open_menu = Some(sync::ToolbarMenu::BrowseQuick(s.sync.pairs[0].id, sync::Side::Right));
    }),
    // Salvar sincronização.
    ("sync-save", |s| {
        s.main_tab = MainTab::Sync;
        sync::open_save(s);
    }),
    ("sync-compared", |s| {
        use sync::{CompareRow, RowStatus, SideMeta, SyncAction};
        s.main_tab = MainTab::Sync;
        let side = |i: usize| SideMeta {
            id: format!("IMG_{:04}.jpg", 2000 + i),
            size: Some(2_400_000 + 37_000 * i as u64),
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_780_000_000 + 3600 * i as u64)),
            md5: None,
            drive_file: None,
        };
        let rows = (0..40)
            .map(|i| {
                let action = [SyncAction::None, SyncAction::CopyRight, SyncAction::DeleteRight, SyncAction::None, SyncAction::CopyLeft][i % 5];
                CompareRow {
                    id: i,
                    pair_index: 0,
                    rel_path: format!("Celular/IMG_{:04}.jpg", 2000 + i),
                    is_dir: false,
                    left: (action != SyncAction::CopyLeft).then(|| side(i)),
                    right: (action != SyncAction::CopyRight).then(|| side(i)),
                    action,
                    enabled: action != SyncAction::None,
                    status: RowStatus::Pending,
                }
            })
            .collect();
        s.sync.set_rows(rows);
    }),
    ("sync-options-menu", |s| {
        s.main_tab = MainTab::Sync;
        sync::open_options(s);
        if let Some(actions::Dialog::SyncOptions(o)) = &mut s.dialog {
            o.draft.mode = sync::SyncMode::Custom;
            o.open_dropdown = Some(sync::OptionsDropdown::LeftOnly);
        }
    }),
    ("sync-actions-menu", |s| {
        s.main_tab = MainTab::Sync;
        s.sync.open_menu = Some(sync::ToolbarMenu::ActionFilter);
    }),
    // Opções › Cache with fixed sizes (not the real folders'), as measured, asking to
    // clear, and after a clear that left a file in use.
    ("options-cache", |s| cache_scene(s, |_| {})),
    ("options-cache-confirm", |s| {
        cache_scene(s, |p| p.confirming = true);
        if let Some(actions::Dialog::Options(v)) = &mut s.dialog {
            v.at_end = true;
        }
    }),
    ("options-cache-error", |s| {
        cache_scene(s, |p| {
            p.usage = Some(caches::Usage { drive: 0, mega: 48_211_968, dropbox: 0, b2: 0, onedrive: 0, box_cloud: 0, telegram: 0, s3: 0, seafile: 0 });
            p.error = Some(tr!("main.couldnt_delete_path_the_process", path = r"C:\Users\voce\AppData\Local\OpenExplorer\mega\3f9a0c1b.tree"));
        })
    }),
    ("options-logs", |s| {
        let mut v = settings::OptionsView::open(settings::OptionsTab::Logs, &s.settings);
        if v.log_lines.is_empty() {
            v.set_logs(
                vec![
                    "22:14:03.118 conta Google conectada: voce@gmail.com".into(),
                    "22:14:04.402 list root: 248 ms (42 itens)".into(),
                    "22:15:19.084 servidor salvo: Nextcloud (cloud.exemplo.com) (https://ana@cloud.exemplo.com)".into(),
                    "22:16:08.510 aviso: HTTP 429 recebido em files.get; tentativa 2 em 1,5 s".into(),
                    "22:16:40.911 operação: Enviado: 3 itens (Relatorio_Anual_2026_Final_Revisado_Cliente_Sul_v4.pdf).".into(),
                    "22:18:02.330 erro: 192.168.0.10 recusou o usuário ou a senha.".into(),
                ],
                612,
            );
        }
        s.dialog = Some(actions::Dialog::Options(Box::new(v)));
    }),
    ("options-plugins-installed", |s| plugins_options_scene(s, plugin_catalog::SubTab::Installed)),
    ("options-plugins-catalog", |s| plugins_options_scene(s, plugin_catalog::SubTab::Catalog)),
    ("options-plugins-permissions", plugins_permissions_scene),
    ("options-plugins-settings", plugins_settings_scene),
    // The address being edited, all selected.
    ("address", |s| actions::edit_address(s, 0)),
    // Drive names holding `/`, shown with `／` in the path bar, the list and the rename
    // field, without a network.
    ("slash", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Séries/Filmes".into())] });
        let mut entries = view_sample();
        entries[0].name = "tes/test".into();
        entries[1].name = "Fotos 2024/25.pdf".into();
        // Renomear open on the second one, as F2 opens it.
        let renamed = entries[1].clone();
        s.panes[1].set_entries(Ok(entries));
        s.panes[1].selected = [renamed.id.clone()].into();
        s.name_edit = actions::name_field(&renamed);
        s.renaming = Some((1, renamed));
    }),
    // The path bar's menu over a Drive folder (with Copiar link do Drive), without a
    // network.
    ("address-menu", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Projetos".into())] });
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.address_menu = Some((1, rune::PointerPress { x: 820.0, y: 92.0 }));
    }),
    // The address field's own right-click menu while it is edited, nothing selected.
    ("address-field-menu", |s| {
        let mut edit = rune::TextEdit::new(r"C:\Windows\Fonts");
        edit.focused = true;
        s.address[1] = Some(edit);
        s.active = 1;
        s.address_field_menu = Some((1, rune::PointerPress { x: 900.0, y: 92.0 }));
    }),
    // A search of the computer with results, a disk still being read; and one without
    // the service installed.
    ("found", |s| found_scene(s, true)),
    // The same, with the experimental highlighter on its matches.
    ("found-marker", |s| {
        s.settings.search_marker = true;
        found_scene(s, true);
    }),
    ("found-missing", |s| found_scene(s, false)),
    // The Acrylic background where the system draws none (a headless run): Rune's
    // near-opaque neutral tint shows around the panes and through the folder trees.
    ("acrylic", |s| s.acrylic = true),
    // An upload whose names are taken in the Drive folder: all at once, or the second
    // of three asked on its own.
    ("clash", |s| clash_scene(s, true)),
    ("clash-each", |s| clash_scene(s, false)),
    ("edited-copy", |s| edited_scene(s, false)),
    ("edited-copy-both", |s| edited_scene(s, true)),
    // The transfer queue with a row in each state.
    ("copying", |s| {
        use transfers::{End, Op};
        let from = |name: &str| End::local(&PathBuf::from(r"D:\Desenhos").join(name));
        let drive = Location::drive("voce@gmail.com", Space::MyDrive);
        let rows = [
            (Op::Copy, from("Episódio 05.mkv"), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos"))),
            (Op::Copy, from("Episódio 06.mkv"), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos"))),
            (Op::Move, End::drive(&drive, Some("Relatório.pdf")), End::drive(&drive, None)),
            (Op::Copy, from("Episódio 07.mkv"), End::local(&PathBuf::from(r"E:\"))),
            (Op::Download, End::drive(&drive, Some("Fotos 2026")), End::local(&PathBuf::from(r"C:\Users\voce\Downloads"))),
        ];
        for (op, a, b) in rows {
            std::mem::forget(transfers::queue(&mut s.transfers, None, op, [(a, b)]));
        }
        let p = |i: usize| s.transfers[i].progress.clone();
        p(0).size(2_858_000_000);
        p(0).begin();
        p(0).add_bytes(54_760_000);
        p(1).size(1_240_000_000);
        p(2).cancel();
        p(2).end(Err(ops::CANCELLED.into()));
        p(3).size(900_000_000);
        p(3).begin();
        p(3).end(Err("Copiar \"Episódio 07.mkv\": Não há espaço suficiente no disco.".into()));
        p(4).add_items(120);
        p(4).size(640_000_000);
        p(4).begin();
        p(4).add_bytes(212_000_000);
        for _ in 0..37 {
            p(4).item_done();
        }
    }),
    // The transfer queue showing offline-paused and manually paused rows alongside active ones.
    ("queue-paused", |s| {
        use transfers::{End, Op};
        let from = |name: &str| End::local(&PathBuf::from(r"D:\Desenhos").join(name));
        let drive = Location::drive("voce@gmail.com", Space::MyDrive);
        let rows = [
            (Op::Copy, from("Episódio 05.mkv"), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos"))),
            (Op::Copy, from("Episódio 06.mkv"), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos"))),
            (Op::Download, End::drive(&drive, Some("Backup 2026.zip")), End::local(&PathBuf::from(r"C:\Users\voce\Downloads"))),
            (Op::Upload, from("Relatório final.pdf"), End::drive(&drive, None)),
            (Op::Copy, from("Episódio 07.mkv"), End::local(&PathBuf::from(r"E:\"))),
            (Op::Download, End::drive(&drive, Some("Contrato.pdf")), End::local(&PathBuf::from(r"C:\Users\voce\Downloads"))),
        ];
        for (op, a, b) in rows {
            std::mem::forget(transfers::queue(&mut s.transfers, None, op, [(a, b)]));
        }
        let p = |i: usize| s.transfers[i].progress.clone();
        p(0).size(2_858_000_000);
        p(0).begin();
        p(0).add_bytes(540_000_000);
        p(1).size(1_240_000_000);
        p(2).size(1_900_000_000);
        p(2).begin();
        p(2).add_bytes(620_000_000);
        p(2).pause_offline();
        p(3).size(120_000_000);
        p(3).begin();
        p(3).add_bytes(45_000_000);
        p(3).pause_manual();
        p(4).size(900_000_000);
        p(4).begin();
        p(4).end(Err("Copiar \"Episódio 07.mkv\": Não há espaço suficiente no disco.".into()));
        p(5).size(14_000_000);
        p(5).begin();
        p(5).end(Ok(()));
    }),
    // The right-click menu on an item of a Drive folder, without a network.
    ("menu-item", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
        s.panes[1].set_entries(Ok(view_sample()));
        s.panes[1].selected = ["f2".to_string()].into();
        s.menu = Some((1, rune::PointerPress { x: 900.0, y: 160.0 }));
    }),
    // The right-click menu over a folder's empty space.
    ("menu-folder", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
        s.panes[1].set_entries(Ok(view_sample()));
        s.menu = Some((1, rune::PointerPress { x: 900.0, y: 160.0 }));
    }),
    // Lixeira of an account with its menu open on an item, without a network.
    ("trash", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::Trash));
        s.panes[1].set_entries(Ok(view_sample()));
        s.panes[1].selected = ["f2".to_string()].into();
        s.menu = Some((1, rune::PointerPress { x: 900.0, y: 200.0 }));
    }),
    // Excluir permanentemente asking to confirm.
    ("purge", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::Trash));
        s.panes[1].set_entries(Ok(view_sample()));
        s.panes[1].selected = ["f2".to_string(), "f3".to_string()].into();
        actions::ask_delete(s, 1);
    }),
    // Esvaziar lixeira asking to confirm.
    ("empty-trash", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::Trash));
        s.panes[1].set_entries(Ok(view_sample()));
        actions::ask_empty_trash(s, 1);
    }),
    // Com estrela with the menu on a starred file, and the views in the tree.
    ("starred", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::Starred));
        s.panes[1].set_entries(Ok(view_sample().into_iter().map(|e| Entry { starred: true, ..e }).collect()));
        s.panes[1].selected = ["f3".to_string()].into();
        s.menu = Some((1, rune::PointerPress { x: 900.0, y: 200.0 }));
    }),
    // An account's storage in its status bar, without a network.
    ("quota", |s| {
        s.accounts.push(default_account());
        s.quotas.insert("voce@gmail.com".into(), scene_quota(Some(16_106_127_360), 2_898_000_000, 2_100_000_000, 12_000_000 ));
        s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
    }),
    // A MEGA account's Cloud Drive with its storage, without a network.
    ("mega", |s| {
        let sv = openexplorer_remote::Server::mega("voce@exemplo.com");
        s.servers.list.push(sv.clone());
        s.servers.mega_quotas.insert(sv.id.clone(), Some(openexplorer_mega::Quota { total: 21_474_836_480, used: 5_798_205_849, in_rubbish: 1_073_741_824 }));
        s.panes[1].go(mega::cloud(&sv));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.active = 1;
    }),
    // Adding a MEGA account that asks for its two-factor code.
    // A Dropbox account's top with its storage, without a network.
    ("dropbox", |s| {
        let sv = openexplorer_remote::Server::dropbox("voce@exemplo.com");
        s.servers.list.push(sv.clone());
        s.servers.dropbox_quotas.insert(sv.id.clone(), Some(openexplorer_dropbox::Quota { used: 1_288_490_189, total: 2_199_023_255_552, team: false }));
        s.panes[1].go(dropbox::top(&sv));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.active = 1;
    }),
    // A Dropbox folder's deleted items, two ticked.
    ("dropbox-deleted", |s| {
        let sv = openexplorer_remote::Server::dropbox("voce@exemplo.com");
        s.servers.list.push(sv.clone());
        s.panes[1].go(servers::folder(&sv, vec!["Documentos".into()]));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.active = 1;
        let d = |name: &str, dir, size, when| openexplorer_dropbox::Deleted { name: name.into(), path: format!("/Documentos/{name}"), dir, rev: None, size, when };
        let items = vec![
            d("Relatório final.docx", Some(false), Some(48_213), Some(1_763_560_800)),
            d("orçamento 2026.xlsx", Some(false), Some(12_904), Some(1_763_474_400)),
            d("Fotos da viagem", Some(true), None, None),
            d("rascunho.txt", None, None, None),
        ];
        s.dialog = Some(actions::Dialog::DropboxDeleted(Box::new(dropbox::DeletedView { server: sv, path: "/Documentos".into(), place: "Documentos".into(), picked: vec![true, false, true, false], items: Some(Ok(items)) })));
    }),
    // A B2 key's bucket, without a network.
    ("b2", |s| {
        let sv = openexplorer_remote::Server::b2("0051a2b3c4d5e6f0000000001", "B2 · fotos-familia");
        s.servers.list.push(sv.clone());
        s.panes[1].go(servers::folder(&sv, vec!["fotos-familia".into()]));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.active = 1;
    }),
    // A B2 bucket's unfinished uploads, without a network.
    ("b2-unfinished", b2::unfinished_scene),
    // A Telegram account's channel as folders, without a network.
    ("telegram", |s| {
        let sv = openexplorer_remote::Server::telegram(123456789, "Você");
        s.servers.list.push(sv.clone());
        s.panes[1].go(servers::folder(&sv, vec!["Documentos".into()]));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.active = 1;
    }),
    // A OneDrive account's files with its storage, without a network.
    ("onedrive", |s| {
        let sv = openexplorer_remote::Server::onedrive("b!exemplo", "voce@exemplo.com");
        s.servers.list.push(sv.clone());
        s.servers.onedrive.quotas.insert(sv.id.clone(), Some(openexplorer_onedrive::Quota { total: 1_099_511_627_776, used: 214_748_364_800, remaining: 884_763_262_976, deleted: 1_073_741_824, state: "normal".into() }));
        s.panes[1].go(onedrive::files(&sv));
        s.panes[1].set_entries(Ok(MockDrive::new().list(&["Documentos".into()])));
        s.active = 1;
    }),
    // A work OneDrive account's Lixeira, with where each item came from, without a network.
    ("onedrive-bin", |s| onedrive::scene_bin(s, true)),
    // The same Lixeira before SharePoint's permission is granted.
    ("onedrive-bin-consent", |s| onedrive::scene_bin(s, false)),
    // The question Copiar link asks on a OneDrive file with no link.
    ("onedrive-link", |s| {
        let sv = openexplorer_remote::Server::onedrive("b!exemplo", "voce@exemplo.com");
        if let Some(item) = MockDrive::new().list(&["Documentos".into()]).into_iter().find(|e| !e.is_dir) {
            s.dialog = Some(actions::Dialog::OneDriveLink(Box::new(onedrive::MakeLink { server: sv, path: "/Meus arquivos/x".into(), item })));
        }
    }),
    // Compartilhar on a file shared with a few people and the link, without a network.
    ("share", share_scene),
    // Compartilhar with a person's role menu open.
    ("share-menu", |s| {
        share_scene(s);
        if let Some(actions::Dialog::Share(sh)) = &mut s.dialog {
            sh.menu = Some("role-2".into());
        }
    }),
    // The question Copiar link asks on a private item.
    ("make-public", |s| {
        let item = MockDrive::new().list(&["Documentos".into()]).into_iter().find(|e| !e.is_dir);
        if let Some(item) = item {
            s.dialog = Some(actions::Dialog::MakePublic(Box::new(sharing::MakePublic { email: "voce@gmail.com".into(), item, link: None })));
        }
    }),
    // The shared drives list of an account, without a network.
    ("shared", |s| {
        s.accounts.push(default_account());
        s.panes[1].go(Location::drive("voce@gmail.com", Space::SharedDrives));
        let d = |id: &str, name: &str| Entry { id: id.into(), name: name.into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
        s.panes[1].set_entries(Ok(vec![d("0AAa", "Equipe de design"), d("0AAb", "Financeiro"), d("0AAc", "Projetos 2026")]));
    }),
    ("accounts-hub", accounts_hub_scene),
    ("drives", drives_scene),
    ("drives-ring", drives_ring_scene),
    // The README's screenshots (`showcase`).
    ("readme-main", showcase::main_scene),
    ("readme-conflict", showcase::conflict_scene),
    ("readme-search", showcase::search_scene),
    ("accounts-hub-empty", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.main_tab = MainTab::Accounts;
    }),
    ("accounts-hub-light", |s| {
        accounts_hub_scene(s);
        s.settings.theme = settings::Theme::Light;
    }),
    ("update-available", |s| {
        s.updater.support = Ok(updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") });
        s.updater.release = Some(updater::Release {
            version: "0.5.0".into(),
            url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
            notes: updater::release_notes(SCENE_RELEASE_BODY),
            asset_name: "OpenExplorer-0.5.0-windows-x64-setup.exe".into(),
            download_url: "https://example.invalid/setup.exe".into(),
            size: 18_400_000,
            sha256: None,
            signed: None,
            delta: None,
        });
        s.updater.download = updater::DownloadState::Idle;
        s.dialog = Some(actions::Dialog::Update);
    }),
    ("update-downloading", |s| {
        s.updater.support = Ok(updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") });
        s.updater.release = Some(updater::Release {
            version: "0.5.0".into(),
            url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
            notes: String::new(),
            asset_name: "OpenExplorer-0.5.0-windows-x64-setup.exe".into(),
            download_url: "https://example.invalid/setup.exe".into(),
            size: 18_400_000,
            sha256: None,
            signed: None,
            delta: None,
        });
        s.updater.download = updater::DownloadState::Downloading { received: 11_200_000, total: 18_400_000 };
        s.dialog = Some(actions::Dialog::Update);
    }),
    // Nova pasta, with a name that is taken; Propriedades of a file; Fechar o Open
    // Explorer? with a copy under way.
    ("new-folder", |s| {
        s.name_edit = rune::TextEdit::new("Documentos");
        s.dialog = Some(actions::Dialog::NewFolder { pane: 0, loc: s.panes[0].loc.clone(), error: Some("Já existe um item chamado \"Documentos\" aqui.".into()) });
    }),
    ("properties", |s| {
        let loc = s.panes[0].loc.clone();
        let item = s.panes[0].entries.iter().find(|e| !e.is_dir).or(s.panes[0].entries.first()).cloned();
        if let Some(item) = item {
            actions::properties_of(s, 0, loc, vec![item]);
        }
    }),
    ("quit", |s| {
        use transfers::{End, Op};
        let batch = transfers::queue(&mut s.transfers, None, Op::Copy, [(End::local(&PathBuf::from(r"D:\Desenhos\Episódio 05.mkv")), End::local(&PathBuf::from(r"C:\Users\voce\Vídeos")))]);
        // The copy stays under way while the scene shows.
        std::mem::forget(batch);
        s.quit_asked = true;
    }),
    // Remover conta on a Google Drive account.
    ("remove-account", |s| {
        s.dialog = Some(actions::Dialog::RemoveAccount { target: actions::AccountTarget::GoogleDrive("voce@gmail.com".into()), provider: "Google Drive".into(), who: "voce@gmail.com".into() });
    }),
    ("seafile-unlock", seafile::unlock_scene),
    // The image preview (Space on an image) on a folder of images in %TEMP%: a landscape
    // and the app's icon, a picture this build can't decode, and a text file (which the
    // arrows reach too, so the counter says 4).
    ("image-preview", preview_scene),
    // An image this build can't decode: no preview, and a way to open it.
    ("image-preview-fallback", |s| {
        let e = |name: &str, size: u64| Entry { size: Some(size), modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_000_000)), ..preview_entry(name) };
        let list = vec![e("IMG_2041.DNG", 3_250_000), e("IMG_2042.jpg", 2_900_000), e("notas.txt", 3_100)];
        mock_scene(s, list, "IMG_2041.DNG");
    }),
    // A README in the preview, formatted, at reading width (`setup` reads it).
    ("text-preview-markdown", |s| text_preview_scene(s, "README.md")),
    // The same at full width, as the header's button turns it.
    ("text-preview-markdown-wide", |s| {
        text_preview_scene(s, "README.md");
        preview::toggle_width(s);
    }),
    // The README in the dark theme.
    ("text-preview-markdown-dark", |s| {
        text_preview_scene(s, "README.md");
        s.settings.theme = settings::Theme::Dark;
    }),
    // A Markdown file with a Mermaid diagram, a wide table and a link inside inline code.
    ("text-preview-markdown-rich", |s| text_preview_scene(s, "Arquitetura.md")),
    // A Markdown file with sandboxed WebAssembly LaTeX math fences and inline math.
    ("text-preview-markdown-math", |s| text_preview_scene(s, "Formulas.md")),
    ("text-preview-markdown-math-dark", |s| {
        text_preview_scene(s, "Formulas.md");
        s.settings.theme = settings::Theme::Dark;
    }),
    // FindBar open over code, Markdown and PDF previews.
    ("text-preview-find-code", |s| {
        text_preview_scene(s, "budget.rs");
        preview::scene_open_find(s, "line", false, false);
    }),
    ("text-preview-find-code-dark", |s| {
        text_preview_scene(s, "budget.rs");
        s.settings.theme = settings::Theme::Dark;
        preview::scene_open_find(s, "line", false, false);
    }),
    ("text-preview-find-markdown", |s| {
        text_preview_scene(s, "README.md");
        preview::scene_open_find(s, "orçamento", false, false);
    }),
    ("pdf-preview-find", |s| {
        text_preview_scene(s, "Manual do usuário.pdf");
        preview::scene_open_find(s, "capítulo", false, false);
    }),
    // Meeting notes in the preview: numbered lines wrapped at reading width.
    ("text-preview-plain", |s| text_preview_scene(s, "notas da reunião.txt")),
    // A Rust file in the preview: coloured, numbered, full width.
    ("text-preview-code", |s| text_preview_scene(s, "budget.rs")),
    // A 12-page manual in the preview: its pages at 91%, under each other (`setup`
    // reads it and draws the pages in view).
    ("pdf-preview", |s| text_preview_scene(s, "Manual do usuário.pdf")),
    // The same, its pages as wide as the room between the arrows (the header's button).
    ("pdf-preview-wide", |s| {
        text_preview_scene(s, "Manual do usuário.pdf");
        preview::toggle_width(s);
    }),
    // The manual at 200%, wider than the window, scrolled sideways to its right end:
    // the pages' bars on strips of their own, 4 points off the pages.
    ("pdf-preview-zoomed", |s| {
        text_preview_scene(s, "Manual do usuário.pdf");
        preview::pdf_scene_zoom(s, 200);
    }),
    // The manual in the dark theme: the pages stay white.
    ("pdf-preview-dark", |s| {
        text_preview_scene(s, "Manual do usuário.pdf");
        s.settings.theme = settings::Theme::Dark;
    }),
    // A PDF that needs a password: no preview, and why.
    ("pdf-preview-password", |s| text_preview_scene(s, "Contrato assinado.pdf")),
    // A 2-second video in the preview, playing (`setup` opens it): the counter says 4.
    ("video-preview", |s| media_preview_scene(s, "visita à obra.mp4")),
    // The same video with the timeline hover/scrub thumbnail popover active.
    ("video-preview-scrub", |s| {
        media_preview_scene(s, "visita à obra.mp4");
        preview::set_scene_scrub(s, 0.5);
    }),
    // A 2-second modulated audio clip in the preview with waveform.
    ("audio-preview", |s| media_preview_scene(s, "gravação da reunião.wav")),
    // Properties › Details for a local video showing probed media metadata.
    ("properties-media", properties_media_scene),
    // A video in a cloud too large to read into memory: no preview, and why.
    ("video-preview-cloud-too-large", |s| {
        let e = |name: &str, size: u64| Entry { size: Some(size), modified: Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_762_000_000)), ..preview_entry(name) };
        let list = vec![e("visita à obra.mp4", 412_000_000), e("gravação da reunião.wav", 2_100_000), e("notas.txt", 3_100)];
        mock_scene(s, list, "visita à obra.mp4");
    }),
    // A picture on its way: the simulated drive reads none, so it stays loading.
    ("image-preview-loading", |s| {
        let list = ["fachada_render_final.png", "planta_baixa.png", "notas.txt"].map(preview_entry).to_vec();
        mock_scene(s, list, "fachada_render_final.png");
    }),
    ("update-ready", |s| {
        s.updater.support = Ok(updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") });
        s.updater.release = Some(updater::Release {
            version: "0.5.0".into(),
            url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
            notes: "- Atualização integrada no aplicativo\n- Melhorias de desempenho na listagem".into(),
            asset_name: "OpenExplorer-0.5.0-windows-x64-setup.exe".into(),
            download_url: "https://example.invalid/setup.exe".into(),
            size: 18_400_000,
            sha256: None,
            signed: None,
            delta: None,
        });
        s.updater.download = updater::DownloadState::Ready(updater::Staged {
            version: "0.5.0".into(),
            file_path: PathBuf::from("staged.exe"),
            sha256: "0".repeat(64),
            install_kind: updater::InstallKind::WindowsInstalled { install_dir: PathBuf::from(r"C:\Program Files\OpenExplorer") },
            release_url: "https://github.com/orezraey/OpenExplorer/releases/tag/v0.5.0".into(),
            signed: Default::default(),
        });
        s.dialog = Some(actions::Dialog::Update);
    }),
    ("plugins-games", plugins_games_scene),
    ("plugins-media-organizer", plugins_media_organizer_scene),
    ("plugins-flatten-confirm", plugins_flatten_confirm_scene),
    ("plugins-transfer-confirm", plugins_transfer_confirm_scene),
    ("grid-medium", |s| grid_scene(s, model::ViewMode::Grid(0))),
    ("grid-large", |s| grid_scene(s, model::ViewMode::Grid(2))),
    ("preview-svg-text", preview_svg_text_scene),
    ("compare-images", |s| compare_images_scene(s, false)),
    ("compare-images-swipe", |s| compare_images_scene(s, true)),
    ("compare-images-zoomed", compare_images_zoomed_scene),
    ("compare-text", compare_text_scene),
    ("clash-compare", clash_compare_scene),
    ("tree-bookmarks", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.bookmarks = Default::default();
        s.missing_bookmarks.clear();
        let synth_projects = if cfg!(windows) {
            PathBuf::from(r"D:\Projects\OpenExplorer")
        } else {
            PathBuf::from("/srv/projects/OpenExplorer")
        };
        let synth_archive = if cfg!(windows) {
            PathBuf::from(r"E:\Archives\2025")
        } else {
            PathBuf::from("/srv/archives/2025")
        };
        let synth_desktop = if cfg!(windows) {
            PathBuf::from(r"D:\Desktop")
        } else {
            PathBuf::from("/srv/desktop")
        };
        let synth_drive = if cfg!(windows) {
            PathBuf::from(r"D:\")
        } else {
            PathBuf::from("/srv")
        };
        s.places = places::Places {
            desktop: Some((synth_desktop, "Desktop".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: Vec::new(),
            wsl: Vec::new(),
        };
        s.local_drives = vec![(synth_drive, model::DriveKind::Fixed)];
        s.accounts = vec![default_account()];
        let file_entry = |name: &str, mime: Option<&str>| Entry {
            id: name.into(),
            name: name.into(),
            is_dir: false,
            size: Some(4096),
            modified: None,
            target: None,
            mime: mime.map(str::to_string),
            md5: None,
            starred: false,
            drive_origin: None,
        };
        let dir_entry = |name: &str| Entry {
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
        actions::pin_folder(s, &Location::Local(synth_projects.clone()));
        actions::pin_folder(
            s,
            &Location::Drive {
                email: "voce@gmail.com".into(),
                space: Space::MyDrive,
                path: vec![("f-shared".into(), "Shared Assets".into())],
            },
        );
        if let tree_bookmarks::PinOutcome::Pinned(offline_id) = s.bookmarks.pin(
            "Offline Archive".into(),
            tree_bookmarks::BookmarkLocation::Local { path: synth_archive.clone() },
            100,
        ) {
            s.missing_bookmarks.insert(offline_id);
        }
        let loc = Location::Local(synth_projects);
        actions::record_recent_entry(s, &loc, &file_entry("notes.txt", Some("text/plain")));
        actions::record_recent_entry(s, &loc, &file_entry("release.zip", Some("application/zip")));
        actions::record_recent_entry(s, &loc, &file_entry("budget.xlsx", None));
        actions::record_recent_entry(s, &loc, &file_entry("Report Q4.pdf", Some("application/pdf")));
        let missing_rec = s.bookmarks.record_recent(
            "missing-draft.docx".into(),
            tree_bookmarks::BookmarkLocation::Local { path: synth_archive.join("missing-draft.docx") },
            None,
            Some(1024),
            200,
        );
        s.missing_bookmarks.insert(missing_rec);
        s.bookmarks.set_pinned_collapsed(false);
        s.bookmarks.set_recent_collapsed(false);
        s.panes[0].go(loc);
        s.panes[0].set_entries(Ok(vec![
            dir_entry("Photos"),
            dir_entry("Docs"),
            file_entry("Report Q4.pdf", Some("application/pdf")),
            file_entry("budget.xlsx", None),
            file_entry("notes.txt", Some("text/plain")),
            file_entry("release.zip", Some("application/zip")),
        ]));
        s.panes[1].go(Location::drive("voce@gmail.com", Space::MyDrive));
        s.panes[1].set_entries(Ok(vec![dir_entry("Shared Assets")]));
        s.tree.version += 1;
    }),
    ("sidebar-customize", |s| {
        crate::showcase::main_scene(s);
        let proj = PathBuf::from(t!("showcase.d_projects_garden_house").to_string());
        actions::pin_folder(s, &Location::Local(proj));
        s.settings.sidebar.cloud_account_bars = false;
        s.sidebar_customize = Some(crate::sidebar::CustomizePanel::initial(0, [214.0, 148.0]));
        s.tree.version += 1;
    }),
    ("sidebar-local-only-bars", |s| {
        crate::showcase::main_scene(s);
        s.settings.sidebar.local_drive_bars = true;
        s.settings.sidebar.cloud_account_bars = false;
        s.tree.open[0].insert(tree::NodeId::CloudsGroup);
        s.tree.version += 1;
    }),
    ("new-file-dialog", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.bookmarks = Default::default();
        s.missing_bookmarks.clear();
        let root = std::env::temp_dir().join("openexplorer-scene-new-file");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Desktop")).unwrap();
        std::fs::create_dir_all(root.join("Workspace")).unwrap();
        std::fs::write(root.join("Workspace/notes.txt"), b"hello").unwrap();
        s.places = places::Places {
            desktop: Some((root.join("Desktop"), "Desktop".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: Vec::new(),
            wsl: Vec::new(),
        };
        s.local_drives = vec![(root.clone(), model::DriveKind::Fixed)];
        let loc = Location::Local(root.join("Workspace"));
        s.panes[0].go(loc.clone());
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
        s.panes[1].go(loc);
        s.panes[1].set_entries(Ok(Vec::new()));
        actions::ask_new_file(s, 0, &mut Tx::default());
        s.name_edit = rune::TextEdit::new("readme.md");
        s.tree.version += 1;
    }),
    ("context-archive", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.bookmarks = Default::default();
        s.missing_bookmarks.clear();
        let root = std::env::temp_dir().join("openexplorer-scene-context-archive");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Desktop")).unwrap();
        let work = root.join("Workspace");
        std::fs::create_dir_all(work.join("Assets")).unwrap();
        std::fs::write(work.join("release-bundle.zip"), b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        std::fs::write(work.join("notes.txt"), b"hello").unwrap();
        s.places = places::Places {
            desktop: Some((root.join("Desktop"), "Desktop".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: Vec::new(),
            wsl: Vec::new(),
        };
        s.local_drives = vec![(root, model::DriveKind::Fixed)];
        let loc = Location::Local(work);
        s.panes[0].go(loc.clone());
        s.panes[0].set_entries(Ok(vec![
            Entry { id: "Assets".into(), name: "Assets".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            Entry { id: "notes.txt".into(), name: "notes.txt".into(), is_dir: false, size: Some(5), modified: None, target: None, mime: Some("text/plain".into()), md5: None, starred: false, drive_origin: None },
            Entry { id: "release-bundle.zip".into(), name: "release-bundle.zip".into(), is_dir: false, size: Some(22), modified: None, target: None, mime: Some("application/zip".into()), md5: None, starred: false, drive_origin: None },
        ]));
        s.panes[0].selected = ["release-bundle.zip".to_string()].into();
        s.panes[0].cursor = Some("release-bundle.zip".to_string());
        s.panes[1].go(loc);
        s.panes[1].set_entries(Ok(Vec::new()));
        s.active = 0;
        actions::open_context_menu(s, 0, rune::PointerPress { x: 320.0, y: 150.0 });
        s.menu_extract_disabled_reason = None;
        s.tree.version += 1;
    }),
    ("context-archive-classic", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.bookmarks = Default::default();
        s.missing_bookmarks.clear();
        s.settings.context_menu.style = settings::ContextMenuStyle::Classic;
        let root = std::env::temp_dir().join("openexplorer-scene-context-archive-classic");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Desktop")).unwrap();
        let work = root.join("Workspace");
        std::fs::create_dir_all(work.join("Assets")).unwrap();
        std::fs::write(work.join("release-bundle.zip"), b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap();
        std::fs::write(work.join("notes.txt"), b"hello").unwrap();
        s.places = places::Places {
            desktop: Some((root.join("Desktop"), "Desktop".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: Vec::new(),
            wsl: Vec::new(),
        };
        s.local_drives = vec![(root, model::DriveKind::Fixed)];
        let loc = Location::Local(work);
        s.panes[0].go(loc.clone());
        s.panes[0].set_entries(Ok(vec![
            Entry { id: "Assets".into(), name: "Assets".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            Entry { id: "notes.txt".into(), name: "notes.txt".into(), is_dir: false, size: Some(5), modified: None, target: None, mime: Some("text/plain".into()), md5: None, starred: false, drive_origin: None },
            Entry { id: "release-bundle.zip".into(), name: "release-bundle.zip".into(), is_dir: false, size: Some(22), modified: None, target: None, mime: Some("application/zip".into()), md5: None, starred: false, drive_origin: None },
        ]));
        s.panes[0].selected = ["release-bundle.zip".to_string()].into();
        s.panes[0].cursor = Some("release-bundle.zip".to_string());
        s.panes[1].go(loc);
        s.panes[1].set_entries(Ok(Vec::new()));
        s.active = 0;
        actions::open_context_menu(s, 0, rune::PointerPress { x: 320.0, y: 150.0 });
        s.menu_extract_disabled_reason = None;
        s.tree.version += 1;
    }),
    ("context-empty", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.bookmarks = Default::default();
        s.missing_bookmarks.clear();
        s.shell_new_templates = vec![
            shell_new::fallback_text_template(t!("shell_new.text_document")),
            shell_new::NewTemplate {
                id: "mock:bmp".into(),
                label: "Bitmap Image".into(),
                ext: "bmp".into(),
                kind: shell_new::TemplateKind::NullFile,
                dont_rename: false,
            },
            shell_new::NewTemplate {
                id: "mock:zip".into(),
                label: "Compressed (zipped) Folder".into(),
                ext: "zip".into(),
                kind: shell_new::TemplateKind::Data(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec()),
                dont_rename: false,
            },
        ];
        let root = std::env::temp_dir().join("openexplorer-scene-context-empty");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Desktop")).unwrap();
        let work = root.join("Workspace");
        std::fs::create_dir_all(work.join("Docs")).unwrap();
        std::fs::write(work.join("notes.txt"), b"hello").unwrap();
        s.places = places::Places {
            desktop: Some((root.join("Desktop"), "Desktop".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: Vec::new(),
            wsl: Vec::new(),
        };
        s.local_drives = vec![(root, model::DriveKind::Fixed)];
        let loc = Location::Local(work);
        s.panes[0].go(loc.clone());
        s.panes[0].set_entries(Ok(vec![
            Entry { id: "Docs".into(), name: "Docs".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            Entry { id: "notes.txt".into(), name: "notes.txt".into(), is_dir: false, size: Some(5), modified: None, target: None, mime: Some("text/plain".into()), md5: None, starred: false, drive_origin: None },
        ]));
        s.panes[0].selected.clear();
        s.panes[1].go(loc);
        s.panes[1].set_entries(Ok(Vec::new()));
        s.active = 0;
        s.menu = Some((0, rune::PointerPress { x: 240.0, y: 170.0 }));
        s.menu_sub = Some(ContextSub::New);
        s.tree.version += 1;
    }),
    ("pane-command-bar", |s| {
        s.accounts.clear();
        s.servers.list.clear();
        s.bookmarks = Default::default();
        s.missing_bookmarks.clear();
        s.shell_new_templates = vec![
            shell_new::fallback_text_template(t!("shell_new.text_document")),
            shell_new::NewTemplate {
                id: "mock:bmp".into(),
                label: "Bitmap Image".into(),
                ext: "bmp".into(),
                kind: shell_new::TemplateKind::NullFile,
                dont_rename: false,
            },
            shell_new::NewTemplate {
                id: "mock:zip".into(),
                label: "Compressed (zipped) Folder".into(),
                ext: "zip".into(),
                kind: shell_new::TemplateKind::Data(b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec()),
                dont_rename: false,
            },
        ];
        let root = std::env::temp_dir().join("openexplorer-scene-pane-command-bar");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Desktop")).unwrap();
        let work = root.join("Workspace");
        std::fs::create_dir_all(work.join("Projects")).unwrap();
        std::fs::write(work.join("notes.txt"), b"hello").unwrap();
        std::fs::write(work.join("report.pdf"), b"%PDF-1.4").unwrap();
        s.places = places::Places {
            desktop: Some((root.join("Desktop"), "Desktop".into())),
            desktop_also: Vec::new(),
            documents: None,
            pictures: None,
            user: Vec::new(),
            wsl: Vec::new(),
        };
        s.local_drives = vec![(root, model::DriveKind::Fixed)];
        let loc = Location::Local(work);
        s.panes[0].go(loc.clone());
        s.panes[0].set_entries(Ok(vec![
            Entry { id: "Projects".into(), name: "Projects".into(), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            Entry { id: "notes.txt".into(), name: "notes.txt".into(), is_dir: false, size: Some(5), modified: None, target: None, mime: Some("text/plain".into()), md5: None, starred: false, drive_origin: None },
            Entry { id: "report.pdf".into(), name: "report.pdf".into(), is_dir: false, size: Some(8), modified: None, target: None, mime: Some("application/pdf".into()), md5: None, starred: false, drive_origin: None },
        ]));
        s.panes[0].selected = ["notes.txt".to_string()].into();
        s.panes[0].cursor = Some("notes.txt".to_string());
        s.panes[1].go(loc);
        s.panes[1].set_entries(Ok(Vec::new()));
        s.active = 0;
        s.tree.version += 1;
    }),
    // Inline expandable folders (Details tree) and orthogonal Miller side columns, mock-only.
    ("details-expanded", details_expanded_scene),
    ("details-expanded-popover", |s| {
        details_expanded_scene(s);
        s.view_mode_menu = Some(0);
    }),
    ("miller-columns", |s| miller_columns_scene(s, false)),
    ("miller-columns-dual-narrow", |s| miller_columns_scene(s, true)),
];

fn mock_item(name: &str, is_dir: bool, size: Option<u64>, days_ago: u64) -> Entry {
    let modified = Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_797_540_000 - days_ago * 86_400));
    Entry {
        id: name.into(),
        name: name.into(),
        is_dir,
        size: if is_dir { None } else { size },
        modified,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    }
}

fn details_expanded_scene(s: &mut State) {
    s.accounts.clear();
    s.servers.list.clear();
    s.bookmarks = Default::default();
    s.missing_bookmarks.clear();
    s.settings.pane_layout = settings::PaneLayout::Two;
    s.settings.expandable_folders = true;
    s.settings.show_hidden = true;
    s.show_tree = [false; layout::MAX_PANES];
    s.now = 1.0;

    let root0 = Location::Mock(vec!["Projetos".into(), "OpenExplorer".into()]);
    let p0 = &mut s.panes[0];
    p0.go(root0.clone());
    p0.view_mode = model::ViewMode::Details;
    p0.set_entries(Ok(vec![
        mock_item("crates", true, None, 0),
        mock_item("docs", true, None, 5),
        mock_item("README.md", false, Some(9_620), 2),
        mock_item("CHANGELOG.md", false, Some(14_200), 1),
    ]));

    let k_crates = "crates".to_string();
    let k_app = expand::child_key(&k_crates, "app");
    let k_src = expand::child_key(&k_app, "src");
    let k_ui = expand::child_key(&k_src, "ui");
    let k_list = expand::child_key(&k_ui, "list.rs");
    let k_cloud = expand::child_key(&k_crates, "Backup Drive");
    let k_empty = expand::child_key(&k_crates, "Vazia");

    for k in [&k_crates, &k_app, &k_src, &k_ui, &k_cloud, &k_empty] {
        p0.expand.expanded.insert(k.clone());
    }
    p0.expand.nodes.insert(
        k_crates.clone(),
        expand::ChildState::Ready {
            loc: Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "crates".into()]),
            entries: vec![
                mock_item("app", true, None, 0),
                mock_item("Backup Drive", true, None, 1),
                mock_item("Vazia", true, None, 3),
            ],
            folder_time: None,
        },
    );
    p0.expand.nodes.insert(
        k_app.clone(),
        expand::ChildState::Ready {
            loc: Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "crates".into(), "app".into()]),
            entries: vec![
                mock_item("src", true, None, 0),
                mock_item("Cargo.toml", false, Some(3_180), 2),
            ],
            folder_time: None,
        },
    );
    p0.expand.nodes.insert(
        k_src.clone(),
        expand::ChildState::Ready {
            loc: Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "crates".into(), "app".into(), "src".into()]),
            entries: vec![
                mock_item("ui", true, None, 0),
                mock_item("actions", true, None, 1),
            ],
            folder_time: None,
        },
    );
    p0.expand.nodes.insert(
        k_ui.clone(),
        expand::ChildState::Ready {
            loc: Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "crates".into(), "app".into(), "src".into(), "ui".into()]),
            entries: vec![
                mock_item("list.rs", false, Some(43_820), 0),
                mock_item("miller.rs", false, Some(18_840), 0),
            ],
            folder_time: None,
        },
    );
    p0.expand.nodes.insert(
        k_cloud,
        expand::ChildState::Loading {
            loc: Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "crates".into(), "Backup Drive".into()]),
            request: 1,
            started_at: -5.0,
            spinner_shown_at: Some(0.0),
        },
    );
    p0.expand.nodes.insert(
        k_empty,
        expand::ChildState::Ready {
            loc: Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "crates".into(), "Vazia".into()]),
            entries: Vec::new(),
            folder_time: None,
        },
    );
    p0.selected = [k_list.clone()].into();
    p0.cursor = Some(k_list);
    let (loc0, entries0, sort0) = (p0.loc.clone(), p0.entries.clone(), p0.sort);
    p0.expand.rebuild(&loc0, &entries0, sort0, true, true, s.now);
    p0.version += 1;

    let root1 = Location::Mock(vec!["Fotos".into()]);
    let p1 = &mut s.panes[1];
    p1.go(root1.clone());
    p1.view_mode = model::ViewMode::Details;
    p1.set_entries(Ok(vec![
        mock_item("Viagem 2026", true, None, 1),
        mock_item("Documentos", true, None, 4),
        mock_item("praia_por_do_sol.jpg", false, Some(5_054_000), 1),
        mock_item("Leia-me.txt", false, Some(2_310), 12),
    ]));
    p1.expand.expanded.insert("Viagem 2026".into());
    p1.expand.nodes.insert(
        "Viagem 2026".into(),
        expand::ChildState::Ready {
            loc: Location::Mock(vec!["Fotos".into(), "Viagem 2026".into()]),
            entries: vec![
                mock_item("IMG_0001.jpg", false, Some(3_145_728), 1),
                mock_item("IMG_0002.jpg", false, Some(4_290_000), 1),
                mock_item("video_drone.mp4", false, Some(48_200_000), 2),
            ],
            folder_time: None,
        },
    );
    let (loc1, entries1, sort1) = (p1.loc.clone(), p1.entries.clone(), p1.sort);
    p1.expand.rebuild(&loc1, &entries1, sort1, true, true, s.now);
    p1.version += 1;
    s.active = 0;
}

fn seed_miller_col(
    loc: Location,
    entries: Vec<Entry>,
    opened_child: Option<&str>,
    selected: Option<&str>,
    width_override: Option<f32>,
) -> miller::MillerCol {
    let mut col = miller::MillerCol::new(loc);
    col.entries = entries;
    col.opened_child = opened_child.map(str::to_string);
    if let Some(sel) = selected {
        col.selected.insert(sel.to_string());
        col.cursor = Some(sel.to_string());
        col.anchor = Some(sel.to_string());
    }
    col.width_override = width_override;
    col.version = 1;
    col
}

fn miller_columns_scene(s: &mut State, narrow: bool) {
    s.accounts.clear();
    s.servers.list.clear();
    s.bookmarks = Default::default();
    s.missing_bookmarks.clear();
    s.settings.pane_layout = settings::PaneLayout::Two;
    s.settings.show_hidden = true;
    s.show_tree = [false; layout::MAX_PANES];

    let col_w = if narrow { Some(200.0) } else { Some(196.0) };

    // Left pane: sibling file selected ('ct.log') while 'OpenExplorer' keeps its collapsed '>'
    // badge and deeper columns ('OpenExplorer' -> 'bench') stay open.
    let p0 = &mut s.panes[0];
    p0.go(Location::Mock(vec!["Projetos".into()]));
    p0.view_mode = model::ViewMode::Details;
    p0.miller.cols = vec![
        seed_miller_col(
            Location::Mock(vec!["Projetos".into()]),
            vec![
                mock_item(".mbx-cache", true, None, 2),
                mock_item("OpenExplorer", true, None, 0),
                mock_item("worktrees", true, None, 1),
                mock_item("ct.log", false, Some(14_540), 0),
                mock_item("conf.txt", false, Some(1_240), 3),
                mock_item("fix-6987.patch", false, Some(6_820), 5),
                mock_item("README.md", false, Some(4_900), 6),
            ],
            Some("OpenExplorer"),
            Some("ct.log"),
            col_w,
        ),
        seed_miller_col(
            Location::Mock(vec!["Projetos".into(), "OpenExplorer".into()]),
            vec![
                mock_item(".agents", true, None, 1),
                mock_item(".git", true, None, 0),
                mock_item("bench", true, None, 0),
                mock_item("crates", true, None, 0),
                mock_item("docs", true, None, 2),
                mock_item("tools", true, None, 3),
                mock_item(".gitignore", false, Some(640), 10),
                mock_item("AGENTS.md", false, Some(8_120), 1),
                mock_item("Cargo.toml", false, Some(2_410), 2),
            ],
            Some("bench"),
            None,
            col_w,
        ),
        seed_miller_col(
            Location::Mock(vec!["Projetos".into(), "OpenExplorer".into(), "bench".into()]),
            vec![
                mock_item("results", true, None, 0),
                mock_item("compare.ps1", false, Some(12_400), 2),
                mock_item("linux-copy.sh", false, Some(4_120), 4),
                mock_item("local-copy.ps1", false, Some(7_850), 3),
                mock_item("README.md", false, Some(3_400), 7),
            ],
            None,
            None,
            col_w,
        ),
    ];
    p0.miller.active_col = 0;
    miller::sync_to_pane(p0);

    // Right pane: 3-column cascade focused on deepest folder.
    let p1 = &mut s.panes[1];
    p1.go(Location::Mock(vec!["Drive".into()]));
    p1.view_mode = model::ViewMode::List;
    p1.miller.cols = vec![
        seed_miller_col(
            Location::Mock(vec!["Drive".into()]),
            vec![
                mock_item("Documentos", true, None, 1),
                mock_item("Fotos", true, None, 2),
                mock_item("Backups", true, None, 5),
                mock_item("Leia-me.txt", false, Some(2_310), 14),
            ],
            Some("Documentos"),
            None,
            col_w,
        ),
        seed_miller_col(
            Location::Mock(vec!["Drive".into(), "Documentos".into()]),
            vec![
                mock_item("Relatórios 2026", true, None, 0),
                mock_item("Contratos", true, None, 3),
                mock_item("Orçamento.xlsx", false, Some(184_220), 2),
            ],
            Some("Relatórios 2026"),
            None,
            col_w,
        ),
        seed_miller_col(
            Location::Mock(vec!["Drive".into(), "Documentos".into(), "Relatórios 2026".into()]),
            vec![
                mock_item("Resumo Q4.pdf", false, Some(1_240_500), 0),
                mock_item("Notas.md", false, Some(8_120), 1),
                mock_item("Planilha final.xlsx", false, Some(312_000), 2),
            ],
            None,
            None,
            col_w,
        ),
    ];
    p1.miller.active_col = 2;
    miller::sync_to_pane(p1);
    s.active = 0;
}
