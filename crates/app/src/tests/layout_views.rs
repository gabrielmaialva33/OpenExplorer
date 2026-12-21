use super::*;

/// In Add account, the arrows move between the provider cards by where they're drawn:
/// Right to the card beside, Down to the one below, Left back.
#[test]
fn arrows_move_between_the_add_account_cards() {
    let mut s = init();
    servers::ask_add(&mut s);
    let mut rt = rune::Runtime::new(s, ui::account_window_view, (980.0, 640.0), rune::Env::new(false, 1.0));
    rt.window_focus(true);
    for _ in 0..4 {
        rt.frame(0.016);
    }
    let focused = |rt: &rune::Runtime<State>| rt.elements().iter().find(|e| e.focused && !e.exiting).map(|e| (e.key.clone().unwrap_or_default(), e.rect));
    for _ in 0..12 {
        if focused(&rt).is_some_and(|(key, _)| key.starts_with("pop-card-")) {
            break;
        }
        rt.key(rune::KeyEvent::from(Key::Tab));
        rt.frame(0.016);
    }
    let (first, at) = focused(&rt).expect("a focused card");
    assert!(first.starts_with("pop-card-"), "{first}");
    let press = |rt: &mut rune::Runtime<State>, k: Key| {
        rt.key(rune::KeyEvent::from(k));
        rt.frame(0.016);
        focused(rt).expect("focus stays on a card")
    };
    let (right, r) = press(&mut rt, Key::Right);
    assert!(right.starts_with("pop-card-") && right != first && r[0] > at[0] && (r[1] - at[1]).abs() < 1.0, "{right} {r:?}");
    let (left, _) = press(&mut rt, Key::Left);
    assert_eq!(left, first);
    let (down, d) = press(&mut rt, Key::Down);
    assert!(down.starts_with("pop-card-") && d[1] > at[1] && (d[0] - at[0]).abs() < 1.0, "{down} {d:?}");
}

/// What one window turn costs in the move of the shared state: Rune runs a turn for every
/// event-loop callback of each window (events, wakes, every frame of an animation).
#[test]
#[ignore = "benchmark: cargo test --release -p openexplorer turn_swap_cost -- --ignored --nocapture"]
fn turn_swap_cost() {
    let (mut main_win, mut account_win) = (init(), State::placeholder());
    let rounds = 500;
    let started = std::time::Instant::now();
    for _ in 0..rounds {
        leave_turn(&mut main_win);
        enter_turn(&mut account_win);
        leave_turn(&mut account_win);
        enter_turn(&mut main_win);
    }
    let per_turn = started.elapsed().as_secs_f64() * 1e6 / f64::from(2 * rounds);
    println!("one turn (enter + leave): {per_turn:.2} µs");
    assert!(!main_win.is_placeholder && account_win.is_placeholder);
}

/// What List view costs the window while transfers run: both panes in List on a folder of
/// 1 999 items (just under the count past which List goes virtual), 40 downloads advancing,
/// each tick through `poll`, the view and a frame (no GPU). Run it with
/// `cargo test --release -p openexplorer -- --ignored --nocapture list_view_progress_cost`.
#[test]
#[ignore = "benchmark"]
fn list_view_progress_cost() {
    use std::sync::atomic::Ordering::Relaxed;
    let mut s = init();
    for p in 0..2 {
        s.panes[p].set_entries(Ok(entries(0, 1999)));
        s.panes[p].view_mode = model::ViewMode::List;
    }
    let end = |i: usize| transfers::End::local(std::path::Path::new(&format!(r"C:\Dados\Arquivo {i}.bin")));
    let batch = transfers::queue(&mut s.transfers, None, transfers::Op::Download, (0..40).map(|i| (end(i), end(i))));
    for t in &s.transfers {
        t.progress.size(1 << 34);
        t.progress.begin();
    }
    let rows: Vec<_> = s.transfers.iter().map(|t| t.progress.clone()).collect();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let mut now = 0.0;
    let (best, median) = bench_runs(100, || {
        for p in &rows {
            p.bytes.fetch_add(3 << 20, Relaxed);
        }
        now += 0.1;
        rt.update_if(|s, tx| poll(s, now, tx));
        rt.frame(0.1);
    });
    println!("List view tick: {best:.0} µs best, {median:.0} µs median of 9 runs of 100");
    drop(batch);
}

/// In List's columns the wheel scrolls sideways: down goes right, notches in quick succession
/// add up, and up comes back; switched to List from Details, and in the next folder opened.
#[test]
fn the_wheel_scrolls_list_columns_sideways() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.panes[0].set_entries(Ok(entries(0, 1500)));
    let scroll = s.views[0].scroll.clone();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>, n: usize| {
        for _ in 0..n {
            rt.frame(1.0 / 60.0);
        }
    };
    frames(&mut rt, 6);
    assert!(scroll.get().max_y > 1000.0, "Details scrolls up and down: {:?}", scroll.get());
    rt.update(|s, _| s.panes[0].view_mode = model::ViewMode::List);
    frames(&mut rt, 6);
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[0].rect);
    let (x, y) = (rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0);
    let notch = |rt: &mut rune::Runtime<State>, dy: f32| rt.wheel_event(rune::WheelEvent::new(0.0, dy).at(x, y).notch(true));
    for folder in [1500, 900] {
        let at = scroll.get();
        assert!(at.max_x > 1000.0 && at.max_y == 0.0, "the columns run past the pane: {at:?}");
        notch(&mut rt, -100.0);
        frames(&mut rt, 1);
        notch(&mut rt, -100.0);
        frames(&mut rt, 60);
        let moved = scroll.get().x - at.x;
        assert!((moved - 200.0).abs() < 1.0, "{folder} items: two notches down moved {moved} sideways");
        notch(&mut rt, 100.0);
        frames(&mut rt, 60);
        let back = scroll.get().x - at.x;
        assert!((back - 100.0).abs() < 1.0, "{folder} items: a notch up came back to {back}");
        // A trackpad's points move it at once, each adding up.
        for _ in 0..3 {
            rt.wheel_event(rune::WheelEvent::new(0.0, -10.0).at(x, y).precise(true));
        }
        frames(&mut rt, 1);
        let swiped = scroll.get().x - at.x;
        assert!((swiped - 130.0).abs() < 1.0, "{folder} items: a swipe of 30 points down went to {swiped}");
        // A swipe mostly down, with a little sideways in it, as a trackpad's is.
        rt.wheel_event(rune::WheelEvent::new(0.3, -12.0).at(x, y).precise(true));
        frames(&mut rt, 1);
        let slanted = scroll.get().x - at.x;
        assert!((slanted - 142.0).abs() < 1.0, "{folder} items: a slanted swipe of 12 points down went to {slanted}");
        assert_eq!(scroll.get().y, 0.0);
        // Windows set to scroll a screen at a time: a notch is a page of the columns, not
        // the list's height turned sideways.
        let before = scroll.get();
        let mut page = rune::WheelEvent::new(0.0, -0.875 * before.h).at(x, y).notch(true);
        page.page = true;
        page.ticks = Some(-1.0);
        rt.wheel_event(page);
        frames(&mut rt, 60);
        let paged = scroll.get().x - before.x;
        // The width the notch is measured against is the pane's, not the list's height.
        assert!(before.w <= rect[2] && before.w > rect[2] - 40.0 && (before.w - before.h).abs() > 100.0, "the view {before:?}, the pane {rect:?}");
        assert!((paged - 0.875 * before.w).abs() < 1.0, "{folder} items: a page notch went {paged}, the view {before:?}");
        // Up comes back by as much, and two pages' notches at once go twice as far.
        let page_notch = |rt: &mut rune::Runtime<State>, ticks: f32| {
            let mut e = rune::WheelEvent::new(0.0, ticks * 0.875 * before.h).at(x, y).notch(true);
            e.page = true;
            e.ticks = Some(ticks);
            rt.wheel_event(e);
        };
        page_notch(&mut rt, 1.0);
        frames(&mut rt, 60);
        assert!((scroll.get().x - before.x).abs() < 1.0, "{folder} items: a page notch up came back to {}", scroll.get().x);
        page_notch(&mut rt, -2.0);
        frames(&mut rt, 60);
        let twice = scroll.get().x - before.x;
        assert!((twice - 2.0 * 0.875 * before.w).abs() < 1.0, "{folder} items: two pages went {twice}");
        // Another folder, scrolled back to its start as a new one is.
        rt.update(|s, tx| {
            s.panes[0].set_entries(Ok(entries(0, 900)));
            tx.scroll_to_instant(ui::list_key(0), 0.0, 0.0);
        });
        frames(&mut rt, 6);
    }
}

/// The system's text size zooms the whole window: a step of the path takes 1.5 times its
/// share of the window's width at 150 %. Layout boxes (`target`), not the drawn ones, which
/// glide to them.
#[test]
fn the_window_follows_the_system_text_size() {
    let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let share = |rt: &mut rune::Runtime<State>| {
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        let els = rt.elements();
        let h = els.iter().find(|e| e.key.as_deref() == Some("crumb-0-0")).expect("the path's first step").target[3];
        let w = els.iter().map(|e| e.target[2]).fold(0.0, f32::max);
        h / w
    };
    let normal = share(&mut rt);
    rt.set_system_text_scale(1.5);
    let large = share(&mut rt);
    assert!((large / normal - 1.5).abs() < 0.01, "{normal} -> {large}");
}

/// A move of the main window goes into the settings at once (the file is written once it
/// rests, not here: a test writes no file), and the same place again changes nothing.
#[test]
fn a_moved_window_is_kept_at_once() {
    let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    rt.frame(1.0 / 60.0);
    let moved = rune::WindowPlacement { position: (300, 200), content_size: (1300, 850), scale: 1.0, ..Default::default() };
    let kept = window_place::Saved { position: (300, 200), size: (1300, 850), maximized: false };
    rt.update(|s, tx| {
        assert!(!window_place::placed(s, moved, tx), "nothing the view reads changed");
        assert_eq!(s.settings.window, Some(kept));
        let maximized = rune::WindowPlacement { maximized: true, restore: Some(((300, 200), (1300, 850))), ..moved };
        window_place::placed(s, maximized, tx);
        assert_eq!(s.settings.window, Some(window_place::Saved { maximized: true, ..kept }));
    });
    window_place::forget_unwritten();
}

/// Screen readers hear which folder is the current one: the path's last step and the tree's
/// row of the folder the pane shows.
#[test]
fn the_folder_shown_is_the_current_location() {
    fn labels(v: &rune::rune_json::Value, out: &mut Vec<String>) {
        match v {
            rune::rune_json::Value::Object(o) => {
                if v.get("current").and_then(|c| c.as_str()) == Some("location")
                    && let Some(l) = v.get("label").or_else(|| v.get("name")).and_then(|l| l.as_str())
                {
                    out.push(l.to_string());
                }
                for (_, c) in o {
                    labels(c, out);
                }
            }
            rune::rune_json::Value::Array(a) => a.iter().for_each(|c| labels(c, out)),
            _ => {}
        }
    }
    let mut rt = rune::Runtime::new(init(), ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut last = String::new();
    rt.update(|s, _| last = model::crumbs(&s.panes[0].loc).pop().expect("a step").label);
    let mut current = Vec::new();
    labels(&rt.accessibility_json(), &mut current);
    assert!(current.contains(&last), "{last:?} not among {current:?}");
}

/// The hover highlight follows the pointer to the row under it and fades when it leaves the
/// rows, without the view running for it.
#[test]
fn the_hover_highlight_follows_the_pointer() {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 200)));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[0].rect);
    let pill = |rt: &rune::Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hover-pill")).map(|e| (e.rect, e.opacity));
    rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 5.5 * ROW_H);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let (at, shown) = pill(&rt).expect("the hover highlight is there");
    assert!((at[1] - (rect[1] + lasso::HEADER_H + 5.0 * ROW_H)).abs() < 1.0, "on row 5: {at:?} in {rect:?}");
    assert!(shown > 0.99, "{shown}");
    rt.pointer_leave();
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(pill(&rt).expect("still there").1 < 0.01);
}

#[test]
fn hover_highlight_clears_when_entering_a_shorter_folder() {
    let dir = std::env::temp_dir().join(format!("oe-hover-short-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(dir.join(name), b"x").expect("write temp file");
    }

    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 50)));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[0].rect);
    let pill = |rt: &rune::Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hover-pill")).map(|e| (e.rect, e.opacity));

    rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 10.5 * ROW_H);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let (at, shown) = pill(&rt).expect("hover pill visible on row 10");
    assert!((at[1] - (rect[1] + lasso::HEADER_H + 10.0 * ROW_H)).abs() < 1.0, "on row 10: {at:?} in {rect:?}");
    assert!(shown > 0.99, "{shown}");

    let target = model::Location::Local(dir.clone());
    rt.update(|s, _| switch(s, 0, target));
    rt.frame(1.0 / 60.0);
    let (_, after_switch) = pill(&rt).expect("hover pill present for 3-entry folder");
    assert!(after_switch < 0.01, "expected cleared opacity after switch, got {after_switch}");

    // Moving the pointer in empty space where row 10 used to be keeps the pill hidden.
    rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 10.5 * ROW_H);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    let (_, in_empty) = pill(&rt).expect("hover pill still present");
    assert!(in_empty < 0.01, "expected cleared opacity over empty space, got {in_empty}");

    // Re-entering a valid row snaps straight to row 1 instead of gliding from row 10.
    rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 1.5 * ROW_H);
    rt.frame(1.0 / 60.0);
    let (landed, _) = pill(&rt).expect("hover pill present on row 1");
    assert!((landed[1] - (rect[1] + lasso::HEADER_H + 1.0 * ROW_H)).abs() < 1.0, "expected snap to row 1, got {landed:?} in {rect:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hover_highlight_clears_when_entries_shrink_below_hovered_row() {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 20)));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[0].rect);
    let pill = |rt: &rune::Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hover-pill")).map(|e| (e.rect, e.opacity));

    rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 10.5 * ROW_H);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(pill(&rt).expect("hover pill visible").1 > 0.99);

    rt.update(|s, _| s.panes[0].set_entries(Ok(entries(0, 3))));
    rt.frame(1.0 / 60.0);
    let (_, after_shrink) = pill(&rt).expect("hover pill present for 3 entries");
    assert!(after_shrink < 0.01, "expected cleared opacity after shrink, got {after_shrink}");
}

#[test]
fn hover_highlight_clears_on_tab_switch() {
    let dir = std::env::temp_dir().join(format!("oe-hover-tab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    // Use more entries than hovered row 10 so only `tabs::reset_transient`'s clear can pass.
    for i in 0..15 {
        std::fs::write(dir.join(format!("f{i:02}.txt")), b"x").expect("write temp file");
    }

    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 20)));
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let second = model::Location::Local(dir.clone());
    rt.update(|s, _| {
        tabs::open_new_tab(s, 0, second);
        tabs::select_tab(s, 0, 0);
    });
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[0].rect);
    let pill = |rt: &rune::Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("hover-pill")).map(|e| (e.rect, e.opacity));

    rt.pointer_move(rect[0] + 60.0, rect[1] + lasso::HEADER_H + 10.5 * ROW_H);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(pill(&rt).expect("hover pill visible").1 > 0.99);

    rt.update(|s, _| tabs::select_tab(s, 0, 1));
    rt.frame(1.0 / 60.0);
    let (_, after_tab) = pill(&rt).expect("hover pill present on tab 1");
    assert!(after_tab < 0.01, "expected cleared opacity on tab switch, got {after_tab}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// List builds the columns in sight; scrolled sideways, the view builds the ones it reaches.
#[test]
fn list_builds_the_columns_it_scrolls_to() {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 1999)));
    s.panes[0].view_mode = model::ViewMode::List;
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let has = |rt: &rune::Runtime<State>, key: &str| rt.elements().iter().any(|e| e.key.as_deref() == Some(key));
    assert!(has(&rt, "lcol-0") && !has(&rt, "lcol-40"));
    rt.update(|_, tx| tx.scroll_to_instant(ui::list_key(0), 40.0 * 238.0, 0.0));
    for i in 0..6 {
        rt.update_if(|s, tx| poll(s, 1.0 + f64::from(i), tx));
        rt.frame(1.0 / 60.0);
    }
    assert!(has(&rt, "lcol-40") && !has(&rt, "lcol-0"));
}

/// What the pointer costs moving down a Details list with the hover animation on (the
/// default): one row further each frame, as a quick sweep crosses them. Run it with
/// `cargo test --release -p openexplorer -- --ignored --nocapture hover_sweep_cost`.
#[test]
#[ignore = "benchmark"]
fn hover_sweep_cost() {
    let mut s = init();
    for p in 0..2 {
        s.panes[p].set_entries(Ok(entries(0, 2000)));
    }
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut rect = [0.0; 4];
    rt.update(|s, _| rect = s.views[0].rect);
    assert!(rect[3] > 200.0, "the list was laid out: {rect:?}");
    let rows = ((rect[3] - lasso::HEADER_H) / ROW_H) as usize - 1;
    let mut i = 0;
    let (best, median) = bench_runs(300, || {
        i += 1;
        let y = rect[1] + lasso::HEADER_H + (i % rows) as f32 * ROW_H + ROW_H / 2.0;
        rt.pointer_move(rect[0] + 60.0, y);
        rt.frame(1.0 / 60.0);
    });
    println!("hover, one row a frame: {best:.0} µs best, {median:.0} µs median of 9 runs of 300");
}

/// What going to Sincronizar and back to Explorar costs with 2 000 items in each pane: a
/// frame on each tab, the lists leaving and coming back. Run it with
/// `cargo test --release -p openexplorer -- --ignored --exact --nocapture tests::tab_switch_cost`.
#[test]
#[ignore = "benchmark"]
fn tab_switch_cost() {
    let mut s = init();
    for p in 0..2 {
        s.panes[p].set_entries(Ok(entries(0, 2000)));
    }
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find(&pane_key(0)).is_some(), "Explorar shows");
    let (best, median) = bench_runs(100, || {
        for tab in [MainTab::Sync, MainTab::Explore] {
            rt.update(|s, _| s.main_tab = tab);
            rt.frame(1.0 / 60.0);
        }
    });
    assert!(rt.find(&pane_key(0)).is_some(), "back on Explorar");
    println!("Sincronizar and back to Explorar: {best:.0} µs best, {median:.0} µs median of 9 runs of 100");
}

/// What moving the keyboard focus from one pane to the other costs, 2 000 items in each:
/// one move and a frame. Run it with
/// `cargo test --release -p openexplorer -- --ignored --exact --nocapture tests::focus_switch_cost`.
#[test]
#[ignore = "benchmark"]
fn focus_switch_cost() {
    let mut s = init();
    for p in 0..2 {
        s.panes[p].set_entries(Ok(entries(0, 2000)));
    }
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let mut i = 0;
    let (best, median) = bench_runs(300, || {
        i += 1;
        rt.update(|_, tx| tx.focus(pane_key(i % 2), true));
        rt.frame(1.0 / 60.0);
    });
    println!("focus to the other pane: {best:.0} µs best, {median:.0} µs median of 9 runs of 300");
}

/// The list's bars keep gutters of their own: no row shows under the vertical bar or the
/// horizontal one, with columns wider than the pane.
#[test]
fn no_row_shows_under_the_scroll_bars() {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 500)));
    s.layout.columns[0] = [500.0, 200.0, 200.0, 200.0];
    let mut rt = rune::Runtime::new(s, ui::view, (1200.0, 800.0), rune::Env::new(false, 1.0));
    for i in 0..6 {
        rt.update_if(|s, tx| poll(s, f64::from(i), tx));
        rt.frame(1.0 / 60.0);
    }
    let els = rt.elements();
    let in_bars = |key: &str| els.iter().find(|e| e.path.contains("bars-viewport-0") && e.key.as_deref() == Some(key)).map(|e| e.rect);
    let (v, h) = (in_bars("v-gutter").expect("the vertical gutter"), in_bars("h-gutter").expect("the horizontal gutter"));
    let rows: Vec<_> = els.iter().filter(|e| e.path.contains("viewport-0/") && e.role == "row").collect();
    assert!(rows.len() > 10);
    for r in rows {
        let [x, y, w, hh] = r.visible;
        if w <= 0.0 || hh <= 0.0 {
            continue;
        }
        assert!(x + w <= v[0] + 0.5, "{:?} shows under the vertical bar at {v:?}: {:?}", r.key, r.visible);
        assert!(y + hh <= h[1] + 0.5, "{:?} shows under the horizontal bar at {h:?}: {:?}", r.key, r.visible);
    }
    // The kit draws its bars in those gutters (its strip told to end a gutter past the
    // viewport's edge), not over the list's edge.
    let (strip, strip_x) = (in_bars("scroll-bar").expect("the vertical bar"), in_bars("scroll-bar-x").expect("the horizontal bar"));
    assert!(strip[0] >= v[0] - 0.5 && strip[0] + strip[2] <= v[0] + v[2] + 0.5, "the vertical bar {strip:?} outside its gutter {v:?}");
    assert!(strip_x[1] >= h[1] - 0.5 && strip_x[1] + strip_x[3] <= h[1] + h[3] + 0.5, "the horizontal bar {strip_x:?} outside its gutter {h:?}");
}

/// The view popover's Size slider on Grid: the arrow keys on it and a press on its track
/// give the tiles that stop's size, as the list lays them out, while the popover stays open
/// and the pane's cursor stays where it was.
#[test]
fn the_size_slider_resizes_the_grid_tiles() {
    let mut rt = view_popover_runtime(model::ViewMode::Grid(2));
    let laid = |rt: &mut rune::Runtime<State>| {
        let mut out = (model::ViewMode::Details, [0.0; 2], [0.0; 2], None, None);
        rt.update(|s, _| {
            let flow = s.views[0].flow.get();
            out = (s.panes[0].view_mode, flow.item, flow.step, s.panes[0].cursor.clone(), s.view_mode_menu);
        });
        out
    };
    let first = laid(&mut rt).3;
    assert_eq!(laid(&mut rt).1, [128.0, 152.0]);
    // A press on the knob takes the focus and leaves the size; → then goes a stop up.
    let (x, y) = size_stop_at(&rt, 2);
    press_at(&mut rt, x, y);
    assert_eq!(laid(&mut rt).0, model::ViewMode::Grid(2));
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (mode, item, step, cursor, menu) = laid(&mut rt);
    assert_eq!((mode, item, step), (model::ViewMode::Grid(3), [184.0, 206.0], [192.0, 214.0]));
    assert_eq!((cursor, menu), (first.clone(), Some(0)), "the arrow moved the slider, not the pane");
    // The keyboard's columns and page follow the new tiles too.
    let mut paged = (0, 0, [0.0; 4]);
    rt.update(|s, _| paged = (s.grid_cols[0], s.page_rows[0], s.views[0].rect));
    let cols = ((paged.2[2] - 8.0) / (184.0 + 8.0)).floor().max(1.0) as usize;
    let rows = (paged.2[3] / (206.0 + 8.0)).floor().max(1.0) as usize;
    assert_eq!((paged.0, paged.1), (cols, cols * rows), "{paged:?}");
    let mut per_line = 0;
    rt.update(|s, _| per_line = s.views[0].flow.get().per_line);
    assert_eq!(per_line, cols);
    // A press on the track at the first stop.
    let (x, y) = size_stop_at(&rt, 0);
    press_at(&mut rt, x, y);
    rt.frame(1.0 / 60.0);
    let (mode, item, _, cursor, menu) = laid(&mut rt);
    assert_eq!((mode, item, cursor, menu), (model::ViewMode::Grid(0), [96.0, 102.0], first, Some(0)));
}

/// The Size slider on Details moves its zoom: stop 2 is 30-point rows. A press inside the
/// popover away from its controls leaves it open; Esc closes it.
#[test]
fn the_size_slider_zooms_details() {
    let mut rt = view_popover_runtime(model::ViewMode::Details);
    let read = |rt: &mut rune::Runtime<State>| {
        let mut out = (0.0, None, None);
        rt.update(|s, _| out = (s.zoom[0].target, s.view_mode_menu, s.panes[0].cursor.clone()));
        out
    };
    let (start, _, first) = read(&mut rt);
    assert_eq!(start, crate::ROW_H);
    let (x, y) = size_stop_at(&rt, 1);
    press_at(&mut rt, x, y);
    assert_eq!(read(&mut rt).0, crate::ROW_H, "a press on the knob leaves the size");
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(read(&mut rt), (30.0, Some(0), first.clone()), "→ zooms to stop 2, the pane's cursor stays");
    let (x, y) = size_stop_at(&rt, 4);
    press_at(&mut rt, x, y);
    assert_eq!(read(&mut rt).0, anim::ROW_H_MAX);

    let [px, py, _, _] = rt.presented("view-popover-0").expect("the popover").0;
    press_at(&mut rt, px + 4.0, py + 4.0);
    assert_eq!(read(&mut rt).1, Some(0), "a press on its padding keeps it open");
    // Hidden items: a press on the row's words or on its switch flips it once, and it stays open.
    let hidden = |rt: &mut rune::Runtime<State>| {
        let mut out = (false, None);
        rt.update(|s, _| out = (s.settings.show_hidden, s.view_mode_menu));
        out
    };
    let was = hidden(&mut rt).0;
    let [rx, ry, _, rh] = rt.presented("vm-hidden-0").expect("the Hidden items row").0;
    press_at(&mut rt, rx + 10.0, ry + rh / 2.0);
    assert_eq!(hidden(&mut rt), (!was, Some(0)));
    let (sx, sy) = rt.find("sw-vm-hidden-0").expect("its switch");
    press_at(&mut rt, sx, sy);
    assert_eq!(hidden(&mut rt), (was, Some(0)));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(read(&mut rt).1, None, "Esc closes it");
}

/// The Cards tile of the view popover: picked from Details it opens at the middle size, laid
/// out in rows of 280-point cards; the Size slider then gives the cards each stop's size.
#[test]
fn the_cards_tile_lays_out_cards_and_the_slider_sizes_them() {
    let mut rt = view_popover_runtime(model::ViewMode::Details);
    let laid = |rt: &mut rune::Runtime<State>| {
        let mut out = (model::ViewMode::Details, [0.0; 2], 0, None);
        rt.update(|s, _| {
            let flow = s.views[0].flow.get();
            out = (s.panes[0].view_mode, flow.item, flow.per_line, s.view_mode_menu);
        });
        out
    };
    let (x, y) = rt.find("vm-tile-0-Cards").expect("the Cards tile");
    press_at(&mut rt, x, y);
    let (mode, item, per_line, menu) = laid(&mut rt);
    assert_eq!((mode, item, menu), (model::ViewMode::Cards(2), [280.0, 74.0], Some(0)));
    assert!(per_line >= 1, "{per_line}");
    // A card holds its three lines: the name, the type, and a file's size.
    let card = rt.presented(&row_key("f0")).expect("the first card").0;
    assert_eq!((card[2], card[3]), (280.0, 74.0));
    let (x, y) = size_stop_at(&rt, 4);
    press_at(&mut rt, x, y);
    assert_eq!(laid(&mut rt).0, model::ViewMode::Cards(4));
    assert_eq!(laid(&mut rt).1, [340.0, 112.0]);
    // Page Up and Page Down move by the cards in view.
    let mut paged = (0, 0, [0.0; 4]);
    rt.update(|s, _| paged = (s.grid_cols[0], s.page_rows[0], s.views[0].rect));
    let cols = ((paged.2[2] - 8.0) / (340.0 + 8.0)).floor().max(1.0) as usize;
    let rows = (paged.2[3] / (112.0 + 8.0)).floor().max(1.0) as usize;
    assert_eq!((paged.0, paged.1), (cols, cols * rows), "{paged:?}");
    let (x, y) = size_stop_at(&rt, 0);
    press_at(&mut rt, x, y);
    assert_eq!(laid(&mut rt).1, [240.0, 74.0]);
    // Picked again, the Cards tile keeps the size; Grid opens at its own middle one.
    let (x, y) = rt.find("vm-tile-0-Cards").unwrap();
    press_at(&mut rt, x, y);
    assert_eq!(laid(&mut rt).0, model::ViewMode::Cards(0));
    let (x, y) = rt.find("vm-tile-0-Grid").unwrap();
    press_at(&mut rt, x, y);
    assert_eq!(laid(&mut rt).0, model::ViewMode::Grid(2));
}

/// File extensions off: Details draws a file's name without its extension, while a folder
/// with a dot and a dotfile keep theirs; F2 still renames the whole name. The popover's
/// switch brings the extensions back without reading the folder again.
#[test]
fn file_extensions_off_hide_them_in_the_list_only() {
    let mut s = init();
    let item = |name: &str, is_dir: bool| Entry { id: name.into(), name: name.into(), is_dir, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    // A Google document: its name has no extension, whatever dots it holds.
    let doc = Entry { mime: Some("application/vnd.google-apps.document".into()), ..item("Notes v1.2", false) };
    s.panes[0].set_entries(Ok(vec![item("Leia-me.txt", false), item("Fotos.2024", true), item(".gitignore", false), item("Planilha 2026.xlsx", false), doc]));
    s.settings.show_extensions = false;
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    // The words drawn in an item's row of pane 0's list.
    let drawn = |rt: &rune::Runtime<State>, id: &str| -> Vec<String> {
        let key = row_key(id);
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting && e.path.contains(&ui::list_key(0)) && e.path.split('/').any(|seg| seg == key))
            .filter_map(|e| e.text)
            .collect()
    };
    let leia = drawn(&rt, "Leia-me.txt");
    assert!(leia.iter().any(|t| t == "Leia-me") && !leia.iter().any(|t| t.contains(".txt")), "{leia:?}");
    assert!(drawn(&rt, "Planilha 2026.xlsx").iter().any(|t| t == "Planilha 2026"));
    assert!(drawn(&rt, "Fotos.2024").iter().any(|t| t == "Fotos.2024"), "a folder keeps its name");
    assert!(drawn(&rt, ".gitignore").iter().any(|t| t == ".gitignore"), "a dotfile keeps its name");
    assert!(drawn(&rt, "Notes v1.2").iter().any(|t| t == "Notes v1.2"), "a Google document keeps its name: {:?}", drawn(&rt, "Notes v1.2"));
    // The row's accessible name stays whole.
    assert_eq!(rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&row_key("Leia-me.txt"))).and_then(|e| e.label).as_deref(), Some("Leia-me.txt"));

    // Cards' name line too.
    rt.update(|s, _| set_view_mode(s, 0, model::ViewMode::Cards(0)));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let card = drawn(&rt, "Leia-me.txt");
    assert!(card.iter().any(|t| t == "Leia-me") && !card.iter().any(|t| t.contains(".txt")), "{card:?}");
    rt.update(|s, _| set_view_mode(s, 0, model::ViewMode::Details));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }

    // F2 renames the whole name.
    let (x, y) = rt.find(&row_key("Leia-me.txt")).unwrap();
    press_at(&mut rt, x, y);
    rt.key(KeyEvent { key: Key::Function(2), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let mut field = String::new();
    rt.update(|s, _| field = s.name_edit.text.clone());
    assert_eq!(field, "Leia-me.txt");
    assert!(rt.find("rename-input").is_some());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);

    // The switch in the popover: on again, the extension shows at once, the folder not read again.
    let mut version = 0;
    rt.update(|s, _| version = s.panes[0].version);
    let (x, y) = rt.find("view-mode-0").unwrap();
    press_at(&mut rt, x, y);
    let (x, y) = rt.find("sw-vm-extensions-0").expect("the File extensions switch");
    press_at(&mut rt, x, y);
    let mut after = (false, 0);
    rt.update(|s, _| after = (s.settings.show_extensions, s.panes[0].version));
    assert_eq!(after, (true, version));
    assert!(drawn(&rt, "Leia-me.txt").iter().any(|t| t == "Leia-me.txt"), "{:?}", drawn(&rt, "Leia-me.txt"));
}

/// Adaptive layout on: the simulated drive's Fotos (300 pictures) opens in Grid at its middle
/// size and Documentos (a PDF and documents) in Details, guesses nothing remembers.
#[test]
fn adaptive_layout_opens_pictures_in_grid_and_documents_in_details() {
    let mut s = init();
    s.settings.adaptive_layout = true;
    let (fotos, docs) = (Location::Mock(vec!["Fotos".into()]), Location::Mock(vec!["Documentos".into()]));
    navigate(&mut s, 0, fotos.clone());
    assert_eq!((s.panes[0].entries.len(), s.panes[0].view_mode), (300, model::ViewMode::Grid(2)));
    navigate(&mut s, 0, docs.clone());
    assert_eq!((s.panes[0].entries.len(), s.panes[0].view_mode), (3, model::ViewMode::Details));
    assert_eq!((s.layouts.get(&layouts::folder_key(&fotos).unwrap()), s.layouts.get(&layouts::folder_key(&docs).unwrap())), (None, None), "a guess isn't remembered");
}

/// A layout picked by hand in a folder stays through its reloads, and comes back with the
/// folder after going elsewhere; a reload never brings the guess back.
#[test]
fn adaptive_layout_keeps_what_was_picked_in_a_folder() {
    let mut s = init();
    s.settings.adaptive_layout = true;
    let (fotos, docs) = (Location::Mock(vec!["Fotos".into()]), Location::Mock(vec!["Documentos".into()]));
    navigate(&mut s, 0, fotos.clone());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Grid(2));
    set_view_mode(&mut s, 0, model::ViewMode::List);
    load(&mut s, 0);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::List, "a reload keeps it");
    navigate(&mut s, 0, docs);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    go_back(&mut s, 0);
    assert_eq!((s.panes[0].loc.clone(), s.panes[0].view_mode), (fotos.clone(), model::ViewMode::List), "the folder's own layout");
    assert_eq!(s.layouts.get(&layouts::folder_key(&fotos).unwrap()), Some(model::ViewMode::List));
}

/// A listing that comes in pages (a cloud's, or a cached one and then the fresh one) decides the
/// layout once, on its first page: the next pages and a reload of the folder don't change it.
#[test]
fn adaptive_layout_decides_once_on_the_first_page() {
    let mut s = init();
    s.settings.adaptive_layout = true;
    let loc = Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Fotos".into())] };
    s.panes[0].go(loc);
    let pic = |name: &str| Entry { id: name.into(), name: name.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let request = s.live[0].load(Ordering::Relaxed);
    let listed = move |part, names: &[&str]| Msg::Listed { pane: 0, request, part, result: Ok(names.iter().map(|n| pic(n)).collect()), at: None };
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let mut now = 1.0;
    let mut take = |rt: &mut rune::Runtime<State>, msg: Msg| {
        rt.update(|s, _| s.outbox.send(msg).unwrap());
        now += 1.0;
        let at = now;
        rt.update_if(|s, tx| poll(s, at, tx));
        let mut out = (0, model::ViewMode::List);
        rt.update(|s, _| out = (s.panes[0].entries.len(), s.panes[0].view_mode));
        out
    };
    assert_eq!(take(&mut rt, listed(Part::Cached, &["a.jpg", "b.jpg"])), (2, model::ViewMode::Grid(2)));
    // The fresh listing is all documents: the folder stays as it opened.
    assert_eq!(take(&mut rt, listed(Part::Page { first: true, more: false }, &["a.pdf", "b.pdf", "c.pdf"])), (3, model::ViewMode::Grid(2)));
    // So does a reload of it.
    assert_eq!(take(&mut rt, listed(Part::WHOLE, &["a.pdf"])), (1, model::ViewMode::Grid(2)));
}

#[test]
fn adaptive_layout_adapts_cached_drive_folder_and_unchanged_reply() {
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.settings.adaptive_layout = true;
    let fotos = Location::Drive { email: "voce@gmail.com".into(), space: Space::MyDrive, path: vec![("x".into(), "Fotos".into())] };
    let pic = |name: &str| Entry { id: name.into(), name: name.into(), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None };
    let k = cache::key(&fotos).unwrap();
    s.cache.put(k.clone(), Arc::new(vec![pic("a.jpg"), pic("b.jpg")]), None);

    // Revisiting an in-memory cached Drive folder adapts immediately from the cached listing.
    s.panes[0].go(fotos);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    list(&mut s, 0, false);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Grid(2));

    // If Adaptive layout was enabled while loading, `Msg::Unchanged` adapts on arrival.
    let request = s.live[0].fetch_add(1, Ordering::Relaxed) + 1;
    s.panes[0].view_mode = model::ViewMode::Details;
    s.panes[0].loading = true;
    adapt_shown(&mut s);
    let listing = s.cache.get(&k).unwrap().clone();
    s.outbox.send(Msg::Unchanged { pane: 0, request, listing }).unwrap();
    let mut tx = Tx::default();
    poll(&mut s, 1.0, &mut tx);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Grid(2));
    assert!(!s.panes[0].loading);
}

#[test]
fn adaptive_layout_adapts_stashed_tab_when_switched_back() {
    let mut s = init();
    navigate(&mut s, 0, Location::Mock(vec!["Documentos".into()]));
    tabs::open_new_tab(&mut s, 0, Location::Mock(vec!["Fotos".into()]));
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    tabs::select_tab(&mut s, 0, 0);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);

    s.settings.adaptive_layout = true;
    adapt_shown(&mut s);
    tabs::select_tab(&mut s, 0, 1);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Grid(2));
}

#[test]
fn adaptive_layout_clears_hidden_panes_on_layout_switch() {
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::Two;
    s.settings.adaptive_layout = true;
    navigate(&mut s, 1, Location::Mock(vec!["Fotos".into()]));
    assert_eq!(s.panes[1].view_mode, model::ViewMode::Grid(2));

    // Turn Adaptive layout off, change pane 1, hide it in 1-pane mode, then re-enable Adaptive layout.
    s.settings.adaptive_layout = false;
    set_view_mode(&mut s, 1, model::ViewMode::List);
    assert_eq!(s.panes[1].view_mode, model::ViewMode::List);
    set_pane_layout(&mut s, settings::PaneLayout::One);
    s.settings.adaptive_layout = true;
    adapt_shown(&mut s);
    set_pane_layout(&mut s, settings::PaneLayout::Two);
    assert_eq!(s.panes[1].view_mode, model::ViewMode::Grid(2));
}

/// Adaptive layout off: a folder of pictures keeps the pane's layout and a pick isn't kept.
/// Turned on, the folders in view take their layout at once.
#[test]
fn adaptive_layout_off_applies_and_keeps_nothing() {
    let mut s = init();
    let fotos = Location::Mock(vec!["Fotos".into()]);
    navigate(&mut s, 0, fotos.clone());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    set_view_mode(&mut s, 0, model::ViewMode::List);
    assert_eq!(s.layouts.get(&layouts::folder_key(&fotos).unwrap()), None);
    load(&mut s, 0);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::List);
    s.settings.adaptive_layout = true;
    adapt_shown(&mut s);
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Grid(2));
}

/// A press on the Size slider's knob that leaves the size where it was keeps nothing: the
/// folder's layout is still the guess it opened in, not a pick.
#[test]
fn adaptive_layout_keeps_no_size_the_slider_left_alone() {
    let mut s = init();
    s.settings.adaptive_layout = true;
    let fotos = Location::Mock(vec!["Fotos".into()]);
    navigate(&mut s, 0, fotos.clone());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Grid(2), "the guess");
    s.view_mode_menu = Some(0);
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (x, y) = size_stop_at(&rt, 2);
    press_at(&mut rt, x, y);
    let mut kept = None;
    rt.update(|s, _| kept = Some((s.panes[0].view_mode, s.layouts.get(&layouts::folder_key(&fotos).unwrap()))));
    assert_eq!(kept, Some((model::ViewMode::Grid(2), None)));
}

/// Select folder's pane has a layout of its own: Adaptive layout neither changes it nor keeps
/// what it's given there.
#[test]
fn adaptive_layout_leaves_select_folder_alone() {
    let mut s = init();
    s.settings.adaptive_layout = true;
    let fotos = Location::Mock(vec!["Fotos".into()]);
    navigate(&mut s, PICKER_PANE, fotos.clone());
    assert_eq!((s.panes[PICKER_PANE].entries.len(), s.panes[PICKER_PANE].view_mode), (300, model::ViewMode::Details));
    set_view_mode(&mut s, PICKER_PANE, model::ViewMode::List);
    assert_eq!(s.layouts.get(&layouts::folder_key(&fotos).unwrap()), None);
    adapt_shown(&mut s);
    assert_eq!(s.panes[PICKER_PANE].view_mode, model::ViewMode::List);
}

/// The Size slider let go on Grid, with Adaptive layout on: the folder keeps that size.
#[test]
fn adaptive_layout_keeps_the_size_the_slider_gave() {
    let mut s = init();
    s.settings.adaptive_layout = true;
    let fotos = Location::Mock(vec!["Fotos".into()]);
    navigate(&mut s, 0, fotos.clone());
    s.view_mode_menu = Some(0);
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let (x, y) = size_stop_at(&rt, 4);
    press_at(&mut rt, x, y);
    let mut kept = None;
    rt.update(|s, _| kept = Some((s.panes[0].view_mode, s.layouts.get(&layouts::folder_key(&fotos).unwrap()))));
    assert_eq!(kept, Some((model::ViewMode::Grid(4), Some(model::ViewMode::Grid(4)))));
}

/// The keyboard walks Cards as Grid's tiles: → to the next card, ↓ a row of cards down.
#[test]
fn the_keyboard_walks_the_cards_row_by_row() {
    // The smallest cards, two or more to a row of the two panes' 1600-point window.
    let mut rt = view_popover_runtime(model::ViewMode::Cards(0));
    rt.update(|s, _| s.view_mode_menu = None);
    rt.frame(1.0 / 60.0);
    let (x, y) = rt.find(&row_key("f0")).expect("the first card");
    press_at(&mut rt, x, y);
    let state = |rt: &mut rune::Runtime<State>| {
        let mut out = (None, 0);
        rt.update(|s, _| out = (s.panes[0].cursor.clone(), s.views[0].flow.get().per_line));
        out
    };
    let (cursor, cols) = state(&mut rt);
    assert_eq!(cursor.as_deref(), Some("f0"));
    assert!(cols >= 2, "{cols} cards a row");
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(state(&mut rt).0.as_deref(), Some("f1"));
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let id = format!("f{}", 1 + cols);
    assert_eq!(state(&mut rt).0, Some(id.clone()));
    // F2 renames it in place: the field takes the card's line of the name.
    rt.key(KeyEvent { key: Key::Function(2), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let mut renaming = None;
    rt.update(|s, _| renaming = s.renaming.as_ref().map(|(p, e)| (*p, e.id.clone())));
    assert_eq!(renaming, Some((0, id.clone())));
    let card = rt.presented(&row_key(&id)).expect("the card").0;
    let field = rt.presented("rename-input").expect("the rename field").0;
    assert!(field[0] > card[0] + 40.0 && field[0] + field[2] <= card[0] + card[2] + 0.5 && field[1] >= card[1] && field[1] + field[3] <= card[1] + card[3] + 0.5, "{field:?} in {card:?}");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

/// A tab dragged along its strip changes place and comes into view; dragged onto the other
/// pane's strip it goes there; Esc on the way leaves it where it was; a press still only picks
/// a tab. The same in the panes' strips and in the title bar (file explorer mode), where the
/// drag doesn't move the window. Nothing of it is a drag of files.
#[test]
fn a_dragged_tab_changes_place_or_pane() {
    for title in [false, true] {
        let mut s = init();
        tab_scene(&mut s, title);
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let settle = |rt: &mut rune::Runtime<State>| {
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
        };
        settle(&mut rt);
        let ids = |rt: &mut rune::Runtime<State>, p: usize| {
            let mut v = (Vec::new(), None);
            rt.update(|s, _| v = (s.tabs[p].items.iter().map(|t| t.id).collect(), s.tabs[p].active));
            v
        };
        let centre = |rt: &rune::Runtime<State>, key: &str| {
            let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
            (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
        };
        // Pressed, moved to `to` in steps, and let go there, unless `escape` first.
        let drag = |rt: &mut rune::Runtime<State>, from: (f32, f32), to: (f32, f32), escape: bool| {
            rt.pointer_move(from.0, from.1);
            rt.pointer_down(from.0, from.1);
            rt.frame(1.0 / 60.0);
            for i in 1..=10 {
                let f = i as f32 / 10.0;
                rt.pointer_move(from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
                rt.frame(1.0 / 60.0);
            }
            if escape {
                rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
                rt.frame(1.0 / 60.0);
            }
            rt.pointer_up(to.0, to.1);
            settle(rt);
        };
        let shown = |rt: &mut rune::Runtime<State>, p: usize| {
            let mut loc = None;
            rt.update(|s, _| loc = Some(s.panes[p].loc.clone()));
            loc.unwrap()
        };
        let fotos = Location::Mock(vec!["Fotos".into()]);
        assert_eq!(ids(&mut rt, 0), (vec![1, 2, 3], Some(1)), "title {title}");

        // A press picks the first tab and moves nothing.
        let (x, y) = centre(&rt, "tab-sel-0-1");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
        assert_eq!(ids(&mut rt, 0), (vec![1, 2, 3], Some(0)), "title {title}");

        // Dragged left of the first tab, the third comes first, and into view.
        let (first, third) = (centre(&rt, "tab-sel-0-1"), centre(&rt, "tab-sel-0-3"));
        drag(&mut rt, third, (first.0 - 30.0, first.1), false);
        assert_eq!(ids(&mut rt, 0), (vec![3, 1, 2], Some(0)), "title {title}");
        assert_eq!(shown(&mut rt, 0), fotos);
        assert_eq!(rt.take_titlebar_action(), None, "title {title}: the window didn't move");

        // Esc on the way: nothing changes.
        let (first, last) = (centre(&rt, "tab-sel-0-3"), centre(&rt, "tab-sel-0-2"));
        drag(&mut rt, first, (last.0 + 30.0, last.1), true);
        assert_eq!(ids(&mut rt, 0), (vec![3, 1, 2], Some(0)), "title {title}");

        // Out of the window, away from the strips, and let go there: nothing changes, and
        // the drag is over (no tab left lifted).
        let (x, y) = centre(&rt, "tab-sel-0-1");
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        for i in 1..=10 {
            rt.pointer_move(x, y - 12.0 * i as f32);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_leave();
        rt.pointer_up(x, y - 150.0);
        settle(&mut rt);
        let mut dragging = true;
        rt.update(|s, _| dragging = s.tab_drag.is_some());
        assert!(!dragging, "title {title}");
        assert_eq!(ids(&mut rt, 0).0, vec![3, 1, 2], "title {title}");
        // Picked by that press, the first tab is in view.
        rt.update(|s, _| crate::tabs::select_tab(s, 0, 0));
        settle(&mut rt);

        // Onto the right pane's strip, at its end: it leaves the left one, with its folder,
        // and shows there; the left pane shows its next tab.
        let (tab, plus) = (centre(&rt, "tab-sel-0-3"), centre(&rt, "tab-plus-1"));
        drag(&mut rt, tab, plus, false);
        assert_eq!(ids(&mut rt, 0), (vec![1, 2], Some(0)), "title {title}");
        let (right, active) = ids(&mut rt, 1);
        assert_eq!((right.len(), active), (3, Some(2)), "title {title}: {right:?}");
        assert_eq!(shown(&mut rt, 1), fotos);
        assert_ne!(shown(&mut rt, 0), fotos);
        let mut files = Some((0, Vec::new()));
        rt.update(|s, _| files = s.last_drag.clone());
        assert!(files.is_none(), "a tab is no drag of files");
    }
}

/// File explorer mode, the tabs in the title bar: a dragged tab shows whole under the pointer
/// all the way, over the other pane's strip and over the panes below (a strip clips its own
/// tabs), never over Visualizar, ⋯ and the window's buttons; and the strip it would land in
/// makes no more room than it has, so its "+" stays in view.
#[test]
fn a_tab_dragged_in_the_title_bar_of_two_panes_shows_whole_and_keeps_its_buttons_clear() {
    drag_a_tab_in_the_title_bar(settings::PaneLayout::Two);
}

#[test]
fn a_tab_dragged_in_the_title_bar_of_one_pane_shows_whole_and_keeps_its_buttons_clear() {
    drag_a_tab_in_the_title_bar(settings::PaneLayout::One);
}

fn drag_a_tab_in_the_title_bar(layout: settings::PaneLayout) {
    {
        let mut s = init();
        tab_scene(&mut s, true);
        s.settings.pane_layout = layout;
        s.tabs[0].items[2].name = Some("Arrastada".into());
        // A third tab on the right: its strip has less room left than a tab, as on a screen
        // where the window's buttons take their part of the title bar.
        tabs::open_new_tab(&mut s, 1, Location::Mock(vec!["Contratos".into()]));
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let settle = |rt: &mut rune::Runtime<State>| {
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
        };
        settle(&mut rt);
        let centre = |rt: &rune::Runtime<State>, key: &str| {
            let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
            (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
        };
        // What of an element is seen: its rect cut by every ancestor that clips, and the
        // window.
        let seen = |els: &[rune::ElementInfo], e: &rune::ElementInfo| {
            let mut r = [e.rect[0], e.rect[1], e.rect[0] + e.rect[2], e.rect[1] + e.rect[3]];
            let cuts = els.iter().filter(|a| a.clips && !a.exiting && e.path.starts_with(&format!("{}/", a.path))).map(|a| a.rect);
            for c in cuts.chain([[0.0, 0.0, 1280.0, 800.0]]) {
                r = [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[0] + c[2]), r[3].min(c[1] + c[3])];
            }
            if r[2] <= r[0] || r[3] <= r[1] { [r[0], r[1], 0.0, 0.0] } else { [r[0], r[1], r[2] - r[0], r[3] - r[1]] }
        };
        // The dragged tab's name as seen (the most of it any drawn copy shows), how wide it
        // is, and the tab around it (its widest ancestor a tab's size).
        let name_seen = |rt: &rune::Runtime<State>| {
            let els = rt.elements();
            els.iter()
                .filter(|e| !e.exiting && e.opacity > 0.5 && e.text.as_deref() == Some("Arrastada"))
                .map(|e| {
                    let tab = els
                        .iter()
                        .filter(|a| !a.exiting && e.path.starts_with(&format!("{}/", a.path)) && a.rect[2] < 260.0 && a.rect[3] <= 34.0)
                        .map(|a| a.rect)
                        .max_by(|a, b| a[2].total_cmp(&b[2]))
                        .unwrap_or(e.rect);
                    (seen(&els, e), e.text_size.map_or(0.0, |t| t[0]), tab)
                })
                .max_by(|a, b| a.0[2].total_cmp(&b.0[2]))
                .expect("the tab's name is drawn")
        };
        let whole = |rt: &rune::Runtime<State>, key: &str| {
            let els = rt.elements();
            let e = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} shows"));
            (seen(&els, e)[2] - e.rect[2]).abs() < 0.5
        };
        let apart = |a: [f32; 4], b: [f32; 4]| {
            a[2] <= 0.0 || a[0] + a[2] <= b[0] + 0.5 || b[0] + b[2] <= a[0] + 0.5 || a[1] + a[3] <= b[1] + 0.5 || b[1] + b[3] <= a[1] + 0.5
        };
        let controls = rt.presented("title-controls").expect("the title bar's buttons").0;
        let shown_panes = layout.count();
        // Where the last strip's "+" is before the drag; on the right, less room after it
        // than a tab takes.
        let last_plus = format!("tab-plus-{}", shown_panes - 1);
        let end = centre(&rt, &last_plus);
        if shown_panes == 2 {
            let (strip, plus, tab) = (rt.presented("title-pane-1").expect("the right strip").0, rt.presented(&last_plus).expect("+").0, rt.presented("tab-0-3").expect("the tab").0);
            let free = strip[0] + strip[2] - (plus[0] + plus[2]) - controls[2];
            assert!(free < tab[2], "{free} free after the right strip's + is less than a tab ({})", tab[2]);
        }

        // Pressed, then moved in steps to each place and held there.
        let start = centre(&rt, "tab-sel-0-3");
        rt.pointer_move(start.0, start.1);
        rt.pointer_down(start.0, start.1);
        rt.frame(1.0 / 60.0);
        let mut at = start;
        let mut go = |rt: &mut rune::Runtime<State>, to: (f32, f32)| {
            for i in 1..=10 {
                let f = i as f32 / 10.0;
                rt.pointer_move(at.0 + (to.0 - at.0) * f, at.1 + (to.1 - at.1) * f);
                rt.frame(1.0 / 60.0);
            }
            at = to;
            settle(rt);
        };

        // Off its own strip: over the other pane's strip, or down over the files.
        let away = if shown_panes == 2 { centre(&rt, "tab-sel-1-2") } else { (start.0, start.1 + 200.0) };
        go(&mut rt, away);
        let (name, width, _) = name_seen(&rt);
        assert!(width > 0.0 && name[2] >= width - 0.5, "{layout:?}: the whole name shows, {name:?} of {width}");
        assert!((name[0] + name[2] / 2.0 - away.0).abs() < 120.0, "{layout:?}: under the pointer, {name:?} at {away:?}");

        // Landing at the end of a strip: every "+" stays whole, clear of the buttons.
        go(&mut rt, end);
        for p in 0..shown_panes {
            let plus = rt.presented(&format!("tab-plus-{p}")).expect("+").0;
            assert!(whole(&rt, &format!("tab-plus-{p}")) && apart(plus, controls), "{layout:?}: pane {p}'s + shows whole, {plus:?}");
        }
        let (name, width, tab) = name_seen(&rt);
        assert!(name[2] >= width - 0.5 && apart(tab, controls), "{layout:?}: {name:?} in {tab:?}");

        // Over ⋯: the tab stops short of the buttons, which stay uncovered.
        let more = centre(&rt, "title-more");
        go(&mut rt, more);
        let (name, width, tab) = name_seen(&rt);
        assert!(name[2] >= width - 0.5 && apart(tab, controls), "{layout:?}: {tab:?} stays off the buttons {controls:?}");
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.pointer_up(at.0, at.1);
        settle(&mut rt);
    }
}

/// F2 right after a press on a tab turns its name into a field, which takes the keyboard;
/// Enter keeps the name typed, the pane gets the keys back. After a press in the pane's list,
/// F2 is the files' again. A right-click on a tab opens its menu, whose items act on that
/// tab: Close other tabs keeps it alone.
#[test]
fn f2_after_a_press_on_a_tab_and_its_menu() {
    let mut s = init();
    tab_scene(&mut s, false);
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let settle = |rt: &mut rune::Runtime<State>| {
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
    };
    settle(&mut rt);
    let centre = |rt: &rune::Runtime<State>, key: &str| {
        let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
        (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0)
    };
    let press = |rt: &mut rune::Runtime<State>, (x, y): (f32, f32)| {
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(rt);
    };
    let f2 = KeyEvent { key: Key::Function(2), mods: Mods::default() };
    let renaming = |rt: &mut rune::Runtime<State>| {
        let mut at = (None, None);
        rt.update(|s, tx| at = (s.tab_rename.as_ref().map(|r| (r.0, r.1)), tx.focused().map(str::to_string)));
        at
    };

    let tab = centre(&rt, "tab-sel-0-3");
    press(&mut rt, tab);
    rt.key(f2.clone());
    settle(&mut rt);
    let (tab, focus) = renaming(&mut rt);
    assert_eq!(tab, Some((0, 3)));
    assert!(focus.is_some_and(|f| f.ends_with("tab-name-0")), "the field takes the keyboard");
    rt.update(|s, _| s.tab_rename.as_mut().unwrap().2 = rune::TextEdit::new("Relatórios"));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    settle(&mut rt);
    let mut name = None;
    rt.update(|s, _| name = s.tabs[0].items[2].name.clone());
    assert_eq!(name.as_deref(), Some("Relatórios"));
    assert_eq!(renaming(&mut rt), (None, Some(pane_key(0))));
    // The tab shows its name.
    assert!(rt.elements().iter().any(|e| !e.exiting && e.path.contains("tab-sel-0-3") && e.text.as_deref() == Some("Relatórios")));

    // Pressed, then left by Ctrl+Tab: F2 doesn't rename the tab no longer in view.
    let tab = centre(&rt, "tab-sel-0-3");
    press(&mut rt, tab);
    // (A headless window has no window-wide keys: Ctrl+Tab's step, as `tab_keys` takes it.)
    rt.update(|s, _| tabs::step_tab(s, 0, 1));
    settle(&mut rt);
    rt.key(f2.clone());
    settle(&mut rt);
    assert_eq!(renaming(&mut rt).0, None);

    // Pressed, then a press in the list: F2 is the files' (nothing selected, so nothing to
    // rename).
    let tab = centre(&rt, "tab-sel-0-3");
    press(&mut rt, tab);
    let list = rt.presented(&pane_key(0)).expect("the pane").0;
    press(&mut rt, (list[0] + list[2] - 60.0, list[1] + list[3] - 60.0));
    rt.key(f2.clone());
    settle(&mut rt);
    assert_eq!(renaming(&mut rt).0, None);

    // Pressed, then an arrow down to a file: F2 is the file's, not the tab's (a mock folder
    // answers that its files can't be renamed here).
    let tab = centre(&rt, "tab-sel-0-3");
    press(&mut rt, tab);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    settle(&mut rt);
    rt.update(|s, _| s.status.clear());
    rt.key(f2);
    settle(&mut rt);
    assert_eq!(renaming(&mut rt).0, None);
    let mut answer = (0, String::new(), String::new());
    rt.update(|s, _| answer = (actions::selected(s, 0).len(), s.status.clone(), actions::why_not(&s.panes[0].loc)));
    assert_eq!(answer.0, 1, "the arrow picked a file");
    assert_eq!(answer.1, answer.2, "F2 went to the file");

    // Right-click on the first tab, then Close other tabs.
    let (x, y) = centre(&rt, "tab-sel-0-1");
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    settle(&mut rt);
    let mut menu = None;
    rt.update(|s, _| menu = s.tab_menu.map(|m| (m.0, m.1)));
    assert_eq!(menu, Some((0, 1)));
    let item = rt.elements().iter().find(|e| !e.exiting && e.text.as_deref() == Some("Fechar as outras abas")).expect("Close other tabs").rect;
    press(&mut rt, (item[0] + item[2] / 2.0, item[1] + item[3] / 2.0));
    let mut left = (Vec::new(), None, true);
    rt.update(|s, _| left = (s.tabs[0].items.iter().map(|t| t.id).collect(), s.tabs[0].active, s.tab_menu.is_some()));
    assert_eq!(left, (vec![1], Some(0), false));
}

/// File explorer mode (Opções, Experimental): the row of Explorar, Contas, Sincronizar and
/// Agendar goes, and each top pane's tabs sit in the title bar, at the window's top, right
/// over the pane (same left edge and width, the pane starting where the strip ends); the
/// bottom panes of four keep theirs. Off, the row is back and the tabs sit under it.
#[test]
fn explorer_mode_puts_the_top_panes_tabs_in_the_title_bar() {
    for layout in [settings::PaneLayout::One, settings::PaneLayout::Two, settings::PaneLayout::Four] {
        for on in [false, true] {
            let mut s = init();
            s.settings.explorer_mode = on;
            s.settings.pane_layout = layout;
            let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
            for _ in 0..10 {
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rt.presented("toolbar").is_some(), !on, "{layout:?}: the row of buttons shows only with the mode off");
            assert_eq!(rt.presented("tab-accounts").is_some(), !on);
            let top = if layout == settings::PaneLayout::One { 1 } else { 2 };
            for p in 0..layout.count() {
                let pane = rt.presented(&format!("pane-wrap-{p}")).expect("the pane").0;
                let strip = rt.presented(&format!("pane-tabs-{p}")).expect("the pane's tabs").0;
                if on && p < top {
                    // The tabs themselves, and the band over the pane that holds them (and, on
                    // the last, the window's buttons).
                    let band = rt.presented(&format!("title-pane-{p}")).expect("the pane's part of the title bar").0;
                    for (what, r) in [("tabs", strip), ("band", band)] {
                        assert_eq!(r[1], 0.0, "{layout:?}: pane {p}'s {what} {r:?} start at the window's top");
                        assert!((r[0] - pane[0]).abs() < 0.5, "{layout:?}: pane {p}'s {what} {r:?} start at the pane's left edge {pane:?}");
                        assert!((r[1] + r[3] - pane[1]).abs() < 0.5, "{layout:?}: pane {p} {pane:?} starts where its {what} {r:?} end");
                    }
                    assert!((band[2] - pane[2]).abs() < 0.5, "{layout:?}: pane {p}'s band {band:?} as wide as the pane {pane:?}");
                    assert!(strip[0] + strip[2] <= band[0] + band[2] + 0.5, "{layout:?}: pane {p}'s tabs {strip:?} inside its band {band:?}");
                } else {
                    assert!(rt.presented(&format!("title-pane-{p}")).is_none());
                    assert!(strip[1] >= pane[1] && strip[0] >= pane[0], "{layout:?}: pane {p}'s tabs {strip:?} inside the pane {pane:?}");
                }
            }
        }
    }
}

/// However many tabs the last top pane holds, Visualizar and the ⋯ menu stay whole inside
/// the window and over their pane: ⋯ is the only way to Contas and Opções there. (A headless
/// window has no buttons of its own; the room kept for them is `ChromeInsets::trailing`.)
#[test]
fn explorer_modes_buttons_stay_in_view_with_many_tabs() {
    for layout in [settings::PaneLayout::One, settings::PaneLayout::Two] {
        let mut s = init();
        s.settings.explorer_mode = true;
        s.settings.pane_layout = layout;
        let last = layout.count() - 1;
        for i in 0..12 {
            tabs::open_new_tab(&mut s, last, Location::Mock(vec![format!("Uma pasta de nome comprido {i}")]));
        }
        let (w, h) = (900.0, 700.0);
        let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        for key in ["toolbar-view", "title-more"] {
            let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
            assert!(r[0] >= 0.0 && r[0] + r[2] <= w - 6.0 + 0.5 && r[2] >= 30.0, "{layout:?}: {key} at {r:?} in a {w} point window");
        }
        let pane = rt.presented(&format!("pane-wrap-{last}")).expect("the pane").0;
        let more = rt.presented("title-more").expect("⋯").0;
        assert!(more[0] >= pane[0] && more[0] + more[2] <= pane[0] + pane[2] + 0.5, "{layout:?}: ⋯ {more:?} over its pane {pane:?}");
    }
}

/// In file explorer mode the title bar's ⋯ reaches Contas, whose title bar leads back to
/// Explorar and its tabs.
#[test]
fn explorer_modes_more_menu_reaches_accounts_and_back() {
    let mut s = init();
    s.settings.explorer_mode = true;
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    let press = |rt: &mut rune::Runtime<State>, key: &str| {
        for _ in 0..10 {
            rt.frame(1.0 / 60.0);
        }
        let r = rt.presented(key).unwrap_or_else(|| panic!("{key} shows")).0;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        // Long enough for what leaves to fade out.
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
    };
    press(&mut rt, "title-more");
    assert!(rt.presented("more-menu").is_some(), "the ⋯ menu opens");
    press(&mut rt, "more-accounts");
    assert!(rt.presented("pane-tabs-0").is_none(), "Contas shows in place of the panes");
    assert!(rt.presented("more-menu").is_none(), "the menu closes");
    press(&mut rt, "title-back");
    assert!(rt.presented("pane-tabs-0").is_some(), "back in Explorar, with its tabs");
    assert!(rt.presented("title-back").is_none());
}

/// A pick of one, two or four panes in Visualizar's menu lands at once: the panes don't
/// slide to their new size.
#[test]
fn a_pane_layout_lands_at_once() {
    for (from, to) in [(settings::PaneLayout::Two, settings::PaneLayout::One), (settings::PaneLayout::One, settings::PaneLayout::Two)] {
        let mut s = init();
        s.settings.pane_layout = from;
        s.view_menu_open = true;
        let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }
        let before = rt.presented("pane-wrap-0").expect("the first pane").0;
        let item = rt.presented(&format!("view-opt-{to:?}")).expect("the menu's item").0;
        let (x, y) = (item[0] + item[2] / 2.0, item[1] + item[3] / 2.0);
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_down(x, y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        let first = rt.presented("pane-wrap-0").expect("the first pane").0;
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        let end = rt.presented("pane-wrap-0").expect("the first pane").0;
        assert!((end[2] - before[2]).abs() > 100.0, "{from:?} to {to:?}: the pane's width changes, {before:?} to {end:?}");
        assert!((first[2] - end[2]).abs() < 0.5, "{from:?} to {to:?}: {} wide on the first frame, {} at rest", first[2], end[2]);
    }
}

/// Explorar's panes run to the window's left, right and bottom edges in every layout, with
/// no strip of the page around them; the transfer queue, when open, takes the bottom edge
/// and runs to both sides.
#[test]
fn the_panes_and_the_queue_run_to_the_window_edges() {
    let (w, h) = (1280.0, 800.0);
    for layout in [settings::PaneLayout::One, settings::PaneLayout::Two, settings::PaneLayout::Four] {
        for queued in [false, true] {
            let mut s = init();
            s.settings.pane_layout = layout;
            if queued {
                let (from, to) = (PathBuf::from("a.txt"), PathBuf::from("b"));
                std::mem::forget(transfers::queue(&mut s.transfers, None, transfers::Op::Copy, [(transfers::End::local(&from), transfers::End::local(&to))]));
            }
            let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
            for _ in 0..6 {
                rt.frame(1.0 / 60.0);
            }
            let mut drawn = Vec::new();
            rt.update(|s, _| drawn = (0..4).map(|p| ui::window_edges(s, p)).collect());
            let rect = |key: &str| rt.presented(key).unwrap_or_else(|| panic!("{layout:?}, queued {queued}: no {key}")).0;
            let panes = match layout {
                settings::PaneLayout::One => 1,
                settings::PaneLayout::Two => 2,
                settings::PaneLayout::Four => 4,
            };
            let at = |a: f32, b: f32| (a - b).abs() < 0.5;
            let (mut left, mut right, mut bottom) = (f32::MAX, f32::MIN, f32::MIN);
            for (p, &edges) in drawn.iter().enumerate().take(panes) {
                let r = rect(&format!("pane-wrap-{p}"));
                left = left.min(r[0]);
                right = right.max(r[0] + r[2]);
                bottom = bottom.max(r[1] + r[3]);
                // The card leaves its line out exactly on the sides where it meets the edge.
                let meets = (at(r[0] + r[2], w), at(r[1] + r[3], h), at(r[0], 0.0));
                assert_eq!(edges, meets, "{layout:?}, queued {queued}: pane {p} at {r:?} meets (right, bottom, left) {meets:?}, drawn as {edges:?}");
            }
            assert!(at(left, 0.0) && at(right, w), "{layout:?}, queued {queued}: the panes span {left} to {right}, not 0 to {w}");
            if queued {
                let q = rect("queue");
                assert!(at(q[0], 0.0) && at(q[0] + q[2], w) && at(q[1] + q[3], h), "{layout:?}: the queue {q:?} meets the window's sides and bottom");
                assert!(bottom < q[1], "{layout:?}: the panes end at {bottom}, above the queue at {}", q[1]);
            } else {
                assert!(at(bottom, h), "{layout:?}: the panes end at {bottom}, not at the window's bottom {h}");
            }
        }
    }
}

/// One pane whose Details columns end short of its right edge: the header's rule runs on to
/// the edge, over the bar's gutter, with no empty piece of header there.
#[test]
fn the_header_runs_to_the_right_edge_past_the_columns() {
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.panes[0].set_entries(Ok(entries(0, 2272)));
    s.panes[0].view_mode = model::ViewMode::Details;
    let total: f32 = s.layout.columns[0].iter().sum();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    let all = rt.elements();
    let in_list = |key: &str| all.iter().find(|e| !e.exiting && e.path.contains("/pane-0/") && e.key.as_deref() == Some(key)).map(|e| e.rect);
    let viewport = in_list("viewport-0").expect("the viewport");
    let head = in_list("v-head").expect("the header's gutter");
    let rest = in_list("header-rest").expect("the header's rule past the columns");
    assert!(total + 100.0 < viewport[2], "the columns ({total}) end short of the viewport: {viewport:?}");
    assert!((rest[1] - viewport[1]).abs() < 0.5 && (rest[3] - ui::HEADER_H).abs() < 0.5, "as tall as the header, at its top: {rest:?} {viewport:?}");
    assert!(rest[0] <= viewport[0] + total && rest[0] + rest[2] >= head[0] - 0.5, "from the columns to the gutter: {rest:?}, columns end at {}, gutter at {head:?}", viewport[0] + total);
}

/// Each wheel choice moves a list by its share of a notch in the first 60 Hz frame after it,
/// down Details and sideways in List: about a third with the fast glide (as RustyFiles'
/// does), 7 % with the previous one, all of it with the glide off; and the whole notch once
/// the glide ends.
#[test]
fn each_wheel_choice_moves_its_share_of_a_notch_in_the_first_frame() {
    use settings::WheelScroll;
    let share = |spring: rune::Spring| spring.sample(0.0, 0.0, 1.0, 1.0 / 60.0).0;
    for wheel in WheelScroll::ALL {
        let mut s = init();
        s.cache = cache::Cache::memory_only();
        s.panes[0].set_entries(Ok(entries(0, 1500)));
        let scroll = s.views[0].scroll.clone();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        // As Opções sets it.
        rt.update(|s, tx| {
            s.settings.wheel_scroll = wheel;
            wheel.apply(tx);
        });
        let frames = |rt: &mut rune::Runtime<State>, n: usize| {
            for _ in 0..n {
                rt.frame(1.0 / 60.0);
            }
        };
        for list in [model::ViewMode::Details, model::ViewMode::List] {
            rt.update(|s, _| s.panes[0].view_mode = list);
            frames(&mut rt, 6);
            let mut rect = [0.0; 4];
            rt.update(|s, _| rect = s.views[0].rect);
            let along = |at: lasso::Scroll| if list == model::ViewMode::List { at.x } else { at.y };
            let at = along(scroll.get());
            rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0).notch(true));
            frames(&mut rt, 1);
            let first = along(scroll.get()) - at;
            frames(&mut rt, 60);
            let whole = along(scroll.get()) - at;
            assert!(whole > 50.0, "{wheel:?} in {list:?}: a notch went {whole}");
            let got = first / whole;
            match wheel {
                WheelScroll::Fast => assert!(got > 0.3 && (got - share(settings::FAST_WHEEL)).abs() < 0.02, "{list:?}: the fast glide moved {got} of a notch"),
                WheelScroll::Smooth => assert!(got < 0.1 && (got - share(rune::WheelCurve::FAST_START_SPRING)).abs() < 0.02, "{list:?}: the previous glide moved {got} of a notch"),
                WheelScroll::Off => assert!(got > 0.999, "{list:?}: with no glide a notch moved {got} of itself"),
            }
        }
    }
}

/// Picked in Opções › Animações as a user picks it (the field, then the choice in its menu),
/// each wheel choice moves the main window's list by its share of a notch in the first
/// frame after it. Off comes first: the window starts on Rune's own ease, which moves
/// nothing in that frame.
#[test]
fn a_wheel_choice_picked_in_options_moves_the_list_at_once() {
    use settings::WheelScroll;
    let share = |spring: rune::Spring| spring.sample(0.0, 0.0, 1.0, 1.0 / 60.0).0;
    let mut s = init();
    s.cache = cache::Cache::memory_only();
    s.settings = settings::Settings::default();
    s.panes[0].set_entries(Ok(entries(0, 1500)));
    let scroll = s.views[0].scroll.clone();
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    let frames = |rt: &mut rune::Runtime<State>, n: usize| {
        for _ in 0..n {
            rt.frame(1.0 / 60.0);
        }
    };
    let click = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        frames(rt, 2);
    };
    frames(&mut rt, 6);
    for wheel in [WheelScroll::Off, WheelScroll::Smooth, WheelScroll::Fast] {
        rt.update(|s, _| s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::Animations, &s.settings)))));
        frames(&mut rt, 2);
        click(&mut rt, "wheel-trigger");
        click(&mut rt, &format!("wheel-{wheel:?}"));
        let mut chosen = None;
        rt.update(|s, _| {
            chosen = Some(s.settings.wheel_scroll);
            s.dialog = None;
        });
        assert_eq!(chosen, Some(wheel));
        frames(&mut rt, 6);
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[0].rect);
        let at = scroll.get().y;
        rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0).notch(true));
        frames(&mut rt, 1);
        let first = scroll.get().y - at;
        frames(&mut rt, 60);
        let whole = scroll.get().y - at;
        assert!(whole > 50.0, "{wheel:?}: a notch went {whole}");
        let got = first / whole;
        match wheel {
            WheelScroll::Fast => assert!(got > 0.3 && (got - share(settings::FAST_WHEEL)).abs() < 0.02, "the fast glide moved {got} of a notch"),
            WheelScroll::Smooth => assert!(got < 0.1 && (got - share(rune::WheelCurve::FAST_START_SPRING)).abs() < 0.02, "the previous glide moved {got} of a notch"),
            WheelScroll::Off => assert!(got > 0.999, "with no glide a notch moved {got} of itself"),
        }
    }
}

/// The numbers behind the wheel's choices, as Rune moves a list: the share of a notch in the
/// first frame at 60 and 144 Hz, and the time to half of it, to 95 % and to where it lands
/// (Rune's rule: 0.1 pt from the end, slower than 4 pt/s), stepped 1 ms at a time. Run it with
/// `cargo test -p openexplorer -- --ignored --exact --nocapture tests::wheel_curve_numbers`.
#[test]
#[ignore = "measurement"]
fn wheel_curve_numbers() {
    use settings::WheelScroll;
    let notch = |wheel: WheelScroll, step: f64, frames: usize| {
        let mut s = init();
        s.panes[0].set_entries(Ok(entries(0, 1500)));
        let scroll = s.views[0].scroll.clone();
        let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        rt.update(|_, tx| wheel.apply(tx));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[0].rect);
        let at = scroll.get().y;
        rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(rect[0] + 100.0, rect[1] + 200.0).notch(true));
        (0..frames)
            .map(|_| {
                rt.frame(step);
                f64::from(scroll.get().y - at)
            })
            .collect::<Vec<_>>()
    };
    for wheel in WheelScroll::ALL {
        let ys = notch(wheel, 0.001, 1000);
        let whole = *ys.last().unwrap();
        let ms = |part: f64| ys.iter().position(|y| *y >= part * whole).map_or(0, |i| i + 1);
        let lands = ys.iter().rposition(|y| *y != whole).map_or(0, |i| i + 2);
        let at60 = notch(wheel, 1.0 / 60.0, 1)[0] / whole;
        let at144 = notch(wheel, 1.0 / 144.0, 1)[0] / whole;
        println!(
            "{wheel:?}: a notch of {whole:.1} pt; first frame {:.1} % at 60 Hz, {:.1} % at 144 Hz; half in {} ms, 95 % in {} ms, lands in {} ms",
            at60 * 100.0,
            at144 * 100.0,
            ms(0.5),
            ms(0.95),
            lands
        );
    }
}

/// What scrolling Details costs on the frames that bring new rows in: Rune mounts them
/// without running the view (a remount, not a rebuild) when the lists whose rows move allow
/// it. 2 000 items in both panes, notches 40 ms apart at 240 Hz, 10 runs of 6 notches for each
/// of the wheel's choices, taken in turn. Run it with
/// `cargo test --release -p openexplorer -- --ignored --exact --nocapture tests::wheel_rows_entering_cost`.
#[test]
#[ignore = "benchmark"]
fn wheel_rows_entering_cost() {
    use settings::WheelScroll;
    static VIEWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    #[derive(Default)]
    struct Cost {
        entering: Vec<f64>,
        others: Vec<f64>,
        views: usize,
        rebuilds: u64,
        remounts: u64,
    }
    let mut costs: [Cost; 3] = Default::default();
    for run in 0..30 {
        let (wheel, c) = (WheelScroll::ALL[run % 3], &mut costs[run % 3]);
        let mut s = init();
        for p in 0..2 {
            s.panes[p].set_entries(Ok(entries(0, 2000)));
        }
        let view = |s: &State, cx: &mut rune::Cx<State>| {
            VIEWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ui::view(s, cx)
        };
        let mut rt = rune::Runtime::new(s, view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
        rt.check_live_only(false);
        rt.update(|_, tx| wheel.apply(tx));
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
        let mut rect = [0.0; 4];
        rt.update(|s, _| rect = s.views[0].rect);
        rt.frame(1.0 / 60.0);
        let v0 = VIEWS.load(std::sync::atomic::Ordering::Relaxed);
        let (r0, m0) = (rt.stats.rebuilds, rt.stats.remounts);
        for f in 0..60 {
            if f % 10 == 0 {
                rt.wheel_event(rune::WheelEvent::new(0.0, -400.0 / 3.0).at(rect[0] + 100.0, rect[1] + 200.0).notch(true));
            }
            let c0 = rt.stats.commits;
            let started = std::time::Instant::now();
            rt.frame(1.0 / 240.0);
            let cost = started.elapsed().as_secs_f64() * 1e6;
            if rt.stats.commits > c0 { c.entering.push(cost) } else { c.others.push(cost) }
        }
        c.views += VIEWS.load(std::sync::atomic::Ordering::Relaxed) - v0;
        c.rebuilds += rt.stats.rebuilds - r0;
        c.remounts += rt.stats.remounts - m0;
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v.get(v.len() / 2).copied().unwrap_or(0.0)
    };
    for (wheel, c) in WheelScroll::ALL.iter().zip(&mut costs) {
        println!(
            "{wheel:?}: Details, rows entering: {} frames, median {:.0} µs, worst {:.0} µs; {} view runs, {} rebuilds, {} remounts; other frames median {:.0} µs",
            c.entering.len(),
            median(&mut c.entering),
            c.entering.last().copied().unwrap_or(0.0),
            c.views,
            c.rebuilds,
            c.remounts,
            median(&mut c.others)
        );
    }
}

#[test]
fn preview_webp_buttons_appear_for_ready_image_and_pdf_and_fit_narrow_window() {
    let mut s = init();
    s.previews.start(rune::ImageCache::new(Arc::new(|| {})));
    preview_scene(&mut s);
    let mut rt = rune::Runtime::new(s, ui::view, (900.0, 700.0), rune::Env::new(false, 1.0));
    let pump_settled = |rt: &mut rune::Runtime<State>| {
        let start = std::time::Instant::now();
        let mut settled = false;
        loop {
            rt.update(|s, tx| {
                poll(s, 0.2, tx);
            });
            rt.frame(1.0 / 60.0);
            rt.update(|s, _| settled = preview::settled(s));
            if settled || start.elapsed() > std::time::Duration::from_secs(5) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        settled
    };

    assert!(pump_settled(&mut rt), "image preview settled");
    for key in ["image-preview-header", "image-preview-copy-webp", "image-preview-save-webp", "image-preview-open"] {
        let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key} in image preview"));
        assert!(rect[2] > 0.0 && rect[3] > 0.0, "{key} empty: {rect:?}");
        assert!(rect[0] >= 0.0 && rect[0] + rect[2] <= 900.0, "{key} clipped at 900w: {rect:?}");
    }

    // Switching to text preview omits WebP export buttons.
    rt.update(|s, _| {
        text_preview_scene(s, "README.md");
        preview::start(s);
    });
    assert!(pump_settled(&mut rt), "text preview settled");
    assert!(rt.presented("image-preview-copy-webp").is_none());
    assert!(rt.presented("image-preview-save-webp").is_none());

    // PDF preview includes WebP buttons as soon as PDF is opened and fits inside 900x700.
    rt.update(|s, _| {
        text_preview_scene(s, "Manual do usuário.pdf");
        preview::start(s);
    });
    assert!(pump_settled(&mut rt), "pdf preview settled");
    for key in ["image-preview-header", "image-preview-copy-webp", "image-preview-save-webp", "image-preview-width", "image-preview-open"] {
        let (rect, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key} in pdf preview"));
        assert!(rect[2] > 0.0 && rect[3] > 0.0, "{key} empty in pdf preview: {rect:?}");
        assert!(rect[0] >= 0.0 && rect[0] + rect[2] <= 900.0, "{key} clipped in pdf preview at 900w: {rect:?}");
    }

    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("openexplorer-preview-scene"));
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("openexplorer-text-preview-scene"));
}

/// Opções › Menu de contexto: a press on a style's card picks that style, and the live
/// preview draws the menus over a file and over empty space again as the style and the
/// switches change.
#[test]
fn context_menu_style_cards_pick_the_style_and_the_preview_follows() {
    let mut s = init();
    s.dialog = Some(actions::Dialog::Options(Box::new(settings::OptionsView::open(settings::OptionsTab::ContextMenu, &s.settings))));
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 2600.0), rune::Env::new(false, 1.0));
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    let menu = |rt: &mut rune::Runtime<State>| {
        let mut out = None;
        rt.update(|s, _| out = Some(s.settings.context_menu));
        out.unwrap()
    };
    let shown = |rt: &rune::Runtime<State>, key: &str| rt.presented(key).is_some();
    // A press, then frames enough for a line going out of the preview to be gone.
    let press = |rt: &mut rune::Runtime<State>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        press_at(rt, x, y);
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
    };
    assert_eq!(menu(&mut rt).style, settings::ContextMenuStyle::Compact);
    assert!(shown(&rt, "ctx-pv-file-bar"), "the Compact preview leads with its icon bar");
    assert!(!shown(&rt, "ctx-pv-file-cut"), "Compact has no Cut row");

    press(&mut rt, "opt-ctx-style-Classic");
    assert_eq!(menu(&mut rt).style, settings::ContextMenuStyle::Classic);
    assert!(!shown(&rt, "ctx-pv-file-bar"), "Classic has no icon bar");
    assert!(shown(&rt, "ctx-pv-file-cut") && shown(&rt, "ctx-pv-file-delete"), "Classic lists Cut … Delete");

    // A switch takes its line out of the preview, and puts it back.
    for (switch, line) in [("sw-opt-ctx-duplicate", "ctx-pv-file-duplicate"), ("sw-opt-ctx-sort", "ctx-pv-empty-sort"), ("sw-opt-ctx-properties", "ctx-pv-empty-properties")] {
        assert!(shown(&rt, line), "{line} shows while {switch} is on");
        press(&mut rt, switch);
        assert!(!shown(&rt, line), "{line} goes with {switch} off");
        press(&mut rt, switch);
        assert!(shown(&rt, line), "{line} comes back with {switch} on");
    }
    let cm = menu(&mut rt);
    assert!(cm.show_duplicate && cm.show_sort && cm.show_properties, "each switch flipped twice: {cm:?}");

    press(&mut rt, "opt-ctx-style-Compact");
    assert_eq!(menu(&mut rt).style, settings::ContextMenuStyle::Compact);
    assert!(shown(&rt, "ctx-pv-file-bar") && !shown(&rt, "ctx-pv-file-cut"));
}

/// The preview over a file: Mais ações holds what goes under it only when more than one
/// such line is on, the one alone showing in the menu itself; lines between groups never
/// double or end the menu.
#[test]
fn context_menu_preview_folds_more_actions_as_the_real_menu() {
    let keys = |cm: &settings::ContextMenuConfig, empty: bool| {
        let rows = if empty { ui::ctx_preview_empty(cm) } else { ui::ctx_preview_file(cm) };
        ui::mini_rows_normalized(rows)
    };
    let mut cm = settings::ContextMenuConfig::default();
    assert!(keys(&cm, false).contains(&"more"));
    cm.show_selection_tools = false;
    cm.show_reveal = false;
    assert_eq!(keys(&cm, false).iter().filter(|k| ["more", "refresh"].contains(k)).copied().collect::<Vec<_>>(), ["refresh"], "Refresh alone shows flat");
    cm.show_refresh = false;
    cm.show_duplicate = false;
    cm.show_copy_path = false;
    cm.show_compare = false;
    cm.show_archives = false;
    cm.show_properties = false;
    assert_eq!(keys(&cm, false), ["bar", "|", "open"], "nothing but the bar and Open");
    let none = settings::ContextMenuConfig { show_new: false, show_sort: false, show_refresh: false, show_pin: false, show_copy_path: false, show_selection_tools: false, show_terminal: false, show_reveal: false, show_properties: false, ..Default::default() };
    assert_eq!(keys(&none, true), ["paste"], "Paste alone, no stray lines");
}

#[test]
fn grid_scene_settles_with_visible_thumbnails_and_artwork_cards() {
    let mut s = init();
    s.thumbs.start(rune::ImageCache::new(Arc::new(|| {})), Arc::new(|| {}));
    grid_scene(&mut s, model::ViewMode::Grid(2));
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    // Let the pane layout settle its real width/columns before polling `thumbs.settled()`.
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    let start = std::time::Instant::now();
    let mut done = false;
    loop {
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            poll(s, 0.1, tx);
            s.thumbs.sync_panes(&s.panes, s.previews.missing_codecs());
            s.thumbs.tick();
            done = s.thumbs.settled();
        });
        if done || start.elapsed() > std::time::Duration::from_secs(5) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let thumb_px = thumbnails::scaled_px(model::ViewMode::Grid(2).thumbnail_px(), 1.0);
    rt.update(|s, _| {
        assert!(s.thumbs.settled(), "grid thumbnails settled");
        let loc = s.panes[0].loc.clone();
        let ready_count = s.panes[0]
            .entries
            .iter()
            .filter_map(|e| thumbnails::local_thumb_target(&loc, e, thumbnails::MissingCodecs::default()).map(|(p, _)| thumbnails::key_for(e, p, thumb_px)))
            .filter(|k| matches!(s.thumbs.lookup(k), thumbnails::ThumbLookup::Ready(_)))
            .count();
        assert!(ready_count >= 4, "expected at least 4 ready grid thumbnails (pngs + svg), got {ready_count}");
        #[cfg(any(windows, target_os = "macos"))]
        {
            let video_entry = s.panes[0].entries.iter().find(|e| e.name == "visita_obra.mp4").expect("visita_obra.mp4 entry");
            let (v_path, _) = thumbnails::local_thumb_target(&loc, video_entry, thumbnails::MissingCodecs::default()).expect("video thumb target");
            let v_key = thumbnails::key_for(video_entry, v_path, thumb_px);
            assert!(
                matches!(s.thumbs.lookup(&v_key), thumbnails::ThumbLookup::Ready(art) if art.kind == thumbnails::ThumbKind::Video),
                "expected ready video thumbnail for visita_obra.mp4"
            );
        }
    });
    assert!(rt.presented("rows-grid").is_some(), "rows-grid rendered");
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("openexplorer-grid-scene"));
}

fn mock_dir_entry(name: &str) -> Entry {
    Entry {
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
    }
}

fn mock_file_entry(name: &str, size: u64) -> Entry {
    Entry {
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
    }
}

fn mock_nested_drive() -> model::MockDrive {
    let mut mock = model::MockDrive::empty();
    mock.add(&[], mock_dir_entry("Projects"));
    mock.add(&[], mock_file_entry("readme.txt", 42));
    mock.add(&["Projects".into()], mock_dir_entry("2026"));
    mock.add(&["Projects".into()], mock_file_entry("notes.md", 120));
    mock.add(&["Projects".into(), "2026".into()], mock_file_entry("spec.md", 512));
    mock
}

#[test]
fn view_popover_shows_four_modes_expandable_switch_and_folder_split_button() {
    for (w, h) in [(1280.0, 800.0), (900.0, 700.0)] {
        let mut s = init();
        s.mock = mock_nested_drive();
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].load_now(&s.mock, false);
        expand::rebuild_pane(&mut s, 0);
        s.view_mode_menu = Some(0);

        let mut rt = rune::Runtime::new(s, ui::view, (w, h), rune::Env::new(false, 1.0));
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }

        let (pop_rect, _) = rt.presented("view-popover-0").expect("view popover presented");
        let tile_keys = [
            "vm-tile-0-Details",
            "vm-tile-0-List",
            "vm-tile-0-Cards",
            "vm-tile-0-Grid",
        ];
        assert!(rt.presented("vm-tile-0-Columns").is_none(), "Columns tile must be removed");
        let mut prev_right = pop_rect[0];
        let mut row_y: Option<f32> = None;
        for key in tile_keys {
            let (r, _) = rt.presented(key).unwrap_or_else(|| panic!("{key} missing at {w}x{h}"));
            assert!(r[2] >= 48.0 && r[3] >= 48.0, "{key} clipped at {w}x{h}: {r:?}");
            assert!(r[0] >= prev_right - 0.5, "{key} overlaps previous tile at {w}x{h}: {r:?}");
            assert!(r[0] + r[2] <= pop_rect[0] + pop_rect[2] + 0.5, "{key} overflows popover at {w}x{h}: {r:?} vs {pop_rect:?}");
            if let Some(y) = row_y {
                assert!((r[1] - y).abs() < 1.0, "{key} wrapped off single row at {w}x{h}: {r:?}");
            } else {
                row_y = Some(r[1]);
            }
            prev_right = r[0] + r[2];
        }
        assert!(rt.presented("sw-vm-expandable-0").is_some(), "expandable folders switch missing at {w}x{h}");
        assert!(rt.presented("vm-size-0").is_some(), "Size slider shown in Details");

        // Dismiss popover and verify the right-edge '>' split button opens side columns orthogonally.
        rt.update(|s, _| {
            s.view_mode_menu = None;
            s.show_tree[0] = false;
        });
        for _ in 0..24 {
            rt.frame(1.0 / 60.0);
        }
        let (sx, sy) = rt.find("split-col").expect("right-edge '>' split button on folder row");
        press_at(&mut rt, sx, sy);
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        rt.update(|s, _| {
            assert!(s.panes[0].is_miller_split(), "clicking '>' opens side column at {w}x{h}");
            assert_eq!(s.panes[0].view_mode, model::ViewMode::Details, "original view_mode preserved");
            assert_eq!(s.panes[0].miller.cols.len(), 2);
        });
    }
}

#[test]
fn nested_details_split_carries_chain_and_closing_restores_original_view() {
    let mut s = init();
    s.settings.expandable_folders = true;
    s.mock = mock_nested_drive();
    s.panes[0] = Pane::new(Location::Mock(Vec::new()));
    s.panes[0].load_now(&s.mock, false);
    expand::rebuild_pane(&mut s, 0);

    let mut tx = Tx::default();
    let sub_key = expand::child_key("Projects", "2026");
    expand::expand_node(&mut s, &mut tx, 0, "Projects");
    s.panes[0].cursor = Some(sub_key.clone());
    s.panes[0].selected = [sub_key.clone()].into();

    // Alt+Right on nested folder `Projects/2026` carries the chain and opens `2026` in col 2.
    let alt = Mods { alt: true, ..Mods::default() };
    assert!(key(&mut s, 0, &KeyEvent { key: Key::Right, mods: alt }, &mut tx));
    assert!(s.panes[0].is_miller_split());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    assert_eq!(s.panes[0].miller.cols.len(), 3);
    assert_eq!(s.panes[0].miller.cols[1].loc, Location::Mock(vec!["Projects".into()]));
    assert_eq!(s.panes[0].miller.cols[2].loc, Location::Mock(vec!["Projects".into(), "2026".into()]));

    // Closing side columns returns to unsplit Details at root.
    miller::close_split(&mut s, 0, None);
    assert!(!s.panes[0].is_miller_split());
    assert_eq!(s.panes[0].view_mode, model::ViewMode::Details);
    assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()));
}

#[test]
fn toggling_expandable_folders_hides_expanded_rows_and_restores_chevrons() {
    let mut s = init();
    s.settings.expandable_folders = true;
    s.mock = mock_nested_drive();
    s.panes[0] = Pane::new(Location::Mock(Vec::new()));
    s.panes[0].load_now(&s.mock, false);
    expand::rebuild_pane(&mut s, 0);

    let nested_key = expand::child_key("Projects", "notes.md");
    let nested_row_key = row_key(&nested_key);
    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    rt.update(|s, tx| expand::expand_node(s, tx, 0, "Projects"));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.presented(&nested_row_key).is_some(), "nested row visible when expanded");
    assert!(rt.presented("exp-chev").is_some(), "disclosure chevron visible when enabled");

    rt.update(|s, _| pane::toggle_expandable_folders(s));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| {
        assert!(!s.settings.expandable_folders);
        assert!(!s.panes[0].expand.has_expanded());
    });
    assert!(rt.presented(&nested_row_key).is_none(), "expanded rows hidden when feature disabled");
    assert!(rt.find("exp-chev").is_none(), "chevrons removed from layout when feature disabled");
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.presented("exp-chev").is_none(), "chevrons finished exiting when feature disabled");

    rt.update(|s, _| pane::toggle_expandable_folders(s));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| assert!(s.settings.expandable_folders));
    assert!(rt.presented("exp-chev").is_some(), "chevrons restored when re-enabled");
}

#[test]
fn toggling_side_columns_hides_split_buttons_closes_splits_and_disables_alt_right() {
    let mut s = init();
    s.settings.side_columns = true;
    s.show_tree = [false; MAX_PANES];
    s.mock = mock_nested_drive();
    s.panes[0] = Pane::new(Location::Mock(Vec::new()));
    s.panes[0].load_now(&s.mock, false);
    s.panes[0].selected = ["Projects".into()].into();
    s.panes[0].cursor = Some("Projects".into());

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("split-col").is_some(), "'>' split button visible when side_columns is enabled");

    // Open split in tab 0, open a second tab and split it too so we test both active & stashed tabs.
    rt.update(|s, tx| {
        assert!(miller::open_side_column_from_unsplit(s, tx, 0, "Projects"));
        assert!(s.panes[0].is_miller_split());
        tabs::open_new_tab(s, 0, Location::Mock(Vec::new()));
        assert!(miller::open_side_column_from_unsplit(s, tx, 0, "Projects"));
        assert!(s.panes[0].is_miller_split());
    });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }

    // Turn off side columns via toggle_side_columns.
    rt.update(pane::toggle_side_columns);
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, tx| {
        assert!(!s.settings.side_columns);
        assert!(!s.panes[0].is_miller_split(), "active split must close when side_columns disabled");
        assert!(
            s.tabs[0].items.iter().all(|slot| slot.pane.as_ref().is_none_or(|p| !p.is_miller_split())),
            "stashed tabs must also close open side columns"
        );
        // Alt+Right must NOT open side columns when disabled.
        s.panes[0].selected = ["Projects".into()].into();
        s.panes[0].cursor = Some("Projects".into());
        let alt = Mods { alt: true, ..Mods::default() };
        assert!(key(s, 0, &KeyEvent { key: Key::Right, mods: alt }, tx));
        assert!(!s.panes[0].is_miller_split(), "Alt+Right must not open side columns when disabled");
    });
    assert!(rt.find("split-col").is_none(), "'>' split button hidden when side_columns is disabled");

    // Re-enable side columns: '>' button returns and Alt+Right opens split again.
    rt.update(pane::toggle_side_columns);
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("split-col").is_some(), "'>' split button restored when side_columns re-enabled");
    rt.update(|s, tx| {
        s.panes[0].selected = ["Projects".into()].into();
        s.panes[0].cursor = Some("Projects".into());
        let alt = Mods { alt: true, ..Mods::default() };
        assert!(key(s, 0, &KeyEvent { key: Key::Right, mods: alt }, tx));
        assert!(s.panes[0].is_miller_split(), "Alt+Right works again when side_columns re-enabled");
    });
}

#[test]
fn dual_pane_miller_columns_renders_cleanly_at_narrow_900x700() {
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::Two;
    s.show_tree = [false; MAX_PANES];
    s.mock = mock_nested_drive();
    for p in 0..2 {
        s.panes[p] = Pane::new(Location::Mock(Vec::new()));
        s.panes[p].load_now(&s.mock, false);
        s.panes[p].view_mode = model::ViewMode::Details;
    }

    let mut rt = rune::Runtime::new(s, ui::view, (900.0, 700.0), rune::Env::new(false, 1.0));
    rt.update(|s, tx| {
        assert!(miller::open_side_column_from_unsplit(s, tx, 0, "Projects"));
        assert!(miller::open_side_column_from_unsplit(s, tx, 1, "Projects"));
    });
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }
    for p in 0..2 {
        let (wrap, _) = rt
            .presented(&format!("miller-columns-{p}"))
            .unwrap_or_else(|| panic!("miller-columns-{p} missing"));
        assert!(wrap[2] > 300.0 && wrap[3] > 300.0, "pane {p} Miller container collapsed: {wrap:?}");
        assert!(wrap[0] + wrap[2] <= 901.0 && wrap[1] + wrap[3] <= 701.0, "pane {p} overflows 900x700: {wrap:?}");
        assert!(rt.presented(&format!("miller-col-wrap-{p}-0")).is_some(), "col 0 present in pane {p}");
        let (col1, _) = rt
            .presented(&format!("miller-col-wrap-{p}-1"))
            .unwrap_or_else(|| panic!("col 1 missing in pane {p}"));
        // Rightmost column must fill to at least the pane's right edge (zero empty void).
        assert!(
            col1[0] + col1[2] >= wrap[0] + wrap[2] - 1.5,
            "pane {p} rightmost column left empty void: col1={col1:?} vs wrap={wrap:?}"
        );
    }
}

#[test]
fn view_mode_switch_clears_stale_expand_and_miller_state() {
    let mut s = init();
    s.settings.expandable_folders = true;
    s.mock = mock_nested_drive();
    s.panes[0] = Pane::new(Location::Mock(Vec::new()));
    s.panes[0].load_now(&s.mock, false);
    expand::rebuild_pane(&mut s, 0);

    let mut tx = Tx::default();
    expand::expand_node(&mut s, &mut tx, 0, "Projects");
    let nested = expand::child_key("Projects", "notes.md");
    s.panes[0].selected = [nested.clone()].into();
    s.panes[0].cursor = Some(nested.clone());

    // Leaving Details for List clears expand state and prunes nested selection keys.
    set_view_mode(&mut s, 0, model::ViewMode::List);
    assert!(!s.panes[0].expand.has_expanded(), "leaving Details clears expanded folders");
    assert!(s.panes[0].selected.is_empty(), "nested selection keys pruned when leaving Details");
    assert!(s.panes[0].cursor.is_none());

    // Open side columns orthogonally from List (`Projects -> 2026`), select leaf `spec.md`,
    // then switch view mode to Details: miller split must close and root selection must not leak child IDs.
    assert!(miller::open_side_column_from_unsplit(&mut s, &mut tx, 0, "Projects"));
    miller::click_row(&mut s, &mut tx, 0, 1, "2026", false, false);
    miller::click_row(&mut s, &mut tx, 0, 2, "spec.md", false, false);
    assert_eq!(s.panes[0].miller.cols.len(), 3);

    s.settings.expandable_folders = false;
    set_view_mode(&mut s, 0, model::ViewMode::Details);
    assert!(s.panes[0].miller.cols.is_empty(), "switching view mode closes miller split");
    assert_eq!(s.panes[0].loc, Location::Mock(Vec::new()), "root location restored");
    assert!(!s.panes[0].selected.contains("spec.md"), "child column selection must not leak onto root");

    // Closing split while root_col.loading == true must not leave pane.loading stuck true.
    assert!(miller::open_side_column_from_unsplit(&mut s, &mut tx, 0, "Projects"));
    s.panes[0].miller.cols[0].loading = true;
    let live_before = s.live[0].load(std::sync::atomic::Ordering::Relaxed);
    set_view_mode(&mut s, 0, model::ViewMode::Details);
    assert!(!s.panes[0].loading, "closing split reloads root cleanly instead of sticking loading=true");
    assert!(s.live[0].load(std::sync::atomic::Ordering::Relaxed) > live_before);
}

#[test]
fn details_split_button_sits_at_extreme_right_edge_of_folder_row() {
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::One;
    s.show_tree = [false; MAX_PANES];
    s.mock = mock_nested_drive();
    s.panes[0] = Pane::new(Location::Mock(Vec::new()));
    s.panes[0].load_now(&s.mock, false);
    s.panes[0].view_mode = model::ViewMode::Details;

    let mut rt = rune::Runtime::new(s, ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }

    let (vp_rect, _) = rt.presented("viewport-0").expect("details viewport presented");
    let (h_name, _) = rt.presented("h-name").expect("Name header presented");
    let (h_kind, _) = rt.presented("h-kind").expect("Type header presented");
    let (btn_rect, _) = rt.presented("split-col").expect("split button presented");

    let name_right = h_name[0] + h_name[2];
    let kind_right = h_kind[0] + h_kind[2];
    let vp_right = vp_rect[0] + vp_rect[2];
    let btn_right = btn_rect[0] + btn_rect[2];

    assert!(
        btn_rect[0] > name_right + 50.0,
        "split button must NOT sit inside the Name column: btn={btn_rect:?} name_right={name_right}"
    );
    assert!(
        btn_rect[0] >= kind_right - 1.0,
        "split button must sit to the right of all 4 columns on a wide pane: btn={btn_rect:?} kind_right={kind_right}"
    );
    assert!(
        (vp_right - btn_right).abs() <= 10.0,
        "split button must sit at the extreme right edge of the row: btn_right={btn_right} vp_right={vp_right}"
    );
}
