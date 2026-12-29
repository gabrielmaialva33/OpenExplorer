//! Real-time local folder auto-refresh backed by `rune-fs-watch` (`ReadDirectoryChangesW` on
//! Windows, `inotify` on Linux, `FSEvents` on macOS).
//!
//! All OS watcher creation, registration, unwatching, and shutdown happen on a dedicated
//! background thread (`"local-watch"`) so the UI thread never blocks on filesystem or mount
//! checks. Events are coalesced with a short debounce window, self-initiated Open Explorer
//! operations suppress redundant reloads (and release subtree handles before local rename,
//! delete, or move), and network/SMB/UNC/FUSE folders stay on the manual/fallback path.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use rune::{Tx, Waker};
use rune_fs_watch::{Error as WatchError, EventKind, RecursiveMode, Result as WatchResult, WatchEvent, Watcher};

use crate::layout::PICKER_PANE;
use crate::model::{Location, ViewMode};
use crate::{State, expand, miller, model, mounts, scroll_anchor, transfers};

/// Coalescing delay before applying an external directory change.
pub const DEBOUNCE_SECS: f64 = 0.18;
/// Maximum delay during a sustained burst so panes refresh periodically instead of starving.
pub const MAX_DEBOUNCE_SECS: f64 = 1.0;
/// Hard cap on simultaneously watched local directories (bounds Win32 threads and OS FDs).
pub const MAX_WATCHED_DIRS: usize = 24;
/// Cap on consecutive automatic watcher resets before falling back to 1 Hz mtime polling.
const MAX_AUTO_RESETS: u8 = 2;
/// Maximum number of distinct modified files coalesced for in-place metadata updates before
/// falling back to a full directory re-read.
const MAX_INPLACE_MODIFIED: usize = 64;
/// Bound on waiting for background handle release before a destructive/rename local op runs.
const RELEASE_WAIT_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Default)]
struct PendingEvents {
    dirty_dirs: HashSet<PathBuf>,
    modified_files: HashMap<PathBuf, HashSet<PathBuf>>,
    newly_armed: HashSet<PathBuf>,
    removed_paths: HashSet<PathBuf>,
    rescan_all: bool,
    needs_reset: bool,
    notified: bool,
}

#[derive(Default)]
struct SharedWatchState {
    active: HashSet<PathBuf>,
    failed: HashSet<PathBuf>,
    unsupported: HashSet<PathBuf>,
}

#[derive(Default)]
struct SuppressedDirs {
    exact: HashMap<PathBuf, usize>,
    subtrees: HashMap<PathBuf, usize>,
    waker: Option<Waker>,
}

#[derive(Clone, Debug)]
enum DirtyKind {
    Full,
    Files(HashSet<PathBuf>),
}

impl DirtyKind {
    fn merge_in_place(&mut self, other: DirtyKind) {
        match (&mut *self, other) {
            (DirtyKind::Full, _) => {}
            (_, DirtyKind::Full) => *self = DirtyKind::Full,
            (DirtyKind::Files(dst), DirtyKind::Files(src)) => {
                dst.extend(src);
                if dst.len() > MAX_INPLACE_MODIFIED {
                    *self = DirtyKind::Full;
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct DebounceEntry {
    first_at: f64,
    due_at: f64,
    kind: DirtyKind,
}

enum Cmd {
    SetTargets(Vec<PathBuf>),
    ForceRearm(Vec<PathBuf>),
    ResetDead { give_up_dirs: Option<Vec<PathBuf>> },
    ReleaseUnder { roots: Vec<PathBuf>, done: mpsc::SyncSender<()> },
    Pause,
    #[cfg(test)]
    Barrier(mpsc::SyncSender<()>),
    Shutdown,
}

/// RAII suppression guard held by background Open Explorer operations so self-generated events
/// coalesce into at most one consolidated reload after the operation finishes.
pub struct LocalOpGuard {
    suppressed: Arc<Mutex<SuppressedDirs>>,
    exact: Vec<PathBuf>,
    subtrees: Vec<PathBuf>,
}

impl Drop for LocalOpGuard {
    fn drop(&mut self) {
        if self.exact.is_empty() && self.subtrees.is_empty() {
            return;
        }
        let wake = {
            let mut st = lock(&self.suppressed);
            let mut released = false;
            for dir in &self.exact {
                if dec_ref(&mut st.exact, dir) {
                    released = true;
                }
            }
            for root in &self.subtrees {
                if dec_ref(&mut st.subtrees, root) {
                    released = true;
                }
            }
            if released { st.waker.clone() } else { None }
        };
        if let Some(w) = wake {
            w();
        }
    }
}

/// Waits (off the UI thread) until the watcher thread has closed handles under a suspended
/// subtree before a local rename, delete, or move runs.
pub struct ReleaseWaiter(Option<mpsc::Receiver<()>>);

impl ReleaseWaiter {
    pub fn wait(self) {
        if let Some(rx) = self.0
            && matches!(rx.recv_timeout(RELEASE_WAIT_TIMEOUT), Err(mpsc::RecvTimeoutError::Timeout))
        {
            openexplorer_gdrive::log("local_watch: timed out waiting for watch handle release");
        }
    }
}

struct AliveGuard {
    alive: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedWatchState>>,
    waker: Option<Waker>,
}

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        lock(&self.shared).active.clear();
        if std::thread::panicking()
            && let Some(wake) = &self.waker
        {
            wake();
        }
    }
}

/// Per-window controller for native non-recursive local directory watching.
///
/// `Default` performs zero allocations and spawns no threads so headless tests and
/// `State::placeholder()` never open OS watches on the user's folders.
pub struct LocalWatch {
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    worker: Option<JoinHandle<()>>,
    worker_alive: Arc<AtomicBool>,
    pending: Arc<Mutex<PendingEvents>>,
    shared: Arc<Mutex<SharedWatchState>>,
    suppressed: Arc<Mutex<SuppressedDirs>>,
    desired: Vec<PathBuf>,
    debounce: HashMap<PathBuf, DebounceEntry>,
    deferred_after_op: HashSet<PathBuf>,
    pending_catchup: HashSet<PathBuf>,
    pending_picker_dirs: HashMap<PathBuf, DirtyKind>,
    paused: bool,
    started: bool,
    needs_catchup: bool,
    reset_attempts: u8,
}

impl Default for LocalWatch {
    fn default() -> Self {
        Self {
            cmd_tx: None,
            worker: None,
            worker_alive: Arc::new(AtomicBool::new(false)),
            pending: Arc::new(Mutex::new(PendingEvents::default())),
            shared: Arc::new(Mutex::new(SharedWatchState::default())),
            suppressed: Arc::new(Mutex::new(SuppressedDirs::default())),
            desired: Vec::new(),
            debounce: HashMap::new(),
            deferred_after_op: HashSet::new(),
            pending_catchup: HashSet::new(),
            pending_picker_dirs: HashMap::new(),
            paused: false,
            started: false,
            needs_catchup: false,
            reset_attempts: 0,
        }
    }
}

impl Drop for LocalWatch {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl LocalWatch {
    /// Starts the background watcher thread once. Calling again after start is a no-op.
    pub fn start(&mut self, waker: Option<Waker>) {
        if self.started {
            return;
        }
        lock(&self.suppressed).waker = waker.clone();
        let (tx, rx) = mpsc::channel();
        let pending = Arc::clone(&self.pending);
        let shared = Arc::clone(&self.shared);
        let alive = Arc::clone(&self.worker_alive);
        alive.store(true, Ordering::Release);
        match std::thread::Builder::new()
            .name("local-watch".into())
            .spawn(move || worker_loop(rx, pending, shared, waker, alive))
        {
            Ok(handle) => {
                self.cmd_tx = Some(tx);
                self.worker = Some(handle);
                self.started = true;
            }
            Err(e) => {
                self.worker_alive.store(false, Ordering::Release);
                openexplorer_gdrive::log(&format!("local_watch: failed to spawn worker: {e}"));
            }
        }
    }

    /// Stops the background watcher thread, drops all OS watches, and joins deterministically.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        self.started = false;
        self.desired.clear();
        self.debounce.clear();
        self.deferred_after_op.clear();
        self.pending_catchup.clear();
        self.pending_picker_dirs.clear();
        self.needs_catchup = false;
        self.reset_attempts = 0;
        let mut p = lock(&self.pending);
        p.dirty_dirs.clear();
        p.modified_files.clear();
        p.newly_armed.clear();
        p.removed_paths.clear();
        p.rescan_all = false;
        p.needs_reset = false;
        p.notified = false;
        drop(p);
        lock(&self.suppressed).waker = None;
        let mut sh = lock(&self.shared);
        sh.active.clear();
        sh.failed.clear();
        sh.unsupported.clear();
    }

    /// Marks the watcher paused before [`Self::start`] (e.g. startup hidden in tray).
    pub fn set_paused_initial(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Suppresses reloads for a single exact directory while the returned guard lives.
    pub fn suppress_dir(&self, dir: PathBuf) -> LocalOpGuard {
        let dir = normalize_path(&dir);
        let mut st = lock(&self.suppressed);
        *st.exact.entry(dir.clone()).or_insert(0) += 1;
        LocalOpGuard {
            suppressed: Arc::clone(&self.suppressed),
            exact: vec![dir],
            subtrees: Vec::new(),
        }
    }

    /// Suppresses reloads for every `Location::Local` folder in `locs`.
    pub fn suppress_locations(&self, locs: &[Location]) -> LocalOpGuard {
        let exact = unique_norm(locs.iter().filter_map(|l| match l {
            Location::Local(dir) => Some(dir.clone()),
            _ => None,
        }));
        if exact.is_empty() {
            return LocalOpGuard {
                suppressed: Arc::clone(&self.suppressed),
                exact: Vec::new(),
                subtrees: Vec::new(),
            };
        }
        let mut st = lock(&self.suppressed);
        for dir in &exact {
            *st.exact.entry(dir.clone()).or_insert(0) += 1;
        }
        LocalOpGuard {
            suppressed: Arc::clone(&self.suppressed),
            exact,
            subtrees: Vec::new(),
        }
    }

    /// Suppresses `roots` AND requests immediate release of any OS watch handle at or under them
    /// (for local rename, move, or delete). Call `waiter.wait()` off the UI thread before the OS op.
    pub fn suspend_subtrees(&mut self, roots: Vec<PathBuf>) -> (LocalOpGuard, ReleaseWaiter) {
        let subtrees = unique_norm(roots);
        if subtrees.is_empty() {
            return (
                LocalOpGuard {
                    suppressed: Arc::clone(&self.suppressed),
                    exact: Vec::new(),
                    subtrees: Vec::new(),
                },
                ReleaseWaiter(None),
            );
        }
        let guard = {
            let mut st = lock(&self.suppressed);
            for root in &subtrees {
                *st.subtrees.entry(root.clone()).or_insert(0) += 1;
            }
            LocalOpGuard {
                suppressed: Arc::clone(&self.suppressed),
                exact: Vec::new(),
                subtrees: subtrees.clone(),
            }
        };
        let hits_subtree = |d: &PathBuf| subtrees.iter().any(|r| is_same_or_under(d, r));
        for d in self
            .desired
            .iter()
            .chain(self.debounce.keys())
            .chain(self.deferred_after_op.iter())
        {
            if hits_subtree(d) {
                self.pending_catchup.insert(d.clone());
            }
        }
        self.desired.retain(|d| !hits_subtree(d));
        self.debounce.retain(|d, _| !hits_subtree(d));
        self.deferred_after_op.retain(|d| !hits_subtree(d));
        let waiter = if let Some(tx) = &self.cmd_tx {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx.send(Cmd::ReleaseUnder { roots: subtrees, done: done_tx }).is_ok() {
                ReleaseWaiter(Some(done_rx))
            } else {
                ReleaseWaiter(None)
            }
        } else {
            ReleaseWaiter(None)
        };
        (guard, waiter)
    }

    /// Drops queued/debounced events for `dir` after Open Explorer already reloaded it.
    /// Leaves `pending.dirty_dirs` intact so concurrent external edits are never dropped;
    /// reload helpers compare sorted entries and skip no-op echo churn.
    pub fn on_self_reload(&mut self, dir: &Path) {
        let norm = normalize_path(dir);
        self.debounce.retain(|d, _| !same_dir(d, &norm));
        self.deferred_after_op.retain(|d| !same_dir(d, &norm));
    }

    /// Clears previous watch failure/unsupported marks for `dirs` and forces the worker to drop
    /// and re-arm any dead watches in one batch on the next [`sync`] (called on manual Refresh / F5).
    pub fn clear_failed_many(&mut self, dirs: &[PathBuf]) {
        let norms = unique_norm(dirs.iter().cloned());
        if norms.is_empty() {
            return;
        }
        self.reset_attempts = 0;
        self.desired.retain(|d| !norms.iter().any(|n| same_dir(d, n)));
        {
            let mut sh = lock(&self.shared);
            sh.failed.retain(|d| !norms.iter().any(|n| same_dir(d, n)));
            sh.unsupported.retain(|d| !norms.iter().any(|n| same_dir(d, n)));
        }
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(Cmd::ForceRearm(norms));
        }
    }

    /// Whether `dir` is currently backed by an active live OS watch (so 1 Hz polling skips it).
    pub fn covers_dir(&self, dir: &Path) -> bool {
        if !self.started || self.paused || !self.worker_alive.load(Ordering::Acquire) {
            return false;
        }
        let norm = normalize_path(dir);
        lock(&self.shared).active.iter().any(|a| same_dir(a, &norm))
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    #[cfg(test)]
    pub fn wait_synced(&self) {
        if let Some(tx) = &self.cmd_tx {
            let (done_tx, done_rx) = mpsc::sync_channel(1);
            if tx.send(Cmd::Barrier(done_tx)).is_ok() {
                let _ = done_rx.recv_timeout(Duration::from_secs(5));
            }
        }
    }

    #[cfg(test)]
    pub fn active_watch_count(&self) -> usize {
        lock(&self.shared).active.len()
    }

    #[cfg(test)]
    pub fn watched_paths(&self) -> Vec<PathBuf> {
        lock(&self.shared).active.iter().cloned().collect()
    }

    #[cfg(test)]
    pub fn worker_alive(&self) -> bool {
        self.worker_alive.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn has_pending_events(&self) -> bool {
        let p = lock(&self.pending);
        p.rescan_all || !p.dirty_dirs.is_empty() || !p.modified_files.is_empty()
    }
}

/// Computes deduplicated, non-suspended, local-disk directories to watch for visible panes,
/// plus any visible local directories currently skipped because a `suspend_subtrees` guard is held.
fn collect_targets(s: &State) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if s.local_watch.paused || s.headless || crate::in_scene() {
        return (Vec::new(), Vec::new());
    }
    let suspended: Vec<PathBuf> = lock(&s.local_watch.suppressed).subtrees.keys().cloned().collect();
    let mut out = Vec::new();
    let mut skipped_suspended = Vec::new();
    let mut push = |dir: &Path| {
        if out.len() >= MAX_WATCHED_DIRS {
            return;
        }
        let norm = normalize_path(dir);
        if suspended.iter().any(|root| is_same_or_under(&norm, root)) {
            if !skipped_suspended.iter().any(|existing: &PathBuf| same_dir(existing, &norm)) {
                skipped_suspended.push(norm);
            }
            return;
        }
        if !out.iter().any(|existing: &PathBuf| same_dir(existing, &norm)) {
            out.push(norm);
        }
    };

    let visible: Vec<usize> = (0..s.settings.pane_layout.count())
        .filter(|&p| !s.tabs[p].is_picker())
        .chain(s.picker_shown.then_some(PICKER_PANE))
        .collect();

    // Priority 1: active pane root directories (non-Miller).
    for &p in &visible {
        let pane = &s.panes[p];
        if !pane.is_miller_split()
            && !pane.loading
            && pane.error.is_none()
            && let (Location::Local(dir), Some((read, Some(_)))) = (&pane.loc, &pane.folder_time)
            && read == dir
        {
            push(dir);
        }
    }
    // Priority 2: open Miller columns.
    for &p in &visible {
        let pane = &s.panes[p];
        if pane.is_miller_split() {
            for col in &pane.miller.cols {
                if !col.loading
                    && col.error.is_none()
                    && col.folder_time.is_some()
                    && let Location::Local(dir) = &col.loc
                {
                    push(dir);
                }
            }
        }
    }
    // Priority 3: expanded Details subfolders in visible order.
    for &p in &visible {
        let pane = &s.panes[p];
        if !pane.is_miller_split() && pane.shown_mode() == ViewMode::Details && pane.expand.has_expanded() {
            for row in &pane.expand.rows {
                if let expand::VisibleRow::Item { key, entry, .. } = row
                    && entry.is_dir
                    && pane.expand.expanded.contains(key)
                    && let Some(expand::ChildState::Ready { loc: Location::Local(dir), folder_time: Some(_), .. }) =
                        pane.expand.nodes.get(key)
                {
                    push(dir);
                }
            }
        }
    }
    (out, skipped_suspended)
}

/// Synchronizes OS watch registrations with currently visible local panes/nodes.
pub(crate) fn sync(s: &mut State) {
    if !s.local_watch.started {
        return;
    }
    let (targets, skipped_suspended) = collect_targets(s);
    for dir in skipped_suspended {
        if !s.local_watch.pending_catchup.iter().any(|d| same_dir(d, &dir)) {
            s.local_watch.pending_catchup.insert(dir);
        }
    }
    if targets == s.local_watch.desired {
        return;
    }
    s.local_watch.reset_attempts = 0;
    s.local_watch.desired = targets.clone();
    s.local_watch.debounce.retain(|d, _| targets.iter().any(|t| same_dir(t, d)));
    s.local_watch.deferred_after_op.retain(|d| targets.iter().any(|t| same_dir(t, d)));
    for t in &targets {
        if s.local_watch.pending_catchup.iter().any(|d| same_dir(d, t)) {
            s.local_watch.pending_catchup.retain(|d| !same_dir(d, t));
            s.local_watch.deferred_after_op.insert(t.clone());
        }
    }
    if let Some(tx) = &s.local_watch.cmd_tx {
        let _ = tx.send(Cmd::SetTargets(targets));
    }
}

/// Pauses (releases all OS watches) when minimized/hidden in tray, or resumes with catch-up.
pub(crate) fn set_paused(s: &mut State, paused: bool, tx: &mut Tx) {
    if s.local_watch.paused == paused {
        return;
    }
    s.local_watch.paused = paused;
    if paused {
        s.local_watch.desired.clear();
        s.local_watch.debounce.clear();
        s.local_watch.deferred_after_op.clear();
        s.local_watch.pending_picker_dirs.clear();
        {
            let mut p = lock(&s.local_watch.pending);
            p.dirty_dirs.clear();
            p.modified_files.clear();
            p.newly_armed.clear();
            p.removed_paths.clear();
            p.rescan_all = false;
            p.needs_reset = false;
            p.notified = false;
        }
        if let Some(cmd_tx) = &s.local_watch.cmd_tx {
            let _ = cmd_tx.send(Cmd::Pause);
        }
    } else {
        s.local_watch.reset_attempts = 0;
        s.local_watch.needs_catchup = true;
        sync(s);
        tx.wake_after(Duration::ZERO);
    }
}

/// Schedules a one-shot catch-up check on the next poll (e.g. after system wake).
pub(crate) fn mark_catchup(s: &mut State) {
    if s.local_watch.started {
        s.local_watch.needs_catchup = true;
    }
}

/// Clears queued/debounced events for every `Location::Local` folder Open Explorer just reloaded.
pub(crate) fn on_self_reload_locs(s: &mut State, locs: &[Location]) {
    for loc in locs {
        if let Location::Local(dir) = loc {
            s.local_watch.on_self_reload(dir);
        }
    }
}

/// Drains incoming watcher events, applies debounce and self-op suppression, and reloads
/// affected panes/nodes. Returns `(main_changed, picker_changed)`.
pub(crate) fn poll(s: &mut State, now: f64, tx: &mut Tx) -> (bool, bool) {
    if !s.local_watch.started {
        return (false, false);
    }
    sync(s);
    if s.local_watch.paused {
        return (false, false);
    }

    let mut changed = false;
    let mut picker_changed = false;

    if std::mem::take(&mut s.local_watch.needs_catchup) {
        let targets = s.local_watch.desired.clone();
        for dir in targets {
            if is_dir_suppressed(s, &dir) {
                s.local_watch.deferred_after_op.insert(dir);
            } else {
                s.local_watch.deferred_after_op.retain(|d| !same_dir(d, &dir));
                let (c, pc) = reload_dir(s, &dir, tx);
                changed |= c;
                picker_changed |= pc;
            }
        }
    }

    let (dirty_dirs, modified_files, newly_armed, removed_paths, rescan_all, needs_reset) = {
        let mut p = lock(&s.local_watch.pending);
        p.notified = false;
        (
            std::mem::take(&mut p.dirty_dirs),
            std::mem::take(&mut p.modified_files),
            std::mem::take(&mut p.newly_armed),
            std::mem::take(&mut p.removed_paths),
            std::mem::take(&mut p.rescan_all),
            std::mem::take(&mut p.needs_reset),
        )
    };

    if (!dirty_dirs.is_empty() || !modified_files.is_empty()) && !needs_reset {
        s.local_watch.reset_attempts = 0;
    }

    // Close the gap between reading a folder and arming its OS watch: compare folder_time once.
    for dir in newly_armed {
        if !s.local_watch.desired.iter().any(|d| same_dir(d, &dir)) {
            continue;
        }
        if is_dir_suppressed(s, &dir) {
            s.local_watch.deferred_after_op.insert(dir);
        } else {
            let (c, pc) = catchup_dir_if_stale(s, &dir, tx);
            changed |= c;
            picker_changed |= pc;
        }
    }

    if needs_reset {
        if s.local_watch.reset_attempts < MAX_AUTO_RESETS {
            s.local_watch.reset_attempts += 1;
            if let Some(cmd_tx) = &s.local_watch.cmd_tx {
                let _ = cmd_tx.send(Cmd::ResetDead { give_up_dirs: None });
                if !s.local_watch.desired.is_empty() {
                    let _ = cmd_tx.send(Cmd::SetTargets(s.local_watch.desired.clone()));
                }
            }
        } else if let Some(cmd_tx) = &s.local_watch.cmd_tx {
            let _ = cmd_tx.send(Cmd::ResetDead { give_up_dirs: Some(s.local_watch.desired.clone()) });
        }
    } else if !removed_paths.is_empty() {
        let dead: Vec<PathBuf> = s
            .local_watch
            .desired
            .iter()
            .filter(|d| removed_paths.iter().any(|r| same_dir(d, r)))
            .cloned()
            .collect();
        if !dead.is_empty() {
            s.local_watch.desired.retain(|d| !dead.iter().any(|x| same_dir(d, x)));
            if let Some(cmd_tx) = &s.local_watch.cmd_tx {
                let _ = cmd_tx.send(Cmd::ForceRearm(dead));
            }
            sync(s);
        }
    }

    if rescan_all || !dirty_dirs.is_empty() {
        let matched: Vec<PathBuf> = s
            .local_watch
            .desired
            .iter()
            .filter(|d| rescan_all || dirty_dirs.iter().any(|dirty| same_dir(d, dirty)))
            .cloned()
            .collect();
        for dir in matched {
            if is_dir_suppressed(s, &dir) {
                s.local_watch.deferred_after_op.insert(dir);
            } else {
                schedule_debounce(&mut s.local_watch.debounce, dir, DirtyKind::Full, now);
            }
        }
    }

    if !modified_files.is_empty() {
        for (mod_dir, files) in modified_files {
            if let Some(target) = s.local_watch.desired.iter().find(|d| same_dir(d, &mod_dir)).cloned() {
                if is_dir_suppressed(s, &target) {
                    s.local_watch.deferred_after_op.insert(target);
                } else {
                    let kind = if files.len() > MAX_INPLACE_MODIFIED {
                        DirtyKind::Full
                    } else {
                        DirtyKind::Files(files)
                    };
                    schedule_debounce(&mut s.local_watch.debounce, target, kind, now);
                }
            }
        }
    }

    let ready_deferred: Vec<PathBuf> = s
        .local_watch
        .deferred_after_op
        .iter()
        .filter(|dir| !is_dir_suppressed(s, dir))
        .cloned()
        .collect();
    for dir in ready_deferred {
        s.local_watch.deferred_after_op.remove(&dir);
        schedule_debounce(&mut s.local_watch.debounce, dir, DirtyKind::Full, now);
    }

    let due: Vec<(PathBuf, DirtyKind)> = s
        .local_watch
        .debounce
        .iter()
        .filter(|(_, entry)| now >= entry.due_at)
        .map(|(dir, entry)| (dir.clone(), entry.kind.clone()))
        .collect();
    for (dir, kind) in due {
        s.local_watch.debounce.remove(&dir);
        if is_dir_suppressed(s, &dir) {
            s.local_watch.deferred_after_op.insert(dir);
            continue;
        }
        let (c, pc) = match kind {
            DirtyKind::Full => reload_dir(s, &dir, tx),
            DirtyKind::Files(files) => refresh_modified_files(s, &dir, &files, tx),
        };
        changed |= c;
        picker_changed |= pc;
    }

    if let Some(earliest) = s.local_watch.debounce.values().map(|e| e.due_at).reduce(f64::min) {
        tx.wake_at(earliest);
    }

    (changed, picker_changed)
}

fn schedule_debounce(map: &mut HashMap<PathBuf, DebounceEntry>, dir: PathBuf, kind: DirtyKind, now: f64) {
    if let Some(entry) = map.get_mut(&dir) {
        entry.due_at = (now + DEBOUNCE_SECS).min(entry.first_at + MAX_DEBOUNCE_SECS);
        entry.kind.merge_in_place(kind);
    } else {
        map.insert(dir, DebounceEntry { first_at: now, due_at: now + DEBOUNCE_SECS, kind });
    }
}

fn queue_picker(s: &mut State, dir: PathBuf, kind: DirtyKind) {
    match s.local_watch.pending_picker_dirs.get_mut(&dir) {
        Some(existing) => existing.merge_in_place(kind),
        None => {
            s.local_watch.pending_picker_dirs.insert(dir, kind);
        }
    }
}

pub(crate) fn is_dir_suppressed(s: &State, dir: &Path) -> bool {
    {
        let st = lock(&s.local_watch.suppressed);
        if st.exact.keys().any(|d| same_dir(d, dir))
            || st.subtrees.keys().any(|root| is_same_or_under(dir, root))
        {
            return true;
        }
    }
    if s.transfers.iter().any(|t| {
        if t.progress.over() {
            return false;
        }
        let dest_match = t.to.disk.is_some() && same_dir(Path::new(&t.to.text), dir);
        let move_src_match = t.op == transfers::Op::Move
            && t.from.disk.is_some()
            && Path::new(&t.from.text).parent().is_some_and(|p| same_dir(p, dir));
        dest_match || move_src_match
    }) {
        return true;
    }
    if s.moving
        .iter()
        .any(|m| m.is_active() && matches!(&m.from, Location::Local(p) if same_dir(p, dir)))
    {
        return true;
    }
    false
}

/// Applies queued `PICKER_PANE` refreshes inside `poll_picker_window` so scroll anchors are
/// captured with the picker window's own `Tx`.
pub(crate) fn poll_picker(s: &mut State, tx: &mut Tx) -> bool {
    let pending = std::mem::take(&mut s.local_watch.pending_picker_dirs);
    if !s.picker_shown || pending.is_empty() {
        return false;
    }
    let mut changed = false;
    for (dir, kind) in pending {
        if is_dir_suppressed(s, &dir) {
            s.local_watch.deferred_after_op.insert(dir);
        } else {
            changed |= match kind {
                DirtyKind::Full => reload_in_pane(s, PICKER_PANE, &dir, tx),
                DirtyKind::Files(files) => refresh_modified_in_pane(s, PICKER_PANE, &dir, &files, tx),
            };
        }
    }
    changed
}

fn pane_shows_local_dir(pane: &model::Pane, dir: &Path) -> bool {
    if pane.is_miller_split() {
        return pane
            .miller
            .cols
            .iter()
            .any(|c| !c.loading && matches!(&c.loc, Location::Local(d) if same_dir(d, dir)));
    }
    let root_match = !pane.loading && matches!(&pane.loc, Location::Local(d) if same_dir(d, dir));
    root_match
        || (pane.shown_mode() == ViewMode::Details
            && pane.expand.expanded.iter().any(|key| {
                matches!(
                    pane.expand.nodes.get(key),
                    Some(expand::ChildState::Ready { loc: Location::Local(d), .. })
                        if same_dir(d, dir)
                )
            }))
}

fn reload_dir(s: &mut State, dir: &Path, tx: &mut Tx) -> (bool, bool) {
    let mut changed = false;
    let mut picker_changed = false;
    let shown = s.settings.pane_layout.count();
    for p in 0..shown {
        if s.tabs[p].is_picker() {
            continue;
        }
        changed |= reload_in_pane(s, p, dir, tx);
    }
    if s.picker_shown && pane_shows_local_dir(&s.panes[PICKER_PANE], dir) {
        queue_picker(s, normalize_path(dir), DirtyKind::Full);
        picker_changed = true;
    }
    (changed, picker_changed)
}

fn catchup_dir_if_stale(s: &mut State, dir: &Path, tx: &mut Tx) -> (bool, bool) {
    let cur_ft = model::folder_time(dir);
    let mut changed = false;
    let mut picker_changed = false;
    let shown = s.settings.pane_layout.count();
    for p in 0..shown {
        if s.tabs[p].is_picker() {
            continue;
        }
        if s.panes[p].is_miller_split() {
            changed |= miller::refresh_local_dir_if_stale(s, p, dir, Some(cur_ft));
        } else {
            let root_stale = matches!(
                (&s.panes[p].loc, &s.panes[p].folder_time),
                (Location::Local(pane_dir), Some((read, ft)))
                    if !s.panes[p].loading && same_dir(pane_dir, dir) && same_dir(read, dir) && *ft != cur_ft
            );
            if root_stale {
                changed |= reload_pane_if_changed(s, p, dir, tx);
            }
            changed |= expand::refresh_local_dir_if_stale(s, p, dir, Some(cur_ft), tx);
        }
    }
    if s.picker_shown && pane_is_stale(&s.panes[PICKER_PANE], dir, cur_ft) {
        queue_picker(s, normalize_path(dir), DirtyKind::Full);
        picker_changed = true;
    }
    (changed, picker_changed)
}

fn pane_is_stale(pane: &model::Pane, dir: &Path, cur_ft: Option<std::time::SystemTime>) -> bool {
    if pane.is_miller_split() {
        return pane.miller.cols.iter().any(|c| {
            !c.loading
                && matches!(&c.loc, Location::Local(d) if same_dir(d, dir))
                && c.folder_time != cur_ft
        });
    }
    let root_stale = !pane.loading
        && matches!(
            (&pane.loc, &pane.folder_time),
            (Location::Local(d), Some((read, ft))) if same_dir(d, dir) && same_dir(read, dir) && *ft != cur_ft
        );
    root_stale
        || (pane.shown_mode() == ViewMode::Details
            && pane.expand.expanded.iter().any(|key| {
                matches!(
                    pane.expand.nodes.get(key),
                    Some(expand::ChildState::Ready { loc: Location::Local(d), folder_time, .. })
                        if same_dir(d, dir) && *folder_time != cur_ft
                )
            }))
}

fn refresh_modified_files(
    s: &mut State,
    dir: &Path,
    files: &HashSet<PathBuf>,
    tx: &mut Tx,
) -> (bool, bool) {
    let mut changed = false;
    let mut picker_changed = false;
    let shown = s.settings.pane_layout.count();
    for p in 0..shown {
        if s.tabs[p].is_picker() {
            continue;
        }
        changed |= refresh_modified_in_pane(s, p, dir, files, tx);
    }
    if s.picker_shown && pane_shows_local_dir(&s.panes[PICKER_PANE], dir) {
        queue_picker(s, normalize_path(dir), DirtyKind::Files(files.clone()));
        picker_changed = true;
    }
    (changed, picker_changed)
}

fn refresh_modified_in_pane(
    s: &mut State,
    p: usize,
    dir: &Path,
    files: &HashSet<PathBuf>,
    tx: &mut Tx,
) -> bool {
    if s.panes[p].is_miller_split() {
        return match miller::update_local_modified_files(s, p, dir, files) {
            Some(c) => c,
            None => miller::refresh_local_dir(s, p, dir),
        };
    }
    let mut changed = match update_pane_modified_files(s, p, dir, files, tx) {
        Some(c) => c,
        None => reload_pane_if_changed(s, p, dir, tx),
    };
    changed |= match expand::update_local_modified_files(s, p, dir, files, tx) {
        Some(c) => c,
        None => expand::refresh_local_dir(s, p, dir, tx),
    };
    changed
}

/// Applies metadata updates for `files` directly to `entries` when every modified path is an
/// already-known, non-symlink entry whose visibility has not changed.
/// Returns `None` if a full directory re-read is required, otherwise `Some((changed, reordered))`.
pub(crate) fn apply_modified_in_place(
    entries: &mut [model::Entry],
    sort: (model::SortCol, bool),
    show_hidden: bool,
    files: &HashSet<PathBuf>,
) -> Option<(bool, bool)> {
    let mut changed = false;
    let reordered = apply_modified_in_place_inner(entries, sort, show_hidden, files, None, &mut changed)?;
    Some((changed, reordered))
}

type EntryMetaUpdate = (String, Option<u64>, Option<std::time::SystemTime>);

fn apply_modified_in_place_collect(
    entries: &mut [model::Entry],
    sort: (model::SortCol, bool),
    show_hidden: bool,
    files: &HashSet<PathBuf>,
    updates: Option<&mut Vec<EntryMetaUpdate>>,
) -> Option<bool> {
    let mut changed = false;
    apply_modified_in_place_inner(entries, sort, show_hidden, files, updates, &mut changed)
}

fn apply_modified_in_place_inner(
    entries: &mut [model::Entry],
    sort: (model::SortCol, bool),
    show_hidden: bool,
    files: &HashSet<PathBuf>,
    mut updates: Option<&mut Vec<EntryMetaUpdate>>,
    changed: &mut bool,
) -> Option<bool> {
    let mut staged: Vec<(usize, Option<u64>, Option<std::time::SystemTime>)> = Vec::new();
    for path in files {
        let name = path.file_name()?.to_string_lossy();
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        let hidden = model::is_hidden(&name, Some(&meta));
        let idx = entries.iter().position(|e| {
            if crate::ops::IGNORES_CASE {
                e.name.len() == name.len() && e.name.to_lowercase() == name.to_lowercase()
            } else {
                e.name == name.as_ref()
            }
        });
        let Some(idx) = idx else {
            // Hidden file staying hidden needs no reload; anything else needs a full re-read.
            if !show_hidden && hidden {
                continue;
            }
            return None;
        };
        if !show_hidden && hidden {
            return None;
        }
        let is_dir = meta.is_dir();
        if entries[idx].is_dir != is_dir {
            return None;
        }
        let new_size = if is_dir { None } else { Some(meta.len()) };
        let new_mod = meta.modified().ok();
        if entries[idx].size == new_size && entries[idx].modified == new_mod {
            continue;
        }
        staged.push((idx, new_size, new_mod));
    }
    for &(idx, new_size, new_mod) in &staged {
        // Skip duplicate paths resolving to the same entry (e.g. differing only by case).
        if entries[idx].size == new_size && entries[idx].modified == new_mod {
            continue;
        }
        entries[idx].size = new_size;
        entries[idx].modified = new_mod;
        *changed = true;
        if let Some(list) = updates.as_deref_mut() {
            list.push((entries[idx].id.clone(), new_size, new_mod));
        }
    }
    let mut reordered = false;
    if matches!(sort.0, model::SortCol::Size | model::SortCol::Modified) {
        for &(idx, _, _) in &staged {
            if idx > 0 && !model::sorted_pair(sort, &entries[idx - 1], &entries[idx]) {
                reordered = true;
                break;
            }
            if idx + 1 < entries.len() && !model::sorted_pair(sort, &entries[idx], &entries[idx + 1]) {
                reordered = true;
                break;
            }
        }
    }
    Some(reordered)
}

/// Attempts an in-place metadata refresh for modified files in pane `p`'s root folder.
/// Returns `None` when a full `reload_pane_if_changed` is needed, `Some(true)` if entries updated,
/// or `Some(false)` when nothing actually changed.
fn update_pane_modified_files(
    s: &mut State,
    p: usize,
    dir: &Path,
    files: &HashSet<PathBuf>,
    tx: &mut Tx,
) -> Option<bool> {
    let (pane_dir, sort, recorded_ft) = match &s.panes[p].loc {
        Location::Local(pane_dir) if same_dir(pane_dir, dir) => {
            if s.panes[p].loading || s.panes[p].error.is_some() {
                return None;
            }
            let Some((read, ft)) = &s.panes[p].folder_time else {
                return None;
            };
            if !same_dir(read, pane_dir) {
                return None;
            }
            (pane_dir.clone(), s.panes[p].sort, *ft)
        }
        _ => return Some(false),
    };
    if model::folder_time(&pane_dir) != recorded_ft {
        return None;
    }
    let show_hidden = s.settings.show_hidden;
    let mut updates: Vec<EntryMetaUpdate> = Vec::new();
    let reordered = apply_modified_in_place_collect(
        &mut s.panes[p].entries,
        sort,
        show_hidden,
        files,
        Some(&mut updates),
    )?;
    if updates.is_empty() {
        return Some(false);
    }
    let free = model::free_space(&pane_dir);
    s.panes[p].free = free;
    if reordered {
        scroll_anchor::capture_for_refresh(s, p, tx);
        s.panes[p].sort_entries();
        if s.panes[p].shown_mode() == ViewMode::Details {
            expand::rebuild_pane(s, p);
        }
    } else {
        s.panes[p].version += 1;
        if s.panes[p].shown_mode() == ViewMode::Details && !s.panes[p].expand.rows.is_empty() {
            let refs: Vec<(&str, Option<u64>, Option<std::time::SystemTime>)> =
                updates.iter().map(|(id, sz, m)| (id.as_str(), *sz, *m)).collect();
            expand::patch_root_rows(&mut s.panes[p], &refs);
        }
    }
    Some(true)
}

fn reload_in_pane(s: &mut State, p: usize, dir: &Path, tx: &mut Tx) -> bool {
    if s.panes[p].is_miller_split() {
        return miller::refresh_local_dir(s, p, dir);
    }
    let mut changed = reload_pane_if_changed(s, p, dir, tx);
    changed |= expand::refresh_local_dir(s, p, dir, tx);
    changed
}

fn reload_pane_if_changed(s: &mut State, p: usize, dir: &Path, tx: &mut Tx) -> bool {
    let (pane_dir, sort) = match &s.panes[p].loc {
        Location::Local(pane_dir) if same_dir(pane_dir, dir) && !s.panes[p].loading => {
            (pane_dir.clone(), s.panes[p].sort)
        }
        _ => return false,
    };
    let ft = model::folder_time(&pane_dir);
    let show_hidden = s.settings.show_hidden;
    match model::read_local(&pane_dir, show_hidden) {
        Ok(mut entries) => {
            model::sort_entries(&s.panes[p].loc, sort, &mut entries);
            if s.panes[p].error.is_none() && s.panes[p].entries == entries {
                s.panes[p].folder_time = Some((pane_dir, ft));
                return false;
            }
            scroll_anchor::capture_for_refresh(s, p, tx);
            let free = model::free_space(&pane_dir);
            let pane = &mut s.panes[p];
            pane.free = free;
            pane.folder_time = Some((pane_dir, ft));
            pane.set_entries(Ok(entries));
            if pane.shown_mode() == ViewMode::Details {
                expand::rebuild_pane(s, p);
            }
            crate::drop_stale_rename(s, p);
            true
        }
        Err(e) => {
            let already_gone = s.panes[p].error.is_some()
                && s.panes[p].entries.is_empty()
                && matches!(&s.panes[p].folder_time, Some((_, None)));
            if already_gone {
                return false;
            }
            let msg = format!("{}: {e}", pane_dir.display());
            let pane = &mut s.panes[p];
            pane.free = None;
            pane.folder_time = Some((pane_dir, None));
            pane.set_entries(Err(msg));
            if pane.shown_mode() == ViewMode::Details {
                expand::rebuild_pane(s, p);
            }
            crate::drop_stale_rename(s, p);
            true
        }
    }
}

/// Checks off the UI thread whether `path` sits on a local fixed disk safe to watch natively.
/// Rejects removable USB drives (so Windows eject is never blocked), SMB/UNC, WSL, FUSE,
/// network, and optical mounts without blocking the window.
pub(crate) fn is_safe_to_watch(path: &Path) -> bool {
    #[cfg(windows)]
    {
        if crate::network::unc(path).is_some()
            || crate::model::drive_kind(path) != crate::model::DriveKind::Fixed
        {
            return false;
        }
        // Resolve junctions, directory symlinks, and `subst` aliases before checking UNC/drive kind.
        let Ok(real) = std::fs::canonicalize(path) else {
            return false;
        };
        let real = normalize_path(&real);
        if crate::network::unc(&real).is_some()
            || crate::model::drive_kind(&real) != crate::model::DriveKind::Fixed
        {
            return false;
        }
        mounts::on_local_disk(&real)
    }
    #[cfg(not(windows))]
    {
        mounts::on_local_disk(path)
    }
}

/// Normalizes a path lexically by removing `.` segments, collapsing `..` after normal segments,
/// normalizing Windows verbatim disk prefixes (`\\?\C:\...` -> `C:\...`), and stripping trailing separators.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut parts: Vec<PathBuf> = Vec::new();
    let mut has_cur = false;
    for comp in path.components() {
        match comp {
            Component::CurDir => has_cur = true,
            Component::ParentDir => {
                if let Some(last) = parts.last()
                    && !matches!(
                        last.components().next(),
                        Some(Component::Prefix(_) | Component::RootDir | Component::ParentDir)
                    )
                {
                    parts.pop();
                    has_cur = true;
                } else {
                    parts.push(PathBuf::from(comp.as_os_str()));
                }
            }
            Component::Prefix(pref) => {
                if let std::path::Prefix::VerbatimDisk(drive) = pref.kind() {
                    parts.push(PathBuf::from(format!("{}:", drive as char)));
                } else {
                    parts.push(PathBuf::from(comp.as_os_str()));
                }
            }
            _ => parts.push(PathBuf::from(comp.as_os_str())),
        }
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part);
    }
    if out.as_os_str().is_empty() && has_cur {
        PathBuf::from(".")
    } else if out.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        out
    }
}

/// Compares two directory paths honoring the platform's case sensitivity (`ops::IGNORES_CASE`).
pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    let a = normalize_path(a);
    let b = normalize_path(b);
    let mut ca = a.components();
    let mut cb = b.components();
    loop {
        match (ca.next(), cb.next()) {
            (Some(x), Some(y)) => {
                if !comp_eq(x, y) {
                    return false;
                }
            }
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Returns `true` when `path` equals `root` or lies strictly beneath it (component-wise).
/// Returns `false` if `root` is empty so an empty root never matches every directory.
pub(crate) fn is_same_or_under(path: &Path, root: &Path) -> bool {
    let path = normalize_path(path);
    let root = normalize_path(root);
    let mut cr = root.components();
    let Some(first_r) = cr.next() else {
        return false;
    };
    let mut cp = path.components();
    let Some(first_p) = cp.next() else {
        return false;
    };
    if !comp_eq(first_p, first_r) {
        return false;
    }
    for r in cr {
        let Some(p) = cp.next() else {
            return false;
        };
        if !comp_eq(p, r) {
            return false;
        }
    }
    true
}

fn comp_eq(a: Component<'_>, b: Component<'_>) -> bool {
    if crate::ops::IGNORES_CASE {
        match (a.as_os_str().to_str(), b.as_os_str().to_str()) {
            (Some(sa), Some(sb)) => sa.to_lowercase() == sb.to_lowercase(),
            _ => a == b,
        }
    } else {
        a == b
    }
}

fn unique_norm(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        let norm = normalize_path(&p);
        if !out.iter().any(|existing| same_dir(existing, &norm)) {
            out.push(norm);
        }
    }
    out
}

fn dec_ref(map: &mut HashMap<PathBuf, usize>, key: &Path) -> bool {
    if let Some(count) = map.get_mut(key) {
        if *count <= 1 {
            map.remove(key);
            return true;
        }
        *count -= 1;
    }
    false
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn worker_loop(
    rx: mpsc::Receiver<Cmd>,
    pending: Arc<Mutex<PendingEvents>>,
    shared: Arc<Mutex<SharedWatchState>>,
    waker: Option<Waker>,
    alive: Arc<AtomicBool>,
) {
    let _alive = AliveGuard {
        alive,
        shared: Arc::clone(&shared),
        waker: waker.clone(),
    };
    let mut watcher: Option<Watcher> = None;
    let mut armed: HashSet<PathBuf> = HashSet::new();
    let mut deferred: std::collections::VecDeque<Cmd> = std::collections::VecDeque::new();

    loop {
        let cmd = match deferred.pop_front() {
            Some(c) => c,
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
        };
        match cmd {
            Cmd::SetTargets(mut targets) => {
                // Coalesce consecutive queued `SetTargets` so rapid tab/folder switches never
                // stall a subsequent `ReleaseUnder` or `Shutdown`.
                while let Ok(next) = rx.try_recv() {
                    match next {
                        Cmd::SetTargets(newer) => targets = newer,
                        other => {
                            deferred.push_back(other);
                            break;
                        }
                    }
                }
                apply_targets(&mut watcher, &mut armed, &targets, &pending, &shared, &waker);
            }
            Cmd::ForceRearm(dirs) => {
                let to_drop: Vec<PathBuf> = armed
                    .iter()
                    .filter(|p| dirs.iter().any(|d| same_dir(p, d)))
                    .cloned()
                    .collect();
                if let Some(w) = watcher.as_mut() {
                    for path in &to_drop {
                        let _ = w.unwatch(path);
                    }
                }
                for path in &to_drop {
                    armed.remove(path);
                }
                let mut sh = lock(&shared);
                sh.active.retain(|p| !dirs.iter().any(|d| same_dir(p, d)));
                sh.failed.retain(|p| !dirs.iter().any(|d| same_dir(p, d)));
                sh.unsupported.retain(|p| !dirs.iter().any(|d| same_dir(p, d)));
                drop(sh);
                if armed.is_empty() {
                    watcher = None;
                }
            }
            Cmd::ResetDead { give_up_dirs } => {
                watcher = None;
                armed.clear();
                let mut sh = lock(&shared);
                sh.active.clear();
                if let Some(dirs) = give_up_dirs {
                    for d in dirs {
                        sh.failed.insert(d);
                    }
                    drop(sh);
                    if let Some(wake) = &waker {
                        wake();
                    }
                } else {
                    sh.failed.clear();
                }
            }
            Cmd::ReleaseUnder { roots, done } => {
                release_under(&mut watcher, &mut armed, &roots, &shared);
                let _ = done.send(());
            }
            Cmd::Pause => {
                watcher = None;
                armed.clear();
                lock(&shared).active.clear();
            }
            #[cfg(test)]
            Cmd::Barrier(done) => {
                let _ = done.send(());
            }
            Cmd::Shutdown => break,
        }
    }

    drop(watcher);
    armed.clear();
    lock(&shared).active.clear();
}

fn apply_targets(
    watcher: &mut Option<Watcher>,
    armed: &mut HashSet<PathBuf>,
    targets: &[PathBuf],
    pending: &Arc<Mutex<PendingEvents>>,
    shared: &Arc<Mutex<SharedWatchState>>,
    waker: &Option<Waker>,
) {
    let to_remove: Vec<PathBuf> = armed
        .iter()
        .filter(|p| !targets.iter().any(|t| same_dir(p, t)))
        .cloned()
        .collect();
    if let Some(w) = watcher.as_mut() {
        for path in &to_remove {
            let _ = w.unwatch(path);
        }
    }
    for path in &to_remove {
        armed.remove(path);
    }
    {
        let mut sh = lock(shared);
        for path in &to_remove {
            sh.active.remove(path);
        }
        sh.failed.retain(|p| targets.iter().any(|t| same_dir(p, t)));
        sh.unsupported.retain(|p| targets.iter().any(|t| same_dir(p, t)));
    }

    if targets.is_empty() {
        *watcher = None;
        armed.clear();
        lock(shared).active.clear();
        return;
    }

    let mut newly_failed = false;
    for path in targets {
        if armed.iter().any(|a| same_dir(a, path)) {
            continue;
        }
        {
            let sh = lock(shared);
            if sh.failed.iter().any(|f| same_dir(f, path))
                || sh.unsupported.iter().any(|u| same_dir(u, path))
            {
                continue;
            }
        }
        if !is_safe_to_watch(path) {
            lock(shared).unsupported.insert(path.clone());
            newly_failed = true;
            continue;
        }
        if watcher.is_none() {
            match make_watcher(Arc::clone(pending), waker.clone()) {
                Ok(w) => *watcher = Some(w),
                Err(err) => {
                    openexplorer_gdrive::log(&format!("local_watch: watcher init failed: {err}"));
                    lock(shared).failed.insert(path.clone());
                    newly_failed = true;
                    continue;
                }
            }
        }
        if let Some(w) = watcher.as_mut() {
            match w.watch(path, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    armed.insert(path.clone());
                    lock(shared).active.insert(path.clone());
                    let should_wake = {
                        let mut p = lock(pending);
                        p.newly_armed.insert(path.clone());
                        if p.notified {
                            false
                        } else {
                            p.notified = true;
                            true
                        }
                    };
                    if should_wake && let Some(wake) = waker {
                        wake();
                    }
                }
                Err(err) => {
                    let missing = matches!(
                        &err,
                        WatchError::Io(io) if matches!(io.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory)
                    );
                    if missing {
                        lock(shared).unsupported.insert(path.clone());
                    } else {
                        openexplorer_gdrive::log(&format!(
                            "local_watch: watch failed for {}: {err}",
                            path.display()
                        ));
                        lock(shared).failed.insert(path.clone());
                    }
                    newly_failed = true;
                }
            }
        }
    }

    if newly_failed && let Some(wake) = waker {
        wake();
    }
}

fn release_under(
    watcher: &mut Option<Watcher>,
    armed: &mut HashSet<PathBuf>,
    roots: &[PathBuf],
    shared: &Arc<Mutex<SharedWatchState>>,
) {
    let to_drop: Vec<PathBuf> = armed
        .iter()
        .filter(|p| roots.iter().any(|r| is_same_or_under(p, r)))
        .cloned()
        .collect();
    if to_drop.is_empty() {
        return;
    }
    if let Some(w) = watcher.as_mut() {
        for path in &to_drop {
            let _ = w.unwatch(path);
        }
    }
    let mut sh = lock(shared);
    for path in &to_drop {
        armed.remove(path);
        sh.active.remove(path);
    }
    drop(sh);
    if armed.is_empty() {
        *watcher = None;
    }
}

fn make_watcher(pending: Arc<Mutex<PendingEvents>>, waker: Option<Waker>) -> WatchResult<Watcher> {
    Watcher::new(move |res: WatchResult<WatchEvent>| {
        let should_wake = {
            let mut p = lock(&pending);
            match res {
                Err(_) => {
                    p.needs_reset = true;
                    p.rescan_all = true;
                }
                Ok(ev) => {
                    if ev.need_rescan() {
                        p.rescan_all = true;
                        #[cfg(target_os = "macos")]
                        {
                            p.needs_reset = true;
                        }
                    } else if ev.kind == EventKind::Modify {
                        if ev.paths.is_empty() {
                            p.rescan_all = true;
                        } else {
                            for raw in ev.paths {
                                let norm = normalize_path(&raw);
                                if let Some(parent) = norm.parent()
                                    && !parent.as_os_str().is_empty()
                                {
                                    p.modified_files
                                        .entry(normalize_path(parent))
                                        .or_default()
                                        .insert(norm);
                                }
                            }
                        }
                    } else {
                        let include_self = matches!(
                            ev.kind,
                            EventKind::Remove | EventKind::Rename | EventKind::Other
                        );
                        for raw in ev.paths {
                            if let Some(parent) = raw.parent()
                                && !parent.as_os_str().is_empty()
                            {
                                p.dirty_dirs.insert(normalize_path(parent));
                            }
                            if include_self {
                                let norm = normalize_path(&raw);
                                p.dirty_dirs.insert(norm.clone());
                                p.removed_paths.insert(norm);
                            }
                        }
                    }
                }
            }
            if p.notified {
                false
            } else {
                p.notified = true;
                true
            }
        };
        if should_wake && let Some(wake) = &waker {
            wake();
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{init, navigate, poll as app_poll, settings, tabs};
    use std::time::Instant;

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "openexplorer-lw-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn started_state(dir: &Path) -> State {
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        s.local_watch.start(None);
        navigate(&mut s, 0, Location::Local(dir.to_path_buf()));
        sync(&mut s);
        s.local_watch.wait_synced();
        // Drain the initial `newly_armed` catch-up check so subsequent tests observe fresh events.
        let _ = poll(&mut s, 0.0, &mut Tx::default());
        s
    }

    fn wait_for_events(s: &State, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if s.local_watch.has_pending_events() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for filesystem watch event");
    }

    fn wait_until_applied(s: &mut State, now: &mut f64, cond: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            *now += DEBOUNCE_SECS + 0.05;
            let mut tx = Tx::default();
            poll(s, *now, &mut tx);
            if cond(s) {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("timed out waiting for pane state to reflect filesystem change");
    }

    #[test]
    fn external_create_modify_rename_and_delete_update_local_pane() {
        let dir = temp_dir("crud");
        std::fs::write(dir.join("seed.txt"), "seed").unwrap();
        let mut s = started_state(&dir);
        assert_eq!(s.local_watch.active_watch_count(), 1);
        assert!(s.local_watch.covers_dir(&dir));

        // When local_watch covers the pane, 1 Hz fallback mtime polling does NOT arm a wakeup.
        let mut tx = Tx::default();
        app_poll(&mut s, 200.0, &mut tx);
        assert_eq!(s.local_check_at, 0.0, "covered local pane must not schedule 1 Hz fallback");

        let mut now = 200.0;
        // Create
        std::fs::write(dir.join("hello.txt"), "hi").unwrap();
        wait_until_applied(&mut s, &mut now, |s| s.panes[0].entry("hello.txt").is_some());

        // Modify size
        std::fs::write(dir.join("hello.txt"), "hello world updated").unwrap();
        wait_until_applied(&mut s, &mut now, |s| {
            s.panes[0].entry("hello.txt").and_then(|e| e.size) == Some(19)
        });

        // Rename
        std::fs::rename(dir.join("hello.txt"), dir.join("renamed.txt")).unwrap();
        wait_until_applied(&mut s, &mut now, |s| {
            s.panes[0].entry("hello.txt").is_none() && s.panes[0].entry("renamed.txt").is_some()
        });

        // Delete
        std::fs::remove_file(dir.join("renamed.txt")).unwrap();
        wait_until_applied(&mut s, &mut now, |s| {
            s.panes[0].entry("renamed.txt").is_none() && s.panes[0].entry("seed.txt").is_some()
        });

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn burst_of_external_files_debounces_into_single_reload() {
        let dir = temp_dir("burst");
        let mut s = started_state(&dir);
        let initial_version = s.panes[0].version;

        for i in 0..40 {
            std::fs::write(dir.join(format!("item_{i:02}.txt")), "x").unwrap();
        }
        wait_for_events(&s, Duration::from_secs(5));
        // Brief settle so trailing events from the burst land before the first poll.
        std::thread::sleep(Duration::from_millis(80));

        let mut tx = Tx::default();
        let (changed_early, _) = poll(&mut s, 10.0, &mut tx);
        assert!(!changed_early, "must debounce before DEBOUNCE_SECS elapses");
        assert_eq!(s.panes[0].version, initial_version);

        // Poll again well inside the debounce window: still no reload.
        let (changed_mid, _) = poll(&mut s, 10.0 + DEBOUNCE_SECS * 0.5, &mut tx);
        assert!(!changed_mid);
        assert_eq!(s.panes[0].version, initial_version);

        // Advance past MAX_DEBOUNCE_SECS so trailing write/close events cannot slide the deadline past this poll.
        let (changed_due, _) = poll(&mut s, 10.0 + MAX_DEBOUNCE_SECS + 0.05, &mut tx);
        assert!(changed_due);
        assert_eq!(s.panes[0].version, initial_version + 1);
        assert_eq!(s.panes[0].entries.len(), 40);

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn navigation_tab_close_pause_and_shutdown_release_watches_without_leaking() {
        let parent = temp_dir("lifecycle");
        let sub_a = parent.join("a");
        let sub_b = parent.join("b");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();

        let mut s = started_state(&sub_a);
        assert_eq!(s.local_watch.active_watch_count(), 1);

        // Navigating to a Mock drive releases the OS watch completely.
        navigate(&mut s, 0, Location::Mock(Vec::new()));
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 0);

        // Opening a local tab watches it; switching to a Mock tab releases it; closing keeps 0.
        tabs::open_new_tab(&mut s, 0, Location::Local(sub_a.clone()));
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);
        tabs::open_new_tab(&mut s, 0, Location::Local(sub_b.clone()));
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);
        let watched = s.local_watch.watched_paths();
        assert!(watched.iter().any(|p| same_dir(p, &sub_b)));
        tabs::close_active_tab(&mut s, 0);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);
        assert!(s.local_watch.watched_paths().iter().any(|p| same_dir(p, &sub_a)));

        // Pausing (hide to tray / minimize) releases all OS handles so the parent can be renamed.
        let mut tx = Tx::default();
        set_paused(&mut s, true, &mut tx);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 0);
        let moved_parent = parent.with_file_name(format!(
            "{}-moved",
            parent.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&moved_parent);
        std::fs::rename(&parent, &moved_parent).expect("rename must succeed while paused");
        std::fs::rename(&moved_parent, &parent).unwrap();

        // Resuming catches up on changes written while paused.
        std::fs::write(sub_a.join("while_paused.txt"), "p").unwrap();
        set_paused(&mut s, false, &mut tx);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);
        poll(&mut s, 5.0, &mut tx);
        assert!(s.panes[0].entry("while_paused.txt").is_some());

        // Shutdown joins the worker thread deterministically and leaves zero watches.
        assert!(s.local_watch.worker_alive());
        s.local_watch.shutdown();
        assert!(!s.local_watch.worker_alive());
        assert_eq!(s.local_watch.active_watch_count(), 0);
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn suppression_defers_reloads_during_internal_op_and_consolidates_after() {
        let dir = temp_dir("suppress");
        std::fs::write(dir.join("base.txt"), "base").unwrap();
        let mut s = started_state(&dir);
        let initial_version = s.panes[0].version;

        let guard = s.local_watch.suppress_dir(dir.clone());
        std::fs::write(dir.join("op1.txt"), "1").unwrap();
        std::fs::write(dir.join("op2.txt"), "2").unwrap();
        wait_for_events(&s, Duration::from_secs(5));

        let mut tx = Tx::default();
        let (changed_suppressed, _) = poll(&mut s, 10.0, &mut tx);
        assert!(!changed_suppressed);
        assert_eq!(s.panes[0].version, initial_version);
        let (changed_later, _) = poll(&mut s, 10.0 + MAX_DEBOUNCE_SECS + 1.0, &mut tx);
        assert!(!changed_later, "must stay suppressed until guard drops");

        // Drop guard: one consolidated debounced reload catches both files.
        drop(guard);
        let (changed_promote, _) = poll(&mut s, 12.0, &mut tx);
        assert!(!changed_promote, "deferred reload waits for debounce window");
        // Advance past MAX_DEBOUNCE_SECS so trailing write/close events cannot slide the deadline past this poll.
        let (changed_done, _) = poll(&mut s, 12.0 + MAX_DEBOUNCE_SECS + 0.05, &mut tx);
        assert!(changed_done);
        assert_eq!(s.panes[0].version, initial_version + 1);
        assert!(s.panes[0].entry("op1.txt").is_some() && s.panes[0].entry("op2.txt").is_some());

        // Self-reload suppresses echo churn when entries match what the pane already shows.
        let version_after = s.panes[0].version;
        std::fs::write(dir.join("echo.txt"), "e").unwrap();
        wait_for_events(&s, Duration::from_secs(5));
        s.panes[0].load_now(&s.mock, s.settings.show_hidden);
        let reloaded_version = s.panes[0].version;
        s.local_watch.on_self_reload(&dir);
        let (changed_echo, _) = poll(&mut s, 15.0 + DEBOUNCE_SECS, &mut tx);
        assert!(!changed_echo, "on_self_reload echo must not trigger a redundant reload");
        assert_eq!(s.panes[0].version, reloaded_version);
        assert!(reloaded_version > version_after);

        // `suspend_subtrees` releases watches and suppresses reloads until dropped.
        let (sub_guard, waiter) = s.local_watch.suspend_subtrees(vec![dir.clone()]);
        waiter.wait();
        assert_eq!(s.local_watch.active_watch_count(), 0);
        assert!(is_dir_suppressed(&s, &dir));
        drop(sub_guard);
        assert!(!is_dir_suppressed(&s, &dir));
        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reload_preserves_selection_cursor_focus_rename_and_scroll_position() {
        let dir = temp_dir("preserve");
        for i in 0..40 {
            std::fs::write(dir.join(format!("m_{i:02}.txt")), "x").unwrap();
        }
        let mut s = started_state(&dir);
        s.panes[0].view_mode = ViewMode::Details;
        s.panes[0].selected = ["m_20.txt".to_string(), "m_21.txt".to_string()].into();
        s.panes[0].cursor = Some("m_21.txt".to_string());
        s.panes[0].anchor = Some("m_20.txt".to_string());

        let mut rt = rune::Runtime::new(s, crate::ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        rt.poll = Some(app_poll);
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.focus("pane-0", false);
            tx.scroll_to_instant(crate::ui::list_key(0), 0.0, 420.0);
        });
        rt.frame(0.0);

        let vp_top = rt.presented(&crate::ui::list_key(0)).expect("viewport").0[1];
        let y_of = |rt: &rune::Runtime<State>, name: &str| {
            rt.presented(&format!("viewport-0/table/rows/r:{name}"))
                .map(|(rect, _)| rect[1] - vp_top)
        };
        let top_before = rt
            .state
            .panes[0]
            .entries
            .iter()
            .filter_map(|e| y_of(&rt, &e.id).filter(|&y| y >= 0.0).map(|y| (e.id.clone(), y)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("visible top row");

        // Externally add items sorting BEFORE and AFTER the visible viewport.
        std::fs::write(dir.join("aaa_top.txt"), "top").unwrap();
        std::fs::write(dir.join("zzz_bottom.txt"), "bot").unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut now = 1.0;
        while Instant::now() < deadline && rt.state.panes[0].entry("aaa_top.txt").is_none() {
            now += DEBOUNCE_SECS + 0.05;
            rt.frame(now);
            std::thread::sleep(Duration::from_millis(15));
        }
        rt.frame(now + 0.01);

        assert!(rt.state.panes[0].entry("aaa_top.txt").is_some());
        assert!(rt.state.panes[0].entry("zzz_bottom.txt").is_some());
        assert_eq!(
            rt.state.panes[0].selected,
            ["m_20.txt".to_string(), "m_21.txt".to_string()].into()
        );
        assert_eq!(rt.state.panes[0].cursor.as_deref(), Some("m_21.txt"));
        assert_eq!(rt.state.panes[0].anchor.as_deref(), Some("m_20.txt"));
        assert_eq!(rt.presented_focus_key(), Some("pane-0"));
        let top_after = y_of(&rt, &top_before.0).expect("anchored row still visible");
        assert!(
            (top_after - top_before.1).abs() < 2.0,
            "scroll jumped: before={}, after={top_after}",
            top_before.1
        );

        // Inline rename survives an external sibling file creation.
        let target = rt.state.panes[0].entry("m_20.txt").cloned().unwrap();
        rt.update(|s, _| {
            s.name_edit = rune::TextEdit::new("typed-name");
            s.renaming = Some((0, target));
        });
        std::fs::write(dir.join("sibling.txt"), "s").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && rt.state.panes[0].entry("sibling.txt").is_none() {
            now += DEBOUNCE_SECS + 0.05;
            rt.frame(now);
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(rt.state.renaming.as_ref().is_some_and(|(p, e)| *p == 0 && e.id == "m_20.txt"));
        assert_eq!(rt.state.name_edit.text, "typed-name");

        rt.update(|s, _| s.local_watch.shutdown());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expanded_details_folder_and_dual_pane_update_in_real_time() {
        let dir = temp_dir("dual-expand");
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("inside.txt"), "i").unwrap();

        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::Two;
        s.settings.expandable_folders = true;
        s.local_watch.start(None);
        navigate(&mut s, 0, Location::Local(dir.clone()));
        navigate(&mut s, 1, Location::Local(dir.clone()));
        let mut tx = Tx::default();
        expand::expand_node(&mut s, &mut tx, 0, "sub");
        sync(&mut s);
        s.local_watch.wait_synced();

        // Deduplicated: root watched once (not twice across both panes) + expanded `sub`.
        assert_eq!(s.local_watch.active_watch_count(), 2);

        let mut now = 10.0;
        std::fs::write(dir.join("root_new.txt"), "r").unwrap();
        wait_until_applied(&mut s, &mut now, |s| {
            s.panes[0].entry("root_new.txt").is_some() && s.panes[1].entry("root_new.txt").is_some()
        });

        std::fs::write(sub.join("sub_new.txt"), "s").unwrap();
        wait_until_applied(&mut s, &mut now, |s| {
            s.panes[0].expand.expanded.contains("sub")
                && matches!(
                    s.panes[0].expand.nodes.get("sub"),
                    Some(expand::ChildState::Ready { entries, .. }) if entries.iter().any(|e| e.name == "sub_new.txt")
                )
        });

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_paths_never_watch_and_suspend_subtrees_unblocks_parent_rename() {
        #[cfg(windows)]
        {
            assert!(!is_safe_to_watch(Path::new(r"\\server\share")));
            assert!(!is_safe_to_watch(Path::new(r"\\wsl.localhost\Ubuntu\home")));
        }
        assert!(is_same_or_under(Path::new("/a/b/c"), Path::new("/a/b")));
        assert!(!is_same_or_under(Path::new("/a/bc"), Path::new("/a/b")));
        assert!(!is_same_or_under(Path::new("/a/b"), Path::new("")));
        assert!(same_dir(Path::new("/a/b/../c"), Path::new("/a/c")));
        assert_eq!(normalize_path(Path::new("a/..")), PathBuf::from("."));
        assert_eq!(normalize_path(Path::new("a/b/../..")), PathBuf::from("."));
        #[cfg(windows)]
        assert!(same_dir(Path::new(r"\\?\C:\a\b"), Path::new(r"C:\a\b")));

        // A folder with `folder_time = None` (e.g. network mount) registers zero watches and is not covered.
        let dir = temp_dir("untimed");
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        s.local_watch.start(None);
        navigate(&mut s, 0, Location::Local(dir.clone()));
        s.panes[0].folder_time = None;
        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 0);
        assert!(!s.local_watch.covers_dir(&dir));
        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);

        // A directory deleted and recreated at the same path re-arms after `poll` + `sync`.
        let replaced = temp_dir("recreate");
        let mut s = started_state(&replaced);
        assert_eq!(s.local_watch.active_watch_count(), 1);
        std::fs::remove_dir_all(&replaced).unwrap();
        std::fs::create_dir_all(&replaced).unwrap();
        std::fs::write(replaced.join("fresh.txt"), "f").unwrap();
        let mut now = 100.0;
        wait_until_applied(&mut s, &mut now, |s| s.panes[0].entry("fresh.txt").is_some());
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1, "recreated directory must be re-armed");
        assert!(s.local_watch.covers_dir(&replaced));
        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&replaced);

        // `suspend_subtrees` + `wait()` releases an active child watch so parent rename succeeds.
        let parent = temp_dir("suspend");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let mut s = started_state(&child);
        assert_eq!(s.local_watch.active_watch_count(), 1);

        let (guard, waiter) = s.local_watch.suspend_subtrees(vec![parent.clone()]);
        waiter.wait();
        assert_eq!(s.local_watch.active_watch_count(), 0);

        let renamed = parent.with_file_name(format!(
            "{}-renamed",
            parent.file_name().unwrap().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&renamed);
        std::fs::rename(&parent, &renamed).expect("parent rename must succeed once suspended");
        std::fs::rename(&renamed, &parent).unwrap();
        drop(guard);

        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn force_rearm_unwatches_exact_key_and_reset_loop_is_capped() {
        let parent = temp_dir("rearm-cap");
        let sub_a = parent.join("sub_a");
        let sub_b = parent.join("sub_b");
        std::fs::create_dir_all(&sub_a).unwrap();
        std::fs::create_dir_all(&sub_b).unwrap();

        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::Two;
        s.local_watch.start(None);
        navigate(&mut s, 0, Location::Local(sub_a.clone()));
        navigate(&mut s, 1, Location::Local(sub_b.clone()));
        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 2);

        // Passing different ASCII casing on Windows must still unwatch the exact key stored in `armed`.
        let rearm_path = if crate::ops::IGNORES_CASE {
            parent.join("SUB_A")
        } else {
            sub_a.clone()
        };
        s.local_watch.clear_failed_many(&[rearm_path]);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);
        let moved_a = parent.join("sub_a_moved");
        std::fs::rename(&sub_a, &moved_a).expect("case-different ForceRearm must release OS handle");
        std::fs::rename(&moved_a, &sub_a).unwrap();

        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 2);

        // Automatic resets are capped at MAX_AUTO_RESETS before falling back to 1 Hz polling.
        let mut tx = Tx::default();
        for _ in 0..MAX_AUTO_RESETS {
            lock(&s.local_watch.pending).needs_reset = true;
            poll(&mut s, 50.0, &mut tx);
            s.local_watch.wait_synced();
            assert_eq!(s.local_watch.active_watch_count(), 2);
            assert!(s.local_watch.covers_dir(&sub_a));
        }
        lock(&s.local_watch.pending).needs_reset = true;
        poll(&mut s, 51.0, &mut tx);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 0);
        assert!(!s.local_watch.covers_dir(&sub_a));

        // Manual refresh (`clear_failed_many`) resets the counter and re-arms both watches.
        s.local_watch.clear_failed_many(&[sub_a.clone(), sub_b.clone()]);
        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 2);

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn suspend_subtrees_catches_up_quad_pane_on_rearm() {
        let parent = temp_dir("suspend-catchup");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("before.txt"), "b").unwrap();

        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::Four;
        s.local_watch.start(None);
        navigate(&mut s, 2, Location::Local(child.clone()));
        sync(&mut s);
        s.local_watch.wait_synced();
        assert!(s.local_watch.covers_dir(&child));

        let (guard, waiter) = s.local_watch.suspend_subtrees(vec![parent.clone()]);
        waiter.wait();
        assert!(!s.local_watch.covers_dir(&child));
        std::fs::write(child.join("during.txt"), "d").unwrap();
        drop(guard);

        let mut now = 10.0;
        let mut tx = Tx::default();
        poll(&mut s, now, &mut tx);
        s.local_watch.wait_synced();
        now += DEBOUNCE_SECS + 0.05;
        poll(&mut s, now, &mut tx);
        assert!(
            s.panes[2].entry("during.txt").is_some(),
            "pane 2 must catch up after suspend_subtrees re-arms"
        );

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn suspend_subtrees_catches_up_after_pause_resume() {
        let parent = temp_dir("suspend-pause-resume");
        let child = parent.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("before.txt"), "b").unwrap();

        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::Four;
        s.local_watch.start(None);
        navigate(&mut s, 2, Location::Local(child.clone()));
        sync(&mut s);
        s.local_watch.wait_synced();
        assert!(s.local_watch.covers_dir(&child));

        // Case 1: pause and resume while a suspend_subtrees guard started before pause is still held.
        let mut now = 10.0;
        let mut tx = Tx::default();
        let (guard, waiter) = s.local_watch.suspend_subtrees(vec![parent.clone()]);
        waiter.wait();
        assert!(!s.local_watch.covers_dir(&child));
        set_paused(&mut s, true, &mut tx);
        std::fs::write(child.join("during.txt"), "d").unwrap();
        set_paused(&mut s, false, &mut tx);
        poll(&mut s, now, &mut tx);
        assert!(s.panes[2].entry("during.txt").is_none());
        drop(guard);

        now += 1.0;
        poll(&mut s, now, &mut tx);
        s.local_watch.wait_synced();
        now += MAX_DEBOUNCE_SECS + 0.05;
        poll(&mut s, now, &mut tx);
        assert!(s.local_watch.covers_dir(&child));
        assert!(
            s.panes[2].entry("during.txt").is_some(),
            "pane 2 must catch up when suspend_subtrees re-arms after pause/resume"
        );

        // Case 2: suspend_subtrees started while paused, resumed while guard is still held.
        set_paused(&mut s, true, &mut tx);
        let (guard, waiter) = s.local_watch.suspend_subtrees(vec![parent.clone()]);
        waiter.wait();
        std::fs::write(child.join("during_paused.txt"), "p").unwrap();
        set_paused(&mut s, false, &mut tx);
        now += 1.0;
        poll(&mut s, now, &mut tx);
        assert!(s.panes[2].entry("during_paused.txt").is_none());
        drop(guard);

        now += 1.0;
        poll(&mut s, now, &mut tx);
        s.local_watch.wait_synced();
        now += MAX_DEBOUNCE_SECS + 0.05;
        poll(&mut s, now, &mut tx);
        assert!(s.local_watch.covers_dir(&child));
        assert!(
            s.panes[2].entry("during_paused.txt").is_some(),
            "pane 2 must catch up when suspend_subtrees started while paused later re-arms"
        );

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn hidden_tab_and_layout_restore_catch_up_expanded_details_and_miller() {
        let root = temp_dir("hidden-catchup");
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("old.txt"), "1").unwrap();

        // Tab 0 on pane 0 watches `root` and expands `sub`.
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        s.settings.expandable_folders = true;
        s.local_watch.start(None);
        navigate(&mut s, 0, Location::Local(root.clone()));
        let mut tx = Tx::default();
        expand::expand_node(&mut s, &mut tx, 0, "sub");
        sync(&mut s);
        s.local_watch.wait_synced();

        // Switch pane 0 to a Mock tab (stashing the Details tab), edit `sub`, then return.
        // Pane 1 also shows `sub` so `covers_dir(&sub)` is already true (proving skip_covered=false).
        tabs::open_new_tab(&mut s, 0, Location::Mock(Vec::new()));
        // Backdate the stashed node's mtime so the test does not depend on filesystem tick speed.
        if let Some(slot) = s.tabs[0].items.get_mut(0)
            && let Some(pane) = slot.pane.as_mut()
            && let Some(expand::ChildState::Ready { folder_time, .. }) = pane.expand.nodes.get_mut("sub")
        {
            *folder_time = Some(std::time::UNIX_EPOCH);
        }
        std::fs::write(sub.join("new_while_hidden.txt"), "2").unwrap();
        tabs::select_tab(&mut s, 0, 0);
        assert!(
            matches!(
                s.panes[0].expand.nodes.get("sub"),
                Some(expand::ChildState::Ready { entries, .. })
                    if entries.iter().any(|e| e.name == "new_while_hidden.txt")
            ),
            "returning to hidden tab must catch up expanded Details subfolder"
        );

        // Restoring pane 1 via set_pane_layout catches up its expanded Details subfolder.
        s.settings.pane_layout = settings::PaneLayout::Two;
        navigate(&mut s, 1, Location::Local(root.clone()));
        expand::expand_node(&mut s, &mut tx, 1, "sub");
        s.settings.pane_layout = settings::PaneLayout::One;
        if let Some(expand::ChildState::Ready { folder_time, .. }) = s.panes[1].expand.nodes.get_mut("sub") {
            *folder_time = Some(std::time::UNIX_EPOCH);
        }
        std::fs::write(sub.join("new_while_pane_hidden.txt"), "3").unwrap();
        crate::pane::set_pane_layout(&mut s, settings::PaneLayout::Two);
        assert!(
            matches!(
                s.panes[1].expand.nodes.get("sub"),
                Some(expand::ChildState::Ready { entries, .. })
                    if entries.iter().any(|e| e.name == "new_while_pane_hidden.txt")
            ),
            "restoring hidden pane must catch up expanded Details subfolder"
        );

        // Hidden tab in Miller split view catches up stale non-root column.
        tabs::open_new_tab(&mut s, 0, Location::Local(root.clone()));
        assert!(miller::open_side_column_from_unsplit(&mut s, &mut tx, 0, "sub"));
        assert_eq!(s.panes[0].miller.cols.len(), 2);
        let tab_idx = s.tabs[0].active.unwrap();
        tabs::select_tab(&mut s, 0, 0);
        if let Some(pane) = s.tabs[0].items[tab_idx].pane.as_mut() {
            pane.miller.cols[1].folder_time = Some(std::time::UNIX_EPOCH);
        }
        std::fs::write(sub.join("new_miller.txt"), "4").unwrap();
        tabs::select_tab(&mut s, 0, tab_idx);
        assert!(
            s.panes[0].miller.cols[1].entries.iter().any(|e| e.name == "new_miller.txt"),
            "returning to hidden Miller tab must catch up stale non-root column"
        );

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn picker_pane_reload_defers_to_poll_picker_window() {
        let dir = temp_dir("picker-defer");
        std::fs::write(dir.join("seed.txt"), "s").unwrap();
        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        s.local_watch.start(None);
        s.picker_shown = true;
        navigate(&mut s, PICKER_PANE, Location::Local(dir.clone()));
        s.panes[PICKER_PANE].scroll_anchors = vec![rune::ScrollAnchor {
            key: "seed.txt".to_string(),
            local_offset: 12.0,
        }];
        sync(&mut s);
        s.local_watch.wait_synced();

        std::fs::write(dir.join("picked.txt"), "p").unwrap();
        wait_for_events(&s, Duration::from_secs(5));
        let mut main_tx = Tx::default();
        poll(&mut s, 10.0, &mut main_tx);
        // Advance past MAX_DEBOUNCE_SECS so a trailing write/close event cannot slide the deadline past this poll.
        let (_, picker_changed) = poll(&mut s, 10.0 + MAX_DEBOUNCE_SECS + 0.05, &mut main_tx);
        assert!(picker_changed, "poll must signal picker window when PICKER_PANE dir changes");
        assert!(
            s.panes[PICKER_PANE].entry("picked.txt").is_none(),
            "main poll must not reload PICKER_PANE directly with main window Tx"
        );
        assert_eq!(s.panes[PICKER_PANE].scroll_anchors.len(), 1);

        let mut picker_tx = Tx::default();
        assert!(poll_picker(&mut s, &mut picker_tx));
        assert!(s.panes[PICKER_PANE].entry("picked.txt").is_some());

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn programmatic_refresh_keeps_watch_and_backoff_while_manual_rearms() {
        let dir = temp_dir("prog-refresh");
        let mut s = started_state(&dir);
        assert_eq!(s.local_watch.active_watch_count(), 1);
        s.local_watch.reset_attempts = MAX_AUTO_RESETS;

        crate::refresh(&mut s, 0);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);
        assert_eq!(
            s.local_watch.reset_attempts, MAX_AUTO_RESETS,
            "programmatic refresh must not reset MAX_AUTO_RESETS backoff"
        );

        crate::pane::refresh_manual(&mut s, 0);
        s.local_watch.wait_synced();
        assert_eq!(
            s.local_watch.reset_attempts, 0,
            "manual refresh must reset MAX_AUTO_RESETS backoff"
        );
        sync(&mut s);
        s.local_watch.wait_synced();
        assert_eq!(s.local_watch.active_watch_count(), 1);

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_comparing_does_not_suppress_and_dead_worker_falls_back() {
        let dir = temp_dir("compare-dead");
        let mut s = started_state(&dir);
        s.sync.phase = crate::sync::SyncPhase::Comparing;
        s.sync.pairs = vec![crate::sync::FolderPair {
            id: 1,
            left: Some(crate::sync::SyncLocation::Local(dir.clone())),
            right: None,
        }];
        assert!(
            !is_dir_suppressed(&s, &dir),
            "read-only SyncPhase::Comparing must not suppress watching"
        );

        // Dropping AliveGuard simulates unexpected worker death/panic.
        assert!(s.local_watch.covers_dir(&dir));
        drop(AliveGuard {
            alive: Arc::clone(&s.local_watch.worker_alive),
            shared: Arc::clone(&s.local_watch.shared),
            waker: None,
        });
        assert!(!s.local_watch.worker_alive());
        assert_eq!(s.local_watch.active_watch_count(), 0);
        assert!(!s.local_watch.covers_dir(&dir));

        #[cfg(windows)]
        {
            assert!(is_safe_to_watch(&dir));
            assert!(!is_safe_to_watch(&dir.join("missing-subdir")));
        }

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_created_between_read_and_watch_arm_shows_up_on_catchup() {
        let dir = temp_dir("arm-gap");
        std::fs::write(dir.join("seed.txt"), "seed").unwrap();

        let mut s = init();
        s.settings.pane_layout = settings::PaneLayout::One;
        navigate(&mut s, 0, Location::Local(dir.clone()));
        assert!(s.panes[0].entry("seed.txt").is_some());
        assert!(s.panes[0].entry("late.txt").is_none());

        // Advance past filesystem timestamp granularity and create `late.txt` before watching starts.
        let before = model::folder_time(&dir);
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(20));
            std::fs::write(dir.join("late.txt"), "late").unwrap();
            if model::folder_time(&dir) != before {
                break;
            }
        }
        assert_ne!(model::folder_time(&dir), before, "folder_time must move when late.txt is created");

        // Now start and arm the watcher (simulating the gap after read_local finished).
        s.local_watch.start(None);
        sync(&mut s);
        s.local_watch.wait_synced();
        assert!(s.local_watch.covers_dir(&dir));

        let mut tx = Tx::default();
        let (changed, _) = poll(&mut s, 10.0, &mut tx);
        assert!(changed, "newly armed watch must catch up stale folder_time");
        assert!(s.panes[0].entry("late.txt").is_some(), "late.txt must appear without F5");

        // Wait 10 s of 1 Hz polling checks: should remain synced with no missed entries.
        let (changed_again, _) = poll(&mut s, 20.0, &mut tx);
        assert!(!changed_again, "clean catch-up must not reload again");

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn modified_file_updates_in_place_resorts_when_needed_and_falls_back_on_delete() {
        let dir = temp_dir("inplace-mod");
        std::fs::write(dir.join("alpha.bin"), "1").unwrap();
        std::fs::write(dir.join("beta.bin"), "12345").unwrap();
        let mut s = started_state(&dir);
        s.panes[0].sort = (model::SortCol::Name, true);
        s.panes[0].sort_entries();
        s.panes[0].view_mode = ViewMode::Details;
        expand::rebuild_pane(&mut s, 0);

        // Grow alpha.bin while keeping folder_time unchanged (content write only).
        let before_ft = model::folder_time(&dir);
        std::fs::write(dir.join("alpha.bin"), "1234567890").unwrap();
        assert_eq!(model::folder_time(&dir), before_ft, "content write must not change folder mtime");

        let files: HashSet<PathBuf> = [normalize_path(&dir.join("alpha.bin"))].into_iter().collect();
        let mut tx = Tx::default();
        assert_eq!(update_pane_modified_files(&mut s, 0, &dir, &files, &mut tx), Some(true));
        assert_eq!(s.panes[0].entry("alpha.bin").unwrap().size, Some(10));
        // Details visible row updated in place too.
        assert!(s.panes[0].expand.rows.iter().any(|r| {
            matches!(r, expand::VisibleRow::Item { entry, .. } if entry.name == "alpha.bin" && entry.size == Some(10))
        }));
        // Repeating with no change is a no-op.
        assert_eq!(update_pane_modified_files(&mut s, 0, &dir, &files, &mut tx), Some(false));

        // Sort by Size ascending: alpha (10) after beta (5); growing beta past 10 re-sorts in place.
        s.panes[0].sort = (model::SortCol::Size, true);
        s.panes[0].sort_entries();
        expand::rebuild_pane(&mut s, 0);
        assert_eq!(s.panes[0].entries[0].name, "beta.bin");
        assert_eq!(s.panes[0].entries[1].name, "alpha.bin");

        std::fs::write(dir.join("beta.bin"), "123456789012345").unwrap();
        let beta_files: HashSet<PathBuf> = [normalize_path(&dir.join("beta.bin"))].into_iter().collect();
        assert_eq!(update_pane_modified_files(&mut s, 0, &dir, &beta_files, &mut tx), Some(true));
        assert_eq!(s.panes[0].entries[0].name, "alpha.bin");
        assert_eq!(s.panes[0].entries[1].name, "beta.bin");

        // Deleting a file falls back to full reload (returns None).
        std::fs::remove_file(dir.join("beta.bin")).unwrap();
        assert_eq!(update_pane_modified_files(&mut s, 0, &dir, &beta_files, &mut tx), None);
        assert!(refresh_modified_in_pane(&mut s, 0, &dir, &beta_files, &mut tx));
        assert!(s.panes[0].entry("beta.bin").is_none());

        s.local_watch.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_modified_batch_with_invalid_path_leaves_entries_intact_for_fallback_reload() {
        for round in 0..5 {
            let dir = temp_dir(&format!("inplace-rollback-{round}"));
            let names: Vec<String> = (0..8).map(|i| format!("f{i}.bin")).collect();
            for name in &names {
                std::fs::write(dir.join(name), "1").unwrap();
            }
            let mut s = started_state(&dir);
            s.panes[0].sort = (model::SortCol::Name, true);
            s.panes[0].sort_entries();
            s.panes[0].view_mode = ViewMode::Details;
            expand::rebuild_pane(&mut s, 0);

            let before_ft = model::folder_time(&dir);
            let mut files = HashSet::new();
            for name in &names {
                std::fs::write(dir.join(name), "1234567890").unwrap();
                files.insert(normalize_path(&dir.join(name)));
            }
            assert_eq!(model::folder_time(&dir), before_ft, "content writes must not change folder mtime");
            // Spurious path not on disk makes `apply_modified_in_place_inner` return `None`.
            files.insert(normalize_path(&dir.join("vanished.bin")));

            let ver_before = s.panes[0].version;
            let mut tx = Tx::default();
            assert_eq!(update_pane_modified_files(&mut s, 0, &dir, &files, &mut tx), None);
            for name in &names {
                assert_eq!(
                    s.panes[0].entry(name).unwrap().size,
                    Some(1),
                    "entries must remain unmutated when another path in the batch requires fallback"
                );
            }
            assert_eq!(s.panes[0].version, ver_before);

            assert!(refresh_modified_in_pane(&mut s, 0, &dir, &files, &mut tx));
            assert!(s.panes[0].version > ver_before);
            for name in &names {
                assert_eq!(s.panes[0].entry(name).unwrap().size, Some(10));
                assert!(s.panes[0].expand.rows.iter().any(|r| {
                    matches!(r, expand::VisibleRow::Item { entry, .. } if entry.name == *name && entry.size == Some(10))
                }));
            }

            s.local_watch.shutdown();
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
