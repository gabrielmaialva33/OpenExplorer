use super::fetch::{
    FetchOptions, MAX_FETCH_BYTES, fetch_confined, is_forbidden_fetch_header, is_public_ip, resolve_redirect_url,
};
use super::sandbox::{
    MAX_READ_TEXT_BYTES, check_confined_lexical, data_to_json, list_dir_confined, validate_move_request,
    verify_image_path, walk_dir_confined,
};
use super::*;
use std::net::IpAddr;
use std::time::UNIX_EPOCH;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn make_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "oe-plugins-test-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn dummy_cache() -> Rc<ImageCache> {
    Rc::new(ImageCache::new(Arc::new(|| {})))
}

fn make_dir_link(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(target, link).is_ok() {
            return;
        }
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink /J");
        assert!(out.status.success(), "mklink /J failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("create symlink");
}

#[test]
fn loads_plugin_from_temp_dir() {
    let tmp = make_temp_dir("load");
    let sample = tmp.join("hello");
    std::fs::create_dir_all(&sample).unwrap();
    std::fs::write(
        sample.join("init.js"),
        r#"const ui = require("@rune/ui");
module.exports = {
name: "Hello Plugin",
commands: [
    { id: "hi", label: "Show greeting", view(v, folder) { return ui.text(`Hi ${folder}`); } }
]
};
"#,
    )
    .unwrap();

    let mut plugins = Plugins::default();
    plugins.start(&tmp, dummy_cache(), Arc::new(|| {}), None);
    assert_eq!(plugins.plugins.len(), 1);
    let p = &plugins.plugins[0];
    assert_eq!(p.id, "hello");
    assert_eq!(&*p.name(), "Hello Plugin");
    let cmds = p.commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].id, "hi");
    assert_eq!(cmds[0].label, "Show greeting");
    assert!(cmds[0].view.is_some());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn list_and_walk_confine_to_root_and_skip_links() {
    let tmp = make_temp_dir("confine");
    let root = tmp.join("root");
    let outside = tmp.join("outside");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("a.txt"), b"hello").unwrap();
    std::fs::write(root.join("sub").join("b.txt"), b"world!").unwrap();
    std::fs::write(outside.join("secret.txt"), b"nope").unwrap();

    let link_out = root.join("link_out");
    make_dir_link(&outside, &link_out);
    assert!(std::fs::symlink_metadata(&link_out).is_ok(), "link_out must exist for link-skip test");

    let roots = vec![root.clone()];

    let listed = list_dir_confined(&root, &roots).expect("list root");
    let names: Vec<&str> = listed.iter().filter_map(|d| d.get("name").as_str()).collect();
    assert!(names.contains(&"a.txt"), "{names:?}");
    assert!(names.contains(&"sub"), "{names:?}");
    assert!(!names.contains(&"link_out"), "list must skip symlinks/junctions: {names:?}");

    let walked = walk_dir_confined(&root, &roots, || true).expect("walk root");
    let rels: Vec<&str> = walked.iter().filter_map(|d| d.get("path").as_str()).collect();
    assert_eq!(rels, vec!["a.txt", "sub/b.txt"]);

    // Outside root, `..` traversal, and links pointing outside root must be rejected.
    assert!(list_dir_confined(&outside, &roots).is_err());
    assert!(list_dir_confined(&root.join("..").join("outside"), &roots).is_err());
    assert!(list_dir_confined(&link_out, &roots).is_err());
    assert!(verify_image_path(&link_out.join("secret.txt"), &roots).is_err());

    // Same folder in another letter case is accepted on Windows/macOS and rejected on Linux.
    let flipped_str = root.to_string_lossy().to_uppercase();
    let flipped = PathBuf::from(flipped_str);
    if flipped != root {
        assert_eq!(list_dir_confined(&flipped, &roots).is_ok(), crate::ops::IGNORES_CASE);
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn image_node_lexical_confinement_and_scaling() {
    let tmp = make_temp_dir("img-lex");
    let root = tmp.join("Games");
    let outside = tmp.join("Other");
    let roots = vec![root.clone()];

    assert!(check_confined_lexical(&root.join("Halo").join("cover.png"), &roots));
    assert!(!check_confined_lexical(&root.join("..").join("Other").join("secret.png"), &roots));
    assert!(!check_confined_lexical(&outside.join("secret.png"), &roots));

    let flipped = PathBuf::from(root.to_string_lossy().to_uppercase()).join("Halo").join("cover.png");
    if flipped != root.join("Halo").join("cover.png") {
        assert_eq!(check_confined_lexical(&flipped, &roots), crate::ops::IGNORES_CASE);
    }

    // Cover scale uses bucketed resolution tiers around the larger requested card dimension.
    assert_eq!(scaled_cover_pt(116.0, 174.0), 192.0);
    assert_eq!(scaled_cover_pt(84.0, 126.0), 128.0);
    assert_eq!(scaled_cover_pt(176.0, 264.0), 288.0);
    assert_eq!(scaled_cover_pt(240.0, 360.0), 432.0);
    assert_eq!(scaled_cover_pt(0.0, 0.0), 1.0);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn games_sample_plugin_loads_and_renders() {
    let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    assert!(repo_plugins.join("games").join("init.js").is_file());

    let tmp = make_temp_dir("games-sample");
    let games_dir = tmp.join("Games");
    std::fs::create_dir_all(games_dir.join("Ember Keep")).unwrap();
    std::fs::create_dir_all(games_dir.join("Lantern Road")).unwrap();
    // Minimal 1x1 PNG bytes.
    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
        0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
        0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
        0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(games_dir.join("Ember Keep").join("cover.png"), png).unwrap();

    let mut s = State::placeholder();
    let state_path = tmp.join("plugins-state.json");
    s.plugins.set_state_path(state_path.clone());
    s.plugins.start(&repo_plugins, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
    let gi = s.plugins.index_of("games").expect("games plugin");
    s.panes[0].go(Location::Local(games_dir.clone()));
    s.panes[0].plugin_view = Some((gi, 0, s.panes[0].moves));
    s.plugins.sync_roots(vec![games_dir.clone()], &[games_dir]);

    fn render_test_pane(s: &State, cx: &mut rune::Cx<State>) -> El {
        let Some((pi, ci, _)) = s.panes[0].plugin_view else {
            return rune::el();
        };
        let Location::Local(ref dir) = s.panes[0].loc else {
            return rune::el();
        };
        s.plugins.render_pane_view(0, pi, ci, dir, s.panes[0].version, cx.system_dark())
    }

    let mut rt = rune::Runtime::new(
        s,
        render_test_pane,
        (800.0, 600.0),
        rune::Env::new(false, 1.0),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    rt.update(|s, tx| {
        let _ = s.plugins.poll(0.0, tx);
    });
    rt.frame(1.0 / 60.0);
    while Instant::now() < deadline && (!rt.state.plugins.settled() || rt.presented("game-Ember Keep").is_none()) {
        std::thread::sleep(Duration::from_millis(10));
        rt.update(|s, tx| {
            let _ = s.plugins.poll(0.05, tx);
        });
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.plugins.settled(), "games plugin did not finish scanning/decoding");
    assert!(
        rt.state.plugins.plugins[gi].error().is_none(),
        "{:?}",
        rt.state.plugins.plugins[gi].error()
    );
    assert!(rt.presented("size-small").is_some(), "small size toggle missing from rendered games view");
    assert!(rt.presented("size-large").is_some(), "size toggle missing from rendered games view");
    assert!(rt.presented("size-xl").is_some(), "xl size toggle missing from rendered games view");
    assert!(rt.presented("size-plus").is_some(), "+ size button missing from rendered games view");
    assert!(rt.presented("size-minus").is_some(), "- size button missing from rendered games view");
    assert!(rt.presented("size-value").is_some(), "px indicator missing from rendered games view");
    assert!(rt.presented("games-refresh").is_some(), "refresh button missing from rendered games view");
    assert!(rt.presented("game-Ember Keep").is_some(), "Ember Keep tile missing from rendered games view");
    assert!(rt.presented("game-Lantern Road").is_some(), "Lantern Road tile missing from rendered games view");
    let g_meta = &rt.state.plugins.plugins[gi];
    assert_eq!(g_meta.version().as_deref(), Some("2.0"));
    assert_eq!(
        g_meta.declared_permissions().network,
        vec![
            "api.steampowered.com".to_string(),
            "cdn2.steamgriddb.com".to_string(),
            "shared.fastly.steamstatic.com".to_string(),
            "store.steampowered.com".to_string(),
            "www.steamgriddb.com".to_string(),
        ]
    );
    let g_defs = g_meta.settings_defs();
    assert_eq!(g_defs.len(), 1);
    assert_eq!(g_defs[0].id, "sgdbApiKey");
    assert!(g_defs[0].secret);
    let verified_allowed = rt
        .state
        .plugins
        .verified_images
        .lock()
        .unwrap()
        .values()
        .any(|v| matches!(v, VerifyState::Allowed(_)));
    assert!(verified_allowed, "Ember Keep cover.png should be verified and allowed");

    // Clicking size presets persists numeric coverWidth in oe.storage.
    rt.click("size-small");
    rt.frame(1.0 / 60.0);
    let stored_sm = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(stored_sm.contains("\"coverWidth\":80"), "{stored_sm}");
    rt.click("size-xl");
    rt.frame(1.0 / 60.0);
    let stored_xl = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(stored_xl.contains("\"coverWidth\":240"), "{stored_xl}");
    rt.click("size-medium");
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let stored = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(stored.contains("\"coverWidth\":128"), "{stored}");

    // Normal wheel without Ctrl leaves coverWidth untouched; Ctrl+wheel zooms up to 280px and back down.
    let tile_rect = |r: &rune::Runtime<State>, key: &str| {
        r.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"))
            .rect
    };
    let before_tile = tile_rect(&rt, "game-Ember Keep");
    assert!(
        (before_tile[2] - 140.0).abs() < 0.5,
        "expected settled Medium tile width ~140, got {}",
        before_tile[2]
    );
    let plain_wheel = rune::WheelEvent::new(0.0, 120.0).at(200.0, 200.0);
    rt.wheel_event(plain_wheel);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(
        tile_rect(&rt, "game-Ember Keep")[2],
        before_tile[2],
        "plain wheel without Ctrl must not resize covers"
    );
    let stored_plain_wheel =
        std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(stored_plain_wheel.contains("\"coverWidth\":128"), "{stored_plain_wheel}");
    let mut zoom_in = rune::WheelEvent::new(0.0, 120.0).at(200.0, 200.0);
    zoom_in.mods.ctrl = true;
    rt.wheel_event(zoom_in);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let after_zoom_in = tile_rect(&rt, "game-Ember Keep")[2];
    assert!(
        after_zoom_in > before_tile[2] && (after_zoom_in - 156.0).abs() < 0.5,
        "Ctrl+wheel up must enlarge cover width ({} -> {after_zoom_in})",
        before_tile[2]
    );
    let stored_zoom = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(stored_zoom.contains("\"coverWidth\":144"), "{stored_zoom}");
    for _ in 0..10 {
        let mut more = rune::WheelEvent::new(0.0, 120.0).at(200.0, 200.0);
        more.mods.ctrl = true;
        rt.wheel_event(more);
        rt.frame(1.0 / 60.0);
    }
    let max_stored = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(max_stored.contains("\"coverWidth\":280"), "expected 280px max cap: {max_stored}");
    let mut zoom_out = rune::WheelEvent::new(0.0, -120.0).at(200.0, 200.0);
    zoom_out.mods.ctrl = true;
    rt.wheel_event(zoom_out);
    rt.frame(1.0 / 60.0);
    let after_zoom_out = std::fs::read_to_string(tmp.join("plugins-storage").join("games.json")).expect("games storage json");
    assert!(after_zoom_out.contains("\"coverWidth\":264"), "{after_zoom_out}");
    rt.click("size-medium");
    rt.frame(1.0 / 60.0);

    // First click selects the game tile; second click triggers oe.navigate(game.path).
    rt.click("game-Ember Keep");
    rt.frame(1.0 / 60.0);
    rt.click("game-Ember Keep");
    rt.frame(1.0 / 60.0);
    let deadline_nav = Instant::now() + Duration::from_secs(3);
    let mut got_nav = false;
    while Instant::now() < deadline_nav && !got_nav {
        rt.update(|s, tx| {
            let _ = s.plugins.poll(0.05, tx);
        });
        while let Ok(msg) = rt.state.inbox.try_recv() {
            if let crate::Msg::PluginAction(act) = msg
                && matches!(&*act, PluginAction::Navigate { path, .. } if path.ends_with("Ember Keep"))
            {
                got_nav = true;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(got_nav, "double click/second click on selected game must emit PluginAction::Navigate");

    // Wrapped rows must stay tightly spaced instead of stretching across the viewport height.
    rt.click("size-large");
    rt.frame(1.0 / 60.0);
    let mut narrow_rt = rune::Runtime::new(
        rt.state,
        render_test_pane,
        (280.0, 700.0),
        rune::Env::new(false, 1.0),
    );
    for _ in 0..40 {
        narrow_rt.frame(1.0 / 60.0);
    }
    let r1 = tile_rect(&narrow_rt, "game-Ember Keep");
    let r2 = tile_rect(&narrow_rt, "game-Lantern Road");
    let row_gap = r2[1] - (r1[1] + r1[3]);
    assert!(
        (0.0..=24.0).contains(&row_gap),
        "wrapped second row should sit right below first row, got gap={row_gap} (r1={r1:?}, r2={r2:?})"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

fn make_dangling_link(link: &Path, scratch: &Path) {
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_file(scratch.join("missing"), link).is_ok() {
            return;
        }
        let target = scratch.join("dangling-target");
        std::fs::create_dir_all(&target).unwrap();
        make_dir_link(&target, link);
        std::fs::remove_dir(&target).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(scratch.join("missing"), link).expect("create dangling symlink");
}

fn pump_state_until(s: &mut State, timeout_secs: u64, mut pred: impl FnMut(&State) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let mut now = 0.0;
    while Instant::now() < deadline {
        let _ = crate::poll(s, now, &mut Tx::default());
        if pred(s) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        now += 0.01;
    }
    panic!("timed out waiting for state condition (status: {:?})", s.status);
}

#[test]
fn flatten_sample_plugin_moves_nested_files_with_keep_both_and_undo() {
    let repo_plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    assert!(repo_plugins.join("flatten").join("init.js").is_file());

    let tmp = make_temp_dir("flatten-sample");
    let root = tmp.join("Games");
    let scratch = tmp.join("scratch");
    std::fs::create_dir_all(root.join("A")).unwrap();
    std::fs::create_dir_all(root.join("B")).unwrap();
    std::fs::create_dir_all(root.join("C")).unwrap();
    std::fs::create_dir_all(root.join("D")).unwrap();
    std::fs::create_dir_all(root.join("E")).unwrap();
    std::fs::create_dir_all(root.join("foo")).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();

    std::fs::write(root.join("top.txt"), "already-top").unwrap();
    std::fs::write(root.join("A").join("cover.jpg"), "from-A").unwrap();
    std::fs::write(root.join("B").join("cover.jpg"), "from-B").unwrap();
    std::fs::write(root.join("foo").join("foo"), "inside-foo").unwrap();
    std::fs::write(root.join("C").join("Readme.txt"), "r1").unwrap();
    std::fs::write(root.join("D").join("README.txt"), "r2").unwrap();
    std::fs::write(root.join("E").join("broken.txt"), "real-file").unwrap();

    let dangling = root.join("broken.txt");
    make_dangling_link(&dangling, &scratch);
    assert!(
        std::fs::symlink_metadata(&dangling).is_ok() && !dangling.exists(),
        "dangling link must exist as a symlink whose target is absent"
    );

    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.plugins
        .start(&repo_plugins, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
    let fi = s.plugins.index_of("flatten").expect("flatten plugin");
    s.panes[0].go(Location::Local(root.clone()));
    crate::sync_plugin_roots(&s);

    s.plugins
        .run_command(fi, 0, &root, &[], None)
        .expect("spawn flatten command");
    pump_state_until(&mut s, 5, |st| matches!(st.dialog, Some(crate::actions::Dialog::PluginMove(_))));

    if let Some(crate::actions::Dialog::PluginMove(prompt)) = &s.dialog {
        assert_eq!(prompt.plugin_name, "Flatten");
        assert_eq!(prompt.dst, root);
        assert_eq!(prompt.file_count, 6);
        assert!(prompt.sources.iter().all(|p| !p.to_string_lossy().starts_with(r"\\?\")));
        assert!(!prompt.sources.iter().any(|p| p == &root.join("top.txt")));
        assert_eq!(prompt.folders.len(), 6);
        assert!(prompt.folders.iter().all(|(_, n)| *n == 1));
    } else {
        panic!("expected Dialog::PluginMove");
    }

    crate::actions::confirm_plugin_move(&mut s);
    pump_state_until(&mut s, 10, |st| {
        !crate::actions::transfers_running(st) && st.undo.lens() == (1, 0)
    });

    assert_eq!(std::fs::read_to_string(root.join("top.txt")).unwrap(), "already-top");
    assert_eq!(std::fs::read_to_string(root.join("cover.jpg")).unwrap(), "from-A");
    assert_eq!(std::fs::read_to_string(root.join("cover (2).jpg")).unwrap(), "from-B");
    assert!(root.join("foo").is_dir(), "subfolder `foo` must remain a directory");
    assert_eq!(std::fs::read_to_string(root.join("foo (2)")).unwrap(), "inside-foo");

    if crate::ops::IGNORES_CASE {
        assert_eq!(std::fs::read_to_string(root.join("Readme.txt")).unwrap(), "r1");
        assert_eq!(std::fs::read_to_string(root.join("README (2).txt")).unwrap(), "r2");
    } else {
        assert_eq!(std::fs::read_to_string(root.join("Readme.txt")).unwrap(), "r1");
        assert_eq!(std::fs::read_to_string(root.join("README.txt")).unwrap(), "r2");
    }

    // Dangling link must remain untouched and NOT be overwritten by E/broken.txt.
    assert!(
        std::fs::symlink_metadata(&dangling)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false),
        "dangling link at broken.txt was overwritten!"
    );
    assert_eq!(std::fs::read_to_string(root.join("broken (2).txt")).unwrap(), "real-file");

    // Empty subfolders remain untouched (flatten does not delete folders).
    for sub in ["A", "B", "C", "D", "E", "foo"] {
        assert!(root.join(sub).is_dir(), "empty subfolder {sub} should still exist");
    }

    // Undo returns every moved file back to its original subfolder.
    crate::undo::undo(&mut s, false);
    pump_state_until(&mut s, 10, |st| st.undo.lens() == (0, 1));

    assert_eq!(std::fs::read_to_string(root.join("A").join("cover.jpg")).unwrap(), "from-A");
    assert_eq!(std::fs::read_to_string(root.join("B").join("cover.jpg")).unwrap(), "from-B");
    assert_eq!(std::fs::read_to_string(root.join("foo").join("foo")).unwrap(), "inside-foo");
    assert_eq!(std::fs::read_to_string(root.join("C").join("Readme.txt")).unwrap(), "r1");
    assert_eq!(std::fs::read_to_string(root.join("D").join("README.txt")).unwrap(), "r2");
    assert_eq!(std::fs::read_to_string(root.join("E").join("broken.txt")).unwrap(), "real-file");
    assert!(!root.join("cover.jpg").exists());
    assert!(!root.join("cover (2).jpg").exists());
    assert!(!root.join("foo (2)").exists());
    assert!(!root.join("broken (2).txt").exists());
    assert!(
        std::fs::symlink_metadata(&dangling)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn move_validation_rejects_symlinks_traversal_and_outside_roots() {
    let tmp = make_temp_dir("move-validate");
    let root = tmp.join("root");
    let root2 = tmp.join("root2");
    let outside = tmp.join("outside");
    std::fs::create_dir_all(root.join("PackA").join("DLC")).unwrap();
    std::fs::create_dir_all(root.join("PackB")).unwrap();
    std::fs::create_dir_all(&root2).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("top.txt"), b"top").unwrap();
    std::fs::write(root.join("PackA").join("DLC").join("1.bin"), b"1").unwrap();
    std::fs::write(root.join("PackA").join("2.bin"), b"2").unwrap();
    std::fs::write(root.join("PackB").join("3.bin"), b"3").unwrap();
    std::fs::write(outside.join("secret.txt"), b"nope").unwrap();

    let dir_link = root.join("sub_link");
    make_dir_link(&outside, &dir_link);
    assert!(std::fs::symlink_metadata(&dir_link).is_ok());

    let inside_link = root.join("inside_link");
    make_dir_link(&root.join("PackA"), &inside_link);
    assert!(std::fs::symlink_metadata(&inside_link).is_ok());

    #[cfg(unix)]
    {
        let file_link = root.join("PackB").join("link.bin");
        std::os::unix::fs::symlink(root.join("PackA").join("2.bin"), &file_link).unwrap();
        assert!(
            validate_move_request(
                &[file_link.to_string_lossy().into_owned()],
                &root.to_string_lossy(),
                std::slice::from_ref(&root),
            )
            .is_err()
        );
    }

    let roots = vec![root.clone()];
    let to = root.to_string_lossy().into_owned();
    let ok_file = root.join("PackA").join("2.bin").to_string_lossy().into_owned();

    // Symlink / junction source rejected, and intermediate symlink inside root rejected too.
    assert!(validate_move_request(&[dir_link.to_string_lossy().into_owned()], &to, &roots).is_err());
    assert!(
        validate_move_request(
            &[inside_link.join("2.bin").to_string_lossy().into_owned()],
            &to,
            &roots,
        )
        .is_err()
    );
    // Directory source rejected.
    assert!(validate_move_request(&[root.join("PackA").to_string_lossy().into_owned()], &to, &roots).is_err());
    // Relative source or destination rejected.
    assert!(validate_move_request(&["PackA/2.bin".into()], &to, &roots).is_err());
    assert!(validate_move_request(std::slice::from_ref(&ok_file), ".", &roots).is_err());
    // Empty paths still validates destination.
    assert!(validate_move_request(&[], &outside.to_string_lossy(), &roots).is_err());
    assert!(validate_move_request(&[], &to, &roots).unwrap().sources.is_empty());
    // Path traversal `..` rejected in source and destination.
    assert!(
        validate_move_request(
            &[root.join("..").join("outside").join("secret.txt").to_string_lossy().into_owned()],
            &to,
            &roots,
        )
        .is_err()
    );
    assert!(
        validate_move_request(
            std::slice::from_ref(&ok_file),
            &root.join("..").join("outside").to_string_lossy(),
            &roots,
        )
        .is_err()
    );
    #[cfg(windows)]
    {
        let verbatim = format!(r"\\?\{}", ok_file);
        assert!(validate_move_request(&[verbatim], &to, &roots).is_err());
    }
    // Outside root rejected.
    assert!(
        validate_move_request(&[outside.join("secret.txt").to_string_lossy().into_owned()], &to, &roots).is_err()
    );
    assert!(
        validate_move_request(std::slice::from_ref(&ok_file), &outside.to_string_lossy(), &roots).is_err()
    );
    // Symlink / junction destination rejected even when pointing inside root.
    assert!(
        validate_move_request(std::slice::from_ref(&ok_file), &inside_link.to_string_lossy(), &roots).is_err()
    );
    // Deduplicates sources, skips files already directly in `dst`, groups nested dirs and sorts desc.
    let grouped = validate_move_request(
        &[
            root.join("top.txt").to_string_lossy().into_owned(),
            root.join("PackA").join("DLC").join("1.bin").to_string_lossy().into_owned(),
            ok_file.clone(),
            ok_file.replace('\\', "/"),
            root.join("PackB").join("3.bin").to_string_lossy().into_owned(),
        ],
        &to,
        &roots,
    )
    .expect("grouped move");
    assert_eq!(grouped.sources.len(), 3);
    assert_eq!(grouped.folders, vec![("PackA".into(), 2), ("PackB".into(), 1)]);

    // Concurrent action_roots track multiple open folders and clear only removed ones.
    let plugin_dir = tmp.join("plugins");
    let p_dir = plugin_dir.join("dummy");
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::write(
        p_dir.join("init.js"),
        r#"module.exports = { name: "Dummy", commands: [{ id: "go", label: "Go", async run(f) { throw new Error("boom"); } }] };"#,
    )
    .unwrap();
    let mut plugins = Plugins::default();
    plugins.start(&plugin_dir, dummy_cache(), Arc::new(|| {}), None);
    plugins.run_command(0, 0, &root, &[], None).expect("run dummy 1");
    plugins.run_command(0, 0, &root2, &[], None).expect("run dummy 2");
    assert_eq!(plugins.plugins[0].action_roots.lock().unwrap().len(), 2);
    plugins.sync_roots(vec![], std::slice::from_ref(&root));
    assert_eq!(*plugins.plugins[0].action_roots.lock().unwrap(), vec![root]);
    plugins.sync_roots(vec![], &[]);
    assert!(plugins.plugins[0].action_roots.lock().unwrap().is_empty());

    let mut tx = Tx::default();
    let _ = plugins.poll(0.05, &mut tx);
    let err = plugins.take_error().expect("async run error surfaced");
    assert!(err.contains("boom"), "{err}");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn plugin_move_dialog_renders_and_truncates_folders_past_four() {
    for dark in [false, true] {
        let mut s = State::placeholder();
        s.is_placeholder = false;
        s.settings.theme = if dark {
            crate::settings::Theme::Dark
        } else {
            crate::settings::Theme::Light
        };
        crate::plugins_flatten_confirm_scene(&mut s);
        let mut rt = rune::Runtime::new(s, crate::ui::view, (1280.0, 800.0), rune::Env::new(dark, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        for key in ["plugin-move-dialog", "plugin-move-folders", "plugin-move-cancel", "plugin-move-confirm"] {
            let found = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key))
                .unwrap_or_else(|| panic!("missing {key} (dark={dark})"));
            assert!(found.rect[2] > 0.0 && found.rect[3] > 0.0, "{key} has empty rect: {:?}", found.rect);
        }
    }
}

#[test]
fn plugin_move_dialog_queues_behind_open_dialog_and_settles_on_cancel_and_confirm() {
    let tmp = make_temp_dir("move-dialog");
    let root = tmp.join("root");
    let plugin_dir = tmp.join("plugins");
    let p_dir = plugin_dir.join("mover");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::write(root.join("sub").join("item.txt"), b"hello").unwrap();
    std::fs::write(
        p_dir.join("init.js"),
        r#"const oe = require("@openexplorer");
let lastResult = null;
module.exports = {
name: "Mover",
commands: [
    {
        id: "go",
        label: "Move",
        async run(folder) {
            const entries = await oe.walk(folder);
            const paths = entries.map(e => folder + (folder.includes("\\") ? "\\" : "/") + e.path.replace("/", folder.includes("\\") ? "\\" : "/"));
            lastResult = await oe.move(paths, folder);
        }
    }
],
getLast() { return lastResult; }
};
"#,
    )
    .unwrap();

    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.plugins
        .start(&plugin_dir, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
    s.panes[0].go(Location::Local(root.clone()));
    crate::sync_plugin_roots(&s);

    let get_last_fn = s.plugins.plugins[0]
        .script
        .as_ref()
        .and_then(|sc| {
            sc.module()
                .and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "getLast")).flatten())
        })
        .expect("getLast fn");

    // Block s.dialog with another dialog, then trigger plugin move: it must queue in plugin_move_waiting.
    s.dialog = Some(crate::actions::Dialog::EmptyTrash { email: "test".into() });
    s.plugins.run_command(0, 0, &root, &[], None).expect("run mover");
    pump_state_until(&mut s, 5, |st| !st.plugin_move_waiting.is_empty());
    assert!(matches!(s.dialog, Some(crate::actions::Dialog::EmptyTrash { .. })));

    // Closing the active dialog promotes the waiting plugin move prompt.
    s.dialog = None;
    pump_state_until(&mut s, 5, |st| matches!(st.dialog, Some(crate::actions::Dialog::PluginMove(_))));

    // Cancelling settles the JS promise with { cancelled: true } and leaves the file unmoved.
    crate::actions::cancel_plugin_move(&mut s);
    pump_state_until(&mut s, 5, |st| {
        let res = st.plugins.plugins[0]
            .script
            .as_ref()
            .and_then(|sc| sc.eval_fn(&get_last_fn, &[]).ok())
            .unwrap_or(Data::Nil);
        res.get("cancelled").as_bool() == Some(true)
    });
    assert!(root.join("sub").join("item.txt").is_file());

    // Trigger again with no dialog open, then confirm: settles with { queued: 1 } and moves the file.
    s.plugins.run_command(0, 0, &root, &[], None).expect("run mover 2");
    pump_state_until(&mut s, 5, |st| matches!(st.dialog, Some(crate::actions::Dialog::PluginMove(_))));
    crate::actions::confirm_plugin_move(&mut s);
    pump_state_until(&mut s, 10, |st| {
        let res = st.plugins.plugins[0]
            .script
            .as_ref()
            .and_then(|sc| sc.eval_fn(&get_last_fn, &[]).ok())
            .unwrap_or(Data::Nil);
        res.get("queued").as_i64() == Some(1) && !crate::actions::transfers_running(st)
    });
    assert!(root.join("item.txt").is_file());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn scan_skips_staging_dirs_reconcile_remaps_tabs_and_uninstall_refuses_symlinks_without_dropping() {
    let tmp = make_temp_dir("reconcile-and-safety");
    let plugins_dir = tmp.join("plugins");
    let view_js = |id: &str| {
        format!(
            r#"const ui = require("@rune/ui");
module.exports = {{
name: "{id}",
commands: [{{ id: "v", label: "View", view() {{ return ui.text("{id}"); }} }}]
}};"#
        )
    };
    std::fs::create_dir_all(plugins_dir.join("beta")).unwrap();
    std::fs::write(plugins_dir.join("beta").join("init.js"), view_js("beta")).unwrap();
    std::fs::create_dir_all(plugins_dir.join(".install-temp-1")).unwrap();
    std::fs::write(plugins_dir.join(".install-temp-1").join("init.js"), view_js("temp")).unwrap();
    std::fs::create_dir_all(plugins_dir.join(".backup-old-1")).unwrap();
    std::fs::write(plugins_dir.join(".backup-old-1").join("init.js"), view_js("old")).unwrap();

    let dummy_cache = || Rc::new(rune::ImageCache::new(Arc::new(|| {})));
    let mut plugins = Plugins::default();
    plugins.set_state_path(tmp.join("plugins-state.json"));
    plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    assert_eq!(plugins.len(), 1, "staging/hidden dirs must be skipped");
    assert!(plugins.is_installed("beta"));

    // Put active view for "beta" in panes[0] and an inactive tab slot, then add "alpha" (sorts before "beta").
    let mut s = State::placeholder();
    let bi = plugins.index_of("beta").unwrap();
    s.panes[0].plugin_view = Some((bi, 0, s.panes[0].moves));
    let mut bg_pane = crate::model::Pane::new(crate::model::Location::Mock(Vec::new()));
    bg_pane.plugin_view = Some((bi, 0, bg_pane.moves));
    s.tabs[0].items.push(crate::tabs::TabSlot {
        id: 99,
        pane: Some(bg_pane),
        search: String::new(),
        searched: String::new(),
        search_scope: Default::default(),
        name: None,
    });

    std::fs::create_dir_all(plugins_dir.join("alpha")).unwrap();
    std::fs::write(plugins_dir.join("alpha").join("init.js"), view_js("alpha")).unwrap();

    let snap = plugins.view_snapshot();
    plugins.reload();
    plugins.reconcile_views(Some(&snap), &mut s.panes, &mut s.tabs);

    let new_bi = plugins.index_of("beta").unwrap();
    assert_ne!(new_bi, bi, "alpha inserted before beta must shift beta index");
    assert_eq!(s.panes[0].plugin_view, Some((new_bi, 0, s.panes[0].moves)));
    assert_eq!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view, Some((new_bi, 0, 0)));

    // Replace alpha folder with a symlink (or file when symlinks aren't permitted) -> uninstall must fail AND keep alpha in memory.
    std::fs::remove_dir_all(plugins_dir.join("alpha")).unwrap();
    let target_real = tmp.join("real-target");
    std::fs::create_dir_all(&target_real).unwrap();
    #[cfg(windows)]
    if std::os::windows::fs::symlink_dir(&target_real, plugins_dir.join("alpha")).is_err() {
        std::fs::write(plugins_dir.join("alpha"), b"not a dir").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target_real, plugins_dir.join("alpha")).unwrap();

    assert!(plugins.uninstall("alpha").is_err(), "uninstall must refuse symlink/non-dir");
    assert!(plugins.is_installed("alpha"), "failed uninstall must not drop entry from memory");

    // Disabling beta makes find_command return None, run_command return Err, and clears both active and inactive tab views.
    plugins.set_enabled("beta", false).unwrap();
    assert!(plugins.find_command("beta", "v").is_none());
    assert!(plugins.run_command(new_bi, 0, &tmp, &[], None).is_err());
    plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
    assert!(s.panes[0].plugin_view.is_none());
    assert!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view.is_none());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn permissions_validation_persistence_and_live_toggle() {
    assert!(is_safe_network_host("store.steampowered.com"));
    assert!(!is_safe_network_host("*.steampowered.com"));
    assert!(!is_safe_network_host("localhost"));
    assert!(!is_safe_network_host("foo.local"));
    assert!(!is_safe_network_host("169.254.169.254"));
    assert!(!is_safe_network_host("10.0.0.1"));
    assert!(!is_safe_network_host("example.com:8080"));
    assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
    assert!(!is_public_ip("10.1.2.3".parse().unwrap()));
    assert!(!is_public_ip("169.254.169.254".parse().unwrap()));
    assert!(!is_public_ip("100.64.0.1".parse().unwrap()));
    assert!(is_public_ip("8.8.8.8".parse().unwrap()));

    let tmp = make_temp_dir("perms-persist");
    let plugins_dir = tmp.join("plugins");
    let p_dir = plugins_dir.join("reader");
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::write(
        p_dir.join("init.js"),
        r#"module.exports = {
name: "Reader",
permissions: {
    readFiles: true,
    openFiles: true,
    network: ["STORE.STEAMPOWERED.COM", "localhost", "*.bad.com"]
},
commands: [{ id: "go", label: "Go", run() {} }]
};"#,
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let dummy_cache = || Rc::new(rune::ImageCache::new(Arc::new(|| {})));
    let mut plugins = Plugins::default();
    plugins.set_state_path(state_path.clone());
    plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);

    let dec = plugins.plugins[0].declared_permissions();
    assert!(dec.read_files);
    assert!(dec.open_files);
    assert_eq!(dec.network, vec!["store.steampowered.com".to_string()]);
    assert_eq!(plugins.plugins[0].pending_permissions(), dec);

    // Live toggle grants read_files and store.steampowered.com without VM restart.
    let partial = PluginPermissions {
        read_files: true,
        open_files: false,
        network: vec!["store.steampowered.com".into(), "extra.com".into()],
    };
    plugins.set_permissions("reader", partial);
    let gr = plugins.plugins[0].granted_permissions();
    assert!(gr.read_files);
    assert!(!gr.open_files);
    assert_eq!(gr.network, vec!["store.steampowered.com".to_string()]);
    assert_eq!(
        plugins.plugins[0].pending_permissions(),
        PluginPermissions {
            read_files: false,
            open_files: true,
            network: Vec::new(),
        }
    );

    // Restart preserves grants.
    let mut restarted = Plugins::default();
    restarted.set_state_path(state_path);
    restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    assert_eq!(restarted.plugins[0].granted_permissions(), gr);

    // Uninstall clears grant and storage file cleanly.
    let storage_file = tmp.join("plugins-storage").join("reader.json");
    std::fs::create_dir_all(storage_file.parent().unwrap()).unwrap();
    std::fs::write(&storage_file, b"{}").unwrap();
    restarted.uninstall("reader").unwrap();
    assert!(!storage_file.exists());
    assert!(!restarted.state.granted.contains_key("reader"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn api_read_text_open_navigate_storage_and_selection() {
    let tmp = make_temp_dir("apis-expanded");
    let root = tmp.join("root");
    let sub = root.join("sub");
    let outside = tmp.join("outside.txt");
    let plugins_dir = tmp.join("plugins");
    let p_dir = plugins_dir.join("apicheck");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::write(root.join("note.txt"), b"hello open explorer").unwrap();
    std::fs::write(root.join("big.txt"), vec![b'a'; MAX_READ_TEXT_BYTES + 1]).unwrap();
    std::fs::write(&outside, b"secret").unwrap();

    std::fs::write(
        p_dir.join("init.js"),
        r#"const oe = require("@openexplorer");
let log = { runs: 0, readErr: null, text: null, openErr: null, navOk: null, bigErr: null, outErr: null, sel: null, stored: null };
module.exports = {
name: "ApiCheck",
permissions: { readFiles: true, openFiles: true },
commands: [
    {
        id: "test",
        label: "Test",
        scope: "any",
        async run(folder, selection) {
            log.readErr = null;
            log.text = null;
            log.bigErr = null;
            log.outErr = null;
            log.openErr = null;
            try {
                log.sel = selection;
                oe.storage.set("k", { a: 42 });
                log.stored = oe.storage.get("k");
                try {
                    log.text = await oe.readText(folder + (folder.includes("\\") ? "\\" : "/") + "note.txt");
                } catch (e) {
                    log.readErr = String(e && e.message ? e.message : e);
                }
                try {
                    await oe.readText(folder + (folder.includes("\\") ? "\\" : "/") + "big.txt");
                } catch (e) {
                    log.bigErr = String(e && e.message ? e.message : e);
                }
                try {
                    await oe.readText(folder + (folder.includes("\\") ? "\\..\\" : "/../") + "outside.txt");
                } catch (e) {
                    log.outErr = String(e && e.message ? e.message : e);
                }
                try {
                    await oe.open(folder + (folder.includes("\\") ? "\\" : "/") + "note.txt");
                } catch (e) {
                    log.openErr = String(e && e.message ? e.message : e);
                }
            } finally {
                log.runs += 1;
            }
        }
    },
    {
        id: "nav",
        label: "Nav",
        async run(folder) {
            log.navOk = await oe.navigate(folder + (folder.includes("\\") ? "\\" : "/") + "sub");
        }
    }
],
getLog() { return log; }
};"#,
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.plugins.set_state_path(state_path.clone());
    s.plugins
        .start(&plugins_dir, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
    s.panes[0].go(Location::Local(root.clone()));
    crate::sync_plugin_roots(&s);

    let get_log = s.plugins.plugins[0]
        .script
        .as_ref()
        .and_then(|sc| sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "getLog")).flatten()))
        .expect("getLog");

    // Without granted permissions, readText and open reject, while storage & selection succeed.
    s.plugins
        .run_command(0, 0, &root, &[root.join("note.txt")], None)
        .expect("run api test denied");
    pump_state_until(&mut s, 5, |st| {
        let v = st.plugins.plugins[0].script.as_ref().and_then(|sc| sc.eval_fn(&get_log, &[]).ok()).unwrap_or(Data::Nil);
        v.get("runs").as_i64() == Some(1)
    });
    let v1 = s.plugins.plugins[0].script.as_ref().unwrap().eval_fn(&get_log, &[]).unwrap();
    assert!(v1.get("readErr").as_str().unwrap().contains("permission required"));
    assert!(v1.get("openErr").as_str().unwrap().contains("permission required"));
    assert_eq!(v1.get("stored").get("a").as_i64(), Some(42));

    // Grant readFiles (leave openFiles false), verify readText succeeds while big/outside fail.
    s.plugins.set_permissions(
        "apicheck",
        PluginPermissions { read_files: true, open_files: false, network: Vec::new() },
    );
    s.plugins
        .run_command(0, 0, &root, &[root.join("note.txt")], None)
        .expect("run api test granted");
    pump_state_until(&mut s, 5, |st| {
        let v = st.plugins.plugins[0].script.as_ref().and_then(|sc| sc.eval_fn(&get_log, &[]).ok()).unwrap_or(Data::Nil);
        v.get("runs").as_i64() == Some(2)
    });
    let v2 = s.plugins.plugins[0].script.as_ref().unwrap().eval_fn(&get_log, &[]).unwrap();
    assert_eq!(v2.get("text").as_str(), Some("hello open explorer"));
    assert!(v2.get("bigErr").as_str().is_some_and(|m| m.contains("256 KB")));
    assert!(v2.get("outErr").as_str().is_some());

    // Navigate command moves pane[0] into `sub` when PluginAction arrives via inbox.
    s.plugins.run_command(0, 1, &root, &[], None).expect("run nav");
    let sub_canon = std::fs::canonicalize(&sub).unwrap();
    pump_state_until(&mut s, 5, |st| {
        let loc_ok = matches!(
            &st.panes[0].loc,
            Location::Local(p) if std::fs::canonicalize(p).ok().as_ref() == Some(&sub_canon)
        );
        let nav_ok = st.plugins.plugins[0]
            .script
            .as_ref()
            .and_then(|sc| sc.eval_fn(&get_log, &[]).ok())
            .and_then(|v| v.get("navOk").as_bool())
            == Some(true);
        loc_ok && nav_ok
    });
    let v3 = s.plugins.plugins[0].script.as_ref().unwrap().eval_fn(&get_log, &[]).unwrap();
    assert_eq!(v3.get("navOk").as_bool(), Some(true));

    // Storage persisted across restart.
    let mut restarted = Plugins::default();
    restarted.set_state_path(state_path);
    restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    let get_log2 = restarted.plugins[0]
        .script
        .as_ref()
        .and_then(|sc| sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "getLog")).flatten()))
        .expect("getLog2");
    restarted.run_command(0, 0, &root, &[], None).unwrap();
    let v4 = restarted.plugins[0].script.as_ref().unwrap().eval_fn(&get_log2, &[]).unwrap();
    assert_eq!(v4.get("stored").get("a").as_i64(), Some(42));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn api_fetch_respects_permissions_redirects_and_limits() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for stream in listener.incoming().take(3) {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            if path == "/ok" {
                let body = b"{\"ok\":true}";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            } else if path == "/redir-evil" {
                let head = "HTTP/1.1 302 Found\r\nLocation: https://evil.example.com/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(head.as_bytes());
            } else {
                let body = vec![b'x'; MAX_FETCH_BYTES + 10];
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        }
    });

    let perms_none = PluginPermissions::default();
    assert!(
        fetch_confined(
            &format!("http://127.0.0.1:{port}/ok"),
            FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
            || perms_none.clone(),
            || true,
        )
        .is_err()
    );

    let perms_local = PluginPermissions {
        read_files: false,
        open_files: false,
        network: vec!["127.0.0.1".into()],
    };
    let ok = fetch_confined(
        &format!("http://127.0.0.1:{port}/ok"),
        FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
        || perms_local.clone(),
        || true,
    )
    .expect("allowed local fetch");
    assert_eq!(ok.get("ok").as_bool(), Some(true));
    assert_eq!(ok.get("status").as_i64(), Some(200));
    assert_eq!(ok.get("text").as_str(), Some("{\"ok\":true}"));

    // Redirect to unapproved domain must fail cleanly.
    let redir_err = fetch_confined(
        &format!("http://127.0.0.1:{port}/redir-evil"),
        FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
        || perms_local.clone(),
        || true,
    )
    .unwrap_err();
    assert!(redir_err.contains("permission required"), "{redir_err}");

    // Oversized response must fail cleanly.
    let big_err = fetch_confined(
        &format!("http://127.0.0.1:{port}/big"),
        FetchOptions { method: "GET".into(), headers: Vec::new(), body: None },
        || perms_local.clone(),
        || true,
    )
    .unwrap_err();
    assert!(
        big_err.contains("1 MB") || big_err.contains("limit"),
        "{big_err}"
    );

    let _ = server.join();
}

#[test]
fn network_hardening_ip_filters_redirects_headers_and_action_revalidation() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    // 1. Special-use / tunneling IPv4 & IPv6 blocks are rejected by is_public_ip.
    for bad_ip in [
        "::127.0.0.1",
        "64:ff9b::169.254.169.254",
        "2002:7f00:0001::",
        "2001::1",
        "2001:db8::1",
        "fec0::1",
        "192.0.0.1",
        "240.0.0.1",
    ] {
        let addr: IpAddr = bad_ip.parse().unwrap();
        assert!(!is_public_ip(addr), "should block non-public IP {bad_ip}");
    }
    assert!(is_public_ip("1.1.1.1".parse().unwrap()));
    assert!(is_public_ip("2606:4700:4700::1111".parse().unwrap()));

    // 2. resolve_redirect_url ignores slashes inside query/fragment strings.
    assert_eq!(
        resolve_redirect_url("https://api.example.com/v1/items?cb=https://a/b#x/y", "next.json").unwrap(),
        "https://api.example.com/v1/next.json"
    );
    assert_eq!(
        resolve_redirect_url("https://api.example.com?cb=https://a/b", "next.json").unwrap(),
        "https://api.example.com/next.json"
    );

    // 3. Forbidden hop-by-hop headers are rejected.
    for h in ["te", "Trailer", "Keep-Alive", "Proxy-Authorization", "Host", "Content-Length"] {
        assert!(is_forbidden_fetch_header(h), "should forbid header {h}");
    }

    // 4. Cross-origin redirect strips Authorization/Cookie and Content-Type on 302->GET, and blocks 307 POST.
    fn read_http_req(stream: &mut std::net::TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0u8; 2048];
        let header_end = loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                return String::from_utf8_lossy(&raw).into_owned();
            }
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head_str = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
        let content_len: usize = head_str
            .lines()
            .find_map(|l| l.strip_prefix("content-length:")?.trim().parse().ok())
            .unwrap_or(0);
        while raw.len() < header_end + content_len {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target_port = target_listener.local_addr().unwrap().port();
    let target_srv = std::thread::spawn(move || {
        let mut captured = String::new();
        if let Some(Ok(mut stream)) = target_listener.incoming().next() {
            captured = read_http_req(&mut stream);
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
        captured
    });

    let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let redir_port = redir_listener.local_addr().unwrap().port();
    let redir_srv = std::thread::spawn(move || {
        for stream in redir_listener.incoming().take(2) {
            let Ok(mut stream) = stream else { break };
            let req = read_http_req(&mut stream);
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            let status = if path == "/307" { "307 Temporary Redirect" } else { "302 Found" };
            let head = format!(
                "HTTP/1.1 {status}\r\nLocation: http://127.0.0.1:{target_port}/landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });

    let perms_local = PluginPermissions {
        read_files: false,
        open_files: false,
        network: vec!["127.0.0.1".into()],
    };
    let ok = fetch_confined(
        &format!("http://127.0.0.1:{redir_port}/302"),
        FetchOptions {
            method: "POST".into(),
            headers: vec![
                ("Authorization".into(), "Bearer secret".into()),
                ("Cookie".into(), "sid=abc".into()),
                ("Content-Type".into(), "application/json".into()),
                ("X-Custom".into(), "keep".into()),
            ],
            body: Some("{\"a\":1}".into()),
        },
        || perms_local.clone(),
        || true,
    )
    .expect("302 cross-origin redirect succeeds without leaking credentials");
    assert_eq!(ok.get("text").as_str(), Some("ok"));
    let landed_req = target_srv.join().unwrap().to_ascii_lowercase();
    assert!(!landed_req.contains("authorization:"), "auth leaked: {landed_req}");
    assert!(!landed_req.contains("cookie:"), "cookie leaked: {landed_req}");
    assert!(!landed_req.contains("content-type:"), "content-type leaked on 302 GET downgrade: {land_req}", land_req = landed_req);
    assert!(landed_req.contains("x-custom: keep"), "{landed_req}");

    let err_307 = fetch_confined(
        &format!("http://127.0.0.1:{redir_port}/307"),
        FetchOptions {
            method: "POST".into(),
            headers: Vec::new(),
            body: Some("secret".into()),
        },
        || perms_local.clone(),
        || true,
    )
    .unwrap_err();
    assert!(err_307.contains("cross-origin"), "{err_307}");
    let _ = redir_srv.join();

    // 5. data_to_json rejects deeply nested structures instead of overflowing the stack.
    let mut deep = Data::Integer(1);
    for _ in 0..40 {
        deep = Data::List(vec![deep]);
    }
    let mut budget = MAX_STORAGE_BYTES * 2;
    assert!(data_to_json(&deep, 0, &mut budget).is_err());

    // 6. handle_plugin_action rejects revoked openFiles, disabled plugins, and open dialogs.
    let tmp = make_temp_dir("action-recheck");
    let root = tmp.join("root");
    let plugins_dir = tmp.join("plugins");
    let p_dir = plugins_dir.join("act");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::write(root.join("note.txt"), b"hi").unwrap();
    std::fs::write(
        p_dir.join("init.js"),
        r#"module.exports = { name: "Act", permissions: { openFiles: true }, commands: [] };"#,
    )
    .unwrap();

    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), Some(s.outbox.clone()));
    s.panes[0].go(Location::Local(root.clone()));
    crate::sync_plugin_roots(&s);

    // Open permission is missing: rejected.
    crate::handle_plugin_action(
        &mut s,
        PluginAction::Open {
            plugin_id: "act".into(),
            path: root.join("note.txt"),
            completer: None,
            guard: None,
        },
    );
    // Disable plugin -> Navigate rejected.
    s.plugins.set_enabled("act", false).unwrap();
    crate::handle_plugin_action(
        &mut s,
        PluginAction::Navigate {
            plugin_id: "act".into(),
            path: root.clone(),
            completer: None,
            guard: None,
        },
    );
    // Re-enable plugin -> still open root, dialog open rejects Navigate and leaves loc unchanged.
    s.plugins.set_enabled("act", true).unwrap();
    s.dialog = Some(crate::actions::Dialog::Options(Box::new(
        crate::settings::OptionsView::open(crate::settings::OptionsTab::General, &s.settings),
    )));
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    crate::handle_plugin_action(
        &mut s,
        PluginAction::Navigate {
            plugin_id: "act".into(),
            path: sub,
            completer: None,
            guard: None,
        },
    );
    assert!(matches!(&s.panes[0].loc, Location::Local(p) if p == &root));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn remote_image_node_caches_validates_downscales_revokes_and_cleans_on_uninstall() {
    use sha2::Digest as _;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let png: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
        0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
        0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
        0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let ok_hits = Arc::new(AtomicUsize::new(0));
    let ok_hits_srv = ok_hits.clone();
    let bad_hits = Arc::new(AtomicUsize::new(0));
    let bad_hits_srv = bad_hits.clone();
    let png_vec = png.to_vec();
    let srv = std::thread::spawn(move || {
        for stream in listener.incoming().take(2) {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            if path == "/cover.png" {
                ok_hits_srv.fetch_add(1, Ordering::Relaxed);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    png_vec.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&png_vec);
            } else {
                bad_hits_srv.fetch_add(1, Ordering::Relaxed);
                let body = b"not-an-image";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });

    let tmp = make_temp_dir("remote-img");
    let plugins_dir = tmp.join("plugins");
    let p_dir = plugins_dir.join("netimg");
    let root = tmp.join("root");
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let ok_url = format!("http://127.0.0.1:{port}/cover.png");
    let bad_url = format!("http://127.0.0.1:{port}/bad.bin");
    std::fs::write(
        p_dir.join("init.js"),
        format!(
            r#"const ui = require("@rune/ui");
let curUrl = "{ok_url}";
let curW = 64;
let curH = 96;
module.exports = {{
name: "NetImg",
permissions: {{ network: ["127.0.0.1"] }},
commands: [
    {{
        id: "show",
        label: "Show",
        view() {{
            return ui.col({{ w: "full", h: "full" }}, [
                ui.image({{ key: "img-net", url: curUrl, w: curW, h: curH, radius: 6 }})
            ]);
        }}
    }}
],
setTarget(u, w, h) {{ curUrl = u; curW = w; curH = h; }}
}};"#
        ),
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let mut s = State::placeholder();
    s.plugins.set_state_path(state_path.clone());
    s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].plugin_view = Some((0, 0, s.panes[0].moves));
    s.plugins.sync_roots(vec![root.clone()], std::slice::from_ref(&root));

    fn render_net(s: &State, cx: &mut rune::Cx<State>) -> El {
        let Some((pi, ci, _)) = s.panes[0].plugin_view else {
            return rune::el();
        };
        let Location::Local(ref dir) = s.panes[0].loc else {
            return rune::el();
        };
        s.plugins.render_pane_view(0, pi, ci, dir, s.panes[0].version, cx.system_dark())
    }

    let mut rt = rune::Runtime::new(s, render_net, (400.0, 300.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(ok_hits.load(Ordering::Relaxed), 0, "must not fetch without granted permission");

    // Grant permission -> downloads once, caches PNG on disk, settles cleanly.
    rt.update(|s, _| {
        s.plugins.set_permissions(
            "netimg",
            PluginPermissions { read_files: false, open_files: false, network: vec!["127.0.0.1".into()] },
        );
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    rt.frame(1.0 / 60.0);
    while Instant::now() < deadline && !rt.state.plugins.settled() {
        std::thread::sleep(Duration::from_millis(10));
        rt.update(|s, tx| {
            let _ = s.plugins.poll(0.05, tx);
        });
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.plugins.settled());
    assert_eq!(ok_hits.load(Ordering::Relaxed), 1);

    let cache_dir = tmp.join("plugins-images").join("netimg");
    let ok_file = cache_dir.join(format!("{}.img", hex::encode(sha2::Sha256::digest(ok_url.as_bytes()))));
    assert!(ok_file.is_file(), "cached remote image file missing");

    // Resizing Small -> Large triggers downscaled decode without any second HTTP fetch.
    rt.update(|s, _| {
        let sc = s.plugins.plugins[0].script.as_ref().unwrap();
        let f = sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "setTarget")).flatten()).unwrap();
        let _ = sc.eval_fn(&f, &[Data::String(ok_url.clone()), Data::Integer(116), Data::Integer(174)]);
        s.panes[0].version += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(ok_hits.load(Ordering::Relaxed), 1, "resize must reuse disk cache");
    assert_eq!(scaled_cover_pt(64.0, 96.0), 128.0);
    assert_eq!(scaled_cover_pt(116.0, 174.0), 192.0);

    // Non-image payload is rejected and never written to disk cache.
    rt.update(|s, _| {
        let sc = s.plugins.plugins[0].script.as_ref().unwrap();
        let f = sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "setTarget")).flatten()).unwrap();
        let _ = sc.eval_fn(&f, &[Data::String(bad_url.clone()), Data::Integer(64), Data::Integer(96)]);
        s.panes[0].version += 1;
    });
    let deadline_bad = Instant::now() + Duration::from_secs(3);
    rt.frame(1.0 / 60.0);
    while Instant::now() < deadline_bad && (!rt.state.plugins.settled() || bad_hits.load(Ordering::Relaxed) == 0) {
        std::thread::sleep(Duration::from_millis(10));
        rt.update(|s, tx| {
            let _ = s.plugins.poll(0.05, tx);
        });
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(bad_hits.load(Ordering::Relaxed), 1);
    let bad_file = cache_dir.join(format!("{}.img", hex::encode(sha2::Sha256::digest(bad_url.as_bytes()))));
    assert!(!bad_file.exists(), "invalid image bytes must not be cached on disk");

    // Revoking network permission clears in-memory remote image cache and stops drawing/fetching it.
    rt.update(|s, _| {
        let sc = s.plugins.plugins[0].script.as_ref().unwrap();
        let f = sc.module().and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "setTarget")).flatten()).unwrap();
        let _ = sc.eval_fn(&f, &[Data::String(ok_url.clone()), Data::Integer(64), Data::Integer(96)]);
        s.panes[0].version += 1;
        s.plugins.set_permissions("netimg", PluginPermissions::default());
    });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.plugins.plugins[0].remote_images.lock().unwrap().map.is_empty(),
        "permission change must clear cached remote image states"
    );
    assert_eq!(ok_hits.load(Ordering::Relaxed), 1, "revoked permission must not refetch");

    // Uninstall deletes the plugin image cache directory.
    rt.update(|s, _| {
        s.plugins.uninstall("netimg").unwrap();
    });
    assert!(!cache_dir.exists(), "uninstall must delete plugin image cache directory");

    let _ = srv.join();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn remote_image_cache_keeps_pending_when_evicting_oldest() {
    let mut cache = RemoteImageCache::default();
    cache.insert("https://a/0.png".into(), VerifyState::Pending);
    for i in 1..MAX_REMOTE_IMAGE_ENTRIES {
        cache.insert(format!("https://a/{i}.png"), VerifyState::Denied);
    }
    cache.insert("https://a/new.png".into(), VerifyState::Allowed(PathBuf::from("new.img")));
    assert!(matches!(cache.get("https://a/0.png"), Some(VerifyState::Pending)));
    assert!(cache.get("https://a/1.png").is_none());
    assert!(cache.get("https://a/new.png").is_some());
}

#[test]
fn remote_image_transient_failure_uses_cooldown_without_retry_loop() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = hits.clone();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();
    let srv = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf);
                    hits_srv.fetch_add(1, Ordering::Relaxed);
                    let _ = stream.write_all(b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let tmp = make_temp_dir("remote-img-cooldown");
    let plugins_dir = tmp.join("plugins");
    let p_dir = plugins_dir.join("netcool");
    let root = tmp.join("root");
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let url = format!("http://127.0.0.1:{port}/cover.png");
    std::fs::write(
        p_dir.join("init.js"),
        format!(
            r#"const ui = require("@rune/ui");
module.exports = {{
name: "NetCool",
permissions: {{ network: ["127.0.0.1"] }},
commands: [{{
    id: "show",
    label: "Show",
    view() {{
        return ui.col({{ w: "full", h: "full" }}, [
            ui.image({{ key: "img-cool", url: "{url}", w: 64, h: 96 }})
        ]);
    }}
}}]
}};"#
        ),
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let mut s = State::placeholder();
    s.plugins.set_state_path(state_path);
    s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    s.plugins.set_permissions(
        "netcool",
        PluginPermissions { read_files: false, open_files: false, network: vec!["127.0.0.1".into()] },
    );
    s.panes[0].go(Location::Local(root.clone()));
    s.panes[0].plugin_view = Some((0, 0, s.panes[0].moves));
    s.plugins.sync_roots(vec![root.clone()], std::slice::from_ref(&root));

    fn render_cool(s: &State, cx: &mut rune::Cx<State>) -> El {
        let Some((pi, ci, _)) = s.panes[0].plugin_view else { return rune::el() };
        let Location::Local(ref dir) = s.panes[0].loc else { return rune::el() };
        s.plugins.render_pane_view(0, pi, ci, dir, s.panes[0].version, cx.system_dark())
    }

    let mut rt = rune::Runtime::new(s, render_cool, (400.0, 300.0), rune::Env::new(false, 1.0));
    let deadline = Instant::now() + Duration::from_secs(3);
    rt.frame(1.0 / 60.0);
    while Instant::now() < deadline && (!rt.state.plugins.settled() || hits.load(Ordering::Relaxed) == 0) {
        std::thread::sleep(Duration::from_millis(10));
        rt.update(|s, tx| {
            let _ = s.plugins.poll(0.05, tx);
        });
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.plugins.settled(), "transient failure must settle instead of tight-looping");
    // Additional forced redraws must hit Cooldown and never issue another HTTP request.
    for _ in 0..5 {
        rt.update(|s, _| {
            s.panes[0].version += 1;
        });
        rt.frame(1.0 / 60.0);
    }
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(hits.load(Ordering::Relaxed), 1, "transient failure must enter cooldown after 1 attempt");
    let guard = rt.state.plugins.plugins[0].remote_images.lock().unwrap();
    assert!(matches!(guard.get(&url), Some(VerifyState::Cooldown(_))));
    drop(guard);

    stop.store(true, Ordering::Release);
    let _ = srv.join();
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn settings_api_reads_live_validates_and_clears_on_uninstall() {
    let tmp = make_temp_dir("settings-api");
    let plugins_dir = tmp.join("plugins");
    let p_dir = plugins_dir.join("cfg");
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::write(
        p_dir.join("init.js"),
        r#"const oe = require("@openexplorer");
module.exports = {
name: "CfgPlugin",
settings: [
    { id: "mode", label: "Mode", description: "Grid mode", secret: false },
    { id: "sgdbApiKey", label: "API Key", description: "Secret key", secret: true }
],
readAll() {
    return {
        mode: oe.settings.get("mode") ?? null,
        key: oe.settings.get("sgdbApiKey") ?? null,
        unknown: oe.settings.get("undeclared") ?? null
    };
}
};"#,
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let mut plugins = Plugins::default();
    plugins.set_state_path(state_path.clone());
    plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    assert_eq!(plugins.plugins[0].settings_defs().len(), 2);

    let read_all = |ps: &Plugins| {
        let sc = ps.plugins[0].script.as_ref().unwrap();
        let f = sc
            .module()
            .and_then(|m| sc.with_ctx(|ctx| m.get_fn(ctx, "readAll")).flatten())
            .unwrap();
        sc.eval_fn(&f, &[]).unwrap()
    };

    let r0 = read_all(&plugins);
    assert!(matches!(r0.get("mode"), Data::Nil));
    assert!(matches!(r0.get("key"), Data::Nil));
    assert!(matches!(r0.get("unknown"), Data::Nil));

    // Validation rejects control characters and > 4 KB values with localized errors, without saving partial values.
    let err_ctrl = plugins
        .set_plugin_settings("cfg", BTreeMap::from([("mode".into(), "bad\nline".into())]))
        .unwrap_err();
    assert_eq!(err_ctrl, tr!("plugins.err_setting_control_chars", label = "Mode"));
    let err_len = plugins
        .set_plugin_settings(
            "cfg",
            BTreeMap::from([("mode".into(), "ok".into()), ("sgdbApiKey".into(), "x".repeat(4097))]),
        )
        .unwrap_err();
    assert_eq!(err_len, tr!("plugins.err_setting_too_long", label = "API Key"));
    assert!(matches!(read_all(&plugins).get("mode"), Data::Nil));

    // Live update makes both plain and secret values immediately visible to JS without restart.
    plugins
        .set_plugin_settings(
            "cfg",
            BTreeMap::from([
                ("mode".into(), "  compact  ".into()),
                ("sgdbApiKey".into(), "secret_123".into()),
                ("undeclared".into(), "ignored".into()),
            ]),
        )
        .expect("save settings");
    let r1 = read_all(&plugins);
    assert_eq!(r1.get("mode").as_str(), Some("compact"));
    assert_eq!(r1.get("key").as_str(), Some("secret_123"));
    assert!(matches!(r1.get("unknown"), Data::Nil));

    // Plain settings persist on disk, while secret values stay out of plaintext state JSON.
    let state_txt = std::fs::read_to_string(&state_path).unwrap();
    assert!(state_txt.contains("\"compact\""));
    assert!(!state_txt.contains("secret_123"));

    let mut restarted = Plugins::default();
    restarted.set_state_path(state_path.clone());
    restarted.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    let r2 = read_all(&restarted);
    assert_eq!(r2.get("mode").as_str(), Some("compact"));
    // In cfg!(test), OS keyring lookup is skipped cleanly so secret stays empty after restart.
    assert!(matches!(r2.get("key"), Data::Nil));

    // Even when cached state.meta is missing/stale on startup, scan_dir refreshes setting_values
    // against newly parsed module.exports.settings so saved plain values remain readable.
    restarted.state.meta.clear();
    restarted.save_state();
    let mut stale_restart = Plugins::default();
    stale_restart.set_state_path(state_path.clone());
    stale_restart.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    let r3 = read_all(&stale_restart);
    assert_eq!(r3.get("mode").as_str(), Some("compact"));

    stale_restart.uninstall("cfg").unwrap();
    assert!(!stale_restart.state.settings.contains_key("cfg"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn folder_plugin_view_persists_across_navigation_restart_rename_and_clear() {
    let tmp = make_temp_dir("folder-view-persist");
    let plugins_dir = tmp.join("plugins");
    let g_dir = plugins_dir.join("games");
    let games_dir = tmp.join("Games");
    let other_dir = tmp.join("Other");
    let renamed_dir = tmp.join("RenamedGames");
    std::fs::create_dir_all(&g_dir).unwrap();
    std::fs::create_dir_all(&games_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::create_dir_all(&renamed_dir).unwrap();
    std::fs::write(
        g_dir.join("init.js"),
        r#"const ui = require("@rune/ui");
module.exports = {
name: "Games",
commands: [{ id: "games", label: "Show as games", view() { return ui.text("games"); } }]
};"#,
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let mut plugins = Plugins::default();
    plugins.set_state_path(state_path.clone());
    plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    let gi = plugins.index_of("games").unwrap();

    // 1. Mark games_dir -> persists in plugins-state.json.
    plugins.remember_folder_view(&games_dir, Some(("games", "games")));
    let mut panes: [crate::model::Pane; crate::MAX_PANES] =
        std::array::from_fn(|_| crate::model::Pane::new(Location::Local(games_dir.clone())));
    plugins.apply_saved_view(&mut panes[0]);
    assert_eq!(panes[0].plugin_view, Some((gi, 0, panes[0].moves)));

    // 2. Navigate away clears plugin_view; returning (even with trailing slash / case difference) restores it.
    panes[0].go(Location::Local(other_dir.clone()));
    plugins.apply_saved_view(&mut panes[0]);
    assert!(panes[0].plugin_view.is_none());

    let with_slash = PathBuf::from(format!("{}{}", games_dir.display(), std::path::MAIN_SEPARATOR));
    panes[0].go(Location::Local(with_slash));
    plugins.apply_saved_view(&mut panes[0]);
    assert_eq!(panes[0].plugin_view, Some((gi, 0, panes[0].moves)));
    if crate::ops::IGNORES_CASE {
        let upper = PathBuf::from(games_dir.to_string_lossy().to_uppercase());
        panes[0].go(Location::Local(upper));
        plugins.apply_saved_view(&mut panes[0]);
        assert_eq!(panes[0].plugin_view, Some((gi, 0, panes[0].moves)));
    }

    // 3. Restart restores on both active pane and stashed background tab.
    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.plugins.set_state_path(state_path.clone());
    s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    s.panes[0] = crate::model::Pane::new(Location::Local(games_dir.clone()));
    crate::tabs::open_tab_behind(&mut s, 0, Location::Local(games_dir.clone()));
    s.tabs[0].items.last_mut().unwrap().pane.as_mut().unwrap().plugin_view = None;
    s.plugins.apply_saved_views(&mut s.panes, &mut s.tabs);
    assert_eq!(s.panes[0].plugin_view, Some((gi, 0, 0)));
    assert_eq!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view, Some((gi, 0, 0)));
    let mut plain_pane = crate::model::Pane::new(Location::Local(other_dir.clone()));
    s.plugins.apply_saved_view(&mut plain_pane);
    assert!(plain_pane.plugin_view.is_none());

    // 4. Disable hides it; re-enabling restores automatically via reconcile_views.
    s.plugins.set_enabled("games", false).unwrap();
    s.plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
    assert!(s.panes[0].plugin_view.is_none());
    assert!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view.is_none());
    s.plugins.set_enabled("games", true).unwrap();
    s.plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
    assert_eq!(s.panes[0].plugin_view, Some((gi, 0, 0)));
    assert_eq!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view, Some((gi, 0, 0)));

    // 5. Renaming moves the saved folder view key to renamed_dir.
    s.plugins.remap_folder_views(&games_dir, &renamed_dir);
    assert!(s.plugins.saved_folder_view(&games_dir).is_none());
    assert_eq!(s.plugins.saved_folder_view(&renamed_dir), Some((gi, 0)));

    // 6. Explicit clear removes saved state; uninstall cleans up any remaining folder_views for the plugin.
    s.plugins.remember_folder_view(&renamed_dir, None);
    assert!(s.plugins.saved_folder_view(&renamed_dir).is_none());
    s.plugins.remember_folder_view(&other_dir, Some(("games", "games")));
    assert_eq!(s.plugins.saved_folder_view(&other_dir), Some((gi, 0)));
    s.plugins.uninstall("games").unwrap();
    assert!(s.plugins.state.folder_views.is_empty());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn folder_plugin_view_respects_picker_errors_tabs_repoint_and_state_sanitization() {
    let tmp = make_temp_dir("folder-view-wiring");
    let plugins_dir = tmp.join("plugins");
    let g_dir = plugins_dir.join("games");
    let games_dir = tmp.join("Games");
    let sub_dir = games_dir.join("Sub");
    let renamed_dir = tmp.join("RenamedGames");
    let other_dir = tmp.join("Other");
    let missing_dir = tmp.join("MissingMarked");
    std::fs::create_dir_all(&g_dir).unwrap();
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::create_dir_all(&renamed_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::write(
        g_dir.join("init.js"),
        r#"const ui = require("@rune/ui");
module.exports = {
name: "Games",
commands: [{ id: "games", label: "Show as games", view() { return ui.text("games"); } }]
};"#,
    )
    .unwrap();

    let state_path = tmp.join("plugins-state.json");
    let mut s = State::placeholder();
    s.is_placeholder = false;
    s.settings.pane_layout = crate::settings::PaneLayout::Two;
    s.plugins.set_state_path(state_path.clone());
    s.plugins.start(&plugins_dir, dummy_cache(), Arc::new(|| {}), None);
    let gi = s.plugins.index_of("games").unwrap();

    s.plugins.remember_folder_view(&games_dir, Some(("games", "games")));
    s.plugins.remember_folder_view(&sub_dir, Some(("games", "games")));
    s.plugins.remember_folder_view(&missing_dir, Some(("games", "games")));

    // 1. Navigating from an errored pane into a healthy marked folder updates allowed_roots immediately.
    s.panes[0].error = Some("previous folder error".into());
    crate::switch(&mut s, 0, Location::Local(games_dir.clone()));
    assert!(s.panes[0].error.is_none());
    assert_eq!(s.panes[0].plugin_view, Some((gi, 0, s.panes[0].moves)));
    assert!(
        s.plugins.current_roots().contains(&games_dir),
        "switch must sync allowed_roots after list clears pane.error"
    );

    // 2. Navigating into an unreadable/missing marked folder must not add it to allowed_roots.
    crate::switch(&mut s, 0, Location::Local(missing_dir.clone()));
    assert!(s.panes[0].error.is_some());
    assert!(!s.plugins.current_roots().contains(&missing_dir));

    // 3. PICKER_PANE never activates saved views and set_view_mode on it never clears saved state.
    crate::switch(&mut s, crate::PICKER_PANE, Location::Local(games_dir.clone()));
    assert!(s.panes[crate::PICKER_PANE].plugin_view.is_none());
    s.panes[crate::PICKER_PANE].plugin_view = Some((gi, 0, s.panes[crate::PICKER_PANE].moves));
    s.plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
    assert!(s.panes[crate::PICKER_PANE].plugin_view.is_none());
    crate::set_view_mode(&mut s, crate::PICKER_PANE, crate::model::ViewMode::Grid(2));
    assert_eq!(s.plugins.saved_folder_view(&games_dir), Some((gi, 0)));

    // 4. set_view_mode on an unmarked pane/disabled plugin preserves saved views,
    //    while exiting an active plugin view clears & syncs across panes and stashed tabs.
    crate::switch(&mut s, 0, Location::Local(games_dir.clone()));
    crate::switch(&mut s, 1, Location::Local(games_dir.clone()));
    crate::tabs::open_tab_behind(&mut s, 0, Location::Local(games_dir.clone()));
    assert_eq!(s.panes[1].plugin_view, Some((gi, 0, s.panes[1].moves)));
    assert!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view.is_some());

    s.plugins.set_enabled("games", false).unwrap();
    s.plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
    crate::set_view_mode(&mut s, 0, crate::model::ViewMode::Details);
    assert_eq!(
        s.plugins.state.folder_views.get(&folder_view_key(&games_dir).unwrap()),
        Some(&("games".to_string(), "games".to_string())),
        "set_view_mode while disabled (no active plugin_view) must not wipe saved state"
    );
    s.plugins.set_enabled("games", true).unwrap();
    s.plugins.reconcile_views(None, &mut s.panes, &mut s.tabs);
    assert_eq!(s.panes[0].plugin_view, Some((gi, 0, s.panes[0].moves)));

    crate::set_view_mode(&mut s, 0, crate::model::ViewMode::Details);
    assert!(s.plugins.saved_folder_view(&games_dir).is_none());
    assert!(s.panes[0].plugin_view.is_none());
    assert!(s.panes[1].plugin_view.is_none());
    assert!(s.tabs[0].items.last().unwrap().pane.as_ref().unwrap().plugin_view.is_none());

    // 5. tabs::repoint remaps marked folder + nested subfolders on rename and removes them on delete.
    s.plugins.remember_folder_view(&games_dir, Some(("games", "games")));
    crate::tabs::repoint(
        &mut s,
        &Location::Local(games_dir.clone()),
        Some(&Location::Local(renamed_dir.clone())),
    );
    assert!(s.plugins.saved_folder_view(&games_dir).is_none());
    assert_eq!(s.plugins.saved_folder_view(&renamed_dir), Some((gi, 0)));
    assert_eq!(s.plugins.saved_folder_view(&renamed_dir.join("Sub")), Some((gi, 0)));
    crate::tabs::repoint(&mut s, &Location::Local(renamed_dir.clone()), None);
    assert!(s.plugins.saved_folder_view(&renamed_dir).is_none());
    assert!(s.plugins.saved_folder_view(&renamed_dir.join("Sub")).is_none());

    // 6. StoredPluginState::load drops invalid/relative/traversal entries and enforces MAX_SAVED_FOLDER_VIEWS.
    let mut raw_map = serde_json::Map::new();
    raw_map.insert("relative/path".into(), serde_json::json!(["games", "games"]));
    raw_map.insert(
        format!("{}{}..{}bad", games_dir.display(), std::path::MAIN_SEPARATOR, std::path::MAIN_SEPARATOR),
        serde_json::json!(["games", "games"]),
    );
    raw_map.insert(games_dir.display().to_string(), serde_json::json!(["../evil", "games"]));
    for i in 0..(MAX_SAVED_FOLDER_VIEWS + 10) {
        let p = tmp.join(format!("Cap_{i:04}"));
        raw_map.insert(p.display().to_string(), serde_json::json!(["games", "games"]));
    }
    let poisoned = serde_json::json!({ "folder_views": raw_map });
    std::fs::write(&state_path, serde_json::to_vec(&poisoned).unwrap()).unwrap();
    let loaded = StoredPluginState::load(&state_path);
    assert_eq!(loaded.folder_views.len(), MAX_SAVED_FOLDER_VIEWS);
    assert!(!loaded.folder_views.keys().any(|k| k.contains("relative") || k.contains("..")));

    let _ = std::fs::remove_dir_all(&tmp);
}
