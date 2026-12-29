use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use openexplorer_i18n::{t, tn, tr};
use serde::Serialize;

use crate::State;
use crate::actions::{self, ClipMode, Dialog};
use crate::conflict::Choice;
use crate::model::{Entry, Location, Space, format_size_exact};
use crate::ops::{Progress, Stage};

use super::resolve::{
    PathSpec, RemoteKind, ResolvedSource, check_dest_relation, child_folder_loc, dest_has_name, display_item,
    ensure_folder, exact_name_matches, existing_folder_loc, find_remote, list_pane, names_match, parse_local_path,
    parse_spec, resolve_item, resolve_source, server_place, split_dest_path, validate_dest,
};
use super::{INTERRUPTED, STOPPABLE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DestExisting {
    None,
    File,
    Dir,
}

struct TrackedRow {
    name: String,
    is_dir: bool,
    dest_existing: DestExisting,
    progress: Arc<Progress>,
    reported: bool,
}

impl TrackedRow {
    fn is_type_clash(&self) -> bool {
        (self.is_dir && self.dest_existing == DestExisting::File) || (!self.is_dir && self.dest_existing == DestExisting::Dir)
    }
}

pub(super) fn format_elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.2}s")
    } else if secs < 3600.0 {
        let mins = (secs / 60.0).floor() as u64;
        format!("{mins}m {:.1}s", secs - (mins as f64) * 60.0)
    } else {
        let total = secs as u64;
        format!("{}h {}m {}s", total / 3600, (total % 3600) / 60, total % 60)
    }
}

pub(super) fn bytes_per_second(bytes: u64, elapsed: Duration) -> u64 {
    let secs = elapsed.as_secs_f64();
    if bytes > 0 && secs > 0.0 {
        (bytes as f64 / secs) as u64
    } else {
        0
    }
}

pub(super) fn format_speed(bytes: u64, elapsed: Duration) -> String {
    let bps = bytes_per_second(bytes, elapsed);
    if bps > 0 {
        format!("{}/s", format_size_exact(bps))
    } else {
        "0 B/s".to_string()
    }
}

pub(super) fn write_transfers_line(out: &mut dyn Write, transfers: usize, connections: Option<&str>) {
    match connections {
        Some(c) => {
            let _ = writeln!(out, "{}", tr!("cli.stats_transfers_connections", transfers, connections = c));
        }
        None => {
            let _ = writeln!(out, "{}", tr!("cli.stats_transfers", transfers));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectionsJson {
    One(usize),
    Two(usize, usize),
}

impl Serialize for ConnectionsJson {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            ConnectionsJson::One(n) => serializer.serialize_u64(n as u64),
            ConnectionsJson::Two(a, b) => [a, b].serialize(serializer),
        }
    }
}

pub(super) fn concurrency_used(s: &State, from: &Location, to: &Location) -> (usize, Option<String>, Option<ConnectionsJson>) {
    let transfers = match (from, to) {
        (Location::Local(_) | Location::Found(_), Location::Local(_)) => 1,
        (Location::Local(_) | Location::Found(_), Location::Drive { .. } | Location::Server { .. }) => usize::from(s.settings.uploads),
        (Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. }, Location::Local(_)) => usize::from(s.settings.downloads),
        _ => 1,
    };
    let (connections, connections_json) = match (from, to) {
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id => {
            (Some(a.limit().to_string()), Some(ConnectionsJson::One(a.limit())))
        }
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) => {
            (Some(format!("{} / {}", a.limit(), b.limit())), Some(ConnectionsJson::Two(a.limit(), b.limit())))
        }
        (Location::Server { server, .. }, _) | (_, Location::Server { server, .. }) => {
            (Some(server.limit().to_string()), Some(ConnectionsJson::One(server.limit())))
        }
        _ => (None, None),
    };
    (transfers, connections, connections_json)
}

struct TransferStats<'a> {
    mode: ClipMode,
    update: bool,
    bytes: u64,
    done: usize,
    replaced: usize,
    skipped: usize,
    partly_moved: usize,
    errors: usize,
    elapsed: Duration,
    transfers: usize,
    connections: Option<&'a str>,
    connections_num: Option<ConnectionsJson>,
}

#[derive(Serialize)]
struct TransferStatsJson {
    bytes: u64,
    seconds: f64,
    bytes_per_second: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    copied: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    moved: Option<usize>,
    replaced: usize,
    skipped: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    partly_moved: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kept: Option<usize>,
    errors: usize,
    transfers: usize,
    connections: Option<ConnectionsJson>,
}

fn write_stats_json(out: &mut dyn Write, st: &TransferStats<'_>) {
    let secs = st.elapsed.as_secs_f64();
    let bps = bytes_per_second(st.bytes, st.elapsed);
    let (copied, moved, partly_moved, kept) = match st.mode {
        ClipMode::Copy => (Some(st.done), None, None, None),
        ClipMode::Cut => (None, Some(st.done), Some(st.partly_moved), Some(st.skipped + st.partly_moved + st.errors)),
    };
    let payload = TransferStatsJson {
        bytes: st.bytes,
        seconds: secs,
        bytes_per_second: bps,
        copied,
        moved,
        replaced: st.replaced,
        skipped: st.skipped,
        partly_moved,
        kept,
        errors: st.errors,
        transfers: st.transfers,
        connections: st.connections_num,
    };
    if let Ok(encoded) = serde_json::to_string(&payload) {
        let _ = writeln!(out, "{encoded}");
    }
}

fn emit_stats(out: &mut dyn Write, err: &mut dyn Write, json: bool, st: &TransferStats<'_>) {
    if json {
        write_stats_json(out, st);
    } else {
        write_stats(err, st);
    }
}

fn write_stats(err: &mut dyn Write, st: &TransferStats<'_>) {
    let speed = format_speed(st.bytes, st.elapsed);
    let _ = writeln!(err, "{}", tr!("cli.stats_transferred", size = format_size_exact(st.bytes), speed));
    let show_replaced = st.update || st.replaced > 0;
    match st.mode {
        ClipMode::Copy => {
            let line = if show_replaced {
                tr!("cli.stats_counts_update", copied = st.done, replaced = st.replaced, skipped = st.skipped, errors = st.errors)
            } else {
                tr!("cli.stats_counts", copied = st.done, skipped = st.skipped, errors = st.errors)
            };
            let _ = writeln!(err, "{line}");
        }
        ClipMode::Cut => {
            let kept = st.skipped + st.partly_moved + st.errors;
            let line = if show_replaced {
                tr!("cli.stats_move_counts_update", moved = st.done, replaced = st.replaced, skipped = st.skipped, kept, errors = st.errors)
            } else {
                tr!("cli.stats_move_counts", moved = st.done, skipped = st.skipped, kept, errors = st.errors)
            };
            let _ = writeln!(err, "{line}");
        }
    }
    let _ = writeln!(err, "{}", tr!("cli.stats_elapsed", elapsed = format_elapsed(st.elapsed)));
    write_transfers_line(err, st.transfers, st.connections);
}

/// Records which top-level items in `items` already exist in `dest_loc` (and whether each existing
/// item is a file or folder), so merged 0-byte folders, `--update` replacements, and file/folder
/// clashes are classified honestly without mutating the transfer engines.
fn dest_existing_info(s: &mut State, dest_loc: &Location, items: &[Entry], need_files: bool) -> Result<Vec<DestExisting>, String> {
    if !need_files && !items.iter().any(|e| e.is_dir) {
        return Ok(vec![DestExisting::None; items.len()]);
    }
    match dest_loc {
        Location::Local(dir) => {
            // Read `dir` once when probing many items and `dir` isn't huge (zero per-item stats on
            // fresh/small destinations); fall back to per-item `metadata` on large destinations.
            let dir_map: Option<HashMap<String, DestExisting>> = if items.len() >= 16 {
                let limit = items.len().saturating_mul(4);
                let mut map = HashMap::new();
                let mut ok = true;
                match std::fs::read_dir(dir) {
                    Ok(entries) => {
                        for entry in entries {
                            let Ok(entry) = entry else {
                                ok = false;
                                break;
                            };
                            if map.len() >= limit {
                                ok = false;
                                break;
                            }
                            let key = crate::ops::path_key(std::path::Path::new(&entry.file_name()));
                            let kind = match entry.file_type() {
                                Ok(ft) if ft.is_symlink() => match std::fs::metadata(entry.path()) {
                                    Ok(m) if m.is_dir() => DestExisting::Dir,
                                    Ok(_) => DestExisting::File,
                                    Err(_) => DestExisting::None,
                                },
                                Ok(ft) if ft.is_dir() => DestExisting::Dir,
                                Ok(_) => DestExisting::File,
                                Err(_) => DestExisting::None,
                            };
                            map.insert(key, kind);
                        }
                    }
                    Err(_) => ok = false,
                }
                ok.then_some(map)
            } else {
                None
            };
            Ok(items
                .iter()
                .map(|e| {
                    if let Some(map) = &dir_map {
                        let key = crate::ops::path_key(std::path::Path::new(&e.name));
                        if let Some(&kind) = map.get(&key) {
                            return kind;
                        }
                        let win = crate::ops::windows_name(&e.name);
                        if win != e.name {
                            let win_key = crate::ops::path_key(std::path::Path::new(&win));
                            if let Some(&kind) = map.get(&win_key) {
                                return kind;
                            }
                        }
                        return DestExisting::None;
                    }
                    let meta = std::fs::metadata(dir.join(&e.name)).or_else(|_| {
                        let win = crate::ops::windows_name(&e.name);
                        if win == e.name {
                            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
                        } else {
                            std::fs::metadata(dir.join(win))
                        }
                    });
                    match meta {
                        Ok(m) if m.is_dir() => DestExisting::Dir,
                        Ok(_) => DestExisting::File,
                        Err(_) => DestExisting::None,
                    }
                })
                .collect())
        }
        Location::Server { .. } => {
            let map: HashMap<String, bool> = list_pane(s, dest_loc.clone())?
                .into_iter()
                .map(|e| (e.name.to_lowercase(), e.is_dir))
                .collect();
            Ok(items
                .iter()
                .map(|e| match map.get(&e.name.to_lowercase()) {
                    Some(true) => DestExisting::Dir,
                    Some(false) => DestExisting::File,
                    None => DestExisting::None,
                })
                .collect())
        }
        _ => {
            let map: HashMap<String, bool> = list_pane(s, dest_loc.clone())?
                .into_iter()
                .map(|e| (e.name, e.is_dir))
                .collect();
            Ok(items
                .iter()
                .map(|e| match map.get(&e.name) {
                    Some(true) => DestExisting::Dir,
                    Some(false) => DestExisting::File,
                    None => DestExisting::None,
                })
                .collect())
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TransferOpts {
    pub(super) mode: ClipMode,
    pub(super) transfers: Option<u8>,
    pub(super) verbose: bool,
    pub(super) progress: bool,
    pub(super) update: bool,
    pub(super) dry_run: bool,
    pub(super) json: bool,
    pub(super) err_tty: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ProgressSnap {
    pub(super) done_bytes: u64,
    pub(super) total_bytes: u64,
    pub(super) all_sized: bool,
    pub(super) items_done: usize,
    pub(super) items_total: usize,
    pub(super) speed_bps: f64,
    pub(super) elapsed: Duration,
}

fn summarize_progress(rows: &[TrackedRow], speed_bps: f64, elapsed: Duration) -> ProgressSnap {
    let mut done_bytes = 0u64;
    let mut total_bytes = 0u64;
    let mut all_sized = true;
    let mut items_done = 0usize;
    for row in rows {
        let p = &row.progress;
        let stage = p.stage();
        if p.over() {
            items_done += 1;
        }
        if stage == Stage::Skipped {
            continue;
        }
        done_bytes = done_bytes.saturating_add(p.bytes.load(Ordering::Relaxed));
        total_bytes = total_bytes.saturating_add(p.total.load(Ordering::Relaxed));
        if !p.sized.load(Ordering::Relaxed) && !p.over() {
            all_sized = false;
        }
    }
    ProgressSnap { done_bytes, total_bytes, all_sized, items_done, items_total: rows.len(), speed_bps, elapsed }
}

/// Formats one live progress line for `-P` / `--progress`.
///
/// - When `total_bytes > 0`: `done / total`, `%` (or `-` while unsized), speed, ETA (only when
///   every row is `sized`, else `-`), elapsed.
/// - When `total_bytes == 0` and `done_bytes > 0` (unsized stream): bytes moved, speed, ETA `-`,
///   elapsed.
/// - When `total_bytes == 0` and `done_bytes == 0` (e.g. Drive server-side copies): items done /
///   items, elapsed, with no fake percentage.
pub(super) fn format_progress_line(snap: &ProgressSnap) -> String {
    let elapsed = format_elapsed(snap.elapsed);
    let speed = if snap.speed_bps > 0.0 {
        format!("{}/s", format_size_exact(snap.speed_bps as u64))
    } else {
        "-".to_string()
    };
    if snap.total_bytes > 0 {
        let pair = crate::transfers::pair(snap.done_bytes, snap.total_bytes);
        let (percent, eta) = if snap.all_sized {
            let frac = (snap.done_bytes as f64 / snap.total_bytes as f64).min(1.0);
            let pct = format!("{}%", (frac * 100.0).floor() as u64);
            let eta = if snap.done_bytes >= snap.total_bytes {
                crate::transfers::hms(0.0)
            } else if snap.speed_bps > 0.0 {
                crate::transfers::hms(snap.total_bytes.saturating_sub(snap.done_bytes) as f64 / snap.speed_bps)
            } else {
                "-".to_string()
            };
            (pct, eta)
        } else {
            ("-".to_string(), "-".to_string())
        };
        return tr!("cli.progress_bytes", pair, percent, speed, eta, elapsed);
    }
    if snap.done_bytes > 0 {
        return tr!("cli.progress_unsized", size = format_size_exact(snap.done_bytes), speed, elapsed);
    }
    tr!("cli.progress_items", done = snap.items_done, items = tn!("common.items", snap.items_total), elapsed)
}

struct ProgressLine {
    enabled: bool,
    tty: bool,
    interval: Duration,
    last_draw: Option<Instant>,
    last_len: usize,
    shown_inline: bool,
}

impl ProgressLine {
    fn new(enabled: bool, tty: bool) -> ProgressLine {
        ProgressLine {
            enabled,
            tty,
            interval: if tty { Duration::from_millis(200) } else { Duration::from_secs(1) },
            last_draw: None,
            last_len: 0,
            shown_inline: false,
        }
    }

    fn clear(&mut self, err: &mut dyn Write) {
        if self.shown_inline {
            let _ = write!(err, "\r{}\r", " ".repeat(self.last_len));
            let _ = err.flush();
            self.shown_inline = false;
            self.last_len = 0;
        }
    }

    fn maybe_draw(&mut self, rows: &[TrackedRow], started: Instant, force: bool, err: &mut dyn Write) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        let ready = match self.last_draw {
            Some(prev) => force || now.duration_since(prev) >= self.interval,
            None => {
                force
                    || now.duration_since(started) >= Duration::from_millis(200)
                    || rows.iter().any(|r| r.progress.sized.load(Ordering::Relaxed) || r.progress.bytes.load(Ordering::Relaxed) > 0)
            }
        };
        if !ready {
            return;
        }
        let done_now: u64 = rows
            .iter()
            .filter(|r| r.progress.stage() != Stage::Skipped)
            .map(|r| r.progress.bytes.load(Ordering::Relaxed))
            .sum();
        // The average since the start: uploads count their bytes in big jumps, so a speed over
        // the last redraw alone read 0 B/s for seconds while data flowed, then spiked. Unknown
        // ("-") for the first second, when one jump would read as a burst.
        let elapsed = now.duration_since(started);
        let secs = elapsed.as_secs_f64();
        let speed_bps = if secs >= 1.0 { done_now as f64 / secs } else { 0.0 };
        self.last_draw = Some(now);

        let snap = summarize_progress(rows, speed_bps, elapsed);
        let mut line = format_progress_line(&snap);
        if self.tty {
            // One row of an 80-column console at most: a longer line wraps, and `\r` would
            // only go back to its last row.
            if line.chars().count() > 79 {
                line = line.chars().take(79).collect();
            }
            let chars = line.chars().count();
            let pad = self.last_len.saturating_sub(chars);
            let _ = write!(err, "\r{line}{}", " ".repeat(pad));
            let _ = err.flush();
            self.last_len = chars;
            self.shown_inline = true;
        } else {
            let _ = writeln!(err, "{line}");
            let _ = err.flush();
        }
    }
}

/// Returns the names of `Stage::Done` top-level folder rows whose source folder still exists
/// after a `ClipMode::Cut` transfer (e.g. a merged folder where some children were skipped).
/// Remote sources issue at most one parent listing at the end, and none if no folder row is Done.
fn remaining_source_dirs(s: &mut State, mode: ClipMode, from_loc: &Location, rows: &[TrackedRow]) -> HashSet<String> {
    let mut still = HashSet::new();
    if mode != ClipMode::Cut {
        return still;
    }
    let done_dirs: Vec<&TrackedRow> = rows.iter().filter(|r| r.is_dir && r.progress.stage() == Stage::Done).collect();
    if done_dirs.is_empty() {
        return still;
    }
    match from_loc {
        Location::Local(src_dir) => {
            for r in done_dirs {
                if src_dir.join(&r.name).exists() {
                    still.insert(r.name.clone());
                }
            }
        }
        _ => {
            match list_pane(s, from_loc.clone()) {
                Ok(entries) => {
                    for r in done_dirs {
                        if entries.iter().any(|e| e.is_dir && e.name == r.name) {
                            still.insert(r.name.clone());
                        }
                    }
                }
                // Unknown: say still at the source rather than claim a move that may not be whole.
                Err(_) => still.extend(done_dirs.iter().map(|r| r.name.clone())),
            }
        }
    }
    still
}

pub(super) struct TransferRunResult {
    pub(super) bytes: u64,
    pub(super) done: usize,
    pub(super) replaced: usize,
    pub(super) skipped: usize,
    pub(super) partly_moved: usize,
    pub(super) errors: usize,
    pub(super) elapsed: Duration,
    pub(super) transfers: usize,
    pub(super) connections: Option<String>,
    pub(super) connections_num: Option<ConnectionsJson>,
}

impl TransferRunResult {
    fn as_stats(&self, mode: ClipMode, update: bool) -> TransferStats<'_> {
        TransferStats {
            mode,
            update,
            bytes: self.bytes,
            done: self.done,
            replaced: self.replaced,
            skipped: self.skipped,
            partly_moved: self.partly_moved,
            errors: self.errors,
            elapsed: self.elapsed,
            transfers: self.transfers,
            connections: self.connections.as_deref(),
            connections_num: self.connections_num,
        }
    }
}

pub(super) fn apply_transfer_limit(s: &mut State, transfers: Option<u8>) {
    s.local_transfers_cap = transfers.map(|n| usize::from(n).max(1));
    if let Some(n) = transfers {
        s.settings.uploads = n;
        s.settings.downloads = n;
        s.upload_slots.set_limit(usize::from(n));
        s.download_slots.set_limit(usize::from(n));
    }
}

/// Runs a transfer of `items` from `from_loc` into `dest_loc` through `actions::transfer_to`,
/// answering conflicts with `Choice::ReplaceNewer` (`opts.update`) or `Choice::Skip`.
pub(super) fn run_transfer_locs(
    s: &mut State,
    from_loc: Location,
    items: Vec<Entry>,
    dest_loc: Location,
    opts: TransferOpts,
    err: &mut dyn Write,
) -> Result<TransferRunResult, String> {
    let (transfers_used, connections, connections_num) = concurrency_used(s, &from_loc, &dest_loc);
    let started = Instant::now();
    let local_transfers = |mode: ClipMode| match (&from_loc, &dest_loc) {
        (Location::Local(src_dir), Location::Local(dst)) if items.is_empty() => {
            crate::ops::copy_threads_for_folders(mode == ClipMode::Cut, &[src_dir.as_path()], dst, s.local_transfers_cap)
        }
        (Location::Local(_) | Location::Found(_), Location::Local(dst)) => {
            let sources: Vec<PathBuf> = items.iter().filter_map(|e| from_loc.local_path(e)).collect();
            crate::ops::copy_threads_capped(mode == ClipMode::Cut, &sources, dst, s.local_transfers_cap)
        }
        _ => transfers_used,
    };
    if items.is_empty() {
        return Ok(TransferRunResult {
            bytes: 0,
            done: 0,
            replaced: 0,
            skipped: 0,
            partly_moved: 0,
            errors: 0,
            elapsed: started.elapsed(),
            transfers: local_transfers(opts.mode),
            connections,
            connections_num,
        });
    }

    let _keep_awake = crate::power::acquire_system_keep_awake();

    // As the app does (see `actions::copies_instead`), said here and counted as a copy.
    let mut opts = opts;
    if actions::copies_instead(s, opts.mode, &from_loc, &items, &dest_loc) {
        opts.mode = ClipMode::Copy;
        let _ = writeln!(err, "{}", t!("encrypted.copying_not_moving_it_holds"));
    }
    // A local copy or move goes as many files at once as its disks take, capped by `--transfers`
    // when given (see `local_transfer`).
    let transfers_used = local_transfers(opts.mode);
    let existed = dest_existing_info(s, &dest_loc, &items, opts.update)?;
    let before = s.transfers.len();
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();
    actions::transfer_to(s, opts.mode, from_loc.clone(), items.clone(), dest_loc);
    if s.transfers.len() == before {
        let msg = if s.status.is_empty() { t!("actions.cant_paste_here").into() } else { s.status.clone() };
        return Err(msg);
    }

    let mut rows: Vec<TrackedRow> = s.transfers[before..]
        .iter()
        .enumerate()
        .map(|(i, t)| TrackedRow {
            name: items.get(i).map_or_else(|| t.from.text.clone(), |e| e.name.clone()),
            is_dir: items.get(i).is_some_and(|e| e.is_dir),
            dest_existing: existed.get(i).copied().unwrap_or(DestExisting::None),
            progress: t.progress.clone(),
            reported: false,
        })
        .collect();

    let mut tx = rune::Tx::default();
    let mut progress_line = ProgressLine::new(opts.progress, opts.err_tty);
    let defer_remote_dir = opts.mode == ClipMode::Cut && !matches!(from_loc, Location::Local(_));
    let conflict_choice = if opts.update { Choice::ReplaceNewer } else { Choice::Skip };
    let mut clash_renamed: HashMap<String, String> = HashMap::new();

    let poll_interval = if opts.verbose || opts.progress {
        Duration::from_millis(10)
    } else {
        Duration::from_millis(50)
    };
    STOPPABLE.store(true, Ordering::SeqCst);
    loop {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if INTERRUPTED.load(Ordering::SeqCst) {
            for row in &rows {
                row.progress.cancel();
            }
        }
        // Never leave a conflict dialog unanswered (that would hang the worker).
        while let Some(Dialog::Conflict(prompt)) = &mut s.dialog {
            let clash = if opts.update
                && prompt.src.is_dir != prompt.dst.is_dir
                && crate::conflict::apply_choice(conflict_choice, prompt.src.modified, prompt.dst.modified) == crate::conflict::Decision::Replace
            {
                Some((prompt.src.name.clone(), prompt.renamed.clone()))
            } else {
                None
            };
            prompt.apply_all = true;
            actions::answer_conflict(s, Some(conflict_choice));
            if let Some((orig, renamed)) = clash {
                clash_renamed.insert(orig, renamed);
            }
        }
        for row in &mut rows {
            if !row.reported && row.progress.over() {
                if defer_remote_dir && row.is_dir && row.progress.stage() == Stage::Done {
                    continue;
                }
                row.reported = true;
                if row_will_print(row, opts.verbose, opts.update) {
                    progress_line.clear(err);
                }
                let still_at_source = match &from_loc {
                    Location::Local(src_dir) if opts.mode == ClipMode::Cut && row.is_dir => src_dir.join(&row.name).exists(),
                    _ => false,
                };
                report_row(row, opts.mode, opts.update, still_at_source, opts.verbose, clash_renamed.get(&row.name).map(String::as_str), err);
            }
        }
        if rows.iter().all(|r| r.progress.over()) {
            break;
        }
        progress_line.maybe_draw(&rows, started, false, err);
        crate::poll_wait(s, started.elapsed().as_secs_f64(), &mut tx, poll_interval);
    }
    STOPPABLE.store(false, Ordering::SeqCst);

    if !opts.err_tty && progress_line.last_draw.is_none() {
        progress_line.maybe_draw(&rows, started, true, err);
    }
    progress_line.clear(err);

    let elapsed = started.elapsed();
    // Drain the batch's trailing Msg::Done so follow-up operations (e.g. copyto rename or
    // speedtest cleanup) don't mistake this transfer's status message for their own.
    let drain_started = Instant::now();
    while s.status.is_empty() && s.status_alert.is_empty() && drain_started.elapsed() < Duration::from_secs(2) {
        crate::poll_wait(s, started.elapsed().as_secs_f64(), &mut tx, Duration::from_millis(50));
    }
    let still_dirs = remaining_source_dirs(s, opts.mode, &from_loc, &rows);
    for row in &mut rows {
        if !row.reported {
            row.reported = true;
            report_row(
                row,
                opts.mode,
                opts.update,
                still_dirs.contains(&row.name),
                opts.verbose,
                clash_renamed.get(&row.name).map(String::as_str),
                err,
            );
        }
    }

    let (mut bytes, mut done, mut replaced, mut skipped, mut partly_moved, mut errors) = (0u64, 0usize, 0usize, 0usize, 0usize, 0usize);
    for row in &rows {
        match row.progress.stage() {
            Stage::Done => {
                let moved = row.progress.bytes.load(Ordering::Relaxed);
                if opts.update && row.is_type_clash() {
                    done += 1;
                    bytes = bytes.saturating_add(moved);
                } else if opts.update && !row.is_dir && row.dest_existing == DestExisting::File {
                    replaced += 1;
                    bytes = bytes.saturating_add(moved);
                } else if opts.mode == ClipMode::Cut && row.is_dir && still_dirs.contains(&row.name) {
                    // Still at the source: nothing of it moved is a skip, else a partial move.
                    if moved == 0 {
                        skipped += 1;
                    } else {
                        partly_moved += 1;
                        bytes = bytes.saturating_add(moved);
                    }
                } else if opts.mode == ClipMode::Copy && row.is_dir && moved == 0 && row.dest_existing == DestExisting::Dir {
                    skipped += 1;
                } else {
                    done += 1;
                    bytes = bytes.saturating_add(moved);
                }
            }
            Stage::Skipped => skipped += 1,
            Stage::Failed | Stage::Cancelled | Stage::Waiting | Stage::Running => errors += 1,
        }
    }

    Ok(TransferRunResult {
        bytes,
        done,
        replaced,
        skipped,
        partly_moved,
        errors,
        elapsed,
        transfers: transfers_used,
        connections,
        connections_num,
    })
}

/// Copies or moves `source` into `dest` and returns the count of failed rows.
pub(super) fn cmd_transfer(s: &mut State, source: &str, dest: &str, opts: TransferOpts, out: &mut dyn Write, err: &mut dyn Write) -> Result<usize, String> {
    apply_transfer_limit(s, opts.transfers);

    let ResolvedSource { loc: from_loc, items, is_dir: src_is_dir } = resolve_source(s, source)?;
    let resolved_dest = validate_dest(s, &from_loc, src_is_dir, dest)?;
    if opts.dry_run {
        if items.is_empty() {
            let _ = writeln!(out, "{}", t!("cli.dry_run_nothing_to_move"));
        } else {
            for item in &items {
                let resolved_src = display_item(&from_loc, item);
                let name = if item.is_dir { format!("{resolved_src}/") } else { resolved_src };
                let _ = writeln!(out, "{}", tr!("cli.dry_run_move", name, dest = resolved_dest));
            }
        }
        return Ok(0);
    }

    let dest_loc = ensure_folder(s, dest)?;
    check_dest_relation(&from_loc, src_is_dir, &dest_loc)?;

    let res = run_transfer_locs(s, from_loc, items, dest_loc, opts, err)?;
    emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
    Ok(res.errors)
}

fn row_will_print(row: &TrackedRow, verbose: bool, update: bool) -> bool {
    match row.progress.stage() {
        Stage::Done if update && row.is_type_clash() => true,
        Stage::Done | Stage::Skipped => verbose,
        Stage::Failed | Stage::Cancelled => true,
        Stage::Waiting | Stage::Running => false,
    }
}

fn report_row(
    row: &TrackedRow,
    mode: ClipMode,
    update: bool,
    still_at_source: bool,
    verbose: bool,
    clash_renamed: Option<&str>,
    err: &mut dyn Write,
) {
    match row.progress.stage() {
        Stage::Done => {
            if update && row.is_type_clash() {
                let line = match clash_renamed {
                    Some(renamed) => tr!("cli.item_clash_kept_both_as", name = row.name, renamed),
                    None => tr!("cli.item_clash_kept_both", name = row.name),
                };
                let _ = writeln!(err, "{line}");
                return;
            }
            if verbose {
                let moved = row.progress.bytes.load(Ordering::Relaxed);
                if update && !row.is_dir && row.dest_existing == DestExisting::File {
                    let _ = writeln!(err, "{}", tr!("cli.item_replaced", name = row.name, size = format_size_exact(moved)));
                } else if mode == ClipMode::Cut && row.is_dir && still_at_source && moved == 0 {
                    let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
                } else if mode == ClipMode::Cut && row.is_dir && still_at_source {
                    let _ = writeln!(err, "{}", tr!("cli.item_partly_moved", name = row.name));
                } else if mode == ClipMode::Copy && row.is_dir && moved == 0 && row.dest_existing == DestExisting::Dir {
                    let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
                } else {
                    let line = match mode {
                        ClipMode::Copy => tr!("cli.item_copied", name = row.name, size = format_size_exact(moved)),
                        ClipMode::Cut => tr!("cli.item_moved", name = row.name, size = format_size_exact(moved)),
                    };
                    let _ = writeln!(err, "{line}");
                }
            }
        }
        Stage::Skipped => {
            if verbose {
                let _ = writeln!(err, "{}", tr!("cli.item_skipped", name = row.name));
            }
        }
        Stage::Failed | Stage::Cancelled => {
            let reason = row.progress.error();
            let _ = writeln!(err, "{}", tr!("cli.item_error", name = row.name, error = reason));
        }
        Stage::Waiting | Stage::Running => {}
    }
}

/// Renames `entry` inside `parent` to `new_name` through the app's `ask_rename_item` +
/// `submit_name` path, then proves via a fresh listing that `new_name` exists.
fn rename_via_app(s: &mut State, parent: Location, entry: Entry, new_name: &str) -> Result<(), String> {
    s.panes[0].loc = parent.clone();
    s.dialog = None;
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();

    actions::ask_rename_item(s, 0, parent.clone(), entry);
    if !matches!(s.dialog, Some(Dialog::Rename { .. })) {
        let msg = if !s.status_alert.is_empty() {
            s.status_alert.clone()
        } else if !s.status.is_empty() {
            s.status.clone()
        } else {
            t!("batch_rename.items_cant_be_renamed_here").into()
        };
        return Err(msg);
    }

    s.name_edit = rune::TextEdit::new(new_name);
    actions::submit_name(s);

    if let Some(Dialog::Rename { error: Some(err), .. }) = s.dialog.take() {
        return Err(err);
    }
    s.dialog = None;

    let expected_ok = [
        tr!("common.renamed_to_name", name = new_name),
        tr!("actions.renamed_to_shown_name", shown_name = new_name),
    ];
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    let timeout = Duration::from_secs(5 * 60);
    while started.elapsed() < timeout {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if !s.status_alert.is_empty() || expected_ok.contains(&s.status) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let alert = s.status_alert.clone();
    let status = s.status.clone();

    let after = list_pane(s, parent.clone())?;
    if after.iter().any(|e| exact_name_matches(&parent, &e.name, new_name)) {
        if !alert.is_empty() {
            return Err(alert);
        }
        return Ok(());
    }
    if !alert.is_empty() {
        Err(alert)
    } else if !status.is_empty() {
        Err(status)
    } else {
        Err(tr!("cli.path_not_found", path = new_name))
    }
}

/// Copies or moves a single file or folder (`source`) to an exact target path/name (`dest`).
pub(super) fn cmd_transfer_to(s: &mut State, source: &str, dest: &str, opts: TransferOpts, out: &mut dyn Write, err: &mut dyn Write) -> Result<usize, String> {
    apply_transfer_limit(s, opts.transfers);

    let (src_parent, src_entry) = resolve_item(s, source)?;
    let (dest_parent_spec, target_name) = split_dest_path(dest)?;

    // Check folder-into-itself / folder-into-descendant when source is a folder.
    let existing_parent = existing_folder_loc(s, &dest_parent_spec)?;
    let preview_parent_loc = match &existing_parent {
        Some(loc) => loc.clone(),
        None => match parse_spec(&dest_parent_spec) {
            PathSpec::Local(local) => Location::Local(parse_local_path(local)?),
            PathSpec::Remote { name, path } => {
                let remote = find_remote(s, name)?;
                match remote.kind {
                    RemoteKind::Server(sv) => server_place(s, &sv, path, &dest_parent_spec)?.0,
                    RemoteKind::Drive { email } => Location::Drive { email, space: Space::MyDrive, path: Vec::new() },
                }
            }
        },
    };
    if let Some(why) = actions::name_problem(&preview_parent_loc, &target_name) {
        return Err(why);
    }

    if src_entry.is_dir
        && let Some(src_dir_loc) = child_folder_loc(&src_parent, &src_entry)
    {
        let _ = validate_dest(s, &src_dir_loc, true, &dest_parent_spec)?;
    }

    let same_parent = existing_parent.as_ref().is_some_and(|p| p == &src_parent);
    let exact_same_name = src_entry.name == target_name;
    let same_name = names_match(&preview_parent_loc, &src_entry.name, &target_name);
    let in_place_rename = opts.mode == ClipMode::Cut && same_parent && !exact_same_name;
    if same_parent && (exact_same_name || (same_name && !in_place_rename)) {
        return Err(t!("cli.same_source_and_dest").into());
    }

    if let Some(parent_loc) = &existing_parent {
        let dest_entries = list_pane(s, parent_loc.clone())?;
        if in_place_rename {
            // Case-only rename on a case-insensitive place targets the item itself; only refuse
            // when a different entry already holds `target_name`.
            if !same_name && dest_has_name(parent_loc, &dest_entries, &target_name) {
                return Err(tr!("cli.copyto_dest_exists", path = dest));
            }
            if same_name && dest_entries.iter().any(|e| e.id != src_entry.id && e.name == target_name) {
                return Err(tr!("cli.copyto_dest_exists", path = dest));
            }
        } else if !same_name {
            if dest_has_name(parent_loc, &dest_entries, &src_entry.name) {
                return Err(tr!("cli.copyto_source_name_clash", name = src_entry.name));
            }
            if dest_has_name(parent_loc, &dest_entries, &target_name) {
                return Err(tr!("cli.copyto_dest_exists", path = dest));
            }
        }
    }

    if opts.dry_run {
        let resolved_src = display_item(&src_parent, &src_entry);
        let src_label = if src_entry.is_dir { format!("{resolved_src}/") } else { resolved_src };
        let fake_dest_entry = Entry { name: target_name.clone(), ..src_entry.clone() };
        let resolved_dst = display_item(&preview_parent_loc, &fake_dest_entry);
        let _ = writeln!(out, "{}", tr!("cli.dry_run_move", name = src_label, dest = resolved_dst));
        return Ok(0);
    }

    if in_place_rename {
        let started = Instant::now();
        let (transfers_used, connections, connections_num) = concurrency_used(s, &src_parent, &src_parent);
        rename_via_app(s, src_parent, src_entry, &target_name)?;
        emit_stats(
            out,
            err,
            opts.json,
            &TransferStats {
                mode: opts.mode,
                update: opts.update,
                bytes: 0,
                done: 1,
                replaced: 0,
                skipped: 0,
                partly_moved: 0,
                errors: 0,
                elapsed: started.elapsed(),
                transfers: transfers_used,
                connections: connections.as_deref(),
                connections_num,
            },
        );
        return Ok(0);
    }

    let dest_parent = ensure_folder(s, &dest_parent_spec)?;
    if src_entry.is_dir
        && let Some(src_dir_loc) = child_folder_loc(&src_parent, &src_entry)
    {
        check_dest_relation(&src_dir_loc, true, &dest_parent)?;
    }

    let res = run_transfer_locs(s, src_parent, vec![src_entry.clone()], dest_parent.clone(), opts, err)?;
    if res.errors > 0 {
        emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
        return Ok(res.errors);
    }
    if res.done == 0 && res.replaced == 0 {
        return Err(tr!("cli.copyto_nothing_transferred", path = dest));
    }
    if same_name {
        emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
        return Ok(0);
    }

    // Transfer succeeded under `src_entry.name`; rename to `target_name` via the app's rename path.
    let copied = list_pane(s, dest_parent.clone())?
        .into_iter()
        .find(|e| names_match(&dest_parent, &e.name, &src_entry.name))
        .ok_or_else(|| tr!("cli.path_not_found", path = src_entry.name))?;

    if let Err(e) = rename_via_app(s, dest_parent, copied, &target_name) {
        let msg = match opts.mode {
            ClipMode::Copy => tr!("cli.copyto_rename_failed", name = src_entry.name, error = e),
            ClipMode::Cut => tr!("cli.moveto_rename_failed", name = src_entry.name, error = e),
        };
        return Err(msg);
    }

    emit_stats(out, err, opts.json, &res.as_stats(opts.mode, opts.update));
    Ok(0)
}
