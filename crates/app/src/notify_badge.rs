//! Taskbar/Dock transfer count badge and desktop notifications for long transfers, folder
//! syncs, and scheduled tasks.

use std::collections::HashSet;
#[cfg(any(windows, test))]
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use openexplorer_i18n::{t, tn, tr};

use crate::{State, actions, ops, sync, tasks, transfers};

/// Minimum elapsed time (seconds) before a finished transfer batch shows a completion toast.
/// Failures always notify; purely cancelled or skipped batches stay silent.
pub const LONG_COPY_SECS: f64 = 10.0;

const APP_ID: &str = "io.github.openexplorer";
const APP_NAME: &str = "Open Explorer";
#[cfg(any(windows, test))]
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// Snapshot of active background work driving the taskbar/Dock badge and progress bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadgeSnapshot {
    pub active_transfers: usize,
    pub sync_running: usize,
    pub task_running: usize,
    pub badge_count: u32,
    pub progress: rune::TaskbarProgress,
}

impl BadgeSnapshot {
    /// Derives the badge count and taskbar progress state from raw activity flags.
    pub fn from_parts(
        active_transfers: usize,
        sync_running: bool,
        task_running: bool,
        conflict_open: bool,
    ) -> Self {
        let sync_running = usize::from(sync_running);
        let task_running = usize::from(task_running);
        let total = active_transfers.saturating_add(sync_running).saturating_add(task_running);
        let badge_count = u32::try_from(total).unwrap_or(u32::MAX);
        let progress = if badge_count == 0 {
            rune::TaskbarProgress::None
        } else if conflict_open {
            rune::TaskbarProgress::Paused
        } else {
            rune::TaskbarProgress::Busy
        };
        Self { active_transfers, sync_running, task_running, badge_count, progress }
    }

    /// Computes the current badge snapshot from application state.
    pub fn of(s: &State) -> Self {
        let mut active_transfers = 0usize;
        let mut paused_transfers = 0usize;
        for t in &s.transfers {
            if matches!(t.progress.stage(), ops::Stage::Waiting | ops::Stage::Running) {
                active_transfers += 1;
                if t.progress.is_paused() {
                    paused_transfers += 1;
                }
            }
        }
        let sync_running = s.sync.phase == sync::SyncPhase::Running;
        let task_running = s.tasks.sched.running.is_some();
        let conflict_open = matches!(s.dialog, Some(actions::Dialog::Conflict(_)));
        let all_paused = active_transfers > 0 && paused_transfers == active_transfers && !sync_running && !task_running;
        Self::from_parts(active_transfers, sync_running, task_running, conflict_open || all_paused)
    }

    /// Returns the macOS Dock app-badge override for this snapshot (`None` clears the override).
    pub fn app_badge(self) -> Option<rune::taskbar::AppBadge> {
        (self.badge_count > 0).then_some(rune::taskbar::AppBadge::Count(self.badge_count))
    }

    /// Builds the `rune::Taskbar` payload with an accessible count description.
    pub fn taskbar(self, description: impl Into<String>) -> rune::Taskbar {
        rune::Taskbar::new().progress(self.progress).badge(self.badge_count, description)
    }
}

/// Recorded notification emitted during `#[cfg(test)]` runs without touching the OS.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedNotification {
    pub id: String,
    pub title: String,
    pub body: String,
    pub group: String,
}

/// Tracks badge idempotency, active transfer-batch lifecycle, and notification dispatch.
#[derive(Default)]
pub struct Tracker {
    last_badge: Option<(u32, rune::TaskbarProgress)>,
    transfer_batch_started: Option<Instant>,
    batch_rows: Vec<Arc<ops::Progress>>,
    batch_seen: HashSet<usize>,
    preexisting_over: HashSet<usize>,
    next_seq: u64,
    #[cfg(test)]
    recorded: Vec<RecordedNotification>,
}

impl Tracker {
    /// Applies a badge update via `apply` only when `(badge_count, progress)` changed.
    pub fn sync_badge_with(
        &mut self,
        snap: BadgeSnapshot,
        apply: impl FnOnce(rune::Taskbar, Option<rune::taskbar::AppBadge>),
    ) -> bool {
        let key = (snap.badge_count, snap.progress);
        if self.last_badge == Some(key) {
            return false;
        }
        self.last_badge = Some(key);
        let desc = if snap.badge_count > 0 {
            tn!("notify.active_transfers", snap.badge_count)
        } else {
            String::new()
        };
        apply(snap.taskbar(desc), snap.app_badge());
        true
    }

    /// Updates the native taskbar / Dock badge when `(badge_count, progress)` changes.
    pub fn sync_badge(&mut self, snap: BadgeSnapshot) -> bool {
        self.sync_badge_with(snap, |taskbar, app_badge| {
            if cfg!(test) || rune::is_headless() || crate::in_scene() {
                let _ = (taskbar, app_badge);
                return;
            }
            crate::window_place::set_taskbar(taskbar);
            #[cfg(target_os = "macos")]
            {
                let _ = rune::taskbar::set_badge(app_badge);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = app_badge;
        })
    }

    /// Tracks the transfer queue across its `0 -> >0 -> 0` batch lifecycle at timestamp `now`.
    ///
    /// Observed `Arc<ops::Progress>` handles are retained for the active batch so rows swept by
    /// `clear_completed` or manual queue clearing are still counted accurately when the batch ends.
    pub fn poll_transfers_at(
        &mut self,
        transfers: &[transfers::Transfer],
        enabled: bool,
        now: Instant,
    ) {
        let live = transfers.iter().filter(|t| !t.progress.over()).count();
        if self.transfer_batch_started.is_none() {
            if live == 0 {
                return;
            }
            self.transfer_batch_started = Some(now);
            self.batch_rows.clear();
            self.batch_seen.clear();
            self.preexisting_over.clear();
            for t in transfers {
                let ptr = Arc::as_ptr(&t.progress) as usize;
                if t.progress.over() {
                    self.preexisting_over.insert(ptr);
                } else if self.batch_seen.insert(ptr) {
                    self.batch_rows.push(t.progress.clone());
                }
            }
            return;
        }

        for t in transfers {
            let ptr = Arc::as_ptr(&t.progress) as usize;
            if !t.progress.over() {
                self.preexisting_over.remove(&ptr);
            }
            if !self.preexisting_over.contains(&ptr) && self.batch_seen.insert(ptr) {
                self.batch_rows.push(t.progress.clone());
            }
        }

        if live > 0 {
            return;
        }

        let started = self.transfer_batch_started.take().unwrap_or(now);
        let elapsed = now.saturating_duration_since(started).as_secs_f64();
        let (mut done, mut failed) = (0usize, 0usize);
        for p in self.batch_rows.drain(..) {
            match p.stage() {
                ops::Stage::Done => done += 1,
                ops::Stage::Failed => failed += 1,
                ops::Stage::Cancelled | ops::Stage::Skipped | ops::Stage::Waiting | ops::Stage::Running => {}
            }
        }
        self.batch_seen.clear();
        self.preexisting_over.clear();

        if failed > 0 {
            let body = if done > 0 {
                format!("{} · {}", tn!("sync.completed_count", done), tn!("sync.failed_count", failed))
            } else {
                tn!("sync.failed_count", failed)
            };
            self.dispatch(enabled, "transfer", "transfers", t!("notify.transfer_failed"), body);
        } else if done > 0 && elapsed >= LONG_COPY_SECS {
            let body = tn!("common.items", done);
            self.dispatch(enabled, "transfer", "transfers", t!("notify.transfer_done"), body);
        }
    }

    /// Emits a notification when a folder sync finishes (skipping cancelled syncs).
    pub fn on_sync_finished(
        &mut self,
        enabled: bool,
        ok: usize,
        failed: usize,
        cancelled: bool,
        summary: &str,
    ) {
        if cancelled {
            return;
        }
        let title = if failed > 0 {
            t!("notify.sync_failed")
        } else {
            t!("notify.sync_done")
        };
        let body = if summary.trim().is_empty() {
            if failed > 0 {
                format!("{} · {}", tn!("sync.completed_count", ok), tn!("sync.failed_count", failed))
            } else {
                tn!("sync.completed_count", ok)
            }
        } else {
            summary.to_string()
        };
        self.dispatch(enabled, "sync", "sync", title, body);
    }

    /// Emits a notification when a scheduled task finishes (`Done | Warnings | Failed`).
    pub fn on_task_ended(&mut self, enabled: bool, name: &str, record: &tasks::RunRecord) {
        let title = match record.result {
            tasks::RunResult::Done => tr!("notify.task_done", name),
            tasks::RunResult::Warnings => tr!("notify.task_warnings", name),
            tasks::RunResult::Failed => tr!("notify.task_failed", name),
            tasks::RunResult::Skipped => return,
        };
        let body = if !record.message.trim().is_empty() {
            record.message.clone()
        } else {
            let copied = tn!("tasks_ui.copied_n", record.copied, n = openexplorer_i18n::grouped(record.copied));
            if record.errors > 0 {
                format!(
                    "{copied} · {}",
                    tn!("tasks_ui.errors_n", record.errors, n = openexplorer_i18n::grouped(record.errors))
                )
            } else {
                copied
            }
        };
        self.dispatch(enabled, "task", "tasks", &title, body);
    }

    fn dispatch(&mut self, enabled: bool, kind: &str, group: &str, title: &str, body: String) {
        if !enabled {
            return;
        }
        self.next_seq += 1;
        let id = format!("{kind}-{}", self.next_seq);
        #[cfg(test)]
        {
            self.recorded.push(RecordedNotification {
                id,
                title: title.to_string(),
                body,
                group: group.to_string(),
            });
        }
        #[cfg(not(test))]
        {
            if rune::is_headless() || crate::in_scene() {
                let _ = (id, group, title, body);
                return;
            }
            let notif = rune_notify::Notification::new(id, title).body(body).group(group);
            let _ = rune_notify::post(&notif);
        }
    }

    /// Drains notifications recorded under `#[cfg(test)]`.
    #[cfg(test)]
    pub fn take_recorded(&mut self) -> Vec<RecordedNotification> {
        std::mem::take(&mut self.recorded)
    }
}

/// Looks for a bundled toast icon file next to the current executable on Windows.
#[cfg(any(windows, test))]
fn windows_icon_near(exe_dir: &Path) -> Option<PathBuf> {
    [
        exe_dir.join("icon.png"),
        exe_dir.join("icon.ico"),
        exe_dir.join("notification-icon.png"),
        exe_dir.join("assets").join("icon.png"),
        exe_dir.join("assets").join("icon.ico"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// Ensures the embedded app PNG exists at `dir/icon.png` so Windows `IconUri` always resolves.
#[cfg(any(windows, test))]
fn ensure_local_icon(dir: &Path, bytes: &[u8]) -> Option<PathBuf> {
    let dest = dir.join("icon.png");
    if std::fs::read(&dest).ok().as_deref() == Some(bytes) {
        return Some(dest);
    }
    std::fs::create_dir_all(dir).ok()?;
    match std::fs::write(&dest, bytes) {
        Ok(()) => Some(dest),
        Err(_) => dest.is_file().then_some(dest),
    }
}

/// Picks a bundled icon next to the executable, or materializes the embedded PNG into `fallback_dir`.
#[cfg(any(windows, test))]
fn resolve_windows_icon(exe_dir: Option<&Path>, fallback_dir: &Path, bytes: &[u8]) -> Option<PathBuf> {
    exe_dir
        .and_then(windows_icon_near)
        .or_else(|| ensure_local_icon(fallback_dir, bytes))
}

fn build_identity() -> rune_notify::Identity {
    let identity = rune_notify::Identity::new(APP_ID, APP_NAME).icon_name("openexplorer");
    #[cfg(windows)]
    {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let fallback_dir = openexplorer_gdrive::local_dir();
        if let Some(icon) = resolve_windows_icon(exe_dir.as_deref(), &fallback_dir, APP_ICON_PNG) {
            return identity.icon(icon);
        }
    }
    identity
}

/// Registers the app notification identity and wires notification clicks to open the main window.
/// Skipped in tests, headless runs, and scenes.
pub fn init(main_handle: rune::AppHandle<State>) {
    if cfg!(test) || rune::is_headless() || crate::in_scene() {
        let _ = main_handle;
        return;
    }
    let identity = build_identity();
    let _ = rune_notify::register(&identity);
    rune_notify::on_click(move |_click| {
        main_handle.open();
    });
}

/// Updates the taskbar/Dock badge from `State`.
pub fn sync_badge(s: &mut State) {
    let snap = BadgeSnapshot::of(s);
    s.notify.sync_badge(snap);
}

/// Polls transfer batch completion notifications and syncs the taskbar/Dock badge.
pub fn poll(s: &mut State) {
    s.notify
        .poll_transfers_at(&s.transfers, s.settings.system_notifications, Instant::now());
    sync_badge(s);
}

/// Reports a finished folder sync from `sync::arrived`.
pub fn on_sync_finished(s: &mut State, ok: usize, failed: usize, cancelled: bool) {
    s.notify.on_sync_finished(
        s.settings.system_notifications,
        ok,
        failed,
        cancelled,
        &s.sync.progress_text,
    );
}

/// Reports an ended scheduled task from `tasks::arrived`.
pub fn on_task_ended(s: &mut State, name: &str, record: &tasks::RunRecord) {
    s.notify
        .on_task_ended(s.settings.system_notifications, name, record);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Duration;

    fn end(name: &str) -> transfers::End {
        transfers::End::local(&crate::test_path(name))
    }

    #[test]
    fn badge_snapshot_counts_active_transfers_sync_and_task() {
        let mut s = crate::init();
        let batch = transfers::queue(
            &mut s.transfers,
            None,
            transfers::Op::Copy,
            [
                (end("a.txt"), end("b.txt")),
                (end("c.txt"), end("d.txt")),
                (end("e.txt"), end("f.txt")),
                (end("g.txt"), end("h.txt")),
                (end("i.txt"), end("j.txt")),
            ],
        );
        // 0: Waiting (active), 1: Running (active), 2: Done, 3: Cancelled, 4: Skipped
        s.transfers[1].progress.begin();
        s.transfers[2].progress.begin();
        s.transfers[2].progress.end(Ok(()));
        s.transfers[3].progress.cancel();
        s.transfers[4].progress.begin();
        s.transfers[4].progress.skip();

        let snap = BadgeSnapshot::of(&s);
        assert_eq!(snap.active_transfers, 2);
        assert_eq!(snap.sync_running, 0);
        assert_eq!(snap.task_running, 0);
        assert_eq!(snap.badge_count, 2);
        assert_eq!(snap.progress, rune::TaskbarProgress::Busy);
        assert_eq!(snap.app_badge(), Some(rune::taskbar::AppBadge::Count(2)));

        // Sync Running adds 1; Sync Comparing adds 0.
        s.sync.phase = sync::SyncPhase::Comparing;
        assert_eq!(BadgeSnapshot::of(&s).badge_count, 2);
        s.sync.phase = sync::SyncPhase::Running;
        assert_eq!(BadgeSnapshot::of(&s).badge_count, 3);

        // Active scheduled task adds 1.
        s.tasks.sched.show_running("task-1", 50);
        let snap = BadgeSnapshot::of(&s);
        assert_eq!(snap.badge_count, 4);
        assert_eq!(snap.task_running, 1);
        assert_eq!(snap.progress, rune::TaskbarProgress::Busy);

        // Conflict pauses taskbar progress while active count stays non-zero.
        let paused = BadgeSnapshot::from_parts(2, false, false, true);
        assert_eq!(paused.badge_count, 2);
        assert_eq!(paused.progress, rune::TaskbarProgress::Paused);

        // Zero active items clears badge and progress even if a conflict flag were set.
        let idle = BadgeSnapshot::from_parts(0, false, false, true);
        assert_eq!(idle.badge_count, 0);
        assert_eq!(idle.progress, rune::TaskbarProgress::None);
        assert_eq!(idle.app_badge(), None);

        drop(batch);
    }

    #[test]
    fn tracker_sync_badge_is_idempotent_and_builds_accessible_description() {
        let mut tracker = Tracker::default();
        let mut applied = Vec::new();

        let two_busy = BadgeSnapshot::from_parts(2, false, false, false);
        assert!(tracker.sync_badge_with(two_busy, |tb, app| applied.push((tb, app))));
        assert!(!tracker.sync_badge_with(two_busy, |tb, app| applied.push((tb, app))));
        assert_eq!(applied.len(), 1);
        assert_eq!(applied[0].0.count(), 2);
        assert_eq!(applied[0].0.shown_progress(), rune::TaskbarProgress::Busy);
        assert_eq!(applied[0].0.badge_description(), tn!("notify.active_transfers", 2));
        assert_eq!(applied[0].1, Some(rune::taskbar::AppBadge::Count(2)));

        let two_paused = BadgeSnapshot::from_parts(2, false, false, true);
        assert!(tracker.sync_badge_with(two_paused, |tb, app| applied.push((tb, app))));
        assert_eq!(applied.len(), 2);
        assert_eq!(applied[1].0.shown_progress(), rune::TaskbarProgress::Paused);

        let cleared = BadgeSnapshot::from_parts(0, false, false, false);
        assert!(tracker.sync_badge_with(cleared, |tb, app| applied.push((tb, app))));
        assert!(!tracker.sync_badge_with(cleared, |tb, app| applied.push((tb, app))));
        assert_eq!(applied.len(), 3);
        assert_eq!(applied[2].0.count(), 0);
        assert_eq!(applied[2].0.shown_badge(), None);
        assert_eq!(applied[2].0.shown_progress(), rune::TaskbarProgress::None);
        assert_eq!(applied[2].1, None);
    }

    #[test]
    fn short_transfer_is_silent_and_long_transfer_emits_done() {
        let mut list = Vec::new();
        let mut tracker = Tracker::default();
        let t0 = Instant::now();

        // Short (< 10s) successful batch -> no notification.
        let b1 = transfers::queue(&mut list, None, transfers::Op::Copy, [(end("a"), end("b"))]);
        tracker.poll_transfers_at(&list, true, t0);
        list[0].progress.begin();
        list[0].progress.end(Ok(()));
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs_f64(9.9));
        assert!(tracker.take_recorded().is_empty());
        drop(b1);

        // Long (>= 10s) successful batch -> transfer_done notification, ignoring preexisting row in `list`.
        let b2 = transfers::queue(&mut list, None, transfers::Op::Copy, [(end("c"), end("d"))]);
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(10));
        list[1].progress.begin();
        list[1].progress.end(Ok(()));
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(20));
        let got = tracker.take_recorded();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].title, t!("notify.transfer_done"));
        assert_eq!(got[0].body, tn!("common.items", 1));
        assert_eq!(got[0].group, "transfers");
        drop(b2);
    }

    #[test]
    fn failed_transfer_notifies_even_when_short_and_pure_cancel_or_skip_is_silent() {
        let mut list = Vec::new();
        let mut tracker = Tracker::default();
        let t0 = Instant::now();

        // Failure in 1s -> emits transfer_failed.
        let b1 = transfers::queue(
            &mut list,
            None,
            transfers::Op::Upload,
            [(end("a"), end("b")), (end("c"), end("d"))],
        );
        tracker.poll_transfers_at(&list, true, t0);
        list[0].progress.begin();
        list[0].progress.end(Ok(()));
        list[1].progress.begin();
        list[1].progress.end(Err("disk full".into()));
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(1));
        let got = tracker.take_recorded();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].title, t!("notify.transfer_failed"));
        assert!(got[0].body.contains(&tn!("sync.completed_count", 1)));
        assert!(got[0].body.contains(&tn!("sync.failed_count", 1)));
        drop(b1);

        // Purely cancelled/skipped batch after 30s -> 0 notifications (previous Failed row must not leak).
        let b2 = transfers::queue(
            &mut list,
            None,
            transfers::Op::Copy,
            [(end("e"), end("f")), (end("g"), end("h"))],
        );
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(2));
        list[2].progress.cancel();
        list[3].progress.begin();
        list[3].progress.skip();
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(32));
        assert!(tracker.take_recorded().is_empty());
        drop(b2);
    }

    #[test]
    fn swept_completed_rows_are_still_counted_when_batch_ends() {
        let mut list = Vec::new();
        let mut tracker = Tracker::default();
        let t0 = Instant::now();

        let batch = transfers::queue(
            &mut list,
            None,
            transfers::Op::Download,
            [(end("1"), end("2")), (end("3"), end("4"))],
        );
        tracker.poll_transfers_at(&list, true, t0);

        // Row 0 finishes and is swept by `clear_completed` while row 1 is still running.
        list[0].progress.begin();
        list[0].progress.end(Ok(()));
        list[1].progress.begin();
        list.retain(|t| !matches!(t.progress.stage(), ops::Stage::Done | ops::Stage::Skipped));
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(5));
        assert!(tracker.take_recorded().is_empty());

        // Row 1 finishes and is swept BEFORE poll_transfers_at runs.
        list[0].progress.end(Ok(()));
        list.retain(|t| !matches!(t.progress.stage(), ops::Stage::Done | ops::Stage::Skipped));
        assert!(list.is_empty());
        tracker.poll_transfers_at(&list, true, t0 + Duration::from_secs(12));

        let got = tracker.take_recorded();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].title, t!("notify.transfer_done"));
        assert_eq!(got[0].body, tn!("common.items", 2));
        drop(batch);
    }

    #[test]
    fn sync_and_task_notifications_respect_result_and_setting() {
        let mut tracker = Tracker::default();

        // Cancelled sync is silent.
        tracker.on_sync_finished(true, 3, 0, true, "cancelled");
        assert!(tracker.take_recorded().is_empty());

        // Completed sync and failed sync emit respective notifications.
        tracker.on_sync_finished(true, 4, 0, false, "4 synced");
        tracker.on_sync_finished(true, 2, 1, false, "2 synced, 1 failed");
        let sync_notes = tracker.take_recorded();
        assert_eq!(sync_notes.len(), 2);
        assert_eq!(sync_notes[0].title, t!("notify.sync_done"));
        assert_eq!(sync_notes[0].body, "4 synced");
        assert_eq!(sync_notes[1].title, t!("notify.sync_failed"));
        assert_eq!(sync_notes[1].body, "2 synced, 1 failed");

        // Tasks: Done / Warnings / Failed emit; Skipped is suppressed.
        let mk = |result, msg: &str| tasks::RunRecord {
            result,
            copied: 3,
            errors: u64::from(result != tasks::RunResult::Done),
            message: msg.into(),
            ..tasks::RunRecord::default()
        };
        tracker.on_task_ended(true, "Nightly", &mk(tasks::RunResult::Done, ""));
        tracker.on_task_ended(true, "Nightly", &mk(tasks::RunResult::Warnings, "1 kept"));
        tracker.on_task_ended(true, "Nightly", &mk(tasks::RunResult::Failed, "network down"));
        tracker.on_task_ended(true, "Nightly", &mk(tasks::RunResult::Skipped, ""));
        let task_notes = tracker.take_recorded();
        assert_eq!(task_notes.len(), 3);
        assert_eq!(task_notes[0].title, tr!("notify.task_done", name = "Nightly"));
        assert_eq!(task_notes[1].title, tr!("notify.task_warnings", name = "Nightly"));
        assert_eq!(task_notes[1].body, "1 kept");
        assert_eq!(task_notes[2].title, tr!("notify.task_failed", name = "Nightly"));
        assert_eq!(task_notes[2].body, "network down");

        // `system_notifications = false` suppresses all notifications while badge calculation keeps working.
        let mut list = Vec::new();
        let batch = transfers::queue(&mut list, None, transfers::Op::Copy, [(end("a"), end("b"))]);
        let t0 = Instant::now();
        tracker.poll_transfers_at(&list, false, t0);
        list[0].progress.begin();
        list[0].progress.end(Err("boom".into()));
        tracker.poll_transfers_at(&list, false, t0 + Duration::from_secs(15));
        tracker.on_sync_finished(false, 1, 0, false, "ok");
        tracker.on_task_ended(false, "Nightly", &mk(tasks::RunResult::Done, ""));
        assert!(tracker.take_recorded().is_empty());
        assert!(tracker.sync_badge_with(BadgeSnapshot::from_parts(1, false, false, false), |_, _| {}));
        drop(batch);
    }

    #[test]
    fn badge_snapshot_pauses_when_all_active_transfers_are_paused() {
        let mut s = crate::init();
        let batch = transfers::queue(
            &mut s.transfers,
            None,
            transfers::Op::Copy,
            [(end("a"), end("b")), (end("c"), end("d"))],
        );
        s.transfers[0].progress.pause_offline();
        s.transfers[1].progress.pause_manual();
        let snap = BadgeSnapshot::of(&s);
        assert_eq!(snap.badge_count, 2);
        assert_eq!(snap.progress, rune::TaskbarProgress::Paused);

        // One running row switches back to Busy.
        s.transfers[0].progress.resume_offline();
        assert_eq!(BadgeSnapshot::of(&s).progress, rune::TaskbarProgress::Busy);

        // Both paused again, but an active sync keeps Busy.
        s.transfers[0].progress.pause_offline();
        s.sync.phase = sync::SyncPhase::Running;
        assert_eq!(BadgeSnapshot::of(&s).progress, rune::TaskbarProgress::Busy);
        drop(batch);
    }

    #[test]
    fn windows_icon_lookup_finds_bundled_icon_when_present() {
        let dir = std::env::temp_dir().join(format!("oe-notify-icon-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(windows_icon_near(&dir), None);

        let notif_png = dir.join("notification-icon.png");
        std::fs::write(&notif_png, b"notif").unwrap();
        assert_eq!(windows_icon_near(&dir).as_deref(), Some(Path::new(&notif_png)));

        let ico = dir.join("icon.ico");
        std::fs::write(&ico, b"ico").unwrap();
        assert_eq!(windows_icon_near(&dir).as_deref(), Some(Path::new(&ico)));

        let png = dir.join("icon.png");
        std::fs::write(&png, b"png").unwrap();
        assert_eq!(windows_icon_near(&dir).as_deref(), Some(Path::new(&png)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_windows_icon_materializes_embedded_png_when_no_bundled_icon_exists() {
        let base = std::env::temp_dir().join(format!("oe-notify-icon-fallback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let exe_dir = base.join("exe");
        let fallback_dir = base.join("local");
        let fresh_fallback = base.join("fresh");
        std::fs::create_dir_all(&exe_dir).unwrap();

        let expected_fallback = fallback_dir.join("icon.png");

        // 1. Empty exe_dir writes embedded PNG to fallback_dir/icon.png.
        let resolved = resolve_windows_icon(Some(&exe_dir), &fallback_dir, APP_ICON_PNG);
        assert_eq!(resolved.as_deref(), Some(expected_fallback.as_path()));
        assert_eq!(std::fs::read(&expected_fallback).unwrap().as_slice(), APP_ICON_PNG);

        // 2. Second call returns the same path and preserves exact bytes.
        let resolved_again = resolve_windows_icon(Some(&exe_dir), &fallback_dir, APP_ICON_PNG);
        assert_eq!(resolved_again.as_deref(), Some(expected_fallback.as_path()));
        assert_eq!(std::fs::read(&expected_fallback).unwrap().as_slice(), APP_ICON_PNG);

        // 3. Stale/wrong bytes at fallback_dir/icon.png are overwritten with APP_ICON_PNG.
        std::fs::write(&expected_fallback, b"stale").unwrap();
        let refreshed = resolve_windows_icon(Some(&exe_dir), &fallback_dir, APP_ICON_PNG);
        assert_eq!(refreshed.as_deref(), Some(expected_fallback.as_path()));
        assert_eq!(std::fs::read(&expected_fallback).unwrap().as_slice(), APP_ICON_PNG);

        // 4. When exe_dir contains icon.png, it wins without creating fresh_fallback/icon.png.
        let bundled = exe_dir.join("icon.png");
        std::fs::write(&bundled, b"bundled").unwrap();
        let from_exe = resolve_windows_icon(Some(&exe_dir), &fresh_fallback, APP_ICON_PNG);
        assert_eq!(from_exe.as_deref(), Some(bundled.as_path()));
        assert!(!fresh_fallback.join("icon.png").exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
