//! The system sleeping, waking and locking the screen, as Rune tells them (`App::on_power`).
//!
//! Asleep, the connections the app keeps may end without a word: a router forgets them, the
//! server or Telegram closes them. After a wake a request on one would wait for a network
//! timeout, a minute or more, so the waking makes them anew: the servers' idle connections
//! close (and those out close as their job gives them back), and each open Telegram account
//! checks its own, making again those that don't answer. The cloud folders on screen are asked
//! what changed a few seconds later, once the network is back.
//!
//! While the screen is locked, or another user's session is in front (macOS's fast user
//! switching), the checks that only matter to someone looking at the window (B2's folders,
//! Telegram's accounts) pause, as they do while another window is in front.

use std::time::{Duration, SystemTime};

use rune::{PowerEvent, Tx};

use crate::State;

/// How long after a wake the folders on screen are asked what changed: the network takes a
/// few seconds to come back (Wi-Fi joining, an address), and asked before it, they'd fail and
/// wait a minute or two before trying again.
pub const CATCH_UP: f64 = 8.0;

/// A wake this soon after the last one that made the connections anew, with no sleep heard of
/// between, is the same wake told twice (an automatic wake, then the user's): what the first
/// made is left. A sleep the system didn't tell of still counts once this has gone by.
const SAME_WAKE: Duration = Duration::from_secs(30);

/// Seconds to wait after connectivity returns from offline before refreshing stale pools and
/// auto-resuming transfers paused because of the outage.
pub const RECONNECT_DELAY: f64 = 3.0;

pub struct Power {
    /// The screen is locked.
    pub locked: bool,
    /// Another user's session is in front (macOS only tells it): the screen may be unlocked
    /// meanwhile, by the other user, and the checks stay paused.
    pub away: bool,
    /// When a wake last made the connections anew (wall clock, which counts the time asleep),
    /// unless a sleep came since.
    reconnected: Option<SystemTime>,
    /// A wake not caught up on yet: the next frame, which knows the clock, sets when.
    woke: bool,
    /// When the folders on screen are asked what changed (app clock).
    catch_up: Option<f64>,
    /// Last connectivity snapshot reported by Rune (`UNKNOWN` until the OS monitor reports).
    network: rune::NetworkStatus,
    /// Connectivity returned from offline; the next frame schedules [`RECONNECT_DELAY`].
    reconnected_net: bool,
    /// App-clock time when offline-paused transfers auto-resume and stale pools refresh.
    resume_at: Option<f64>,
    /// Whether a sleep-inhibition guard is logically active (kept separate from the OS handle so
    /// tests verify acquire/release without touching OS power state).
    keep_awake_active: bool,
    keep_awake_guard: Option<rune::KeepAwakeGuard>,
}

impl Default for Power {
    fn default() -> Power {
        Power {
            locked: false,
            away: false,
            reconnected: None,
            woke: false,
            catch_up: None,
            network: rune::NetworkStatus::UNKNOWN,
            reconnected_net: false,
            resume_at: None,
            keep_awake_active: false,
            keep_awake_guard: None,
        }
    }
}

/// Whether the OS currently reports no usable network path.
#[cfg(test)]
pub fn is_offline(s: &State) -> bool {
    s.power.network.is_offline()
}

/// Whether sleep inhibition is currently active.
#[cfg(test)]
pub fn keep_awake_active(s: &State) -> bool {
    s.power.keep_awake_active
}

/// The latest connectivity snapshot reported by Rune.
#[cfg(test)]
pub fn network_status(s: &State) -> rune::NetworkStatus {
    s.power.network
}

/// Acquires a system sleep-inhibition guard unless running in tests or headless UI scenes.
/// Failures are logged rather than interrupting transfers or CLI commands.
pub fn acquire_system_keep_awake() -> Option<rune::KeepAwakeGuard> {
    if cfg!(test) || crate::in_scene() {
        return None;
    }
    match rune::KeepAwakeGuard::system(openexplorer_i18n::t!("power.keep_awake_reason")) {
        Ok(guard) => Some(guard),
        Err(e) => {
            openexplorer_gdrive::log(&format!("keep-awake indisponível: {e}"));
            None
        }
    }
}

/// Whether any unfinished, uncancelled, unpaused transfer, active sync run, or active
/// scheduled task currently needs the system kept awake.
pub fn needs_keep_awake(s: &State) -> bool {
    let active_transfer = s
        .transfers
        .iter()
        .any(|t| !t.progress.over() && !t.progress.cancelled() && !t.progress.is_paused());
    let active_sync = s.sync.phase == crate::sync::SyncPhase::Running
        && s.sync.cancel.as_ref().is_none_or(|c| !c.load(std::sync::atomic::Ordering::Relaxed));
    let active_task = s.tasks.sched.running.as_ref().is_some_and(|r| !r.is_cancelled());
    active_transfer || active_sync || active_task
}

/// Synchronizes a sleep-inhibition slot with `want` (extracted for deterministic unit tests).
pub fn sync_keep_awake_slot<G>(
    active: &mut bool,
    slot: &mut Option<G>,
    want: bool,
    acquire: impl FnOnce() -> Option<G>,
    release: impl FnOnce(G),
) {
    if want && !*active {
        *slot = acquire();
        *active = true;
    } else if !want && *active {
        if let Some(g) = slot.take() {
            release(g);
        }
        *active = false;
    }
}

/// Acquires or releases the window's system sleep-inhibition guard based on active work.
pub fn sync_keep_awake(s: &mut State) {
    if s.is_placeholder || crate::in_scene() || (!cfg!(test) && rune::is_headless()) {
        release_keep_awake(s);
        return;
    }
    let want = needs_keep_awake(s);
    sync_keep_awake_slot(
        &mut s.power.keep_awake_active,
        &mut s.power.keep_awake_guard,
        want,
        acquire_system_keep_awake,
        drop,
    );
}

/// Immediately releases any held sleep-inhibition guard (e.g. on quit or shutdown).
pub fn release_keep_awake(s: &mut State) {
    drop(s.power.keep_awake_guard.take());
    s.power.keep_awake_active = false;
}

/// Connectivity changed (from `App::on_network_change`). Going offline pauses remote/cloud
/// transfers automatically while leaving local and WSL copies running; returning online schedules
/// [`RECONNECT_DELAY`] stabilization before resuming only offline-paused transfers.
pub fn network_event(s: &mut State, status: rune::NetworkStatus, tx: &mut Tx) {
    let was_offline = s.power.network.is_offline();
    let now_offline = status.is_offline();
    s.power.network = status;
    if now_offline {
        s.power.reconnected_net = false;
        s.power.resume_at = None;
        let mut paused = 0usize;
        for t in &s.transfers {
            if t.is_remote() && t.progress.pause_offline() {
                paused += 1;
            }
        }
        if paused > 0 {
            s.status = openexplorer_i18n::tn!("power.transfers_paused_offline", paused);
            if crate::transfers::sync_looks(&s.transfers, &mut s.queue_looks) {
                s.queue_version += 1;
            }
            crate::transfers::refresh(&s.transfers, &s.queue_totals, crate::transfers::bar_width(s.layout.queue_cols[5]));
            s.main_dirty = true;
        }
        sync_keep_awake(s);
        tx.wake_after(Duration::ZERO);
    } else if was_offline {
        s.power.reconnected_net = true;
        tx.wake_after(Duration::ZERO);
    }
}

/// What the system said happened. Nothing here waits on the network: closing and asking go on
/// threads of their own.
pub fn event(s: &mut State, event: PowerEvent, tx: &mut Tx) {
    match event {
        PowerEvent::WillSleep => s.power.reconnected = None,
        PowerEvent::DidWake { .. } => {
            let now = SystemTime::now();
            let same = s.power.reconnected.is_some_and(|at| now.duration_since(at).is_ok_and(|d| d < SAME_WAKE));
            if !same {
                s.power.reconnected = Some(now);
                s.servers.pool.woke();
                openexplorer_telegram::reconnect_all();
                openexplorer_dropbox::woke();
                openexplorer_box::woke();
            }
            s.power.woke = true;
            crate::local_watch::mark_catchup(s);
            tx.wake_after(Duration::ZERO);
        }
        PowerEvent::ScreenLocked => unseen(s, |p| p.locked = true, tx),
        PowerEvent::ScreenUnlocked => unseen(s, |p| p.locked = false, tx),
        PowerEvent::SessionInactive => unseen(s, |p| p.away = true, tx),
        PowerEvent::SessionActive => unseen(s, |p| p.away = false, tx),
        _ => {}
    }
}

/// The lock or the user's session changed: the accounts pause while either keeps the window
/// out of sight, and go on once neither does.
fn unseen(s: &mut State, change: impl FnOnce(&mut Power), tx: &mut Tx) {
    let was = s.power.locked || s.power.away;
    change(&mut s.power);
    let now = s.power.locked || s.power.away;
    if now != was {
        crate::accounts::screen_lock(s, now, tx);
    }
}

/// Each frame: after a wake, the accounts on screen are asked what changed [`CATCH_UP`]
/// seconds on, sooner than their turn would come; after returning online, offline-paused
/// transfers auto-resume [`RECONNECT_DELAY`] seconds later. Returns the soonest wakeup time.
pub fn poll(s: &mut State, now: f64) -> Option<f64> {
    if std::mem::take(&mut s.power.woke) {
        let at = now + CATCH_UP;
        s.power.catch_up = Some(at);
        crate::watch::catch_up(s, at);
        crate::accounts::catch_up(s, at);
    }
    if std::mem::take(&mut s.power.reconnected_net) {
        s.power.resume_at = Some(now + RECONNECT_DELAY);
    }
    if let Some(at) = s.power.catch_up
        && now >= at
    {
        s.power.catch_up = None;
        // Dropbox's longpoll out across the sleep may be waiting on a dead connection, and the next
        // can't start before it ends: each account reads its change log instead.
        crate::dropbox::catch_up(s);
    }
    if let Some(at) = s.power.resume_at
        && now >= at
    {
        s.power.resume_at = None;
        if s.power.network.is_online() {
            s.servers.pool.woke();
            openexplorer_telegram::reconnect_all();
            openexplorer_dropbox::woke();
            let mut resumed = 0usize;
            for t in &s.transfers {
                if t.progress.resume_offline() {
                    resumed += 1;
                }
            }
            if resumed > 0 {
                s.status = openexplorer_i18n::tn!("power.transfers_resumed_online", resumed);
                if crate::transfers::sync_looks(&s.transfers, &mut s.queue_looks) {
                    s.queue_version += 1;
                }
                crate::transfers::refresh(&s.transfers, &s.queue_totals, crate::transfers::bar_width(s.layout.queue_cols[5]));
                s.main_dirty = true;
            }
            sync_keep_awake(s);
        }
    }
    match (s.power.catch_up, s.power.resume_at) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use openexplorer_telegram::fake::Fake;
    use rune::PowerEvent::{DidWake, ScreenLocked, ScreenUnlocked, SessionActive, SessionInactive, WillSleep};

    use super::*;

    fn tell(s: &mut State, e: PowerEvent) {
        event(s, e, &mut Tx::default());
    }

    /// Each wake after a sleep makes the connections anew once: an automatic wake and then the
    /// user's count as one. A wake the system never said a sleep came before counts too, so does
    /// one long after the last with the sleep between missed.
    #[test]
    fn a_wake_makes_the_connections_anew_once_per_sleep() {
        let fake = Arc::new(Fake::new());
        openexplorer_telegram::open::adopt(7021, Arc::new(openexplorer_telegram::Account::open(7021, "Ana", Box::new(fake.clone()), None)));
        let mut s = crate::init();
        // Telegram's accounts are the whole process's: other tests waking count there too.
        let telegram = || fake.reconnects.load(Ordering::SeqCst);
        // A wake with no sleep heard of first.
        tell(&mut s, DidWake { user: false });
        assert_eq!(s.servers.pool.wakes(), 1);
        assert!(telegram() >= 1);
        tell(&mut s, DidWake { user: true });
        assert_eq!(s.servers.pool.wakes(), 1, "the user's wake after the automatic one");
        tell(&mut s, WillSleep);
        assert_eq!(s.servers.pool.wakes(), 1, "nothing on going to sleep");
        let before = telegram();
        tell(&mut s, DidWake { user: true });
        assert_eq!(s.servers.pool.wakes(), 2);
        assert!(telegram() > before);
        // The screen lock is no sleep.
        tell(&mut s, ScreenLocked);
        tell(&mut s, ScreenUnlocked);
        assert_eq!(s.servers.pool.wakes(), 2);
        // A wake a while later, its sleep never told.
        s.power.reconnected = Some(SystemTime::now() - SAME_WAKE - Duration::from_secs(1));
        tell(&mut s, DidWake { user: true });
        assert_eq!(s.servers.pool.wakes(), 3);
    }

    /// After a wake the folders on screen catch up a few seconds on, the frame waking for it;
    /// another wake meanwhile moves the time on, once.
    #[test]
    fn the_folders_catch_up_a_few_seconds_after_a_wake() {
        let mut s = crate::init();
        assert_eq!(poll(&mut s, 100.0), None, "nothing to catch up on");
        tell(&mut s, DidWake { user: true });
        assert_eq!(poll(&mut s, 100.0), Some(100.0 + CATCH_UP));
        assert_eq!(poll(&mut s, 101.0), Some(100.0 + CATCH_UP));
        tell(&mut s, DidWake { user: true });
        assert_eq!(poll(&mut s, 102.0), Some(102.0 + CATCH_UP));
        assert_eq!(poll(&mut s, 102.0 + CATCH_UP), None);
        assert_eq!(poll(&mut s, 200.0), None, "once");
    }

    /// The screen locked and unlocked is kept, for the accounts that pause meanwhile.
    #[test]
    fn the_screen_lock_is_kept() {
        let mut s = crate::init();
        tell(&mut s, ScreenLocked);
        assert!(s.power.locked);
        tell(&mut s, ScreenUnlocked);
        assert!(!s.power.locked);
    }

    /// Another user's session in front pauses B2's and Telegram's checks as the lock does, and
    /// the screen unlocked meanwhile (by that user) doesn't start them again: only coming back
    /// does.
    #[test]
    fn another_users_session_pauses_the_checks_until_it_comes_back() {
        let mut s = crate::init();
        let paused = |s: &State| (s.servers.b2_watch.locked, s.servers.telegram_watch.locked);
        tell(&mut s, SessionInactive);
        assert_eq!(paused(&s), (true, true), "another user's session in front");
        tell(&mut s, ScreenLocked);
        tell(&mut s, ScreenUnlocked);
        assert_eq!(paused(&s), (true, true), "unlocked by the other user");
        tell(&mut s, SessionActive);
        assert_eq!(paused(&s), (false, false), "back");
        tell(&mut s, ScreenLocked);
        tell(&mut s, SessionInactive);
        tell(&mut s, SessionActive);
        assert_eq!(paused(&s), (true, true), "still locked");
        tell(&mut s, ScreenUnlocked);
        assert_eq!(paused(&s), (false, false));
    }

    /// The main window's hook (`App::on_power`) hands what the system says to this module; what
    /// comes before the window's state is made waits for its first frame.
    #[test]
    fn the_main_windows_hook_reaches_the_state_also_before_it_is_made() {
        let mut s = crate::init();
        crate::main_power(&mut s, ScreenLocked, &mut Tx::default());
        assert!(s.power.locked);
        let mut early = State::placeholder();
        crate::main_power(&mut early, ScreenUnlocked, &mut Tx::default());
        crate::main_power(&mut early, DidWake { user: true }, &mut Tx::default());
        assert!(s.power.locked && !early.power.locked);
        crate::poll(&mut s, 50.0, &mut Tx::default());
        assert!(!s.power.locked, "unlocked at the first frame");
        assert_eq!(s.power.catch_up, Some(50.0 + CATCH_UP), "and catching up on the wake");
    }

    fn local_end(p: &str) -> crate::transfers::End {
        crate::transfers::End::local(&crate::test_path(p))
    }

    fn drive_end() -> crate::transfers::End {
        let loc = crate::model::Location::drive("ana@example.com", crate::model::Space::MyDrive);
        crate::transfers::End::drive(&loc, Some("video.mp4"))
    }

    #[test]
    fn keep_awake_slot_acquires_and_releases_without_leaks() {
        let (mut active, mut slot) = (false, None::<u32>);
        let (mut acq, mut rel) = (0usize, 0usize);
        sync_keep_awake_slot(&mut active, &mut slot, false, || { acq += 1; Some(1) }, |_| rel += 1);
        assert_eq!((active, slot, acq, rel), (false, None, 0, 0));

        sync_keep_awake_slot(&mut active, &mut slot, true, || { acq += 1; Some(42) }, |_| rel += 1);
        sync_keep_awake_slot(&mut active, &mut slot, true, || { acq += 1; Some(99) }, |_| rel += 1);
        assert_eq!((active, slot, acq, rel), (true, Some(42), 1, 0));

        sync_keep_awake_slot(&mut active, &mut slot, false, || { acq += 1; Some(7) }, |_| rel += 1);
        sync_keep_awake_slot(&mut active, &mut slot, false, || { acq += 1; Some(8) }, |_| rel += 1);
        assert_eq!((active, slot, acq, rel), (false, None, 1, 1));
    }

    #[test]
    fn keep_awake_follows_active_transfers_sync_and_tasks() {
        let mut s = crate::init();
        sync_keep_awake(&mut s);
        assert!(!keep_awake_active(&s));

        let batch = crate::transfers::queue(&mut s.transfers, None, crate::transfers::Op::Copy, [(local_end("a"), local_end("b"))]);
        sync_keep_awake(&mut s);
        assert!(keep_awake_active(&s), "active waiting transfer holds keep-awake");

        s.transfers[0].progress.pause_manual();
        sync_keep_awake(&mut s);
        assert!(!keep_awake_active(&s), "paused transfer releases keep-awake");

        s.transfers[0].progress.resume_manual();
        sync_keep_awake(&mut s);
        assert!(keep_awake_active(&s), "resumed transfer re-acquires keep-awake");

        s.transfers[0].progress.pause_offline();
        sync_keep_awake(&mut s);
        assert!(!keep_awake_active(&s), "offline-paused transfer releases keep-awake");

        s.transfers[0].progress.resume_offline();
        s.transfers[0].progress.begin();
        s.transfers[0].progress.end(Err("boom".into()));
        sync_keep_awake(&mut s);
        assert!(!keep_awake_active(&s), "failed transfer releases keep-awake");
        drop(batch);

        // Cancel & tray-idle release check
        let batch2 = crate::transfers::queue(&mut s.transfers, None, crate::transfers::Op::Copy, [(local_end("c"), local_end("d"))]);
        sync_keep_awake(&mut s);
        assert!(keep_awake_active(&s));
        s.tray_memory.on_hidden_or_minimized(std::time::Instant::now());
        s.transfers[1].progress.cancel();
        sync_keep_awake(&mut s);
        assert!(!keep_awake_active(&s), "cancelled transfer in tray releases keep-awake");
        drop(batch2);

        // Sync run
        s.sync.phase = crate::sync::SyncPhase::Running;
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        s.sync.cancel = Some(flag.clone());
        sync_keep_awake(&mut s);
        assert!(keep_awake_active(&s));
        flag.store(true, std::sync::atomic::Ordering::Relaxed);
        sync_keep_awake(&mut s);
        assert!(!keep_awake_active(&s), "cancelling sync releases keep-awake");
        s.sync.phase = crate::sync::SyncPhase::Idle;
        s.sync.cancel = None;

        // Scheduled task
        s.tasks.sched.show_running("task-1", 10);
        sync_keep_awake(&mut s);
        assert!(keep_awake_active(&s));
        crate::tasks::stop(&mut s, "task-1");
        assert!(!keep_awake_active(&s), "stopping task releases keep-awake");

        s.power.keep_awake_active = true;
        release_keep_awake(&mut s);
        assert!(!keep_awake_active(&s));
    }

    #[test]
    fn offline_pauses_only_remote_and_reconnect_resumes_only_offline() {
        use crate::ops::PauseReason;
        let mut s = crate::init();
        let rows = [
            (local_end("a.txt"), local_end("b.txt")),
            (drive_end(), local_end("cloud.mp4")),
            (drive_end(), local_end("manual.mp4")),
        ];
        let batch = crate::transfers::queue(&mut s.transfers, None, crate::transfers::Op::Copy, rows);
        #[cfg(windows)]
        let wsl_batch = crate::transfers::queue(
            &mut s.transfers,
            None,
            crate::transfers::Op::Copy,
            [(crate::transfers::End::local(std::path::Path::new(r"\\wsl.localhost\Ubuntu\home\a")), local_end("wsl"))],
        );

        s.transfers[2].progress.pause_manual();
        network_event(&mut s, rune::NetworkStatus::OFFLINE, &mut Tx::default());
        assert!(is_offline(&s));
        assert_eq!(s.transfers[0].progress.pause_reason(), PauseReason::None, "local copy keeps running");
        assert_eq!(s.transfers[1].progress.pause_reason(), PauseReason::Offline, "cloud pauses offline");
        assert_eq!(s.transfers[2].progress.pause_reason(), PauseReason::Manual, "manual stays manual");
        #[cfg(windows)]
        assert_eq!(s.transfers[3].progress.pause_reason(), PauseReason::None, "WSL stays running offline");

        // Reconnect, then flaky drop before stabilization finishes -> does not resume.
        let wakes_before = s.servers.pool.wakes();
        network_event(&mut s, rune::NetworkStatus::online_with(rune::NetworkKind::Wifi), &mut Tx::default());
        assert_eq!(poll(&mut s, 100.0), Some(100.0 + RECONNECT_DELAY));
        assert_eq!(s.transfers[1].progress.pause_reason(), PauseReason::Offline, "waits for stabilization");
        network_event(&mut s, rune::NetworkStatus::OFFLINE, &mut Tx::default());
        assert_eq!(poll(&mut s, 104.0), None, "flaky drop cancels pending resume");
        assert_eq!(s.transfers[1].progress.pause_reason(), PauseReason::Offline);
        assert_eq!(s.servers.pool.wakes(), wakes_before);

        // Reconnect and stabilize -> refreshes pool and resumes only offline-paused row.
        network_event(&mut s, rune::NetworkStatus::online_with(rune::NetworkKind::Wired), &mut Tx::default());
        assert_eq!(poll(&mut s, 110.0), Some(110.0 + RECONNECT_DELAY));
        assert_eq!(poll(&mut s, 110.0 + RECONNECT_DELAY), None);
        assert_eq!(s.servers.pool.wakes(), wakes_before + 1);
        assert_eq!(s.transfers[1].progress.pause_reason(), PauseReason::None, "offline row resumed");
        assert_eq!(s.transfers[2].progress.pause_reason(), PauseReason::Manual, "manual row stays paused");
        assert!(!s.status.is_empty());

        drop(batch);
        #[cfg(windows)]
        drop(wsl_batch);
    }

    #[test]
    fn manual_pause_upgrades_offline_pause_so_reconnect_keeps_it_paused() {
        use crate::ops::PauseReason;
        let mut s = crate::init();
        let batch = crate::transfers::queue(&mut s.transfers, None, crate::transfers::Op::Download, [(drive_end(), local_end("f"))]);
        network_event(&mut s, rune::NetworkStatus::OFFLINE, &mut Tx::default());
        assert_eq!(s.transfers[0].progress.pause_reason(), PauseReason::Offline);
        assert!(s.transfers[0].progress.pause_manual());
        assert_eq!(s.transfers[0].progress.pause_reason(), PauseReason::Manual);

        network_event(&mut s, rune::NetworkStatus::online_with(rune::NetworkKind::Wired), &mut Tx::default());
        let _ = poll(&mut s, 10.0);
        let _ = poll(&mut s, 10.0 + RECONNECT_DELAY);
        assert_eq!(s.transfers[0].progress.pause_reason(), PauseReason::Manual);
        drop(batch);
    }

    #[test]
    fn early_network_change_is_buffered_before_state_init() {
        let mut s = crate::init();
        let batch = crate::transfers::queue(&mut s.transfers, None, crate::transfers::Op::Download, [(drive_end(), local_end("early"))]);
        let mut early = State::placeholder();
        crate::main_network(&mut early, rune::NetworkStatus::OFFLINE, &mut Tx::default());
        assert_eq!(network_status(&s), rune::NetworkStatus::UNKNOWN);
        crate::poll(&mut s, 50.0, &mut Tx::default());
        assert!(is_offline(&s));
        assert_eq!(s.transfers[0].progress.pause_reason(), crate::ops::PauseReason::Offline);
        drop(batch);
    }

    #[test]
    fn offline_to_unknown_resumes_after_reconnect_delay() {
        use crate::ops::PauseReason;
        assert!(rune::NetworkStatus::UNKNOWN.is_online());
        let mut s = crate::init();
        let batch = crate::transfers::queue(&mut s.transfers, None, crate::transfers::Op::Download, [(drive_end(), local_end("u"))]);
        network_event(&mut s, rune::NetworkStatus::OFFLINE, &mut Tx::default());
        assert_eq!(s.transfers[0].progress.pause_reason(), PauseReason::Offline);
        network_event(&mut s, rune::NetworkStatus::UNKNOWN, &mut Tx::default());
        assert_eq!(poll(&mut s, 10.0), Some(10.0 + RECONNECT_DELAY));
        assert_eq!(poll(&mut s, 10.0 + RECONNECT_DELAY), None);
        assert_eq!(s.transfers[0].progress.pause_reason(), PauseReason::None);
        drop(batch);
    }
}
