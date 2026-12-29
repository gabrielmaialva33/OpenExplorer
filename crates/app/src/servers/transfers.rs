//! Opening, copying, moving, renaming and deleting a server's files: each a job on a
//! background thread with connections from the pool, most of them rows of the queue.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::SystemTime;

use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::{Conn, Item, Server};

use crate::actions::Then;
use crate::conflict::{self, Decision, FileInfo, Resolver};
use crate::model::{Entry, Location, shown};
use crate::ops::{self, CANCELLED, Progress, Stage};
use crate::transfers::{self, End, Op};
use crate::undo;
use crate::{Msg, State, background, catch_panic};

use super::{cancelled, child, end, entry, folder, path_of, pin_all, rename_settled, renamed_on_server, target, with};

/// Opens a file of a server: downloaded to a temp folder first, as a row of the queue, and
/// opened when it arrives. A copy there from an earlier Abrir, as big and as new, opens at once.
pub fn open_file(s: &mut State, p: usize, item: &Entry) {
    let loc = s.panes[p].loc.clone();
    let (Location::Server { server, .. }, Some(path)) = (&loc, path_of(&loc, item)) else { return };
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&server.id, &path).hash(&mut h);
    let dir = std::env::temp_dir().join("OpenExplorer-abrir").join(format!("{:016x}", h.finish()));
    let ready = dir.join(ops::windows_name(&item.name));
    let fresh = std::fs::metadata(&ready).ok().is_some_and(|m| Some(m.len()) == item.size && item.modified.is_some() && m.modified().ok() == item.modified);
    if fresh {
        if let Err(e) = ops::open(&ready) {
            crate::fail(s, e);
        }
        return;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        crate::fail(s, tr!("common.couldnt_create_the_temporary_folder", error = e));
        return;
    }
    let _ = std::fs::remove_file(&ready);
    download(s, &loc, vec![item.clone()], dir, Then::Open, Vec::new());
}

/// Runs a server job on a thread, then reloads `reload` and says how it went.
fn job(s: &State, server: &Server, reload: Vec<Location>, work: impl FnOnce(&mut dyn Conn) -> Result<String, String> + Send + 'static) {
    let (pool, server) = (s.servers.pool.clone(), server.clone());
    background(s, move |emit| emit(Msg::Done { reload, result: catch_panic(t!("common.work_on_the_server"), || with(&pool, &server, work)) }));
}

/// How deep a download goes into folders (links followed, as the copy follows them): a link back
/// up would otherwise go round forever.
const DEEPEST: usize = 64;

/// The bytes the file or folder at `path` holds, as far down as a download goes.
pub(crate) fn measure(c: &mut dyn Conn, path: &str, stop: &dyn Fn() -> bool) -> u64 {
    let mut total = 0;
    let mut todo = vec![(path.to_string(), 0)];
    while let Some((dir, depth)) = todo.pop() {
        if stop() {
            break;
        }
        let items = c.list(&dir).unwrap_or_default();
        if items.iter().any(|it| it.is_dir) {
            c.read_ahead(&dir);
        }
        for it in items {
            match it.is_dir {
                true if depth < DEEPEST && !c.passed_over(&child(&dir, &it.name)) => todo.push((child(&dir, &it.name), depth + 1)),
                true => {}
                false => total += it.size.unwrap_or(0),
            }
        }
    }
    total
}

/// Runs `batch`'s rows on `server`, up to `at_once` at a time, each worker with a connection of
/// its own, one connection left over for the panes' listings; then reloads `reload` and says how
/// it went. `prepare` runs first, on one connection, and gives what the rows share. A worker
/// takes a run of rows that `joins` (up to the connection's [`Conn::batches`]) for one `step`,
/// which gives each its result; the others one at a time.
///
/// The system sleeping can end a worker's connection without a word: once it woke (the pool's
/// [`Pool::wakes`] moved on), the worker takes a new connection before its next rows, as it
/// does after a failed row whose connection no longer answers; and a row that failed across
/// the sleep goes again, once, on the new one, if `again` says doing it twice is safe (`step`
/// must then do it to the same place).
#[allow(clippy::too_many_arguments)]
fn transfer<P: Send + Sync + 'static>(
    s: &State,
    server: &Server,
    reload: Vec<Location>,
    at_once: usize,
    ticket: crate::work::SlotTicket,
    is_file: Vec<bool>,
    batch: transfers::Batch,
    prepare: impl FnOnce(&mut dyn Conn, &transfers::Batch) -> Result<P, String> + Send + 'static,
    joins: impl Fn(&P, usize) -> bool + Send + Sync + 'static,
    again: impl Fn(&P, usize) -> bool + Send + Sync + 'static,
    step: impl Fn(&mut dyn Conn, &P, &[(usize, &Progress)], &dyn Fn()) -> Vec<Result<(), String>> + Send + Sync + 'static,
) {
    let workers = at_once.min(server.limit().saturating_sub(1)).min(batch.rows().len()).max(1);
    let (pool, server) = (s.servers.pool.clone(), server.clone());
    background(s, move |emit| {
        let result = catch_panic(t!("servers.transfer"), || {
            // Wait for our FIFO turn before holding any server connection.
            if !ticket.wait_turn(|| batch.all_stopped()) {
                return batch.summary();
            }
            if !batch.all_stopped() && batch.rows().iter().all(|p| p.over() || p.cancelled() || p.is_paused()) {
                let _yield = ticket.pause_yield();
                while !batch.all_stopped() && batch.rows().iter().all(|p| p.over() || p.cancelled() || p.is_paused()) {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
            }
            if batch.all_stopped() {
                return batch.summary();
            }
            let shared = with(&pool, &server, |c| prepare(c, &batch))?;
            let next = std::sync::atomic::AtomicUsize::new(0);
            let held_count = std::sync::atomic::AtomicUsize::new(0);
            let failed = std::sync::Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    let (ticket, is_file, held_count) = (&ticket, is_file.as_slice(), &held_count);
                    scope.spawn(|| {
                        let lease = |work: &mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>| with(&pool, &server, |c| work(c));
                        // A worker that couldn't log in leaves its rows to the others.
                        if let Err(e) = worker(&lease, &|| pool.wakes(), &patience, ticket, &batch, &next, is_file, held_count, &shared, &joins, &again, &step) {
                            failed.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
                        }
                    });
                }
            });
            if let Some(e) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
                batch.abandon(&e);
            }
            batch.summary()
        });
        drop(step);
        emit(Msg::Done { reload, result });
    });
}

/// How many times, and how far apart, a worker logs in again when it can't just after a wake:
/// the network takes a few seconds to come back, Wi-Fi more.
const LOGINS_AFTER_A_WAKE: u32 = 15;
const BETWEEN_LOGINS: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a worker tries to log in again after its `n`th failure following a wake, having
/// waited a moment.
fn patience(n: u32) -> bool {
    n <= LOGINS_AFTER_A_WAKE && {
        std::thread::sleep(BETWEEN_LOGINS);
        true
    }
}

/// How a worker of [`transfer`] gets a connection: it runs `work` on one, which says whether to
/// go on over a new one.
type Lease<'a> = dyn Fn(&mut dyn FnMut(&mut dyn Conn) -> Result<bool, String>) -> Result<bool, String> + 'a;

/// What a worker of [`transfer`] does with a run of rows on a connection: each one's result.
type RunRows<'a, P> = dyn Fn(&mut dyn Conn, &P, &[(usize, &Progress)], &dyn Fn()) -> Vec<Result<(), String>> + 'a;

/// One worker of [`transfer`]: takes rows in turn over a connection from `lease`, and over a new
/// one once `wakes` moved on (the system slept) or after a failed row whose connection no
/// longer answers. A row that failed across a sleep goes again, once, if `again` allows. A
/// login failing right after a wake is tried again while `patience` allows (the network may not
/// be back yet); else an error is a connection that couldn't be made.
#[allow(clippy::too_many_arguments)]
pub(super) fn worker<P>(
    lease: &Lease,
    wakes: &dyn Fn() -> u64,
    patience: &dyn Fn(u32) -> bool,
    ticket: &crate::work::SlotTicket,
    batch: &transfers::Batch,
    next: &std::sync::atomic::AtomicUsize,
    is_file: &[bool],
    held_count: &std::sync::atomic::AtomicUsize,
    shared: &P,
    joins: &dyn Fn(&P, usize) -> bool,
    again: &dyn Fn(&P, usize) -> bool,
    step: &RunRows<P>,
) -> Result<(), String> {
    let maybe_drain = || {
        let all_over = batch.rows().iter().all(|p| p.over());
        let no_more_files = next.load(Ordering::Acquire) >= batch.rows().len()
            && held_count.load(Ordering::Acquire) == 0
            && batch.rows().iter().enumerate().all(|(i, p)| is_file.get(i).copied().unwrap_or(true) || p.over());
        if all_over || no_more_files {
            ticket.drained();
        }
    };
    let next_row = |at: &std::sync::atomic::AtomicUsize| {
        held_count.fetch_add(1, Ordering::AcqRel);
        match batch.try_next_unpaused(at) {
            Some(r) => Some(r),
            None => {
                held_count.fetch_sub(1, Ordering::AcqRel);
                None
            }
        }
    };
    let done = || next.load(Ordering::Acquire) >= batch.rows().len() || batch.rows().iter().all(|p| p.over());
    if done() {
        maybe_drain();
        return Ok(());
    }
    // Nothing left that anyone wants: every row over or cancelled.
    let wanted = || !batch.rows().iter().all(|p| p.over() || p.cancelled());
    // A row taken that doesn't join the run before it starts the next; paused rows pulled from
    // `next` are deferred so unpaused rows behind them keep running; and rows that failed across
    // a sleep or aborted for a pause go again on a new connection.
    let mut held: Option<(usize, &Progress)> = None;
    let mut deferred: Vec<(usize, &Progress)> = Vec::new();
    let mut redo: Vec<(usize, &Progress)> = Vec::new();
    // The last connection ended for a wake, and how many logins failed since.
    let (mut woke, mut tries) = (false, 0);
    loop {
        let mut idx = 0;
        while idx < deferred.len() {
            if deferred[idx].1.cancelled() {
                let (_, p) = deferred.swap_remove(idx);
                p.end(Err(CANCELLED.into()));
                held_count.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            idx += 1;
        }
        if held.is_none()
            && let Some(pos) = deferred.iter().position(|(_, p)| !p.is_paused())
        {
            let (i, p) = deferred.remove(pos);
            if p.begin() {
                held = Some((i, p));
            } else {
                p.end(Err(CANCELLED.into()));
                held_count.fetch_sub(1, Ordering::AcqRel);
            }
            maybe_drain();
            continue;
        }
        let all_waiting_paused = redo.iter().all(|(_, p)| p.is_paused()) && deferred.iter().all(|(_, p)| p.is_paused());
        if held.is_none() && done() && (!redo.is_empty() || !deferred.is_empty()) && all_waiting_paused {
            let pause_wakes = wakes();
            let _yield = ticket.pause_yield();
            // Poll briefly so resuming *any* deferred/redo row wakes the worker, not only index 0.
            while redo.iter().chain(deferred.iter()).all(|(_, p)| p.is_paused() && !p.cancelled()) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if wakes() != pause_wakes {
                woke = true;
                tries = 0;
            }
            redo.retain(|(_, p)| {
                if p.cancelled() {
                    p.end(Err(CANCELLED.into()));
                    false
                } else {
                    true
                }
            });
            let mut d = 0;
            while d < deferred.len() {
                if deferred[d].1.cancelled() {
                    let (_, p) = deferred.swap_remove(d);
                    p.end(Err(CANCELLED.into()));
                    held_count.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                d += 1;
            }
            maybe_drain();
            continue;
        }
        if let Some((i, p)) = held
            && p.is_paused()
        {
            let pause_wakes = wakes();
            let _yield = ticket.pause_yield();
            let keep = p.wait_if_paused();
            if wakes() != pause_wakes {
                woke = true;
                tries = 0;
            }
            if !keep {
                p.end(Err(CANCELLED.into()));
                held = None;
                held_count.fetch_sub(1, Ordering::AcqRel);
            } else {
                held = Some((i, p));
            }
            maybe_drain();
            continue;
        }
        if redo.is_empty() && held.is_none() && deferred.is_empty() && done() {
            maybe_drain();
            return Ok(());
        }
        // The wake count when the last connection was had: a wake while waiting for one isn't
        // what ended it.
        let mut since = wakes();
        let mut for_pause = false;
        // Whether to go on over a new connection.
        let ran = lease(&mut |c| {
            since = wakes();
            // The slot comes once the connection is held: a worker waiting for the server's pool
            // (two batches on one server) holds none, so it doesn't keep another transfer from
            // starting.
            let Some(_slot) = ticket.acquire_unless(|| redo.is_empty() && held.is_none() && deferred.is_empty() && done()) else {
                maybe_drain();
                return Ok(false);
            };
            if !redo.is_empty() {
                let pending = std::mem::take(&mut redo);
                let mut ready = Vec::new();
                for item in pending {
                    if item.1.cancelled() {
                        item.1.end(Err(CANCELLED.into()));
                    } else if item.1.is_paused() {
                        redo.push(item);
                    } else {
                        ready.push(item);
                    }
                }
                if !ready.is_empty() {
                    let epochs: Vec<u64> = ready.iter().map(|(_, p)| p.pause_epoch()).collect();
                    for (((i, p), epoch), r) in ready.iter().zip(epochs).zip(step(c, shared, &ready, &|| {})) {
                        if p.stage() == Stage::Skipped {
                            continue;
                        }
                        if r.is_err() && !p.cancelled() && (p.is_paused() || p.pause_epoch() != epoch) && again(shared, *i) {
                            p.sub_bytes(p.bytes.load(Ordering::Relaxed));
                            redo.push((*i, *p));
                            for_pause = true;
                            continue;
                        }
                        p.end(r);
                    }
                }
                maybe_drain();
                if for_pause || (ready.is_empty() && !redo.is_empty() && held.is_none() && done()) {
                    for_pause = true;
                    return Ok(true);
                }
            }
            let most = c.batches().0.max(1);
            loop {
                let first = match held.take() {
                    Some(f) => f,
                    None => match next_row(next) {
                        Some(transfers::NextRow::Ready(i, p)) => (i, p),
                        Some(transfers::NextRow::Paused(i, p)) => {
                            deferred.push((i, p));
                            continue;
                        }
                        None => {
                            maybe_drain();
                            if !redo.is_empty() || !deferred.is_empty() {
                                for_pause = true;
                                return Ok(true);
                            }
                            return Ok(false);
                        }
                    },
                };
                // The system slept since this connection was made: this row and the next go over
                // a new one (`held_count` already includes `first`).
                if wakes() != since {
                    held = Some(first);
                    return Ok(true);
                }
                let mut rows = vec![first];
                while joins(shared, first.0) && rows.len() < most {
                    match next_row(next) {
                        Some(transfers::NextRow::Ready(i, p)) if joins(shared, i) => rows.push((i, p)),
                        Some(transfers::NextRow::Ready(i, p)) => {
                            held = Some((i, p));
                            break;
                        }
                        Some(transfers::NextRow::Paused(i, p)) => {
                            deferred.push((i, p));
                            break;
                        }
                        None => break,
                    }
                }
                // Drain only after conflict resolution and target-name claiming finish in `step`
                // (or unconditionally if `step` returned early via skip/cancel/error).
                let dispatched = std::sync::atomic::AtomicBool::new(false);
                let on_dispatched = || {
                    if !dispatched.swap(true, Ordering::AcqRel) {
                        held_count.fetch_sub(rows.len(), Ordering::AcqRel);
                        maybe_drain();
                    }
                };
                let epochs: Vec<u64> = rows.iter().map(|(_, p)| p.pause_epoch()).collect();
                let results = step(c, shared, &rows, &on_dispatched);
                on_dispatched();
                let slept = wakes() != since;
                let mut broken = false;
                for (((i, p), epoch), r) in rows.iter().zip(epochs).zip(results) {
                    if p.stage() == Stage::Skipped {
                        continue;
                    }
                    if r.is_err() && !p.cancelled() && (p.is_paused() || p.pause_epoch() != epoch) && again(shared, *i) {
                        p.sub_bytes(p.bytes.load(Ordering::Relaxed));
                        redo.push((*i, *p));
                        for_pause = true;
                        continue;
                    }
                    let lost = r.as_ref().is_err_and(|e| *e != CANCELLED) && !p.cancelled();
                    if lost && slept && again(shared, *i) {
                        // From the start: what got through before counts again.
                        p.sub_bytes(p.bytes.load(Ordering::Relaxed));
                        redo.push((*i, *p));
                        continue;
                    }
                    broken |= lost && !slept;
                    p.end(r);
                }
                maybe_drain();
                if for_pause {
                    return Ok(true);
                }
                if slept || broken && !c.alive() {
                    return Ok(true);
                }
            }
        });
        match ran {
            Ok(true) if for_pause => {
                woke = wakes() != since;
                tries = 0;
            }
            Ok(true) => (woke, tries) = (wakes() != since, 0),
            Ok(false) => return Ok(()),
            // Just woke: the network may not be back yet. Unless nothing is left to do.
            Err(_) if woke && wanted() && patience(tries + 1) => tries += 1,
            // Couldn't log in: the rows it was holding end so; the others are left to the other
            // workers.
            Err(e) => {
                for (_, p) in redo.drain(..) {
                    p.end(Err(e.clone()));
                }
                if let Some((_, p)) = held.take() {
                    held_count.fetch_sub(1, Ordering::AcqRel);
                    p.end(Err(e.clone()));
                }
                for (_, p) in deferred.drain(..) {
                    held_count.fetch_sub(1, Ordering::AcqRel);
                    p.end(Err(e.clone()));
                }
                maybe_drain();
                return Err(e);
            }
        }
    }
}

pub(super) fn child_place(place: &str, name: &str) -> String {
    let s = shown(name);
    if place.is_empty() { s } else { format!("{place}{}{s}", crate::model::SHOWN_SEP) }
}

/// Downloads `items` of the server folder `from` into the folder `dst` on the computer, a row
/// each in the queue, several at once; then `then` (Recortar: deleting them from the server).
pub fn download(s: &mut State, from: &Location, items: Vec<Entry>, dst: PathBuf, then: Then, reload: Vec<Location>) {
    let Location::Server { server, .. } = from else { return };
    let src_server = (**server).clone();
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(from, e)).collect();
    let to = End::local(&dst);
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), Op::Download, items.iter().map(|e| (end(from, Some(&e.name)), to.clone())));
    let finish_guard = (then == Then::Trash).then(|| {
        let (batch_done, guard) = transfers::FinishGuard::pair();
        transfers::track_moving(&mut s.moving, &mut s.moving_version, from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    let at_once = usize::from(s.settings.downloads);
    let segmented = s.settings.segmented_downloads;
    s.download_slots.set_limit(at_once);
    let ticket = s.download_slots.register();
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = (then != Then::Open).then(|| crate::actions::make_resolver(s, Op::Download, may_have_more, &batch));
    let src_root = end(from, None).text;
    let sizes: Vec<(bool, Option<u64>, String)> = items.iter().zip(&paths).map(|(e, p)| (e.is_dir, e.size, p.clone())).collect();
    // A file cut short by a sleep is fetched again into the same place; a folder isn't, its
    // conflicts having been settled item by item.
    let files: Vec<bool> = items.iter().map(|e| !e.is_dir).collect();
    let prepare = move |c: &mut dyn Conn, batch: &transfers::Batch| {
        for (p, (is_dir, size, path)) in batch.rows().iter().zip(&sizes) {
            p.size(if *is_dir { measure(c, path, &|| p.cancelled()) } else { size.unwrap_or(0) });
        }
        // Each item as it is now, whatever Recortar does to the others meanwhile.
        let paths = pin_all(c, &paths);
        // The names the rows took in `dst`, before their files are made, and where each row
        // went: one going again lands where it was going, not beside it.
        Ok((std::sync::Mutex::new(HashSet::<PathBuf>::new()), paths, std::sync::Mutex::new(HashMap::<usize, (PathBuf, bool)>::new())))
    };
    type Shared = (std::sync::Mutex<HashSet<PathBuf>>, Vec<String>, std::sync::Mutex<HashMap<usize, (PathBuf, bool)>>);
    let one = move |c: &mut dyn Conn, (claimed, paths, placed): &Shared, i: usize, p: &Progress, on_dispatched: &dyn Fn()| {
        let e = &items[i];
        let raw_name = ops::windows_name(&e.name);
        let desired = dst.join(&raw_name);
        let before = placed.lock().unwrap_or_else(|e| e.into_inner()).get(&i).cloned();
        let before = match before {
            Some((prev_local, true)) if !e.is_dir && prev_local.exists() => {
                claimed.lock().unwrap_or_else(|e| e.into_inner()).remove(&prev_local);
                placed.lock().unwrap_or_else(|e| e.into_inner()).remove(&i);
                None
            }
            other => other,
        };
        let (local, created) = if let Some(before) = before {
            before
        } else {
            let chosen = match &resolver {
                None => {
                    let mut claimed = claimed.lock().unwrap_or_else(|e| e.into_inner());
                    let local = ops::unique_where(&dst, &raw_name, &|p| claimed.contains(p));
                    claimed.insert(local.clone());
                    (local, true)
                }
                Some(res) => {
                    if e.is_dir {
                        if desired.is_dir() {
                            claimed.lock().unwrap_or_else(|e| e.into_inner()).insert(desired.clone());
                            (desired, false)
                        } else if desired.exists() {
                            let free = conflict::numbered_local(&dst, &raw_name, true, &|p| claimed.lock().unwrap_or_else(|e| e.into_inner()).contains(p));
                            let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                            let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                                name: raw_name.clone(),
                                place: dst.display().to_string(),
                                is_dir: false,
                                size: None,
                                modified: None,
                                kind: conflict::kind_of(&raw_name, false, None),
                            });
                            match res.resolve(FileInfo::entry(e, src_root.clone()), dst_info, renamed, || p.cancelled()) {
                                Decision::Cancel => return Err(CANCELLED.into()),
                                Decision::Skip => {
                                    p.skip();
                                    return Ok(());
                                }
                                Decision::KeepBoth | Decision::Replace => {
                                    let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                                    let free = conflict::numbered_local(&dst, &raw_name, true, &|p| g.contains(p));
                                    g.insert(free.clone());
                                    (free, true)
                                }
                            }
                        } else {
                            let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                            if !g.contains(&desired) {
                                g.insert(desired.clone());
                                (desired, true)
                            } else {
                                let free = conflict::numbered_local(&dst, &raw_name, true, &|p| g.contains(p));
                                g.insert(free.clone());
                                (free, true)
                            }
                        }
                    } else {
                        let (exists_on_disk, renamed_name) = {
                            let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                            if !desired.exists() && !g.contains(&desired) {
                                g.insert(desired.clone());
                                (false, String::new())
                            } else {
                                let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                                let rn = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                                (desired.exists(), rn)
                            }
                        };
                        if !exists_on_disk && renamed_name.is_empty() {
                            (desired, true)
                        } else if !exists_on_disk {
                            let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                            let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                            g.insert(free.clone());
                            (free, true)
                        } else {
                            let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                                name: raw_name.clone(),
                                place: dst.display().to_string(),
                                is_dir: false,
                                size: None,
                                modified: None,
                                kind: conflict::kind_of(&raw_name, false, None),
                            });
                            let src_ref = (!e.is_dir).then(|| crate::compare::CompareRef::Server {
                                server: Box::new(src_server.clone()),
                                path: paths[i].clone(),
                            });
                            let dst_ref = (!desired.is_dir()).then(|| crate::compare::CompareRef::Local(desired.clone()));
                            match res.resolve_with_refs(FileInfo::entry(e, src_root.clone()), dst_info, src_ref, dst_ref, renamed_name, || p.cancelled()) {
                                Decision::Cancel => return Err(CANCELLED.into()),
                                Decision::Skip => {
                                    p.skip();
                                    return Ok(());
                                }
                                Decision::Replace if !desired.is_dir() => {
                                    let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                                    if g.contains(&desired) {
                                        let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                                        g.insert(free.clone());
                                        (free, true)
                                    } else {
                                        g.insert(desired.clone());
                                        (desired, false)
                                    }
                                }
                                Decision::KeepBoth | Decision::Replace => {
                                    let mut g = claimed.lock().unwrap_or_else(|e| e.into_inner());
                                    let free = conflict::numbered_local(&dst, &raw_name, false, &|p| g.contains(p));
                                    g.insert(free.clone());
                                    (free, true)
                                }
                            }
                        }
                    }
                }
            };
            placed.lock().unwrap_or_else(|e| e.into_inner()).insert(i, chosen.clone());
            chosen
        };
        on_dispatched();
        let mut kept = false;
        let mut dir_created = false;
        let place = if e.is_dir { child_place(&src_root, &e.name) } else { src_root.clone() };
        if let Err(err) = fetch(c, &src_server, &paths[i], e.is_dir, e.modified, &local, created, &mut dir_created, &place, resolver.as_ref(), &mut kept, segmented, p, 0) {
            // Single-file downloads write to `.openexplorer-part`, so only clean up a folder this transfer actually created.
            if p.cancelled() && created && e.is_dir && dir_created {
                let _ = std::fs::remove_dir_all(&local);
            }
            return Err(err);
        }
        match then {
            Then::Nothing => Ok(()),
            Then::Trash => if !kept { c.remove(&paths[i], e.is_dir) } else { Ok(()) },
            Then::Open => ops::open(&local),
        }
    };
    let step = move |c: &mut dyn Conn, shared: &Shared, rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| rows.iter().map(|(i, p)| one(c, shared, *i, p, on_dispatched)).collect();
    let step = move |c: &mut dyn Conn, shared: &Shared, rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| {
        let _ = &finish_guard;
        step(c, shared, rows, on_dispatched)
    };
    let is_file = files.clone();
    transfer(s, server, reload, at_once, ticket, is_file, batch, prepare, |_, _| false, move |_, i| files[i], step);
}

/// A file or a folder and all it holds, from `path` on the server to `local`, `depth` folders
/// down from where the download started. Writes files via a `.openexplorer-part` temp file so
/// overwriting an existing file is atomic and cancellation never destroys the previous file.
#[allow(clippy::too_many_arguments)]
pub(super) fn fetch(
    c: &mut dyn Conn,
    server: &Server,
    path: &str,
    is_dir: bool,
    modified: Option<SystemTime>,
    local: &Path,
    created: bool,
    dir_created: &mut bool,
    src_place: &str,
    resolver: Option<&Resolver>,
    kept: &mut bool,
    segmented: bool,
    p: &Progress,
    depth: usize,
) -> Result<(), String> {
    if p.cancelled() {
        return Err(CANCELLED.into());
    }
    if depth > 0 && !p.wait_if_paused() {
        return Err(CANCELLED.into());
    }
    if is_dir {
        if depth > DEEPEST {
            return Err(tr!("common.path_too_many_folders_inside", path));
        }
        if created || !local.exists() {
            if let Some(parent) = local.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent).map_err(|e| tr!("servers.couldnt_create_local_error", local = local.display(), error = e))?;
            }
            match std::fs::create_dir(local) {
                Ok(()) if depth == 0 => *dir_created = true,
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && local.is_dir() => {}
                Err(e) => return Err(tr!("servers.couldnt_create_local_error", local = local.display(), error = e)),
            }
        }
        let mut child_taken = HashSet::<PathBuf>::new();
        for it in c.list(path)? {
            if !p.wait_if_paused() {
                return Err(CANCELLED.into());
            }
            if it.is_dir && c.passed_over(&child(path, &it.name)) {
                continue;
            }
            let raw_name = ops::windows_name(&it.name);
            let desired = local.join(&raw_name);
            let (to, child_created) = match resolver {
                None => {
                    let to = ops::unique_where(local, &raw_name, &|x| child_taken.contains(x));
                    child_taken.insert(to.clone());
                    (to, true)
                }
                Some(res) => {
                    if it.is_dir && desired.is_dir() {
                        child_taken.insert(desired.clone());
                        (desired, false)
                    } else if desired.exists() {
                        let free = conflict::numbered_local(local, &raw_name, it.is_dir, &|x| child_taken.contains(x));
                        let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                        let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                            name: raw_name.clone(),
                            place: local.display().to_string(),
                            is_dir: desired.is_dir(),
                            size: None,
                            modified: None,
                            kind: conflict::kind_of(&raw_name, desired.is_dir(), None),
                        });
                        let src_ref = (!it.is_dir).then(|| crate::compare::CompareRef::Server {
                            server: Box::new(server.clone()),
                            path: child(path, &it.name),
                        });
                        let dst_ref = (!desired.is_dir()).then(|| crate::compare::CompareRef::Local(desired.clone()));
                        match res.resolve_with_refs(FileInfo::remote(&it, src_place.to_string()), dst_info, src_ref, dst_ref, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                *kept = true;
                                p.unsize(it.size.unwrap_or(0));
                                continue;
                            }
                            Decision::Replace if !it.is_dir && !desired.is_dir() && !child_taken.contains(&desired) => {
                                child_taken.insert(desired.clone());
                                (desired, false)
                            }
                            Decision::KeepBoth | Decision::Replace => {
                                let free = conflict::numbered_local(local, &raw_name, it.is_dir, &|x| child_taken.contains(x));
                                child_taken.insert(free.clone());
                                (free, true)
                            }
                        }
                    } else if !child_taken.contains(&desired) {
                        child_taken.insert(desired.clone());
                        (desired, true)
                    } else {
                        let free = conflict::numbered_local(local, &raw_name, it.is_dir, &|x| child_taken.contains(x));
                        child_taken.insert(free.clone());
                        (free, true)
                    }
                }
            };
            let next_place = if it.is_dir { child_place(src_place, &it.name) } else { src_place.to_string() };
            let mut child_dir_created = false;
            fetch(c, server, &child(path, &it.name), it.is_dir, it.modified, &to, child_created, &mut child_dir_created, &next_place, resolver, kept, segmented, p, depth + 1)?;
        }
        return Ok(());
    }
    let part = ops::part_path(local);
    // Read+write so providers can read back written bytes to verify hashes after segmented downloads.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&part)
        .map_err(|e| tr!("servers.couldnt_create_local_error", local = local.display(), error = e))?;
    let mut last = 0;
    let got = c.download_file(path, &file, segmented, &mut |n| {
        p.reached(&mut last, n);
        if depth > 0 {
            p.wait_if_paused()
        } else {
            !p.cancelled() && !p.is_paused()
        }
    });
    if let Err(e) = got {
        drop(file);
        let _ = std::fs::remove_file(&part);
        return Err(cancelled(e));
    }
    // Dated as on the server, as a copy on the disk is.
    if let Some(m) = modified {
        let _ = file.set_modified(m);
    }
    drop(file);
    if let Err(e) = std::fs::rename(&part, local) {
        let _ = std::fs::remove_file(&part);
        return Err(tr!("servers.couldnt_create_local_error", local = local.display(), error = e));
    }
    Ok(())
}

/// Uploads `sources` (files and folders on the computer) into the server folder `to` shows, a
/// row each in the queue, several at once, prompting on destination collisions (or merging
/// existing folders). With `remove` (Recortar), each original goes to the Recycle Bin once all
/// of it arrived without skipped items.
pub fn upload(s: &mut State, sources: Vec<PathBuf>, to: &Location, remove: bool, reload: Vec<Location>) {
    let Some((server, dir)) = target(to) else {
        s.status = t!("servers.open_a_folder_on_the").into();
        return;
    };
    let server = server.clone();
    let dest = end(to, None);
    let (sources, under_way) = transfers::not_under_way(&s.transfers, sources, &dest);
    if under_way > 0 {
        s.status = tn!("transfers.already_under_way", under_way);
    }
    if sources.is_empty() {
        return;
    }
    let op = if remove { Op::Move } else { Op::Upload };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), op, sources.iter().map(|p| (End::local(p), dest.clone())));
    let finish_guard = remove.then(|| {
        let (batch_done, guard) = transfers::FinishGuard::pair();
        transfers::track_local_moving(&mut s.moving, &mut s.moving_version, &sources, batch.rows(), Some(batch_done));
        guard
    });
    let (sub_guard, release_waiter) = if remove {
        let (g, w) = s.local_watch.suspend_subtrees(sources.clone());
        (Some(g), Some(w))
    } else {
        (None, None)
    };
    let colliding = Arc::new(colliding_upload_keys(&sources));
    let source_keys: Arc<HashSet<String>> = Arc::new(
        sources
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
            .collect(),
    );
    let at_once = if colliding.is_empty() { usize::from(s.settings.uploads) } else { 1 };
    s.upload_slots.set_limit(usize::from(s.settings.uploads));
    let ticket = s.upload_slots.register();
    let may_have_more = sources.len() > 1 || sources.iter().any(|p| p.is_dir());
    let resolver = crate::actions::make_resolver(s, op, may_have_more, &batch);
    let dst_place = dest.text;
    let dst_server = server.clone();
    let measured = sources.clone();
    let listed = dir.clone();
    let (by_path, files): (bool, Vec<bool>) = (
        server.protocol.by_path(),
        sources.iter().map(|p| !p.is_dir()).collect(),
    );
    let colliding_prep = colliding.clone();
    let prepare = move |c: &mut dyn Conn, batch: &transfers::Batch| {
        if let Some(waiter) = release_waiter {
            waiter.wait();
        }
        // Each row's size, and which are files small enough to go in one batch with others.
        let largest = c.batches().1;
        let mut small = Vec::new();
        for (p, src) in batch.rows().iter().zip(&measured) {
            let size = ops::measure(src, &|| p.cancelled());
            p.size(size);
            small.push(!src.is_dir() && size <= largest && colliding_prep.is_empty());
        }
        // Lowercased: a server on Windows (or many NAS) takes "Nota.txt" and "nota.txt" for one
        // file, and an upload under the other spelling would replace it.
        let existing: HashMap<String, Item> = c.list(&listed)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect();
        let taken: HashSet<String> = existing.keys().cloned().collect();
        Ok((std::sync::Mutex::new((existing, taken)), small, Went::default()))
    };
    // What the folder holds already, and the names taken there since.
    type Taken = std::sync::Mutex<(HashMap<String, Item>, HashSet<String>)>;
    // Where each row went: its target, whether a folder, merged into, replacing a file.
    type Went = std::sync::Mutex<HashMap<usize, (String, bool, bool, bool)>>;
    let step = move |c: &mut dyn Conn, (state, _, went): &(Taken, Vec<bool>, Went), rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| {
        enum Action {
            /// `replace`: the target is a file already on the server that this one overwrites, so
            /// a cancelled or failed send never removes it (it isn't the upload's to remove).
            Send { idx: usize, target: String, is_dir: bool, merge: bool, replace: bool },
            Skip,
            Cancel,
        }
        let mut actions = Vec::with_capacity(rows.len());
        let mut to_batch: Vec<(usize, String, PathBuf, bool)> = Vec::new();
        for (i, p) in rows {
            // A row going again (cut short by a sleep) goes where it was going: its conflict
            // isn't asked about again, nor another name taken.
            let before = went.lock().unwrap_or_else(|e| e.into_inner()).get(i).cloned();
            let act = match before {
                Some((target, is_dir, merge, replace)) => Action::Send { idx: *i, target, is_dir, merge, replace },
                None => {
                    let src = &sources[*i];
                    let is_dir = src.is_dir();
                    let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let key = name.to_lowercase();
                    let ex = {
                        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                        let mut ex = g.0.get(&key).cloned();
                        if ex.is_none() && g.1.contains(&key) {
                            drop(g);
                            if let Ok(Some(stat_item)) = c.stat(&child(&dir, &name)) {
                                let mut g2 = state.lock().unwrap_or_else(|e| e.into_inner());
                                g2.0.insert(key.clone(), stat_item.clone());
                                ex = Some(stat_item);
                            }
                        } else if ex.is_none() && !g.1.contains(&key) {
                            g.1.insert(key.clone());
                        }
                        ex
                    };
                    match ex {
                        None => Action::Send { idx: *i, target: child(&dir, &name), is_dir, merge: false, replace: false },
                        Some(ex) if is_dir && ex.is_dir => {
                            Action::Send { idx: *i, target: child(&dir, &ex.name), is_dir: true, merge: true, replace: false }
                        }
                        Some(ex) => {
                            let renamed = {
                                let g = state.lock().unwrap_or_else(|e| e.into_inner());
                                free_name_avoiding(&name, is_dir, &g.1, &source_keys)
                            };
                            let src_info = FileInfo::local(src).unwrap_or_else(|| FileInfo {
                                name: name.clone(),
                                place: src.parent().map(|p| p.display().to_string()).unwrap_or_default(),
                                is_dir,
                                size: None,
                                modified: None,
                                kind: conflict::kind_of(&name, is_dir, None),
                            });
                            let src_ref = (!is_dir).then(|| crate::compare::CompareRef::Local(src.to_path_buf()));
                            let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Server {
                                server: Box::new(dst_server.clone()),
                                path: child(&dir, &ex.name),
                            });
                            match resolver.resolve_with_refs(src_info, FileInfo::remote(&ex, dst_place.clone()), src_ref, dst_ref, renamed, || p.cancelled()) {
                                Decision::Cancel => Action::Cancel,
                                Decision::Skip => Action::Skip,
                                Decision::Replace if !is_dir && !ex.is_dir => {
                                    Action::Send { idx: *i, target: child(&dir, &ex.name), is_dir: false, merge: false, replace: true }
                                }
                                Decision::KeepBoth | Decision::Replace => {
                                    let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                                    let free = free_name_avoiding(&name, is_dir, &g.1, &source_keys);
                                    g.1.insert(free.to_lowercase());
                                    Action::Send { idx: *i, target: child(&dir, &free), is_dir, merge: false, replace: false }
                                }
                            }
                        }
                    }
                }
            };
            if let Action::Send { idx, target, is_dir, merge, replace } = &act {
                went.lock().unwrap_or_else(|e| e.into_inner()).insert(*idx, (target.clone(), *is_dir, *merge, *replace));
            }
            if let Action::Send { idx, target, is_dir: false, replace, .. } = &act
                && rows.len() > 1
            {
                to_batch.push((idx.to_owned(), target.clone(), sources[*idx].clone(), *replace));
            }
            actions.push(act);
        }

        // All destination names in `rows` are now resolved and claimed; idle slots may spill.
        on_dispatched();

        // Fast batch path when all rows in this group are small files to upload.
        if to_batch.len() == rows.len() && rows.len() > 1 {
            let files: Vec<(String, PathBuf)> = to_batch.iter().map(|(_, t, p, _)| (t.clone(), p.clone())).collect();
            let mut last = vec![0u64; rows.len()];
            let sent = c.upload_files(&files, &mut |k, n| {
                let p = rows[k].1;
                p.reached(&mut last[k], n);
                // Block on pause rather than aborting: server upload implementations remove the
                // target path on callback false (and SFTP opens new files without a temp file).
                p.wait_if_paused()
            });
            return rows
                .iter()
                .zip(to_batch)
                .zip(sent)
                .map(|(((i, p), (_, target, _, replace)), r)| {
                    if let Err(e) = r.map_err(cancelled) {
                        // What a cancelled send left is removed, unless the file was there before.
                        if e == CANCELLED && !replace && p.cancelled() {
                            let _ = c.remove(&target, false);
                        }
                        return Err(e);
                    }
                    if remove {
                        crate::ops::trash_context().delete(&sources[*i]).map_err(|e| tr!("servers.uploaded_but_couldnt_move_the", error = e))?;
                    }
                    Ok(())
                })
                .collect();
        }

        rows.iter()
            .zip(actions)
            .map(|((i, p), act)| match act {
                Action::Cancel => Err(CANCELLED.into()),
                Action::Skip => {
                    p.skip();
                    Ok(())
                }
                Action::Send { target, is_dir, merge, replace, .. } => {
                    let mut kept = false;
                    let mut wrote = false;
                    let place = if is_dir { child_place(&dst_place, &sources[*i].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()) } else { dst_place.clone() };
                    let r = send_at(c, &dst_server, &sources[*i], &target, merge, &place, &resolver, &mut kept, &mut wrote, p, 0);
                    if let Err(e) = r {
                        // What a cancelled send left is removed, unless it was there before: a
                        // folder merged into, or a file this one replaces. Completed files inside
                        // a new folder are kept; `send` removes the folder only if empty.
                        if e == CANCELLED && !is_dir && !merge && !replace && p.cancelled() {
                            let _ = c.remove(&target, false);
                        }
                        return Err(e);
                    }
                    let uploaded_name = target.rsplit('/').next().unwrap_or_default().to_string();
                    let uploaded_key = uploaded_name.to_lowercase();
                    if !colliding.is_empty() {
                        let refreshed = c.stat(&target).ok().flatten().unwrap_or_else(|| {
                            let meta = std::fs::metadata(&sources[*i]).ok();
                            Item {
                                name: uploaded_name,
                                is_dir,
                                size: (!is_dir).then(|| meta.as_ref().map(|m| m.len())).flatten(),
                                modified: meta.and_then(|m| m.modified().ok()),
                                link: false,
                            }
                        });
                        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                        g.1.insert(uploaded_key.clone());
                        g.0.insert(uploaded_key, refreshed);
                    }
                    if remove && !kept {
                        crate::ops::trash_context().delete(&sources[*i]).map_err(|e| tr!("servers.uploaded_but_couldnt_move_the", error = e))?;
                    }
                    Ok(())
                }
            })
            .collect()
    };
    // A file cut short by a sleep is sent again where a second sending replaces the first (a
    // file server's path), not where it would be a second file. A folder isn't: what of it
    // arrived would be taken for conflicts.
    let is_file = files.clone();
    let again = move |_: &(Taken, Vec<bool>, Went), i: usize| by_path && files[i];
    let step = move |c: &mut dyn Conn, shared: &(Taken, Vec<bool>, Went), rows: &[(usize, &Progress)], on_dispatched: &dyn Fn()| {
        let _ = (&finish_guard, &sub_guard);
        step(c, shared, rows, on_dispatched)
    };
    transfer(s, &server, reload, at_once, ticket, is_file, batch, prepare, |(_, small, _): &(_, Vec<bool>, _), i| small[i], again, step);
}

/// Returns lowercased basenames that appear more than once in `sources` (e.g. `A/report.txt`
/// and `B/report.txt` from multi-parent expanded Details selection).
pub(crate) fn colliding_upload_keys(sources: &[PathBuf]) -> HashSet<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for src in sources {
        if let Some(name) = src.file_name() {
            *counts.entry(name.to_string_lossy().to_lowercase()).or_default() += 1;
        }
    }
    counts.into_iter().filter(|(_, n)| *n > 1).map(|(k, _)| k).collect()
}

/// `name`, or the first "nome (2).ext" whose lowercase isn't in `taken` (lowercased names).
pub(crate) fn free_name(name: &str, is_dir: bool, taken: &HashSet<String>) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => name.split_at(i),
        _ => (name, ""),
    };
    (2..).map(|k| format!("{stem} ({k}){ext}")).find(|n| !taken.contains(&n.to_lowercase())).expect("some number is free")
}

/// `name`, or the first "nome (2).ext" whose lowercase isn't in `taken` or `reserved`.
/// When `name` itself is not in `taken`, it is returned as-is so a source's own name in
/// `reserved` does not force a rename unless it collides with `taken`.
pub(crate) fn free_name_avoiding(
    name: &str,
    is_dir: bool,
    taken: &HashSet<String>,
    reserved: &HashSet<String>,
) -> String {
    if !taken.contains(&name.to_lowercase()) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => name.split_at(i),
        _ => (name, ""),
    };
    (2..)
        .map(|k| format!("{stem} ({k}){ext}"))
        .find(|n| {
            let k = n.to_lowercase();
            !taken.contains(&k) && !reserved.contains(&k)
        })
        .expect("some number is free")
}

/// A file or a folder and all it holds, from the computer to `target` on the server.
/// Sets `wrote` once any file finishes uploading, so a newly created folder cancelled mid-way
/// keeps completed files and is removed only if it ended up empty.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn send(c: &mut dyn Conn, server: &Server, src: &Path, target: &str, merge: bool, dst_place: &str, resolver: &Resolver, kept: &mut bool, wrote: &mut bool, p: &Progress) -> Result<(), String> {
    send_at(c, server, src, target, merge, dst_place, resolver, kept, wrote, p, 0)
}

#[allow(clippy::too_many_arguments)]
fn send_at(
    c: &mut dyn Conn,
    server: &Server,
    src: &Path,
    target: &str,
    merge: bool,
    dst_place: &str,
    resolver: &Resolver,
    kept: &mut bool,
    wrote: &mut bool,
    p: &Progress,
    depth: usize,
) -> Result<(), String> {
    if p.cancelled() {
        return Err(CANCELLED.into());
    }
    if depth > 0 && !p.wait_if_paused() {
        return Err(CANCELLED.into());
    }
    if src.is_dir() {
        let existing: HashMap<String, Item> = if merge {
            c.list(target)?.into_iter().map(|i| (i.name.to_lowercase(), i)).collect()
        } else {
            c.mkdir(target)?;
            HashMap::new()
        };
        let mut taken: HashSet<String> = existing.keys().cloned().collect();
        let mut child_wrote = false;
        let filled = (|| -> Result<(), String> {
            let items = std::fs::read_dir(src).map_err(|e| tr!("servers.couldnt_read_src_error", src = src.display(), error = e))?;
            // Where the server takes files in batches, the folder's small files go together.
            let (most, largest) = c.batches();
            let mut small = Vec::new();
            for item in items {
                if !p.wait_if_paused() {
                    return Err(CANCELLED.into());
                }
                let item = item.map_err(|e| tr!("servers.couldnt_read_src_error", src = src.display(), error = e))?;
                let from = item.path();
                let raw_name = item.file_name().to_string_lossy().into_owned();
                let is_dir = from.is_dir();
                let key = raw_name.to_lowercase();
                let (child_name, child_merge) = match existing.get(&key) {
                    None => {
                        let chosen = if taken.contains(&key) { free_name(&raw_name, is_dir, &taken) } else { raw_name.clone() };
                        taken.insert(chosen.to_lowercase());
                        (chosen, false)
                    }
                    Some(ex) if is_dir && ex.is_dir => (ex.name.clone(), true),
                    Some(ex) => {
                        let renamed = free_name(&raw_name, is_dir, &taken);
                        let src_info = FileInfo::local(&from).unwrap_or_else(|| FileInfo {
                            name: raw_name.clone(),
                            place: src.display().to_string(),
                            is_dir,
                            size: None,
                            modified: None,
                            kind: conflict::kind_of(&raw_name, is_dir, None),
                        });
                        let src_ref = (!is_dir).then(|| crate::compare::CompareRef::Local(from.clone()));
                        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Server {
                            server: Box::new(server.clone()),
                            path: child(target, &ex.name),
                        });
                        match resolver.resolve_with_refs(src_info, FileInfo::remote(ex, dst_place.to_string()), src_ref, dst_ref, renamed, || p.cancelled()) {
                            Decision::Cancel => return Err(CANCELLED.into()),
                            Decision::Skip => {
                                *kept = true;
                                p.unsize(ops::measure(&from, &|| p.cancelled()));
                                continue;
                            }
                            Decision::Replace if !is_dir && !ex.is_dir => (ex.name.clone(), false),
                            Decision::KeepBoth | Decision::Replace => {
                                let free = free_name(&raw_name, is_dir, &taken);
                                taken.insert(free.to_lowercase());
                                (free, false)
                            }
                        }
                    }
                };
                let to = child(target, &child_name);
                match item.metadata() {
                    Ok(m) if !is_dir && most > 1 && m.is_file() && m.len() <= largest => small.push((to, from)),
                    _ => {
                        let next_place = if is_dir { child_place(dst_place, &child_name) } else { dst_place.to_string() };
                        let done = send_at(c, server, &from, &to, child_merge, &next_place, resolver, kept, &mut child_wrote, p, depth + 1);
                        if matches!(&done, Err(e) if e == CANCELLED) && !is_dir && !existing.contains_key(&child_name.to_lowercase()) {
                            let _ = c.remove_file(&to);
                        }
                        done?;
                    }
                }
            }
            for files in small.chunks(most.max(1)) {
                if !p.wait_if_paused() {
                    return Err(CANCELLED.into());
                }
                let mut last = vec![0u64; files.len()];
                let sent = c.upload_files(files, &mut |k, n| {
                    p.reached(&mut last[k], n);
                    p.wait_if_paused()
                });
                let mut first_err = None;
                for res in sent {
                    match res.map_err(cancelled) {
                        Ok(()) => child_wrote = true,
                        Err(e) => {
                            // Atomic batch providers commit nothing on cancel, so avoid firing
                            // per-file deletes for an uncommitted batch.
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                if let Some(e) = first_err {
                    return Err(e);
                }
            }
            Ok(())
        })();
        if child_wrote {
            *wrote = true;
        }
        if matches!(&filled, Err(e) if e == CANCELLED) && !merge && !child_wrote && c.list(target).is_ok_and(|items| items.is_empty()) {
            let _ = c.remove_dir(target);
        }
        return filled;
    }
    let mut last = 0;
    c.upload_file(target, src, &mut |n| {
        p.reached(&mut last, n);
        p.wait_if_paused()
    })
    .map(|_| {
        *wrote = true;
    })
    .map_err(cancelled)
}

struct TempDirGuard(std::path::PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn create_empty_file_on_conn(
    c: &mut dyn Conn,
    dir: &str,
    name: &str,
    shown_name: &str,
) -> Result<Entry, String> {
    let target = child(dir, name);
    if c.stat(&target).map_err(|e| e.to_string())?.is_some() {
        return Err(tr!("actions.already_exists_name", name = shown_name));
    }
    let mut empty = std::io::empty();
    c.upload(&target, &mut empty, 0, &mut |_| true).map_err(|e| e.to_string())?;
    Ok(c.stat(&target)
        .ok()
        .flatten()
        .map(entry)
        .unwrap_or_else(|| Entry {
            id: target,
            name: name.to_string(),
            is_dir: false,
            size: Some(0),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }))
}

pub(crate) fn download_tree_from_conn(
    c: &mut dyn Conn,
    remote_dir: &str,
    name: &str,
    is_dir: bool,
    local_parent: &std::path::Path,
    progress: Option<&crate::ops::Progress>,
) -> Result<std::path::PathBuf, String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
        return Err(tr!("archive.invalid_entry_path", path = name));
    }
    if progress.is_some_and(crate::ops::Progress::cancelled) {
        return Err(crate::ops::CANCELLED.into());
    }
    let remote_path = child(remote_dir, name);
    let safe_name = crate::ops::windows_name(name);
    let safe_name = if safe_name.is_empty() || safe_name == "." || safe_name == ".." {
        "item".to_string()
    } else {
        safe_name
    };
    let local_target = local_parent.join(safe_name);
    if is_dir {
        std::fs::create_dir_all(&local_target).map_err(|e| tr!("common.couldnt_create_dir_error", dir = local_target.display(), error = e))?;
        let children = c.list(&remote_path).map_err(|e| e.to_string())?;
        for item in children {
            download_tree_from_conn(c, &remote_path, &item.name, item.is_dir, &local_target, progress)?;
        }
    } else {
        if let Some(parent) = local_target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| tr!("common.couldnt_create_dir_error", dir = parent.display(), error = e))?;
        }
        let mut out = std::fs::File::create(&local_target)
            .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
        let mut prev = 0u64;
        c.download(&remote_path, &mut out, &mut |n| {
            let delta = n.saturating_sub(prev);
            prev = n;
            if let Some(p) = progress {
                p.bytes.fetch_add(delta, std::sync::atomic::Ordering::Relaxed);
                !p.cancelled()
            } else {
                true
            }
        })
        .map_err(|e| {
            if progress.is_some_and(crate::ops::Progress::cancelled) {
                crate::ops::CANCELLED.into()
            } else {
                e.to_string()
            }
        })?;
        drop(out);
    }
    Ok(local_target)
}

fn upload_local_file_on_conn(
    c: &mut dyn Conn,
    local: &Path,
    len: u64,
    remote_target: &str,
    progress: Option<&Progress>,
    remove_on_cancel: bool,
) -> Result<(), String> {
    let mut file = std::fs::File::open(local).map_err(|e| tr!("common.couldnt_read_local_error", local = local.display(), error = e))?;
    let mut prev = 0u64;
    c.upload(remote_target, &mut file, len, &mut |n| {
        let delta = n.saturating_sub(prev);
        prev = n;
        if let Some(p) = progress {
            p.bytes.fetch_add(delta, Ordering::Relaxed);
            !p.cancelled()
        } else {
            true
        }
    })
    .map_err(|e| {
        if progress.is_some_and(Progress::cancelled) {
            if remove_on_cancel {
                let _ = c.remove_file(remote_target);
            }
            CANCELLED.into()
        } else {
            e.to_string()
        }
    })
}

pub(crate) fn upload_dir_to_conn(
    c: &mut dyn Conn,
    local_dir: &std::path::Path,
    remote_dir: &str,
    progress: Option<&crate::ops::Progress>,
) -> Result<usize, String> {
    let mut uploaded = 0usize;
    let rd = std::fs::read_dir(local_dir).map_err(|e| tr!("common.couldnt_read_local_error", local = local_dir.display(), error = e))?;
    let mut entries = Vec::new();
    for res in rd {
        let de = res.map_err(|e| tr!("common.couldnt_read_local_error", local = local_dir.display(), error = e))?;
        entries.push(de);
    }
    entries.sort_by_key(|e| e.file_name());
    for de in entries {
        if progress.is_some_and(crate::ops::Progress::cancelled) {
            return Err(crate::ops::CANCELLED.into());
        }
        let name = de.file_name().to_string_lossy().into_owned();
        let path = de.path();
        let meta = std::fs::symlink_metadata(&path).map_err(|e| tr!("common.couldnt_read_local_error", local = path.display(), error = e))?;
        let remote_target = child(remote_dir, &name);
        if meta.is_dir() {
            c.mkdir(&remote_target).map_err(|e| e.to_string())?;
            uploaded += 1;
            uploaded += upload_dir_to_conn(c, &path, &remote_target, progress)?;
        } else {
            upload_local_file_on_conn(c, &path, meta.len(), &remote_target, progress, false)?;
            uploaded += 1;
        }
    }
    Ok(uploaded)
}

pub fn new_file(s: &mut State, pane: usize, loc: &Location, name: String) {
    let Some((sv, dir)) = target(loc) else { return };
    let sv = sv.clone();
    let loc = loc.clone();
    let shown = crate::model::shown(&name);
    s.status = tr!("actions.creating_file_shown_name", shown_name = &shown);
    let pool = s.servers.pool.clone();
    crate::background(s, move |emit| {
        let created = with(&pool, &sv, |c| create_empty_file_on_conn(c, &dir, &name, &shown));
        let (entry_id, res) = match created {
            Ok(entry) => (entry.id, Ok(())),
            Err(e) => (String::new(), Err(e)),
        };
        emit(Msg::NewFileDone { pane, loc, entry_id, name: shown, res });
    });
}

pub(crate) fn duplicate_on_conn(
    c: &mut dyn Conn,
    dir: &str,
    items: &[(String, bool)],
    batch: &crate::transfers::Batch,
) -> Result<String, String> {
    let mut taken: HashSet<String> = c
        .list(dir)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|i| i.name.to_lowercase())
        .collect();
    let mut done = 0usize;
    for (idx, (name, is_dir)) in items.iter().enumerate() {
        let p = &batch.rows()[idx];
        if p.cancelled() || !p.begin() {
            p.end(Err(crate::ops::CANCELLED.into()));
            continue;
        }
        let copy_candidate = tr!("actions.copy_of_name", name = name);
        let copy_name = free_name(&copy_candidate, *is_dir, &taken);
        taken.insert(copy_name.to_lowercase());
        let remote_copy = child(dir, &copy_name);
        let res = (|| -> Result<(), String> {
            let stage = TempDirGuard::new("oe-srv-dup")?;
            let downloaded = download_tree_from_conn(c, dir, name, *is_dir, stage.path(), Some(p))?;
            if *is_dir {
                c.mkdir(&remote_copy).map_err(|e| e.to_string())?;
                upload_dir_to_conn(c, &downloaded, &remote_copy, Some(p))?;
            } else {
                let len = std::fs::metadata(&downloaded)
                    .map_err(|e| tr!("common.couldnt_read_local_error", local = downloaded.display(), error = e))?
                    .len();
                upload_local_file_on_conn(c, &downloaded, len, &remote_copy, Some(p), true)?;
            }
            Ok(())
        })();
        if res.is_ok() {
            done += 1;
        }
        p.end(res);
    }
    if let Err(e) = batch.summary() {
        Err(e)
    } else {
        Ok(tn!("actions.duplicated_items", done))
    }
}

pub fn duplicate(s: &mut State, loc: &Location, items: Vec<Entry>) {
    let Some((sv, dir)) = target(loc) else { return };
    let sv = sv.clone();
    let loc_clone = loc.clone();
    let rows: Vec<(crate::transfers::End, crate::transfers::End)> = items
        .iter()
        .map(|e| (end(loc, Some(&e.name)), end(loc, None)))
        .collect();
    let batch = crate::transfers::queue(&mut s.transfers, s.waker.clone(), crate::transfers::Op::Copy, rows);
    let item_pairs: Vec<(String, bool)> = items.into_iter().map(|e| (e.name, e.is_dir)).collect();
    let pool = s.servers.pool.clone();
    let ticket = s.transfer_lanes.server.register();
    crate::background(s, move |emit| {
        let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
            emit(Msg::Done { reload: vec![loc_clone], result: batch.summary() });
            return;
        };
        let result = with(&pool, &sv, |c| duplicate_on_conn(c, &dir, &item_pairs, &batch));
        if result.is_err() {
            batch.abandon(result.as_ref().err().unwrap());
        }
        emit(Msg::Done { reload: vec![loc_clone], result });
    });
}

pub fn open_recent_file(s: &mut State, server: Server, path: Vec<String>, name: String, id: String) {
    let loc = folder(&server, path);
    let Some((_, dir)) = target(&loc) else {
        let shown = crate::model::shown(&name);
        crate::actions::mark_bookmark_missing(s, &id);
        s.status = tr!("actions.recent_target_missing", name = &shown);
        return;
    };
    let remote_file = child(&dir, &name);
    let shown = crate::model::shown(&name);
    s.status = tr!("actions.opening_shown", shown = &shown);
    let pool = s.servers.pool.clone();
    crate::background(s, move |emit| {
        let dl = with(&pool, &server, |c| {
            let Some(item) = c.stat(&remote_file).map_err(|e| e.to_string())? else {
                return Err(tr!("actions.recent_target_missing", name = &shown));
            };
            if item.is_dir {
                return Err(tr!("actions.recent_target_missing", name = &shown));
            }
            let dir_local = std::env::temp_dir().join("openexplorer-open");
            let _ = std::fs::create_dir_all(&dir_local);
            let local_file = crate::ops::unique_in(&dir_local, &name);
            let mut out = std::fs::File::create(&local_file)
                .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
            c.download(&remote_file, &mut out, &mut |_| true).map_err(|e| e.to_string())?;
            drop(out);
            Ok(local_file)
        });
        match dl {
            Ok(local_file) => {
                emit(Msg::BookmarkOk { id });
                if let Err(e) = crate::ops::open(&local_file) {
                    emit(Msg::Done { reload: Vec::new(), result: Err(e) });
                } else {
                    emit(Msg::Done { reload: Vec::new(), result: Ok(String::new()) });
                }
            }
            Err(message) => {
                emit(Msg::BookmarkMissing { id, message });
            }
        }
    });
}

/// Recortar and Colar within one server: each item moves into the folder `to` shows.
pub fn move_within(s: &mut State, from: &Location, items: Vec<Entry>, to: &Location, reload: Vec<Location>) {
    let Some((server, dst)) = target(to).map(|(sv, d)| (sv.clone(), d)) else { return };
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(from, e)).collect();
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), Op::Move, items.iter().map(|e| (end(from, Some(&e.name)), end(to, None))));
    let at = server.clone();
    let (batch_done, finish_guard) = transfers::FinishGuard::pair();
    transfers::track_moving(&mut s.moving, &mut s.moving_version, from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
    let ticket = s.transfer_lanes.server.register();
    undo::server_job_queued(s, &server, ticket, batch, reload, |n| tr!("servers.move_items", items = undo::items(n)), move |c, batch, rec| {
        let _finish_guard = finish_guard;
        let pinned = pin_all(c, &paths);
        // As many at once as the server takes in a batch (Dropbox's), else one at a time.
        let most = c.batches().0.max(1);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let mut more = true;
        while more {
            let mut rows = Vec::new();
            while rows.len() < most {
                let Some((i, p)) = batch.next(&next) else {
                    more = false;
                    break;
                };
                let (e, path) = (&items[i], &paths[i]);
                let into = child(&dst, &e.name);
                if *path == into {
                    p.end(Ok(()));
                } else if e.is_dir && (dst == *path || dst.starts_with(&format!("{path}/"))) {
                    p.end(Err(tr!("common.cant_move_the_folder_name", name = e.name)));
                } else {
                    rows.push((i, p, into));
                }
            }
            if rows.is_empty() {
                continue;
            }
            let moves: Vec<(String, String)> = rows.iter().map(|(i, _, into)| (pinned[*i].clone(), into.clone())).collect();
            for ((i, p, into), moved) in rows.into_iter().zip(c.rename_many(&moves)) {
                if moved.is_ok() {
                    rec.add([undo::Step::ServerMove { server: at.clone(), from: into, to: paths[i].clone() }]);
                }
                p.end(moved);
            }
        }
        batch.summary()
    });
}

/// Deletes `items` of `loc` from the server, for good.
pub fn delete(s: &mut State, loc: &Location, items: Vec<Entry>, reload: Vec<Location>, gone: crate::encrypted::Gone) {
    let Location::Server { server, .. } = loc else { return };
    let paths: Vec<(String, bool)> = items.iter().filter_map(|e| path_of(loc, e).map(|p| (p, e.is_dir))).collect();
    job(s, server, reload, move |c| delete_each(c, &paths, &gone));
}

/// Deletes each of `paths` (and whether it's a folder) in turn, up to the first that fails,
/// telling `gone` of each deleted.
pub(super) fn delete_each(c: &mut dyn Conn, paths: &[(String, bool)], gone: &crate::encrypted::Gone) -> Result<String, String> {
    let pinned = pin_all(c, &paths.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>());
    for (i, ((path, is_dir), at)) in paths.iter().zip(&pinned).enumerate() {
        c.remove(at, *is_dir).map_err(|e| {
            let done = if i == 0 { String::new() } else { tr!("common.already_deleted_for_good_done", done = i) };
            tr!("common.couldnt_delete_path_error_done", path, error = e, done)
        })?;
        gone.done(path);
    }
    Ok(tn!("servers.deleted_for_good", paths.len()))
}

/// Renames `item` of `loc` to `name`, or with no item makes folder `name` in the folder shown.
pub fn name(s: &mut State, pane: usize, loc: &Location, item: Option<Entry>, name: String) {
    let Location::Server { server, path, .. } = loc else { return };
    let reload = vec![loc.clone()];
    let shown_name = shown(&name);
    match item {
        Some(item) => {
            let Some(from) = path_of(loc, &item) else { return };
            let to = child(from.rsplit_once('/').map_or("", |(d, _)| d), &name);
            // The encrypted folders kept in it follow it by what's recorded (`undo::arrived`).
            let (what, at) = (tr!("common.rename_name_to_new_name", name = item.name, new_name = name), Server::clone(server));
            let (tell, here) = (crate::actions::teller(s), loc.clone());
            undo::server_job(s, server, reload, move |_| what, move |c, rec| {
                c.rename(&from, &to)?;
                rec.add([undo::Step::ServerMove { server: at, from: to, to: from }]);
                if !here.finds() {
                    tell(Msg::RevealOnDone(crate::PendingReveal { pane, loc: here.clone(), id: name.clone(), name: shown_name }));
                }
                tell(renamed_on_server(&here, &item, &name));
                if let Some(msg) = rename_settled(&here) {
                    tell(msg);
                }
                Ok(tr!("common.renamed_to_name", name))
            });
        }
        None => {
            let to = child(&server.path(path), &name);
            let (what, at) = (tr!("common.create_the_folder_name", name), Server::clone(server));
            let (tell, here) = (crate::actions::teller(s), loc.clone());
            undo::server_job(s, server, reload, move |_| what, move |c, rec| {
                c.mkdir(&to)?;
                rec.add([undo::Step::ServerRemoveDir { server: at, path: to }]);
                tell(Msg::RevealOnDone(crate::PendingReveal { pane, loc: here, id: name.clone(), name: shown_name }));
                Ok(tr!("common.folder_name_created", name))
            });
        }
    }
}
