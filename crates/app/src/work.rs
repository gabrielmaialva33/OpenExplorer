//! A list of work that workers share and add to as they go: a folder's contents join the list
//! once the folder is read, so files start moving from the first seconds instead of after the
//! whole tree is walked.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// The shared list of work, and how many workers are busy (more work may still come from them).
pub struct Queue<W> {
    state: Mutex<(VecDeque<W>, usize)>,
    ready: Condvar,
}

impl<W> Queue<W> {
    pub fn new(first: impl IntoIterator<Item = W>) -> Queue<W> {
        Queue { state: Mutex::new((first.into_iter().collect(), 0)), ready: Condvar::new() }
    }

    /// The next piece of work, waiting while busy workers may still add some; `None` when all
    /// is done. Hold the returned [`Finished`] until the piece is done.
    pub fn next(&self) -> Option<(W, Finished<'_, W>)> {
        let mut s = self.state.lock().unwrap();
        loop {
            if let Some(w) = s.0.pop_front() {
                s.1 += 1;
                return Some((w, Finished(self)));
            }
            if s.1 == 0 {
                return None;
            }
            s = self.ready.wait(s).unwrap();
        }
    }

    /// Up to `max` more queued pieces that `want` picks, taken for a worker to do along with the
    /// piece it holds (and finished with it).
    pub fn take(&self, max: usize, want: impl Fn(&W) -> bool) -> Vec<W> {
        let mut s = self.state.lock().unwrap();
        let mut out = Vec::new();
        let mut i = 0;
        while i < s.0.len() && out.len() < max {
            if want(&s.0[i]) {
                out.extend(s.0.remove(i));
            } else {
                i += 1;
            }
        }
        out
    }

    pub fn add(&self, work: impl IntoIterator<Item = W>) {
        self.state.lock().unwrap().0.extend(work);
        self.ready.notify_all();
    }

    fn finished_one(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.1 -= 1;
        }
        self.ready.notify_all();
    }
}

/// Marks a worker's piece of work finished however it ends, a panic included, so the other
/// workers don't wait forever for work it would have added.
pub struct Finished<'a, W>(&'a Queue<W>);

impl<W> Drop for Finished<'_, W> {
    fn drop(&mut self) {
        self.0.finished_one();
    }
}

struct SlotsState {
    in_use: usize,
    limit: usize,
    next_id: u64,
    dispatching: VecDeque<u64>,
    paused: HashMap<u64, usize>,
}

impl SlotsState {
    fn is_front(&self, id: u64) -> bool {
        self.dispatching.iter().find(|&&other| !self.paused.contains_key(&other)).is_none_or(|&front| front >= id)
    }
}

/// A shared limit on how many transfers run at the same time across all batches (uploads or
/// downloads), so starting a second batch while one is under way still honours the cap in
/// Opções instead of multiplying it. Batches holding a [`SlotTicket`] are served in FIFO order
/// until the front batch has no more undispatched work, after which later batches may use idle
/// slots.
pub struct Slots {
    state: Mutex<SlotsState>,
    ready: Condvar,
}

impl Slots {
    pub fn new(limit: usize) -> Slots {
        Slots {
            state: Mutex::new(SlotsState {
                in_use: 0,
                limit: limit.max(1),
                next_id: 0,
                dispatching: VecDeque::new(),
                paused: HashMap::new(),
            }),
            ready: Condvar::new(),
        }
    }

    /// Updates the cap (from Opções). Raising it wakes waiting workers at once; lowering it
    /// lets those already running finish before more start.
    pub fn set_limit(&self, limit: usize) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.limit = limit.max(1);
        self.ready.notify_all();
    }

    /// Registers a new batch at the back of the FIFO queue.
    pub fn register(self: &Arc<Slots>) -> SlotTicket {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let id = s.next_id;
        s.next_id += 1;
        s.dispatching.push_back(id);
        SlotTicket {
            slots: self.clone(),
            id,
            drained: AtomicBool::new(false),
        }
    }

    /// Waits until a slot is free and takes it. Drop the returned [`Slot`] when the work ends.
    #[cfg(test)]
    pub fn acquire(&self) -> Slot<'_> {
        self.acquire_unless(|| false).expect("a wait that never gives up")
    }

    /// [`Self::acquire`], giving up (`None`) once `stop` says the work needs no slot any more: a
    /// batch cancelled while it waits behind another ends at once, not when that one frees a
    /// slot. `stop` is asked about every tenth of a second while it waits.
    #[cfg(test)]
    pub fn acquire_unless(&self, stop: impl Fn() -> bool) -> Option<Slot<'_>> {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop() {
                return None;
            }
            if s.dispatching.iter().all(|id| s.paused.contains_key(id)) && s.in_use < s.limit {
                s.in_use += 1;
                return Some(Slot(self));
            }
            s = self.ready.wait_timeout(s, std::time::Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn release(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.in_use -= 1;
        self.ready.notify_all();
    }
}

/// A batch's FIFO position in [`Slots`]. Dropping it marks the batch drained so waiting batches
/// are never blocked indefinitely.
pub struct SlotTicket {
    slots: Arc<Slots>,
    id: u64,
    drained: AtomicBool,
}

impl SlotTicket {
    /// Waits until this ticket reaches the front of the FIFO dispatching queue (or `stop`
    /// returns `true`, in which case this returns `false`).
    pub fn wait_turn(&self, stop: impl Fn() -> bool) -> bool {
        let mut s = self.slots.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop() {
                drop(s);
                self.drained();
                return false;
            }
            if s.is_front(self.id) {
                return true;
            }
            s = self.slots.ready.wait_timeout(s, std::time::Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Waits until this ticket is at the front and a slot is free, returning `None` if `stop`
    /// becomes `true` while waiting.
    pub fn acquire_unless(&self, stop: impl Fn() -> bool) -> Option<Slot<'_>> {
        let mut s = self.slots.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if stop() {
                return None;
            }
            if s.is_front(self.id) && s.in_use < s.limit {
                s.in_use += 1;
                return Some(Slot(&self.slots));
            }
            s = self.slots.ready.wait_timeout(s, std::time::Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Temporarily yields (or restores) this ticket's FIFO priority while waiting on pause so
    /// unrelated unpaused batches can use idle slots. Refcounted so overlapping workers on the
    /// same ticket keep yielding until the last one resumes.
    pub fn set_paused(&self, paused: bool) {
        let mut s = self.slots.state.lock().unwrap_or_else(|e| e.into_inner());
        let changed = if paused {
            if !s.dispatching.contains(&self.id) {
                return;
            }
            let count = s.paused.entry(self.id).or_insert(0);
            *count += 1;
            *count == 1
        } else if let Some(count) = s.paused.get_mut(&self.id) {
            if *count <= 1 {
                s.paused.remove(&self.id);
                true
            } else {
                *count -= 1;
                false
            }
        } else {
            false
        };
        if changed {
            self.slots.ready.notify_all();
        }
    }

    /// Yields this ticket's FIFO priority until the returned guard drops.
    pub fn pause_yield(&self) -> PauseYield<'_> {
        self.set_paused(true);
        PauseYield(self)
    }

    /// Waits until `progress` is unpaused and a slot is available, yielding FIFO priority while
    /// paused. Returns `None` if `stop()` becomes `true`.
    pub fn acquire_or_wait<'a>(&'a self, progress: &crate::ops::Progress, stop: impl Fn() -> bool) -> Option<Slot<'a>> {
        loop {
            if stop() {
                return None;
            }
            if progress.is_paused() {
                let _yield = self.pause_yield();
                if !progress.wait_if_paused() {
                    return None;
                }
                continue;
            }
            let hit_stop = std::cell::Cell::new(false);
            let slot = self.acquire_unless(|| {
                if stop() {
                    hit_stop.set(true);
                    true
                } else {
                    progress.is_paused()
                }
            });
            if slot.is_some() {
                return slot;
            }
            if hit_stop.get() {
                return None;
            }
        }
    }

    /// Marks this batch as having no more undispatched work so later batches can use idle slots.
    pub fn drained(&self) {
        if !self.drained.swap(true, Ordering::AcqRel) {
            let mut s = self.slots.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = s.dispatching.iter().position(|&id| id == self.id) {
                s.dispatching.remove(pos);
            }
            s.paused.remove(&self.id);
            self.slots.ready.notify_all();
        }
    }
}

/// RAII guard returned by [`SlotTicket::pause_yield`] that restores FIFO priority on drop.
pub struct PauseYield<'a>(&'a SlotTicket);

impl Drop for PauseYield<'_> {
    fn drop(&mut self) {
        self.0.set_paused(false);
    }
}

impl Drop for SlotTicket {
    fn drop(&mut self) {
        self.drained();
    }
}

/// Separate single-job FIFO lanes for non-upload/download transfer operations.
#[derive(Clone)]
pub struct Lanes {
    pub local: Arc<Slots>,
    pub drive: Arc<Slots>,
    pub server: Arc<Slots>,
    pub relay: Arc<Slots>,
}

impl Default for Lanes {
    fn default() -> Lanes {
        Lanes {
            local: Arc::new(Slots::new(1)),
            drive: Arc::new(Slots::new(1)),
            server: Arc::new(Slots::new(1)),
            relay: Arc::new(Slots::new(1)),
        }
    }
}

/// Releases a slot taken from [`Slots`] however the work ends, a panic included.
pub struct Slot<'a>(&'a Slots);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A worker takes the queued pieces it can do along with its own, in order, as many as it
    /// asks, and the others stay.
    #[test]
    fn taking_more_leaves_the_rest_in_order() {
        let queue = Queue::new([1, 2, 3, 4, 5, 6]);
        let (first, done) = queue.next().unwrap();
        assert_eq!(first, 1);
        assert_eq!(queue.take(2, |n| n % 2 == 0), vec![2, 4]);
        drop(done);
        let rest: Vec<i32> = std::iter::from_fn(|| queue.next().map(|(n, _)| n)).collect();
        assert_eq!(rest, vec![3, 5, 6]);
    }

    /// Workers keep going while a busy one may still add work, and all stop once nothing is
    /// queued or running: every piece, nested ones included, is taken exactly once.
    #[test]
    fn the_queue_ends_only_when_all_work_is_done() {
        // A piece is its depth: 0 adds three 1s and five 2s, each 1 adds five 2s.
        let queue = Queue::new([0u8]);
        let taken = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while let Some((depth, _finished)) = queue.next() {
                        taken.fetch_add(1, Ordering::Relaxed);
                        if depth < 2 {
                            // A pause first, so the other workers find the list empty while
                            // this one is still busy.
                            std::thread::sleep(std::time::Duration::from_millis(50));
                            if depth == 0 {
                                queue.add([1, 1, 1]);
                            }
                            queue.add([2; 5]);
                        }
                    }
                });
            }
        });
        assert_eq!(taken.load(Ordering::Relaxed), 1 + 3 + 4 * 5);
    }

    /// Two concurrent batches sharing `Slots` never exceed the total cap (e.g. 2 × 4 workers
    /// on 2 × 10 items still run at most 4 at once), and raising the limit wakes waiting workers.
    #[test]
    fn slots_cap_concurrency_across_batches_and_update_live() {
        let slots = Slots::new(4);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let (slots, active, peak, done) = (&slots, &active, &peak, &done);
            for _ in 0..2 {
                let queue = Queue::new(0..10);
                scope.spawn(move || {
                    std::thread::scope(|inner| {
                        for _ in 0..4 {
                            inner.spawn(|| {
                                while let Some((_, _finished)) = queue.next() {
                                    let _slot = slots.acquire();
                                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                                    peak.fetch_max(now, Ordering::SeqCst);
                                    std::thread::sleep(std::time::Duration::from_millis(15));
                                    active.fetch_sub(1, Ordering::SeqCst);
                                    done.fetch_add(1, Ordering::SeqCst);
                                }
                            });
                        }
                    });
                });
            }
        });
        assert_eq!(done.load(Ordering::SeqCst), 20);
        assert!(peak.load(Ordering::SeqCst) <= 4, "peak was {}", peak.load(Ordering::SeqCst));
        assert_eq!(peak.load(Ordering::SeqCst), 4);

        // Raising the limit wakes a blocked acquirer. It's waited for with a deadline, not a
        // fixed sleep, so a busy machine doesn't fail the test.
        let soon = |what: &dyn Fn() -> bool| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !what() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            what()
        };
        let live = Slots::new(1);
        let first = live.acquire();
        let (waiting, acquired) = (AtomicUsize::new(0), AtomicUsize::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                waiting.store(1, Ordering::SeqCst);
                let _second = live.acquire();
                acquired.store(1, Ordering::SeqCst);
            });
            assert!(soon(&|| waiting.load(Ordering::SeqCst) == 1));
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert_eq!(acquired.load(Ordering::SeqCst), 0, "a second slot while the limit is 1");
            live.set_limit(2);
            assert!(soon(&|| acquired.load(Ordering::SeqCst) == 1), "raising the limit didn't wake it");
            drop(first);
        });

        // A wait that's no longer needed gives up: the batch was cancelled while it waited.
        let full = Slots::new(1);
        let held = full.acquire();
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| full.acquire_unless(|| cancelled.load(Ordering::SeqCst)).is_none());
            std::thread::sleep(std::time::Duration::from_millis(20));
            cancelled.store(true, Ordering::SeqCst);
            assert!(waiter.join().unwrap(), "a cancelled wait took a slot");
        });
        drop(held);
    }

    #[test]
    fn fifo_batches_keep_priority_and_spill_into_idle_slots() {
        let slots = Arc::new(Slots::new(2));
        let t1 = slots.register();
        let t2 = slots.register();
        let events = Mutex::new(Vec::<&'static str>::new());
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let release_t1_last = Arc::new((Mutex::new(false), Condvar::new()));
        let t2_spilled = Arc::new(AtomicBool::new(false));
        let t2_waiting = AtomicBool::new(false);

        let soon = |what: &dyn Fn() -> bool| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !what() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            what()
        };

        std::thread::scope(|scope| {
            // Batch 1 holds slot 1 while still dispatching, leaving slot 2 idle.
            let b1_first = t1.acquire_unless(|| false).unwrap();
            active.fetch_add(1, Ordering::SeqCst);
            peak.fetch_max(1, Ordering::SeqCst);
            events.lock().unwrap().push("b1-1");

            // Batch 2 tries to start while Batch 1 still has undispatched work: it must wait.
            let b2 = scope.spawn(|| {
                t2_waiting.store(true, Ordering::SeqCst);
                let _slot = t2.acquire_unless(|| false).unwrap();
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                events.lock().unwrap().push("b2-1");
                if !*release_t1_last.0.lock().unwrap() {
                    t2_spilled.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
                active.fetch_sub(1, Ordering::SeqCst);
            });
            assert!(soon(&|| t2_waiting.load(Ordering::SeqCst)));
            std::thread::sleep(std::time::Duration::from_millis(40));
            assert_eq!(events.lock().unwrap().as_slice(), ["b1-1"], "batch 2 stole an idle slot while batch 1 was dispatching");

            // Batch 1 dispatches its last item and drops its first slot; once drained, Batch 2
            // spills into the idle slot while Batch 1's last item is still running.
            let b1_last = t1.acquire_unless(|| false).unwrap();
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            events.lock().unwrap().push("b1-2");
            drop(b1_first);
            active.fetch_sub(1, Ordering::SeqCst);

            // Still not drained: Batch 2 must still wait even with a free slot.
            std::thread::sleep(std::time::Duration::from_millis(40));
            assert_eq!(events.lock().unwrap().as_slice(), ["b1-1", "b1-2"], "batch 2 started before batch 1 drained");

            // Now Batch 1 has no more undispatched work: Batch 2 spills into the idle slot.
            t1.drained();
            assert!(soon(&|| t2_spilled.load(Ordering::SeqCst)), "batch 2 didn't spill into the idle slot after batch 1 drained");
            assert!(peak.load(Ordering::SeqCst) <= 2);

            *release_t1_last.0.lock().unwrap() = true;
            release_t1_last.1.notify_all();
            drop(b1_last);
            active.fetch_sub(1, Ordering::SeqCst);
            b2.join().unwrap();
        });
        assert_eq!(events.lock().unwrap().as_slice(), ["b1-1", "b1-2", "b2-1"]);
    }

    #[test]
    fn cancelled_ticket_unblocks_next_batch_immediately() {
        let slots = Arc::new(Slots::new(1));
        let t1 = slots.register();
        let t2 = slots.register();
        let t3 = slots.register();

        let held = t1.acquire_unless(|| false).unwrap();
        let cancel_t2 = AtomicBool::new(false);
        let t2_done = AtomicBool::new(false);
        let t3_got_turn = AtomicBool::new(false);

        std::thread::scope(|scope| {
            let h2 = scope.spawn(|| {
                let got = t2.wait_turn(|| cancel_t2.load(Ordering::SeqCst));
                assert!(!got, "cancelled wait_turn should return false");
                assert!(t2.acquire_unless(|| true).is_none());
                drop(t2);
                t2_done.store(true, Ordering::SeqCst);
            });
            let h3 = scope.spawn(|| {
                assert!(t3.wait_turn(|| false));
                t3_got_turn.store(true, Ordering::SeqCst);
                let _s = t3.acquire_unless(|| false).unwrap();
            });

            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(!t3_got_turn.load(Ordering::SeqCst));

            cancel_t2.store(true, Ordering::SeqCst);
            h2.join().unwrap();
            assert!(t2_done.load(Ordering::SeqCst));

            // Once t1 is drained/dropped and its slot released, t3 immediately proceeds.
            t1.drained();
            drop(held);
            h3.join().unwrap();
            assert!(t3_got_turn.load(Ordering::SeqCst));
        });
    }

    #[test]
    fn paused_ticket_yields_fifo_priority_to_next_batch() {
        let slots = Arc::new(Slots::new(2));
        let t1 = slots.register();
        let t2 = slots.register();
        let _held = t1.acquire_unless(|| false).unwrap();
        let t2_got = Arc::new(AtomicBool::new(false));
        let t2_got_c = t2_got.clone();

        std::thread::scope(|scope| {
            let h2 = scope.spawn(move || {
                let _s = t2.acquire_unless(|| false).unwrap();
                t2_got_c.store(true, Ordering::SeqCst);
            });
            std::thread::sleep(std::time::Duration::from_millis(30));
            assert!(!t2_got.load(Ordering::SeqCst), "unpaused front batch keeps priority");

            // Two overlapping pause_yield guards keep yielding until both drop.
            let y1 = t1.pause_yield();
            let y2 = t1.pause_yield();
            drop(y1);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !t2_got.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(t2_got.load(Ordering::SeqCst), "paused front batch must yield idle slot while second guard lives");
            assert_eq!(slots.state.lock().unwrap().paused.get(&t1.id).copied(), Some(1));
            drop(y2);
            assert!(slots.state.lock().unwrap().paused.is_empty());
            h2.join().unwrap();
        });
        t1.drained();
        assert!(slots.state.lock().unwrap().paused.is_empty());
    }

    #[test]
    fn acquire_or_wait_does_not_cancel_on_quick_pause_resume() {
        let slots = Arc::new(Slots::new(1));
        let t1 = slots.register();
        let held = t1.acquire_unless(|| false).unwrap();
        let p = Arc::new(crate::ops::Progress::new(None));
        let p_c = p.clone();
        let t1_c = slots.register();
        let got_slot = std::thread::scope(|scope| {
            let waiter = scope.spawn(move || t1_c.acquire_or_wait(&p_c, || false).is_some());
            std::thread::sleep(std::time::Duration::from_millis(20));
            assert!(p.pause_offline());
            // Hold pause past acquire_unless's 100 ms wait_timeout so the waiter hits the pause branch.
            std::thread::sleep(std::time::Duration::from_millis(150));
            assert!(p.resume_offline());
            drop(held);
            t1.drained();
            waiter.join().unwrap()
        });
        assert!(got_slot, "quick pause/resume while waiting must still acquire a slot");
    }
}
