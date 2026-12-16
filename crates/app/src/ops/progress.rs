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

    /// Marks this row skipped due to a destination conflict (leaves `bytes` untouched).
    pub fn skip(&self) {
        self.stage.store(Stage::Skipped as u8, Ordering::Relaxed);
        self.tick(true);
    }

    /// Asks it to stop: one still waiting is cancelled at once and won't start; one running
    /// stops within a chunk. It wakes at once, on this thread: a wake that cancels must check
    /// `cancelled()` first, or it recurses.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.stage.compare_exchange(Stage::Waiting as u8, Stage::Cancelled as u8, Ordering::Relaxed, Ordering::Relaxed);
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
        let ns = (self.made.elapsed().as_nanos() as u64).max(1);
        self.began_ns.store(ns, Ordering::Release);
        if immediate_wake {
            self.tick(true);
        } else {
            self.tick_pooled();
        }
        true
    }

    /// Seconds since it started running.
    pub fn running_for(&self) -> Option<f64> {
        let start = self.began_ns.load(Ordering::Acquire);
        if start == 0 {
            return None;
        }
        let now = self.made.elapsed().as_nanos() as u64;
        Some(now.saturating_sub(start) as f64 / 1e9)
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
        self.stage.store(stage as u8, Ordering::Relaxed);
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
