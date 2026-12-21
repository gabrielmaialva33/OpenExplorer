use std::sync::mpsc::channel;

use super::*;
use crate::pane::entry_of_search;
use crate::runtime::NOTICE_SECS;

/// What a running transfer queue costs the window: 40 downloads advancing, each tick
/// through `poll`, the view and a frame, as the real loop does (no GPU). Run it with
/// `cargo test --release -p openexplorer -- --ignored --nocapture queue_progress_cost`.
#[test]
#[ignore = "benchmark"]
fn queue_progress_cost() {
    use std::sync::atomic::Ordering::Relaxed;
    let mut s = init();
    let end = |i: usize| transfers::End::local(std::path::Path::new(&format!(r"C:\Dados\Arquivo {i}.bin")));
    let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Download, (0..40).map(|i| (end(i), end(i))));
    for t in &s.transfers {
        t.progress.size(1 << 34);
        t.progress.begin();
    }
    let rows: Vec<_> = s.transfers.iter().map(|t| t.progress.clone()).collect();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let mut tick = |rt: &mut rune::Runtime<State>| {
        for p in &rows {
            p.bytes.fetch_add(3 << 20, Relaxed);
        }
        now += 0.1;
        rt.update_if(|s, tx| poll(s, now, tx));
        rt.frame(0.1);
    };
    for _ in 0..50 {
        tick(&mut rt);
    }
    let mut runs = Vec::new();
    for _ in 0..9 {
        let started = std::time::Instant::now();
        for _ in 0..200 {
            tick(&mut rt);
        }
        runs.push(started.elapsed().as_secs_f64() * 1e6 / 200.0);
    }
    runs.sort_by(f64::total_cmp);
    println!("queue tick: {:.0} µs best, {:.0} µs median of 9 runs of 200", runs[0], runs[4]);
    drop(batch);
}

/// Transferring local files into a folder with collisions prompts via Dialog::Conflict,
/// supports Replace, Skip, KeepBoth, ReplaceNewer, Apply-to-all, and Cancel.
#[test]
fn a_transfer_into_existing_files_prompts_and_honours_choices() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let root = std::env::temp_dir().join(format!("oe-conflict-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let src_dir = root.join("src");
    let dst_dir = root.join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("a.txt"), "new-a").unwrap();
    std::fs::write(src_dir.join("b.txt"), "new-b").unwrap();
    std::fs::write(dst_dir.join("a.txt"), "old-a").unwrap();
    std::fs::write(dst_dir.join("b.txt"), "old-b").unwrap();

    let sources = vec![src_dir.join("a.txt"), src_dir.join("b.txt")];
    actions::local_transfer(&mut s, transfers::Op::Copy, sources, dst_dir.clone(), vec![], None);

    let start = std::time::Instant::now();
    let mut prompts = 0usize;
    while start.elapsed() < std::time::Duration::from_secs(10) {
        poll(&mut s, 0.0, &mut Tx::default());
        if matches!(&s.dialog, Some(actions::Dialog::Conflict(_))) {
            prompts += 1;
            if prompts == 1 {
                actions::answer_conflict(&mut s, Some(conflict::Choice::Skip));
            } else {
                actions::answer_conflict(&mut s, Some(conflict::Choice::KeepBoth));
            }
        }
        if !actions::transfers_running(&s) && s.dialog.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(prompts, 2);
    assert_eq!(std::fs::read_to_string(dst_dir.join("a.txt")).unwrap(), "old-a");
    assert_eq!(std::fs::read_to_string(dst_dir.join("b.txt")).unwrap(), "old-b");
    assert_eq!(std::fs::read_to_string(dst_dir.join("b (2).txt")).unwrap(), "new-b");

    // Cancel from the conflict dialog aborts remaining items cleanly.
    clash_scene(&mut s, true);
    assert!(matches!(&s.dialog, Some(actions::Dialog::Conflict(p)) if p.may_have_more && !p.apply_all));
    actions::toggle_conflict_all(&mut s);
    assert!(matches!(&s.dialog, Some(actions::Dialog::Conflict(p)) if p.apply_all));
    actions::answer_conflict(&mut s, None);
    assert!(s.dialog.is_none());
    let _ = std::fs::remove_dir_all(&root);
}

/// A local copy of 300 files, a folder of 50 and a name already in the destination: every
/// file arrives whole, the clash asks once and, skipped, stays as it was, and Desfazer takes
/// back each of the 301 items copied. Where the disk takes it, the files go several at once.
#[test]
fn a_local_copy_of_many_files_arrives_whole_and_can_be_undone() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let root = std::env::temp_dir().join(format!("oe-many-local-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (src, dst) = (root.join("src"), root.join("dst"));
    std::fs::create_dir_all(src.join("pasta")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    // The clash first: the rows that go together are then not the first ones in the queue.
    std::fs::write(src.join("ja.txt"), "novo").unwrap();
    std::fs::write(dst.join("ja.txt"), "velho").unwrap();
    let mut sources = vec![src.join("ja.txt")];
    for i in 0..300 {
        let file = src.join(format!("f{i:03}.txt"));
        std::fs::write(&file, format!("arquivo {i}")).unwrap();
        sources.push(file);
    }
    for i in 0..50 {
        std::fs::write(src.join("pasta").join(format!("p{i:02}.txt")), format!("pasta {i}")).unwrap();
    }
    sources.push(src.join("pasta"));
    println!("{} files at once into {}", ops::copy_threads(false, &sources, &dst), dst.display());

    actions::local_transfer(&mut s, transfers::Op::Copy, sources, dst.clone(), vec![], None);
    let (mut prompts, mut record) = (0, None);
    while record.is_none() {
        match s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("the copy answers") {
            Msg::Conflict(mut prompt) => {
                prompts += 1;
                let reply = prompt.reply.take().expect("the copy waits for the answer");
                let _ = reply.send(conflict::Reply::Choose { choice: conflict::Choice::Skip, apply_all: false });
            }
            Msg::Undo(undo::Answer::Did { record: r, result, .. }) => {
                assert!(result.is_ok(), "{result:?}");
                record = Some(r.expect("the copies are kept for Desfazer"));
            }
            _ => {}
        }
    }
    let record = record.unwrap();
    assert_eq!(prompts, 1);
    for i in 0..300 {
        assert_eq!(std::fs::read_to_string(dst.join(format!("f{i:03}.txt"))).unwrap(), format!("arquivo {i}"));
    }
    for i in 0..50 {
        assert_eq!(std::fs::read_to_string(dst.join("pasta").join(format!("p{i:02}.txt"))).unwrap(), format!("pasta {i}"));
    }
    assert_eq!(std::fs::read_to_string(dst.join("ja.txt")).unwrap(), "velho");
    assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 302, "nothing else, no part file");
    assert_eq!(record.steps.len(), 301);
    assert_eq!(record.what, tr!("actions.copy_items", items = actions::count(301)));
    // Each row of the queue ended as its own item did: the clash skipped, every other done.
    let rows = &s.transfers[s.transfers.len() - 302..];
    assert_eq!(rows[0].progress.stage(), ops::Stage::Skipped);
    assert!(rows[1..].iter().all(|r| r.progress.stage() == ops::Stage::Done));
    let _ = std::fs::remove_dir_all(&root);
}

/// Replaying Desfazer and Refazer on a parallel `local_transfer` Copy record restores and
/// recycles cleanly, and a Move record excludes any failed row while undoing/redoing the rest.
#[test]
fn parallel_local_transfer_undo_and_redo_replay_cleanly() {
    // 1. Copy record: replay Undo (moves copies to Recycle Bin) then Redo (restores them back
    // so nothing stays in the Recycle Bin).
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let root = std::env::temp_dir().join(format!("oe-undo-replay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (src, dst) = (root.join("src"), root.join("dst"));
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let mut sources = vec![src.join("sub")];
    std::fs::write(src.join("sub/in.txt"), "inside").unwrap();
    for i in 0..4 {
        let f = src.join(format!("c{i}.txt"));
        std::fs::write(&f, format!("copy {i}")).unwrap();
        sources.push(f);
    }
    actions::local_transfer(&mut s, transfers::Op::Copy, sources, dst.clone(), vec![], None);
    let mut answer = None;
    while answer.is_none() {
        if let Msg::Undo(a @ undo::Answer::Did { .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("copy done") {
            answer = Some(a);
        }
    }
    undo::arrived(&mut s, answer.unwrap());
    assert_eq!(s.undo.lens(), (1, 0));

    // Undo copies -> destination emptied (if destination has a Recycle Bin).
    if undo::has_recycle_bin(&dst) {
        undo::undo(&mut s, false);
        let mut undone = None;
        while undone.is_none() {
            if let Msg::Undo(a @ undo::Answer::Undid { .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("undo done") {
                undone = Some(a);
            }
        }
        let undone = undone.unwrap();
        if let undo::Answer::Undid { ref result, .. } = undone {
            assert!(result.is_ok(), "copy undo failed: {result:?}");
        }
        undo::arrived(&mut s, undone);
        assert_eq!(std::fs::read_dir(&dst).unwrap().count(), 0, "undo must remove all copied items");

        // Redo copies -> items restored out of Recycle Bin back to dst.
        undo::undo(&mut s, true);
        let mut redone = None;
        while redone.is_none() {
            if let Msg::Undo(a @ undo::Answer::Undid { .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("redo done") {
                redone = Some(a);
            }
        }
        let redone = redone.unwrap();
        #[cfg(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        {
            if let undo::Answer::Undid { ref result, .. } = redone {
                assert!(result.is_ok(), "copy redo failed: {result:?}");
            }
            undo::arrived(&mut s, redone);
            assert_eq!(std::fs::read_to_string(dst.join("sub/in.txt")).unwrap(), "inside");
            assert_eq!(std::fs::read_to_string(dst.join("c0.txt")).unwrap(), "copy 0");
        }
        #[cfg(not(any(windows, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))))]
        {
            if let undo::Answer::Undid { ref result, .. } = redone {
                assert!(
                    matches!(result, Err(msg) if msg.contains(t!("undo.restoring_from_the_recycle_bin"))),
                    "unexpected copy redo result on platform without Recycle Bin restore: {result:?}"
                );
            }
            undo::arrived(&mut s, redone);
        }
    }

    // 2. Pooled Move (simulated directly through `transfer_fresh` + `undo::Rec` so it exercises
    // the parallel pool even on a single-volume machine) with one failed row excluded from
    // Undo, followed by real `undo::undo` + redo replay through `State`.
    let (msrc, mdst) = (root.join("msrc"), root.join("mdst"));
    std::fs::create_dir_all(msrc.join("ok_dir")).unwrap();
    std::fs::create_dir_all(msrc.join("bad_dir")).unwrap();
    std::fs::create_dir_all(&mdst).unwrap();
    std::fs::write(msrc.join("ok_dir/a.txt"), "ok").unwrap();
    std::fs::write(msrc.join("loose.txt"), "loose").unwrap();
    std::fs::write(msrc.join("bad_dir/b.txt"), "stay").unwrap();
    // Pre-create `mdst/bad_dir` so `bad_dir` fails in `gather` while `ok_dir` and `loose.txt`
    // move in the pool.
    std::fs::create_dir(mdst.join("bad_dir")).unwrap();

    let move_sources = [msrc.join("ok_dir"), msrc.join("loose.txt"), msrc.join("bad_dir")];
    let progs: Vec<ops::Progress> = move_sources.iter().map(|_| ops::Progress::new(None)).collect();
    let rows: Vec<(&std::path::Path, &ops::Progress)> = move_sources.iter().map(PathBuf::as_path).zip(progs.iter()).collect();
    let rec = undo::Rec::default();
    ops::transfer_fresh(&rows, &mdst, true, 4, &|_, res| {
        if let Ok(ops::TransferOutcome::Moved { from, to, replaced: false }) = res {
            rec.add([undo::Step::Move { from: to, to: from }]);
        }
    });
    let msg = undo::did(&rec, |n| tr!("actions.move_items", items = actions::count(n)), vec![], Ok("moved".into()));
    let Msg::Undo(did_ans) = msg else { unreachable!() };
    if let undo::Answer::Did { record: Some(ref r), .. } = did_ans {
        assert_eq!(r.steps.len(), 2, "failed row must be excluded from Undo record: {r:?}");
    } else {
        panic!("expected move Undo record");
    }
    undo::arrived(&mut s, did_ans);
    assert!(msrc.join("bad_dir/b.txt").is_file(), "failed row source stays");
    assert!(!msrc.join("loose.txt").exists() && mdst.join("loose.txt").is_file());

    // Undo the move -> moved items return to `msrc`.
    undo::undo(&mut s, false);
    let mut move_undone = None;
    while move_undone.is_none() {
        if let Msg::Undo(a @ undo::Answer::Undid { .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("move undo") {
            move_undone = Some(a);
        }
    }
    let move_undone = move_undone.unwrap();
    if let undo::Answer::Undid { ref result, .. } = move_undone {
        assert!(result.is_ok(), "move undo failed: {result:?}");
    }
    undo::arrived(&mut s, move_undone);
    assert_eq!(std::fs::read_to_string(msrc.join("loose.txt")).unwrap(), "loose");
    assert_eq!(std::fs::read_to_string(msrc.join("ok_dir/a.txt")).unwrap(), "ok");
    assert!(!mdst.join("loose.txt").exists());

    // Redo the move -> moved items go back to `mdst`.
    undo::undo(&mut s, true);
    let mut move_redone = None;
    while move_redone.is_none() {
        if let Msg::Undo(a @ undo::Answer::Undid { .. }) = s.inbox.recv_timeout(std::time::Duration::from_secs(30)).expect("move redo") {
            move_redone = Some(a);
        }
    }
    let move_redone = move_redone.unwrap();
    if let undo::Answer::Undid { ref result, .. } = move_redone {
        assert!(result.is_ok(), "move redo failed: {result:?}");
    }
    assert_eq!(std::fs::read_to_string(mdst.join("loose.txt")).unwrap(), "loose");
    assert_eq!(std::fs::read_to_string(mdst.join("ok_dir/a.txt")).unwrap(), "ok");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn conflict_dialog_lays_out_in_light_and_dark_themes() {
    for dark in [false, true] {
        let mut s = init();
        s.settings.theme = if dark { settings::Theme::Dark } else { settings::Theme::Light };
        clash_scene(&mut s, true);
        let mut rt = rune::Runtime::new(s, ui::view, (1400.0, 900.0), rune::Env::new(dark, 1.0));
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        for key in ["conflict-replace", "conflict-skip", "conflict-keep-both", "conflict-replace-newer", "conflict-cancel"] {
            let found = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key} (dark={dark})"));
            assert!(found.rect[2] > 0.0 && found.rect[3] > 0.0, "{key} has empty rect: {:?}", found.rect);
        }
    }
}

#[test]
fn a_streamed_listing_keeps_every_page() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.panes[1].go(Location::Drive { email: "t@t".into(), space: Space::Shared { id: "0AAx".into(), name: "x".into() }, path: vec![("big".into(), "Grande".into())] });
    s.live[1].store(7, Ordering::Relaxed);
    let pages = [1000, 1000, 1000, 1000, 1000, 720];
    let mut from = 0;
    for (i, n) in pages.iter().enumerate() {
        let part = Part::Page { first: i == 0, more: i + 1 < pages.len() };
        s.outbox.send(Msg::Listed { pane: 1, request: 7, part, result: Ok(entries(from, *n)), at: None }).unwrap();
        from += n;
    }
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(s.panes[1].entries.len(), 5720);
    assert!(!s.panes[1].loading);
}

/// Each item a Drive job moved shows in its new folder as soon as Google answered: it leaves
/// the pane it came from and arrives, in order, in the one it went to, the kept listings
/// with them. The job's end then reads neither folder again, unless the panes missed a
/// change (a merge) or a listing of the folder was still coming in.
#[test]
fn a_drive_move_shows_as_google_answers_each_item() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let file = |id: &str, name: &str| Entry { id: id.into(), name: name.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let folder = |id: &str| Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![(id.into(), id.into())] };
    let (left, right) = (folder("a"), folder("b"));
    for (p, loc, items) in [(0, &left, vec![file("1", "nota.txt"), file("2", "foto.jpg")]), (1, &right, vec![file("3", "zebra.txt")])] {
        s.panes[p].go(loc.clone());
        s.panes[p].set_entries(Ok(items.clone()));
        s.cache.put(cache::key(loc).unwrap(), Arc::new(items), None);
    }
    s.panes[1].selected.insert("3".into());
    s.panes[0].selected = ["1".to_string(), "2".to_string()].into();
    let names = |s: &State, p: usize| s.panes[p].entries.iter().map(|e| e.name.clone()).collect::<Vec<_>>();
    let kept = |s: &State, loc: &Location| {
        let mut ids: Vec<String> = s.cache.get(&cache::key(loc).unwrap()).unwrap().entries.iter().map(|e| e.id.clone()).collect();
        ids.sort();
        ids
    };

    // "nota.txt" moved, as Google has it now (renamed on the way, say).
    let there = Entry { name: "nota (2).txt".into(), ..file("1", "nota.txt") };
    s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: Some((left.clone(), "1".into())), arrived: Some((right.clone(), there)) }))).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(names(&s, 0), ["foto.jpg"]);
    assert_eq!(names(&s, 1), ["nota (2).txt", "zebra.txt"], "in the pane's order");
    assert_eq!(s.panes[0].selected, ["2".to_string()].into(), "what left isn't selected");
    assert_eq!((kept(&s, &left), kept(&s, &right)), (vec!["2".to_string()], vec!["1".to_string(), "3".to_string()]));
    // One that replaced "zebra.txt": that one left.
    s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: Some((right.clone(), "3".into())), arrived: None }))).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(names(&s, 1), ["nota (2).txt"]);

    // Whether a folder is read again shows in its pane's request number: a reading starts a
    // real listing on another thread, whose answer (this machine's, without an account) may
    // come in during the same poll and end the loading.
    let reads = |s: &State| (s.live[0].load(Ordering::Relaxed), s.live[1].load(Ordering::Relaxed));

    // The job ends with every change taken: neither folder is read again.
    let before = reads(&s);
    s.outbox.send(Msg::Settled(vec![right.clone(), left.clone()])).unwrap();
    s.outbox.send(Msg::Done { reload: vec![right.clone(), left.clone()], result: Ok("Movido: 1 item.".into()) }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(reads(&s), before, "not read again");
    assert!(s.settled.is_empty(), "settled for that job only");
    assert_eq!(names(&s, 1), ["nota (2).txt"]);
    // A job whose changes the panes didn't all take, or a folder still listing, is read again.
    s.panes[0].loading = true;
    let before = reads(&s);
    s.outbox.send(Msg::Settled(vec![right.clone(), left.clone()])).unwrap();
    s.outbox.send(Msg::Done { reload: vec![right.clone(), left.clone()], result: Ok(String::new()) }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(reads(&s), (before.0 + 1, before.1), "only the folder still listing is read again");
    let before = reads(&s);
    s.outbox.send(Msg::Done { reload: vec![right.clone()], result: Ok(String::new()) }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(reads(&s), (before.0, before.1 + 1), "read again");

    // Moved out of search results, the item leaves the folder Drive named, by its id alone,
    // in the pane that shows it there.
    s.panes[0].loading = false;
    let named = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![("a".into(), String::new())] };
    s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: Some((named, "2".into())), arrived: None }))).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(names(&s, 0).is_empty() && kept(&s, &left).is_empty());
    // A pane still reading a folder when an item arrives there: the job's end reads it
    // again, settled or not, since that reading may predate the item.
    s.panes[1].loading = true;
    s.live[1].store(9, Ordering::Relaxed);
    s.outbox.send(Msg::Placed(Box::new(actions::Placed { left: None, arrived: Some((right.clone(), file("4", "nova.txt"))) }))).unwrap();
    s.outbox.send(Msg::Listed { pane: 1, request: 9, part: Part::WHOLE, result: Ok(vec![file("1", "nota (2).txt")]), at: None }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(!s.panes[1].loading && names(&s, 1) == ["nota (2).txt"], "the older listing landed over it");
    let before = reads(&s);
    s.outbox.send(Msg::Settled(vec![right.clone()])).unwrap();
    s.outbox.send(Msg::Done { reload: vec![right.clone()], result: Ok(String::new()) }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(reads(&s).1 == before.1 + 1 && s.relist.is_empty(), "read again");
}

/// A fresh listing's last page keeps where in the change log it's valid; a cached listing
/// the log proved unchanged ends the loading without touching what the pane shows, and an
/// answer for a folder left since is dropped.
#[test]
fn listings_keep_their_position_and_an_unchanged_one_just_stops_loading() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let loc = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![("pasta".into(), "Pasta".into())] };
    let k = cache::key(&loc).unwrap();
    s.panes[1].go(loc);
    s.live[1].store(7, Ordering::Relaxed);
    let at = |token: &str| Some(cache::Pos { token: token.into(), fetched: 1 });
    s.outbox.send(Msg::Listed { pane: 1, request: 7, part: Part::Page { first: true, more: true }, result: Ok(entries(0, 1000)), at: None }).unwrap();
    s.outbox.send(Msg::Listed { pane: 1, request: 7, part: Part::Page { first: false, more: false }, result: Ok(entries(1000, 5)), at: at("t1") }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert_eq!(s.cache.get(&k).map(|l| (l.entries.len(), l.pos.clone())), Some((1005, at("t1"))));
    // Opened again: the cached listing shows, then the log proves it unchanged.
    s.panes[1].loading = true;
    s.live[1].store(8, Ordering::Relaxed);
    let listing = cache::Listing { pos: at("t2"), ..s.cache.get(&k).unwrap().clone() };
    s.outbox.send(Msg::Unchanged { pane: 1, request: 7, listing: listing.clone() }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(s.panes[1].loading, "an answer for an older request is dropped");
    s.outbox.send(Msg::Unchanged { pane: 1, request: 8, listing }).unwrap();
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(!s.panes[1].loading);
    assert_eq!(s.panes[1].entries.len(), 1005);
    assert_eq!(s.cache.get(&k).unwrap().pos, at("t2"));
    // The app changed the folder itself: on reopening it's read whole.
    let here = s.panes[1].loc.clone();
    changed_here(&mut s, &[here]);
    assert_eq!(s.cache.get(&k).unwrap().pos, None);
}

/// Atualizar and every reload read a Drive folder whole; only opening it may skip that.
#[test]
fn only_opening_a_folder_may_keep_its_cached_listing() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let loc = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![] };
    assert!(checks(&s, &loc, false).0.is_some());
    let (check, provable) = checks(&s, &loc, true);
    assert!(check.is_none() && provable.is_some(), "a refresh still records where its listing is valid");
    let shared = Location::Drive { email: "t@t".into(), space: Space::Shared { id: "0A".into(), name: "E".into() }, path: vec![] };
    assert!(checks(&s, &shared, false).0.is_none());
}

/// Each message the notice starts for is said once: an error at once, anything else when
/// the reader is idle. Asked again while it shows, it isn't repeated; once it has gone, the
/// same words are said again.
#[test]
fn each_notice_is_announced_once() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let polite = |m: &str| vec![(m.to_string(), LiveRegion::Polite)];
    s.status = "Copiado: 3 itens.".into();
    assert_eq!(heard(&mut s, 0.0), polite("Copiado: 3 itens."));
    assert_eq!(heard(&mut s, 0.1), []);
    s.status = "Copiado: 3 itens.".into();
    assert_eq!(heard(&mut s, 1.0), []);
    // An operation that failed interrupts; the message after it doesn't.
    // (`Msg::Done` does this with its error; sent through `poll` it would write the log.)
    fail(&mut s, "Sem permissão para excluir.".into());
    assert_eq!(heard(&mut s, 1.6), [("Sem permissão para excluir.".to_string(), LiveRegion::Assertive)]);
    s.status = "Movido: 1 item.".into();
    assert_eq!(heard(&mut s, 2.0), polite("Movido: 1 item."));
    // Gone after its time, then said again.
    assert_eq!(heard(&mut s, 2.0 + NOTICE_SECS), []);
    assert!(s.status.is_empty());
    s.status = "Movido: 1 item.".into();
    assert_eq!(heard(&mut s, 10.0), polite("Movido: 1 item."));
}

#[test]
fn finished_downloads_stay_until_cleared_unless_auto_clear_is_on() {
    let mut s = init();
    s.settings = settings::Settings::default();
    assert!(!s.settings.clear_completed);

    let end = |name: &str| transfers::End::local(std::path::Path::new(name));
    let batch = transfers::queue(
        &mut s.transfers,
        None,
        transfers::Op::Download,
        [(end(r"C:\a.zip"), end(r"D:\a.zip")), (end(r"C:\b.zip"), end(r"D:\b.zip"))],
    );
    s.transfers[0].progress.begin();
    s.transfers[0].progress.end(Ok(()));
    s.transfers[1].progress.begin();
    s.transfers[1].progress.end(Err("falha".into()));

    // By default, completed transfers stay in the queue across `poll` and show the clear button.
    let mut tx = Tx::default();
    poll(&mut s, 0.1, &mut tx);
    assert_eq!(s.transfers.len(), 2);

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("queue-clear")));

    // Manual clear removes finished rows from the queue.
    rt.update(|s, _| {
        actions::clear_transfers(s);
        assert!(s.transfers.is_empty());

        // With `clear_completed` enabled, `poll` removes Done rows and keeps Failed ones.
        let batch2 = transfers::queue(
            &mut s.transfers,
            None,
            transfers::Op::Download,
            [(end(r"C:\c.zip"), end(r"D:\c.zip")), (end(r"C:\d.zip"), end(r"D:\d.zip"))],
        );
        s.transfers[0].progress.begin();
        s.transfers[0].progress.end(Ok(()));
        s.transfers[1].progress.begin();
        s.transfers[1].progress.end(Err("falha".into()));
        s.settings.clear_completed = true;
        poll(s, 0.2, &mut Tx::default());
        assert_eq!(s.transfers.len(), 1);
        assert_eq!(s.transfers[0].progress.stage(), ops::Stage::Failed);
        drop(batch2);
    });

    // The auto-clear option lives in Options -> Transfers, not General.
    rt.update(|s, _| {
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::General, &s.settings))));
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.elements().into_iter().any(|e| e.key.as_deref() == Some("opt-clear-done")));

    rt.update(|s, _| {
        s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings))));
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("opt-clear-done")));

    drop(batch);
}

/// Opções › Transferências takes the transfers at once typed, as the rule editor takes its
/// numbers: one past the bounds counts as the bound and shows so once the field is left, text
/// that is no number changes nothing, and ▲ ▼ step within the bounds.
#[test]
fn transfers_at_once_are_typed_or_stepped() {
    let mut s = init();
    s.settings = settings::Settings::default();
    s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings))));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    };
    let press = |rt: &mut rune::Runtime<State>, key: Key| {
        rt.key(KeyEvent { key, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
    };
    let typed = |rt: &mut rune::Runtime<State>, what: &str| {
        for ch in what.chars() {
            rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        }
        rt.frame(1.0 / 60.0);
    };
    let shown = |rt: &mut rune::Runtime<State>| {
        let mut out = (0, 0, String::new(), String::new());
        rt.update(|s, _| {
            let Some(actions::Dialog::Options(opt)) = &s.dialog else { panic!("Opções closed") };
            out = (s.settings.uploads, s.settings.downloads, opt.uploads.text.clone(), opt.downloads.text.clone());
        });
        out
    };
    assert_eq!(shown(&mut rt), (4, 4, "4".into(), "4".into()));

    // 4 erased and 7 typed in its place.
    click(&mut rt, "uploads");
    press(&mut rt, Key::End);
    press(&mut rt, Key::Backspace);
    typed(&mut rt, "7");
    assert_eq!(shown(&mut rt), (7, 4, "7".into(), "4".into()));
    // No number: nothing changes.
    typed(&mut rt, "x");
    assert_eq!(shown(&mut rt).0, 7);
    press(&mut rt, Key::Backspace);
    press(&mut rt, Key::Backspace);
    // 50, past the bounds: 10 is taken, and shows once Tab leaves the field.
    typed(&mut rt, "50");
    assert_eq!(shown(&mut rt), (10, 4, "50".into(), "4".into()));
    press(&mut rt, Key::Tab);
    assert_eq!(shown(&mut rt), (10, 4, "10".into(), "4".into()));
    // Left empty, the field shows again the number in use: 1, which erasing 10 went by.
    click(&mut rt, "uploads");
    press(&mut rt, Key::End);
    press(&mut rt, Key::Backspace);
    press(&mut rt, Key::Backspace);
    assert_eq!(shown(&mut rt), (1, 4, String::new(), "4".into()));
    press(&mut rt, Key::Tab);
    assert_eq!(shown(&mut rt), (1, 4, "1".into(), "4".into()));
    // And back to 10.
    click(&mut rt, "uploads");
    press(&mut rt, Key::End);
    press(&mut rt, Key::Backspace);
    typed(&mut rt, "10");
    assert_eq!(shown(&mut rt), (10, 4, "10".into(), "4".into()));

    // ▲ and ▼, and ▲ at the most changes nothing.
    click(&mut rt, "downloads-up");
    assert_eq!(shown(&mut rt), (10, 5, "10".into(), "5".into()));
    click(&mut rt, "downloads-dn");
    click(&mut rt, "downloads-dn");
    assert_eq!(shown(&mut rt), (10, 3, "10".into(), "3".into()));
    click(&mut rt, "uploads-up");
    assert_eq!(shown(&mut rt), (10, 3, "10".into(), "3".into()));

    // Opened again, Opções shows what was kept.
    rt.update(|s, _| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Transfers, &s.settings)))));
    rt.frame(1.0 / 60.0);
    assert_eq!(shown(&mut rt), (10, 3, "10".into(), "3".into()));
}

#[test]
fn drive_origin_and_folder_in_for_global_drive_search() {
    let sd = HashMap::from([("0AA".into(), "Séries／HD".into())]);
    let f_sd = DriveFile {
        id: "f1".into(),
        name: "Lost".into(),
        is_dir: true,
        size: None,
        modified: None,
        mime: openexplorer_gdrive::api::FOLDER_MIME.into(),
        target: None,
        starred: false,
        md5: None,
        drive_id: Some("0AA".into()),
        owned_by_me: Some(false),
    };
    let o_single = make_drive_origin("a@b", &f_sd, &sd, false);
    assert_eq!(o_single.label, "Séries／HD");
    let o_multi = make_drive_origin("a@b", &f_sd, &sd, true);
    assert_eq!(o_multi.label, "a@b · Séries／HD");

    let f_my = DriveFile { drive_id: None, owned_by_me: Some(true), ..f_sd.clone() };
    assert_eq!(make_drive_origin("a@b", &f_my, &sd, false).label, "Meu Drive");
    let f_swm = DriveFile { drive_id: None, owned_by_me: Some(false), ..f_sd.clone() };
    assert_eq!(make_drive_origin("a@b", &f_swm, &sd, true).label, "a@b · Compartilhados comigo");

    // A folder found in every account opens under that account's search for the same words,
    // wherever it sits (a shared drive, My Drive, shared with the account).
    let global = Location::DriveSearch(Box::new(model::DriveSearch { text: "lost".into() }));
    let under_search = |email: &str, id: &str, name: &str| Location::Drive {
        email: email.into(),
        space: Space::Search(Box::new(model::Search { text: "lost".into(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() })),
        path: vec![(id.into(), name.into())],
    };
    assert_eq!(folder_in(&global, &entry_of_search("a@b", f_sd, &sd, true)), under_search("a@b", "f1", "Lost"));
    assert_eq!(folder_in(&global, &entry_of_search("c@d", f_my, &sd, true)), under_search("c@d", "f1", "Lost"));
    assert_eq!(folder_in(&global, &entry_of_search("a@b", f_swm, &sd, true)), under_search("a@b", "f1", "Lost"));
    // Up from it goes back to that account's results.
    let mut opened = under_search("a@b", "f1", "Lost");
    if let Location::Drive { path, .. } = &mut opened {
        path.pop();
    }
    assert!(opened.is_drive_search());

    // A shared drive's name not known when the results came is taken once it arrives.
    let mut s = init();
    s.accounts.push(openexplorer_gdrive::store::StoredAccount { email: "a@b".into(), name: "A".into(), client_id: String::new() });
    let unknown = DriveFile { drive_id: Some("0BB".into()), owned_by_me: Some(false), ..f_my_template() };
    s.panes[1].go(global.clone());
    s.panes[1].set_entries(Ok(vec![entry_of_search("a@b", unknown, &HashMap::new(), true)]));
    assert_eq!(s.panes[1].entries[0].drive_origin.as_ref().unwrap().label, "a@b · Drive compartilhado");
    s.shared_drive_names.insert("a@b".into(), HashMap::from([("0BB".into(), "Filmes".into())]));
    name_shared_drives(&mut s, "a@b");
    assert_eq!(s.panes[1].entries[0].drive_origin.as_ref().unwrap().label, "a@b · Filmes");
}

/// A folder of a Drive search's results (one account's or every account's) opens where it
/// really sits, so the tree opens down to it and Up goes to its real parent; folders
/// anywhere else open at once.
#[test]
fn a_folder_found_on_drive_opens_where_it_sits() {
    use openexplorer_gdrive::api::{Place, Top};
    let sd = HashMap::new();
    let folder = DriveFile { id: "f1".into(), name: "Temp 3".into(), is_dir: true, drive_id: None, owned_by_me: Some(true), ..f_my_template() };
    let global = Location::DriveSearch(Box::new(model::DriveSearch { text: "temp".into() }));
    let found = entry_of_search("a@b", folder.clone(), &sd, true);
    assert_eq!(actions::found_folder(&global, &found), Some(("a@b".into(), "f1".into())));
    // One account's search, whose entries may carry no origin.
    let search = model::Search { text: "temp".into(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() };
    let one = Location::Drive { email: "c@d".into(), space: Space::Search(Box::new(search)), path: Vec::new() };
    assert!(one.is_drive_search());
    let plain = entry_of(folder.clone());
    assert_eq!(actions::found_folder(&one, &plain), Some(("c@d".into(), "f1".into())));
    // A shortcut opens its target.
    let shortcut = Entry { target: Some("t9".into()), ..plain.clone() };
    assert_eq!(actions::found_folder(&one, &shortcut), Some(("c@d".into(), "t9".into())));
    // Files, and folders already inside a folder, open as before.
    assert_eq!(actions::found_folder(&one, &Entry { is_dir: false, ..plain.clone() }), None);
    let inside = folder_in(&one, &plain);
    assert!(!inside.is_drive_search());
    assert_eq!(actions::found_folder(&inside, &plain), None);
    assert_eq!(actions::found_folder(&Location::drive("c@d", Space::MyDrive), &plain), None);

    // Where it opens, from where Drive says it sits.
    let place = |top, folders: &[(&str, &str)]| Place { top, folders: folders.iter().map(|(i, n)| (i.to_string(), n.to_string())).collect(), name: "Temp 3".into(), is_folder: true };
    let streaming = [("s1", "Séries"), ("s2", "Streaming")];
    assert_eq!(
        address::folder_location("a@b".into(), "f1", place(Top::MyDrive, &streaming)),
        Location::Drive { email: "a@b".into(), space: Space::MyDrive, path: vec![("s1".into(), "Séries".into()), ("s2".into(), "Streaming".into()), ("f1".into(), "Temp 3".into())] }
    );
    let shared = Top::SharedDrive { id: "0AA".into(), name: "Filmes".into() };
    assert_eq!(
        address::folder_location("a@b".into(), "f1", place(shared.clone(), &[("s2", "Streaming")])),
        Location::Drive { email: "a@b".into(), space: Space::Shared { id: "0AA".into(), name: "Filmes".into() }, path: vec![("s2".into(), "Streaming".into()), ("f1".into(), "Temp 3".into())] }
    );
    // A shared drive found is the drive itself.
    assert_eq!(address::folder_location("a@b".into(), "0AA", place(shared, &[])), Location::Drive { email: "a@b".into(), space: Space::Shared { id: "0AA".into(), name: "Filmes".into() }, path: Vec::new() });
    assert_eq!(
        address::folder_location("a@b".into(), "f1", place(Top::SharedWithMe, &[("s2", "Streaming")])),
        Location::Drive { email: "a@b".into(), space: Space::SharedWithMe, path: vec![("s2".into(), "Streaming".into()), ("f1".into(), "Temp 3".into())] }
    );
}

#[test]
fn memory_warning_trims_unused_icons_and_closed_posters() {
    let mut s = init();
    let (out, _rx) = channel();
    s.icons.start(rune::ImageCache::new(Arc::new(|| {})), out, Arc::new(|| {}), []);
    s.posters.start(rune::ImageCache::new(Arc::new(|| {})));

    let kept = Entry { id: "a.mp4".into(), name: "a.mp4".into(), is_dir: false, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let kept_key = sysicons::IconKey::Ext("mp4".into());
    let drop_key = sysicons::IconKey::Ext("mkv".into());
    s.panes[0].loc = Location::Mock(Vec::new());
    s.panes[0].entries = vec![kept];
    s.icons.show(vec![kept_key.clone(), drop_key.clone()]);
    let bmp = || sysicons::IconBitmaps { small: (1, 1, vec![0; 4]), large: None, jumbo: None };
    s.icons.arrived(kept_key.clone(), Some(bmp()));
    s.icons.arrived(drop_key.clone(), Some(bmp()));

    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="#000"/></svg>"##;
    assert!(s.posters.want("https://example.invalid/a.jpg"));
    s.posters.arrived("https://example.invalid/a.jpg".into(), Some(svg.to_vec()));

    let mut tx = Tx::default();
    assert!(!main_memory_warning(&mut s, &mut tx));
    assert!(s.icons.get_sized(&kept_key, 16.0, 1.0).is_some());
    assert!(s.icons.get_sized(&drop_key, 16.0, 1.0).is_none());
    assert!(s.posters.want("https://example.invalid/a.jpg"), "closed batch-rename posters were cleared");

    s.batch_rename_shown = true;
    assert!(s.posters.want("https://example.invalid/b.jpg"));
    assert!(!main_memory_warning(&mut s, &mut tx));
    assert!(!s.posters.want("https://example.invalid/b.jpg"), "open batch-rename posters stay");
}

/// A finite GPU residency budget smaller than a single mipmapped preview photo (e.g. a 7 MP
/// photo's ~36.4 MiB standalone head vs 32 MiB) causes Rune to evict and destroy the uploaded
/// texture on non-purgeable backends before drawing, triggering a redraw/flicker loop.
#[test]
fn main_image_gpu_budget_avoids_eviction_loop_on_large_photos() {
    assert_eq!(main_image_gpu_budget(), None);
}

/// Separate local transfer batches run strictly in FIFO order; cancelling a waiting batch leaves
/// the rest of the queue moving cleanly once the active batch resumes.
#[test]
fn local_transfers_run_in_fifo_batch_order() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let root = std::env::temp_dir().join(format!("oe-local-fifo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let src = root.join("src");
    let dst1 = root.join("dst1");
    let dst2 = root.join("dst2");
    let dst3 = root.join("dst3");
    for d in [&src, &dst1, &dst2, &dst3] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(src.join("dragon_ball.txt"), "new-db").unwrap();
    std::fs::write(src.join("mob_psycho.txt"), "mob").unwrap();
    std::fs::write(src.join("one_piece.txt"), "op").unwrap();
    std::fs::write(dst1.join("dragon_ball.txt"), "old-db").unwrap();

    actions::local_transfer(&mut s, transfers::Op::Copy, vec![src.join("dragon_ball.txt")], dst1.clone(), vec![], None);
    actions::local_transfer(&mut s, transfers::Op::Copy, vec![src.join("mob_psycho.txt")], dst2.clone(), vec![], None);
    actions::local_transfer(&mut s, transfers::Op::Copy, vec![src.join("one_piece.txt")], dst3.clone(), vec![], None);

    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        poll(&mut s, 0.0, &mut Tx::default());
        if matches!(&s.dialog, Some(actions::Dialog::Conflict(_))) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(matches!(&s.dialog, Some(actions::Dialog::Conflict(_))), "batch 1 should pause on conflict");

    std::thread::sleep(std::time::Duration::from_millis(50));
    poll(&mut s, 0.0, &mut Tx::default());
    assert!(!dst2.join("mob_psycho.txt").exists(), "batch 2 started before batch 1 finished");
    assert!(!dst3.join("one_piece.txt").exists(), "batch 3 started before batch 1 finished");
    assert_eq!(s.transfers[1].progress.stage(), ops::Stage::Waiting);
    assert_eq!(s.transfers[2].progress.stage(), ops::Stage::Waiting);

    actions::cancel_transfer(&s.transfers[1].progress);
    assert_eq!(s.transfers[1].progress.stage(), ops::Stage::Cancelled);

    actions::answer_conflict(&mut s, Some(conflict::Choice::Replace));
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(10) {
        poll(&mut s, 0.0, &mut Tx::default());
        if !actions::transfers_running(&s) && s.dialog.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    assert_eq!(std::fs::read_to_string(dst1.join("dragon_ball.txt")).unwrap(), "new-db");
    assert!(!dst2.join("mob_psycho.txt").exists());
    assert_eq!(std::fs::read_to_string(dst3.join("one_piece.txt")).unwrap(), "op");
    assert_eq!(s.transfers[0].progress.stage(), ops::Stage::Done);
    assert_eq!(s.transfers[1].progress.stage(), ops::Stage::Cancelled);
    assert_eq!(s.transfers[2].progress.stage(), ops::Stage::Done);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn moving_items_dim_until_batch_finishes_and_failed_row_undims_immediately() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    let loc = Location::Drive { email: "t@t".into(), space: Space::MyDrive, path: vec![("src".into(), "Animes".into())] };
    let file = |id: &str, name: &str| Entry {
        id: id.into(),
        name: name.into(),
        is_dir: false,
        size: Some(100),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };
    s.panes[0].go(loc.clone());
    s.panes[0].view_mode = model::ViewMode::Details;
    s.panes[0].set_entries(Ok(vec![file("1", "a.mkv"), file("2", "b.mkv"), file("3", "c.mkv")]));
    let end = transfers::End::drive(&loc, None);
    let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Move, [(end.clone(), end.clone()), (end.clone(), end)]);
    let (batch_done, guard) = transfers::FinishGuard::pair();
    transfers::track_moving(
        &mut s.moving,
        &mut s.moving_version,
        &loc,
        ["1".to_string(), "2".to_string()],
        batch.rows(),
        Some(batch_done),
    );
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.frame(0.016);
    let row_opacity = |rt: &mut rune::Runtime<State>, key: &str| -> f32 {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing row {key}"))
            .opacity
    };
    assert!((row_opacity(&mut rt, "r:1") - 0.55).abs() < 0.01);
    assert!((row_opacity(&mut rt, "r:2") - 0.55).abs() < 0.01);
    assert!((row_opacity(&mut rt, "r:3") - 1.0).abs() < 0.01);

    // Row 0 finishes OK while the batch is still open -> stays dimmed.
    // Row 1 fails -> un-dims immediately after poll.
    batch.rows()[0].begin();
    batch.rows()[0].end(Ok(()));
    batch.rows()[1].begin();
    batch.rows()[1].end(Err("boom".into()));
    rt.update_if(|s, tx| poll(s, 0.1, tx));
    assert_eq!(rt.state.moving.len(), 1, "failed row must leave s.moving on poll");
    assert_eq!(rt.state.moving[0].id, "1");
    for _ in 0..10 {
        rt.frame(0.032);
    }
    assert!((row_opacity(&mut rt, "r:1") - 0.55).abs() < 0.01, "done item stays dimmed until batch ends");
    assert!((row_opacity(&mut rt, "r:2") - 1.0).abs() < 0.01, "failed item must un-dim immediately");

    // Batch emits LeftMany and drops FinishGuard -> row 0 leaves and `moving` empties.
    rt.update(|s, _| {
        s.outbox.send(Msg::LeftMany(vec![(loc.clone(), "1".into())])).unwrap();
    });
    drop(guard);
    rt.update_if(|s, tx| poll(s, 0.2, tx));
    rt.frame(0.016);
    assert!(rt.state.moving.is_empty());
    assert_eq!(rt.state.panes[0].entries.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), vec!["2", "3"]);
}
