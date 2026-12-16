pub(super) use openexplorer_gdrive::DriveFile;
pub(super) use openexplorer_i18n::{t, tr};
pub(super) use rune::{Key, KeyEvent, LiveRegion, Mods, Tx};

pub(super) use crate::model::Space;
pub(super) use crate::scenes::dialogs::*;
pub(super) use crate::scenes::media::*;
pub(super) use crate::windows::{DIALOG_BEFORE_TURN, note_dialog_host};
pub(super) use crate::*;

mod dnd;
mod layout_views;
mod listing_transfers;
mod navigation_keys;
mod picker_tree;
mod ui_misc;

/// The tests that read or write `RESTART`, shared by the whole process, run one at a time.
pub(super) static RESTART_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(super) fn restart_tests() -> std::sync::MutexGuard<'static, ()> {
    RESTART_TESTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One pane on a new folder in %TEMP% holding `a.txt`, listed as going there does. The
/// folder's clock may be coarse: the wait puts whatever the test changes next on a later time.
pub(super) fn local_pane(name: &str) -> (State, PathBuf) {
    let mut s = init();
    s.settings.pane_layout = settings::PaneLayout::One;
    let dir = std::env::temp_dir().join(format!("openexplorer-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    navigate(&mut s, 0, Location::Local(dir.clone()));
    assert!(s.panes[0].entry("a.txt").is_some());
    std::thread::sleep(std::time::Duration::from_millis(50));
    (s, dir)
}

/// What a drag from this app's own list offers: a move or a copy.
pub(super) fn both() -> rune::DragOperations {
    rune::DragOperations::COPY.with(rune::DragOperation::Move)
}

pub(super) fn entries(from: usize, n: usize) -> Vec<Entry> {
    (from..from + n).map(|i| Entry { id: format!("f{i}"), name: format!("arquivo {i}"), is_dir: false, size: Some(1), modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }).collect()
}

/// The median of 9 runs of `per_run` calls to `step`, in µs per call, and the best.
pub(super) fn bench_runs(per_run: usize, mut step: impl FnMut()) -> (f64, f64) {
    for _ in 0..per_run / 4 {
        step();
    }
    let mut runs = Vec::new();
    for _ in 0..9 {
        let started = std::time::Instant::now();
        for _ in 0..per_run {
            step();
        }
        runs.push(started.elapsed().as_secs_f64() * 1e6 / per_run as f64);
    }
    runs.sort_by(f64::total_cmp);
    (runs[0], runs[4])
}

/// A runtime on pane 0 holding 40 items in `mode`, its view popover open.
pub(super) fn view_popover_runtime(mode: model::ViewMode) -> rune::Runtime<State> {
    let mut s = init();
    s.panes[0].set_entries(Ok(entries(0, 40)));
    s.panes[0].view_mode = mode;
    s.panes[0].cursor = Some(s.panes[0].entries[0].id.clone());
    s.view_mode_menu = Some(0);
    let mut rt = rune::Runtime::new(s, ui::view, (1600.0, 1000.0), rune::Env::new(false, 1.0));
    for _ in 0..3 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

/// A press at `(x, y)` as a hand gives it, a frame between each step.
pub(super) fn press_at(rt: &mut rune::Runtime<State>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

/// Where pane 0's Size slider puts stop `i`'s centre: its knob's centre runs from half a
/// knob in from one end to half a knob in from the other.
pub(super) fn size_stop_at(rt: &rune::Runtime<State>, i: usize) -> (f32, f32) {
    let [x, y, w, h] = rt.presented("vm-size-0").expect("the Size slider").0;
    (x + 9.0 + i as f32 * (w - 18.0) / 4.0, y + h / 2.0)
}

/// What a screen reader hears from the notice at app clock `now`.
pub(super) fn heard(s: &mut State, now: f64) -> Vec<(String, LiveRegion)> {
    let mut said = Vec::new();
    notice(s, now, &mut |text, how| said.push((text, how)));
    said
}

pub(super) fn f_my_template() -> DriveFile {
    DriveFile { id: "f2".into(), name: "Filme.mkv".into(), is_dir: false, size: Some(1), modified: None, mime: "video/x-matroska".into(), target: None, starred: false, md5: None, drive_id: None, owned_by_me: Some(true) }
}
