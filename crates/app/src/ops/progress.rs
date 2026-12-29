//! How far a transfer has got: [`Progress`], shared by the thread doing it and the window.

use super::*;

/// Where one transfer stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Waiting,
    Running,
    Done,
    Cancelled,
    Failed,
    Skipped,
}

/// Shared 100 ms wake gate for a batch of [`Progress`] rows so many concurrent rows redraw the
/// window at most ten times a second instead of waking once per row start/end.
pub struct WakeGate {
    made: Instant,
    woke: AtomicU64,
}

impl Default for WakeGate {
    fn default() -> WakeGate {
        WakeGate { made: Instant::now(), woke: AtomicU64::new(0) }
    }
}

/// Why an unfinished transfer is currently paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PauseReason {
    #[default]
    None = 0,
    Manual = 1,
    Offline = 2,
}

/// How far one item's copy, move, upload or download has got, shared by the thread doing it
/// and the window showing it.
pub struct Progress {
    /// Bytes through so far, and in all once known (`sized`).
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub sized: AtomicBool,
    /// Items (files and folders) done, and found so far: a folder's grow as it's walked.
    pub items_done: AtomicU64,
    pub items: AtomicU64,
    stage: AtomicU8,
    /// Why it failed.
    error: Mutex<String>,
    /// Nanoseconds after `made` when it started running (`0` until [`Progress::begin`]), lock-free
    /// for [`transfers::refresh`].
    began_ns: AtomicU64,
    /// Set by Cancelar: the copy stops within a chunk.
    cancel: AtomicBool,
    /// Active [`PauseReason`] (`0` = none, `1` = manual, `2` = offline).
    pause: AtomicU8,
    /// Monotonic counter bumped each time a pause starts or finishes (`finish_pause_locked`),
    /// so workers unwinding across a pause/resume still detect the transition.
    pause_epoch: AtomicU64,
    /// Wakes workers paused via [`Progress::wait_if_paused`] or cancelled/ended.
    pause_gate: (Mutex<()>, Condvar),
    /// Nanoseconds after `made` when the current pause began (`0` when not paused or not started).
    paused_since_ns: AtomicU64,
    /// Accumulated nanoseconds spent paused after [`Progress::begin`].
    paused_total_ns: AtomicU64,
    made: Instant,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Milliseconds after `made` of the last wake: the window redraws at most ten times a
    /// second, not once per 64 KB chunk.
    woke: AtomicU64,
    /// Optional batch-wide wake throttle shared by every row in one transfer batch.
    batch_woke: Option<Arc<WakeGate>>,
}

impl Progress {
    pub fn new(wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Progress {
        Progress::with_gate(wake, None)
    }

    pub fn with_gate(wake: Option<Arc<dyn Fn() + Send + Sync>>, batch_woke: Option<Arc<WakeGate>>) -> Progress {
        Progress {
            bytes: AtomicU64::new(0),
            total: AtomicU64::new(0),
            sized: AtomicBool::new(false),
            items_done: AtomicU64::new(0),
            items: AtomicU64::new(0),
            stage: AtomicU8::new(Stage::Waiting as u8),
            error: Mutex::new(String::new()),
            began_ns: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            pause: AtomicU8::new(PauseReason::None as u8),
            pause_epoch: AtomicU64::new(0),
            pause_gate: (Mutex::new(()), Condvar::new()),
            paused_since_ns: AtomicU64::new(0),
            paused_total_ns: AtomicU64::new(0),
            made: Instant::now(),
            wake,
            woke: AtomicU64::new(0),
            batch_woke,
        }
    }

    pub fn has_wake(&self) -> bool {
        self.wake.is_some()
    }

    fn tick(&self, now: bool) {
        let Some(wake) = &self.wake else { return };
        let (origin, woke) = match &self.batch_woke {
            Some(gate) => (gate.made, &gate.woke),
            None => (self.made, &self.woke),
        };
        let at = origin.elapsed().as_millis() as u64;
        let last = woke.load(Ordering::Relaxed);
        if (now || at >= last + 100) && woke.compare_exchange(last, at, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            wake();
        }
    }

    /// Throttled wake for pooled `begin`/`end`: fires immediately on the very first transition
    /// (`last == 0`) and then at most once every 100 ms across the batch.
    fn tick_pooled(&self) {
        let Some(wake) = &self.wake else { return };
        let (origin, woke) = match &self.batch_woke {
            Some(gate) => (gate.made, &gate.woke),
            None => (self.made, &self.woke),
        };
        let at = origin.elapsed().as_millis() as u64;
        let last = woke.load(Ordering::Relaxed);
        let next = at.max(1);
        if (last == 0 || at >= last + 100) && woke.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            wake();
        }
    }

    /// Wakes the window immediately regardless of the 100 ms throttle (e.g. once a pooled batch
    /// finishes so the final row states always paint).
    pub fn wake_now(&self) {
        self.tick(true);
    }

    pub fn stage(&self) -> Stage {
        match self.stage.load(Ordering::Relaxed) {
            0 => Stage::Waiting,
            1 => Stage::Running,
            2 => Stage::Done,
            3 => Stage::Cancelled,
            5 => Stage::Skipped,
            _ => Stage::Failed,
        }
    }

    /// Whether it has ended, however.
    pub fn over(&self) -> bool {
        !matches!(self.stage(), Stage::Waiting | Stage::Running)
    }

    pub fn error(&self) -> String {
        self.error.lock().map(|e| e.clone()).unwrap_or_default()
    }

    /// Why it failed, without what was being done to which item: the queue's row already
    /// names it. `Enviar "foto.jpg": HTTP 403: …` reads `HTTP 403: …`.
    pub fn reason(&self) -> String {
        reason(&self.error()).to_string()
    }

    fn now_ns(&self) -> u64 {
        (self.made.elapsed().as_nanos() as u64).max(1)
    }

    fn finish_pause_locked(&self) {
        self.pause_epoch.fetch_add(1, Ordering::Release);
        self.pause.store(PauseReason::None as u8, Ordering::Release);
        let since = self.paused_since_ns.swap(0, Ordering::AcqRel);
        if since != 0 {
            let elapsed = self.now_ns().saturating_sub(since);
            self.paused_total_ns.fetch_add(elapsed, Ordering::Relaxed);
        }
    }

    /// Current pause state for this transfer.
    pub fn pause_reason(&self) -> PauseReason {
        match self.pause.load(Ordering::Acquire) {
            1 => PauseReason::Manual,
            2 => PauseReason::Offline,
            _ => PauseReason::None,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.pause_reason() != PauseReason::None
    }

    /// Monotonic counter incremented when this transfer enters or leaves a pause state.
    pub fn pause_epoch(&self) -> u64 {
        self.pause_epoch.load(Ordering::Acquire)
    }

    /// Pauses this transfer manually (also upgrades an [`PauseReason::Offline`] pause so
    /// reconnecting will not auto-resume it). Returns `true` if the state changed.
    pub fn pause_manual(&self) -> bool {
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        if self.over() || self.cancelled() || self.pause_reason() == PauseReason::Manual {
            return false;
        }
        self.pause_epoch.fetch_add(1, Ordering::Release);
        self.pause.store(PauseReason::Manual as u8, Ordering::Release);
        if self.began_ns.load(Ordering::Acquire) != 0 && self.paused_since_ns.load(Ordering::Relaxed) == 0 {
            self.paused_since_ns.store(self.now_ns(), Ordering::Relaxed);
        }
        drop(g);
        self.tick(true);
        true
    }

    /// Pauses this transfer because the network went offline. Does not override an existing
    /// manual pause. Returns `true` if the state changed.
    pub fn pause_offline(&self) -> bool {
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        if self.over() || self.cancelled() || self.pause_reason() != PauseReason::None {
            return false;
        }
        self.pause_epoch.fetch_add(1, Ordering::Release);
        self.pause.store(PauseReason::Offline as u8, Ordering::Release);
        if self.began_ns.load(Ordering::Acquire) != 0 && self.paused_since_ns.load(Ordering::Relaxed) == 0 {
            self.paused_since_ns.store(self.now_ns(), Ordering::Relaxed);
        }
        drop(g);
        self.tick(true);
        true
    }

    /// Resumes a transfer paused manually or offline. Returns `true` if it was paused.
    pub fn resume_manual(&self) -> bool {
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        if self.pause_reason() == PauseReason::None {
            return false;
        }
        self.finish_pause_locked();
        self.pause_gate.1.notify_all();
        drop(g);
        self.tick(true);
        true
    }

    /// Resumes only a transfer paused because the network went offline (never a manual pause).
    /// Returns `true` if it was resumed.
    pub fn resume_offline(&self) -> bool {
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        if self.pause_reason() != PauseReason::Offline {
            return false;
        }
        self.finish_pause_locked();
        self.pause_gate.1.notify_all();
        drop(g);
        self.tick(true);
        true
    }

    /// Blocks while paused until resumed, cancelled, or finished. Returns `false` if cancelled.
    pub fn wait_if_paused(&self) -> bool {
        if self.cancelled() {
            return false;
        }
        if !self.is_paused() {
            return true;
        }
        let mut g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        while self.pause_reason() != PauseReason::None && !self.cancelled() && !self.over() {
            g = self.pause_gate.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        !self.cancelled()
    }

    /// Like [`Progress::wait_if_paused`], also returning `false` promptly when `stop()` turns
    /// `true` (e.g. a sibling error flag).
    pub fn wait_if_paused_unless(&self, stop: impl Fn() -> bool) -> bool {
        if self.cancelled() || stop() {
            return false;
        }
        if !self.is_paused() {
            return true;
        }
        let mut g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        while self.pause_reason() != PauseReason::None && !self.cancelled() && !self.over() && !stop() {
            g = self.pause_gate.1.wait_timeout(g, std::time::Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
        !self.cancelled() && !stop()
    }

    /// Runs `f`, waiting and retrying when it fails while this transfer is paused or crossed a
    /// pause transition (manual or offline). Never hides a real error when unpaused.
    pub fn run_offline_resilient<T>(&self, mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
        loop {
            if !self.wait_if_paused() {
                return Err(CANCELLED.into());
            }
            let epoch = self.pause_epoch();
            match f() {
                Ok(v) => return Ok(v),
                Err(_) if self.cancelled() => return Err(CANCELLED.into()),
                Err(_) if self.is_paused() || self.pause_epoch() != epoch => continue,
                Err(e) => return Err(e),
            }
        }
    }

    /// Marks this row skipped due to a destination conflict (leaves `bytes` untouched).
    pub fn skip(&self) {
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        self.finish_pause_locked();
        self.stage.store(Stage::Skipped as u8, Ordering::Relaxed);
        self.pause_gate.1.notify_all();
        drop(g);
        self.tick(true);
    }

    /// Asks it to stop: one still waiting is cancelled at once and won't start; one running
    /// stops within a chunk. It wakes at once, on this thread: a wake that cancels must check
    /// `cancelled()` first, or it recurses.
    pub fn cancel(&self) {
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        self.cancel.store(true, Ordering::Release);
        self.finish_pause_locked();
        let _ = self.stage.compare_exchange(Stage::Waiting as u8, Stage::Cancelled as u8, Ordering::Relaxed, Ordering::Relaxed);
        self.pause_gate.1.notify_all();
        drop(g);
        self.tick(true);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Its size, once worked out.
    pub fn size(&self, bytes: u64) {
        self.total.store(bytes, Ordering::Relaxed);
        self.sized.store(true, Ordering::Relaxed);
        self.tick(false);
    }

    /// Takes `bytes` off its size: part of it left out (an upload's skipped files).
    pub fn unsize(&self, bytes: u64) {
        let _ = self.total.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| Some(t.saturating_sub(bytes)));
        self.tick(false);
    }

    /// Starts it running, unless it was cancelled while waiting.
    pub fn begin(&self) -> bool {
        self.begin_inner(true)
    }

    /// Like [`Progress::begin`], sharing the batch's 100 ms wake throttle so bulk pools don't
    /// trigger thousands of full UI rebuilds.
    pub fn begin_pooled(&self) -> bool {
        self.begin_inner(false)
    }

    fn begin_inner(&self, immediate_wake: bool) -> bool {
        if self.stage.compare_exchange(Stage::Waiting as u8, Stage::Running as u8, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return false;
        }
        let ns = self.now_ns();
        {
            let _g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
            self.began_ns.store(ns, Ordering::Release);
            if self.pause_reason() != PauseReason::None && self.paused_since_ns.load(Ordering::Relaxed) == 0 {
                self.paused_since_ns.store(ns, Ordering::Relaxed);
            }
        }
        if immediate_wake {
            self.tick(true);
        } else {
            self.tick_pooled();
        }
        true
    }

    /// Seconds since it started running, excluding time spent paused.
    pub fn running_for(&self) -> Option<f64> {
        let start = self.began_ns.load(Ordering::Acquire);
        if start == 0 {
            return None;
        }
        let _g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = self.now_ns();
        let total_paused = self.paused_total_ns.load(Ordering::Relaxed);
        let active_pause = match self.paused_since_ns.load(Ordering::Relaxed) {
            0 => 0,
            since => now.saturating_sub(since),
        };
        let effective = now.saturating_sub(start).saturating_sub(total_paused).saturating_sub(active_pause);
        Some(effective as f64 / 1e9)
    }

    /// How it ended: done (its bar full), cancelled, or failed with why.
    pub fn end(&self, result: Result<(), String>) {
        self.end_inner(result, true);
    }

    /// Like [`Progress::end`], sharing the batch's 100 ms wake throttle; callers wake once when
    /// the whole pool finishes.
    pub fn end_pooled(&self, result: Result<(), String>) {
        self.end_inner(result, false);
    }

    fn end_inner(&self, result: Result<(), String>, immediate_wake: bool) {
        let stage = match result {
            Ok(()) => {
                self.bytes.store(self.total.load(Ordering::Relaxed), Ordering::Relaxed);
                Stage::Done
            }
            Err(e) if e == CANCELLED || self.cancelled() => Stage::Cancelled,
            Err(e) => {
                if let Ok(mut m) = self.error.lock() {
                    *m = e;
                }
                Stage::Failed
            }
        };
        let g = self.pause_gate.0.lock().unwrap_or_else(|e| e.into_inner());
        self.finish_pause_locked();
        self.stage.store(stage as u8, Ordering::Relaxed);
        self.pause_gate.1.notify_all();
        drop(g);
        if immediate_wake {
            self.tick(true);
        } else {
            self.tick_pooled();
        }
    }

    /// Takes back bytes reported for data that has to go again (an upload resumed from
    /// further back).
    pub fn sub_bytes(&self, n: u64) {
        let _ = self.bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(n)));
        self.tick(false);
    }

    /// More items found to do.
    pub fn add_items(&self, n: u64) {
        self.items.fetch_add(n, Ordering::Relaxed);
        self.tick(false);
    }

    pub fn item_done(&self) {
        self.items_done.fetch_add(1, Ordering::Relaxed);
        self.tick(false);
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
        self.tick(false);
    }

    /// A transfer that had reached `*reached` bytes says it's at `now`: what's new is added,
    /// and a count that goes back (a part sent again) adds nothing until it passes `*reached`
    /// again, so the bar neither wraps around nor counts the part twice.
    pub fn reached(&self, reached: &mut u64, now: u64) {
        self.add_bytes(now.saturating_sub(*reached));
        *reached = (*reached).max(now);
    }
}
