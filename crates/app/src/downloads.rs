//! Downloads from Google Drive to the computer, as rows of the transfer queue.
//!
//! Each row is one selected item. Workers (Downloads simultâneos in Opções, 4 unless changed)
//! share one list of work: reading a Drive folder, which makes its subfolders on the computer
//! and adds them and its files to the list, and fetching a file. A worker reads up to
//! [`openexplorer_gdrive::api::MANY`] queued folders at once, in one listing. Files start arriving as soon
//! as their folder is read, so a big tree shows progress at once. A folder row's size grows as
//! its folders are read; its state counts items done.
//!
//! Names come out as Windows takes them (see [`ops::windows_name`]), Google's own formats gain
//! their export's extension, and a name already in use, on the disk or by a download under way,
//! becomes "nome - Cópia", as copies do. Nothing is overwritten.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use openexplorer_gdrive::api::{FOLDER_MIME, MANY};
use openexplorer_gdrive::download::{export_format, local_name};
use openexplorer_gdrive::{Drive, DriveFile};

use crate::conflict::{self, Decision, FileInfo, Resolver};
use crate::model::shown;
use crate::ops::{self, CANCELLED, Progress, Stage};
use crate::transfers::Batch;
use crate::work::{Queue, SlotTicket};

/// What a row runs once all of it arrived: `(row, path made, whether it made it new, whether
/// something in it was skipped)`.
pub type Finish<'a> = dyn Fn(usize, &Path, bool, bool) -> Result<(), String> + Sync + 'a;

/// One piece of work of a row.
enum Work {
    /// Read Drive folder `id` into local folder `dir` (already made).
    Folder { row: usize, id: String, dir: PathBuf, src_place: String },
    /// Fetch `file` into `dir` as `raw_name` (conflict checked before taking a download slot).
    File { row: usize, file: DriveFile, dir: PathBuf, raw_name: String, src_place: String, is_top: bool },
}

impl Work {
    fn row(&self) -> usize {
        match self {
            Work::Folder { row, .. } | Work::File { row, .. } => *row,
        }
    }
}

/// What a row still has going.
struct Row {
    /// Work queued or running.
    left: AtomicUsize,
    /// Some work was skipped (Cancelar, or after an error).
    skipped: AtomicBool,
    /// The top-level item itself was skipped via conflict prompt.
    row_skipped: AtomicBool,
    /// Some inner file inside a folder was skipped (so a move keeps the Drive folder).
    kept: AtomicBool,
    /// Whether this row created its top-level destination item (false when merged or replaced).
    created: AtomicBool,
    /// Whether this row's top-level item is a folder (single files write to `.openexplorer-part`).
    is_dir: bool,
    /// Whether this row actually created `made` as a folder on disk.
    dir_created: AtomicBool,
    error: Mutex<Option<String>>,
    /// Bytes of the files found so far, the row's size.
    total: AtomicU64,
    /// The file or folder the row made/targeted in the destination.
    made: Mutex<PathBuf>,
}

/// Whether Drive keeps `f` in a format of Google's own, with no bytes of its own: its listed
/// size is the quota it uses, not what its export weighs.
fn google(f: &DriveFile) -> bool {
    f.mime.starts_with("application/vnd.google-apps.")
}

/// The bytes a file adds to its row's size, when known before fetching it.
fn known_size(f: &DriveFile) -> u64 {
    if google(f) { 0 } else { f.size.unwrap_or(0) }
}

/// Names claimed by downloads that haven't made their file yet, so two of them never pick the
/// same one.
#[derive(Default)]
pub struct Names(Mutex<HashSet<PathBuf>>);

enum Claimed {
    Write { path: PathBuf, created: bool },
    Skip,
    Cancel,
}

impl Names {
    /// A free path in `dir` for Drive item `f` (auto-renaming without prompting).
    pub fn claim(&self, dir: &Path, f: &DriveFile) -> PathBuf {
        let name = ops::windows_name(&if f.is_dir { f.name.clone() } else { local_name(f) });
        let mut taken = self.0.lock().unwrap();
        let path = ops::unique_where(dir, &name, &|p| taken.contains(p));
        taken.insert(path.clone());
        path
    }

    fn claim_exact(&self, path: &Path) -> bool {
        let mut taken = self.0.lock().unwrap();
        if path.exists() || taken.contains(path) {
            return false;
        }
        taken.insert(path.to_path_buf());
        true
    }

    fn release(&self, path: &Path) {
        self.0.lock().unwrap().remove(path);
    }

    fn claim_numbered(&self, dir: &Path, raw_name: &str, is_dir: bool) -> PathBuf {
        let mut taken = self.0.lock().unwrap();
        let path = conflict::numbered_local(dir, raw_name, is_dir, &|p| taken.contains(p));
        taken.insert(path.clone());
        path
    }

    /// Resolves a destination file conflict (with `resolver`) and claims the target path
    /// without holding any lock while waiting for user input.
    #[allow(clippy::too_many_arguments)]
    fn resolve_file(
        &self,
        email: &str,
        dir: &Path,
        raw_name: &str,
        file: &DriveFile,
        src_place: &str,
        resolver: Option<&Resolver>,
        is_cancelled: impl Fn() -> bool,
    ) -> Claimed {
        let desired = dir.join(raw_name);
        let Some(res) = resolver else {
            let mut taken = self.0.lock().unwrap();
            let path = ops::unique_where(dir, raw_name, &|p| taken.contains(p));
            taken.insert(path.clone());
            return Claimed::Write { path, created: true };
        };
        let (exists_on_disk, renamed_name) = {
            let mut taken = self.0.lock().unwrap();
            if !desired.exists() && !taken.contains(&desired) {
                taken.insert(desired.clone());
                return Claimed::Write { path: desired, created: true };
            }
            let renamed = conflict::numbered_local(dir, raw_name, false, &|p| taken.contains(p));
            let renamed_name = renamed.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.to_string());
            (desired.exists(), renamed_name)
        };
        if !exists_on_disk {
            // Same-name sibling in the same batch already claimed `desired`: give this one a numbered name.
            let path = self.claim_numbered(dir, raw_name, false);
            return Claimed::Write { path, created: true };
        }
        let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
            name: raw_name.to_string(),
            place: dir.display().to_string(),
            is_dir: false,
            size: None,
            modified: None,
            kind: conflict::kind_of(raw_name, false, None),
        });
        let src_info = FileInfo::drive(file, src_place.to_string());
        let src_ref = (!file.is_dir && !email.is_empty()).then(|| crate::compare::CompareRef::Drive {
            email: email.to_string(),
            file: file.clone(),
        });
        let dst_ref = (!desired.is_dir()).then(|| crate::compare::CompareRef::Local(desired.clone()));
        let decision = res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed_name, is_cancelled);
        match decision {
            Decision::Cancel => Claimed::Cancel,
            Decision::Skip => Claimed::Skip,
            Decision::Replace if !desired.is_dir() => {
                let mut taken = self.0.lock().unwrap();
                if taken.contains(&desired) {
                    let path = conflict::numbered_local(dir, raw_name, false, &|p| taken.contains(p));
                    taken.insert(path.clone());
                    Claimed::Write { path, created: true }
                } else {
                    taken.insert(desired.clone());
                    Claimed::Write { path: desired, created: false }
                }
            }
            Decision::KeepBoth | Decision::Replace => {
                let path = self.claim_numbered(dir, raw_name, false);
                Claimed::Write { path, created: true }
            }
        }
    }
}

/// Joins a display subfolder path onto `place`.
fn child_place(place: &str, name: &str) -> String {
    let s = shown(name);
    if place.is_empty() { s } else { format!("{place}{}{s}", crate::model::SHOWN_SEP) }
}

/// Downloads each of `items` (a row of `batch` each) into the folder `dst`, with `at_once` files
/// fetched at the same time, big ones in segments when `segmented`. A row whose files all
/// arrived then runs `finish` with `(row, made_path, created_new, kept_some_skipped)`.
#[allow(clippy::too_many_arguments)]
pub fn run(
    d: &Drive,
    email: &str,
    batch: &Batch,
    items: &[DriveFile],
    dst: &Path,
    src_root: &str,
    at_once: usize,
    segmented: bool,
    ticket: &SlotTicket,
    resolver: Option<&Resolver>,
    finish: &Finish<'_>,
) -> Result<String, String> {
    let rows = batch.rows();
    for (row, f) in items.iter().enumerate() {
        let total = known_size(f);
        if total > 0 || (!f.is_dir && !google(f)) {
            rows[row].size(total);
        }
    }
    if !ticket.wait_turn(|| batch.all_stopped()) {
        return batch.summary();
    }
    let names = Names::default();
    let mut first = Vec::new();
    let mut state = Vec::with_capacity(items.len());
    for (row, f) in items.iter().enumerate() {
        let total = known_size(f);
        let raw_name = ops::windows_name(&if f.is_dir { f.name.clone() } else { local_name(f) });
        let desired = dst.join(&raw_name);
        if f.is_dir {
            let (made, created, skip_row, cancel_row) = if let Some(res) = resolver {
                if desired.is_dir() {
                    (desired, false, false, false)
                } else if desired.exists() {
                    let renamed = conflict::numbered_local(dst, &raw_name, true, &|_| false);
                    let renamed_name = renamed.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                    let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                        name: raw_name.clone(),
                        place: dst.display().to_string(),
                        is_dir: false,
                        size: None,
                        modified: None,
                        kind: conflict::kind_of(&raw_name, false, None),
                    });
                    match res.resolve(FileInfo::drive(f, src_root.to_string()), dst_info, renamed_name, || rows[row].cancelled()) {
                        Decision::Skip => (desired, false, true, false),
                        Decision::Cancel => (desired, false, false, true),
                        Decision::KeepBoth | Decision::Replace => (names.claim_numbered(dst, &raw_name, true), true, false, false),
                    }
                } else if names.claim_exact(&desired) {
                    (desired, true, false, false)
                } else {
                    (names.claim_numbered(dst, &raw_name, true), true, false, false)
                }
            } else {
                (names.claim(dst, f), true, false, false)
            };
            state.push(Row {
                left: AtomicUsize::new(1),
                skipped: AtomicBool::new(false),
                row_skipped: AtomicBool::new(skip_row),
                kept: AtomicBool::new(false),
                created: AtomicBool::new(created),
                is_dir: true,
                dir_created: AtomicBool::new(false),
                error: Mutex::new(None),
                total: AtomicU64::new(total),
                made: Mutex::new(made.clone()),
            });
            if skip_row {
                rows[row].skip();
            } else if cancel_row {
                rows[row].end(Err(CANCELLED.into()));
            } else {
                rows[row].add_items(1);
                first.push(Work::Folder {
                    row,
                    id: f.target.clone().unwrap_or_else(|| f.id.clone()),
                    dir: made,
                    src_place: child_place(src_root, &f.name),
                });
            }
        } else {
            rows[row].add_items(1);
            state.push(Row {
                left: AtomicUsize::new(1),
                skipped: AtomicBool::new(false),
                row_skipped: AtomicBool::new(false),
                kept: AtomicBool::new(false),
                created: AtomicBool::new(true),
                is_dir: false,
                dir_created: AtomicBool::new(false),
                error: Mutex::new(None),
                total: AtomicU64::new(total),
                made: Mutex::new(desired),
            });
            first.push(Work::File {
                row,
                file: f.clone(),
                dir: dst.to_path_buf(),
                raw_name,
                src_place: src_root.to_string(),
                is_top: true,
            });
        }
    }
    let undispatched = AtomicUsize::new(first.len());
    if first.is_empty() {
        ticket.drained();
    }
    let dispatch_done = || {
        if undispatched.fetch_sub(1, Ordering::AcqRel) == 1 {
            ticket.drained();
        }
    };
    let queue = Queue::new(first);
    // Folders already read in each row: a shortcut back up the tree doesn't loop.
    let visited = Mutex::new(HashSet::<(usize, String)>::new());
    std::thread::scope(|scope| {
        for _ in 0..at_once.max(1) {
            scope.spawn(|| {
                while let Some((work, _finished)) = queue.next() {
                    let skip = |row: usize| rows[row].cancelled() || state[row].error.lock().map(|e| e.is_some()).unwrap_or(true);
                    // Resolve file conflicts BEFORE acquiring a download slot so waiting on user
                    // input never starves active downloads.
                    if let Work::File { row, file, dir, raw_name, src_place, is_top } = work {
                        let (p, st) = (&rows[row], &state[row]);
                        if skip(row) {
                            st.skipped.store(true, Ordering::Relaxed);
                            dispatch_done();
                        } else {
                            match names.resolve_file(email, &dir, &raw_name, &file, &src_place, resolver, || skip(row)) {
                                Claimed::Cancel => {
                                    st.skipped.store(true, Ordering::Relaxed);
                                    dispatch_done();
                                }
                                Claimed::Skip => {
                                    if is_top {
                                        st.row_skipped.store(true, Ordering::Relaxed);
                                    } else {
                                        st.kept.store(true, Ordering::Relaxed);
                                        p.unsize(known_size(&file));
                                    }
                                    dispatch_done();
                                }
                                Claimed::Write { path: mut to, mut created } => {
                                    if is_top {
                                        st.created.store(created, Ordering::Relaxed);
                                        if let Ok(mut m) = st.made.lock() {
                                            *m = to.clone();
                                        }
                                    }
                                    let mut dispatched = false;
                                    let mut mark_dispatched = || {
                                        if !dispatched {
                                            dispatched = true;
                                            dispatch_done();
                                        }
                                    };
                                    let mut retrying = false;
                                    loop {
                                        if retrying {
                                            let waited = {
                                                let _yield = ticket.pause_yield();
                                                p.wait_if_paused()
                                            };
                                            if !waited || skip(row) {
                                                st.skipped.store(true, Ordering::Relaxed);
                                                mark_dispatched();
                                                break;
                                            }
                                        }
                                        let slot = ticket.acquire_or_wait(p, || skip(row));
                                        mark_dispatched();
                                        if slot.is_none() || skip(row) {
                                            st.skipped.store(true, Ordering::Relaxed);
                                            break;
                                        }
                                        // A file may have appeared at `to` while this row waited or was paused.
                                        // Release the slot and re-check so we never overwrite it without asking.
                                        if created && to.exists() {
                                            drop(slot);
                                            names.release(&to);
                                            let check_name = to
                                                .file_name()
                                                .map(|n| n.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| raw_name.clone());
                                            match names.resolve_file(email, &dir, &check_name, &file, &src_place, resolver, || skip(row)) {
                                                Claimed::Cancel => {
                                                    st.skipped.store(true, Ordering::Relaxed);
                                                    break;
                                                }
                                                Claimed::Skip => {
                                                    if is_top {
                                                        st.row_skipped.store(true, Ordering::Relaxed);
                                                    } else {
                                                        st.kept.store(true, Ordering::Relaxed);
                                                        p.unsize(known_size(&file));
                                                    }
                                                    break;
                                                }
                                                Claimed::Write { path: next_to, created: next_created } => {
                                                    to = next_to;
                                                    created = next_created;
                                                    if is_top {
                                                        st.created.store(created, Ordering::Relaxed);
                                                        if let Ok(mut m) = st.made.lock() {
                                                            *m = to.clone();
                                                        }
                                                    }
                                                    retrying = false;
                                                    continue;
                                                }
                                            }
                                        }
                                        if p.stage() == Stage::Waiting {
                                            p.begin();
                                        }
                                        let epoch = p.pause_epoch();
                                        let result = fetch(d, &file, &to, segmented, p).map(|n| {
                                            // An export's size is known only now.
                                            if known_size(&file) == 0 && n > 0 {
                                                p.size(st.total.fetch_add(n, Ordering::Relaxed) + n);
                                            }
                                        });
                                        match result {
                                            Ok(()) => {}
                                            Err(_) if p.cancelled() => st.skipped.store(true, Ordering::Relaxed),
                                            Err(_) if p.is_paused() || p.pause_epoch() != epoch => {
                                                drop(slot);
                                                retrying = true;
                                                continue;
                                            }
                                            Err(e) if e == CANCELLED => st.skipped.store(true, Ordering::Relaxed),
                                            Err(e) => {
                                                if let Ok(mut first) = st.error.lock() {
                                                    first.get_or_insert(e);
                                                }
                                            }
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        p.item_done();
                        if st.left.fetch_sub(1, Ordering::Relaxed) == 1 {
                            finish_row(p, st, row, finish);
                        }
                        continue;
                    }

                    let folder_row = work.row();
                    let slot = ticket.acquire_or_wait(&rows[folder_row], || skip(folder_row));
                    // Other folders waiting are read with this one, in one listing.
                    let mut group = vec![work];
                    if slot.is_some() && matches!(group[0], Work::Folder { .. }) {
                        group.extend(queue.take(MANY - 1, |w| matches!(w, Work::Folder { .. })));
                    }
                    let mut to_read = Vec::new();
                    for (k, w) in group.iter().enumerate() {
                        if let Work::Folder { row, id, dir, src_place } = w
                            && !skip(*row)
                            && visited.lock().unwrap().insert((*row, id.clone()))
                        {
                            to_read.push((k, *row, id.as_str(), dir.as_path(), src_place.as_str()));
                        }
                    }
                    let mut read_epochs = vec![0u64; group.len()];
                    for &(k, row, ..) in &to_read {
                        read_epochs[k] = rows[row].pause_epoch();
                    }
                    let mut read: Vec<Option<Result<Vec<Work>, String>>> = (0..group.len()).map(|_| None).collect();
                    for ((k, ..), r) in to_read.iter().zip(read_folders(d, &to_read, &names, resolver, &state, &|r| skip(r))) {
                        read[*k] = Some(r);
                    }
                    // Release slot before waiting/retrying any folder that failed across a pause.
                    drop(slot);
                    for (k, row, id, dir, src_place) in to_read {
                        let paused_during = rows[row].is_paused() || rows[row].pause_epoch() != read_epochs[k];
                        if matches!(&read[k], Some(Err(e)) if e != CANCELLED) && paused_during && !skip(row) {
                            let res = {
                                let _yield = ticket.pause_yield();
                                rows[row].run_offline_resilient(|| read_folder(d, row, id, dir, src_place, &names, resolver, &state[row], &|| skip(row)))
                            };
                            read[k] = Some(res);
                        }
                    }
                    for (work, listed) in group.into_iter().zip(read) {
                        let row = work.row();
                        let (p, st) = (&rows[row], &state[row]);
                        if skip(row) {
                            st.skipped.store(true, Ordering::Relaxed);
                        } else {
                            if p.stage() == Stage::Waiting {
                                p.begin();
                            }
                            let result = match &work {
                                Work::Folder { .. } => {
                                    // Not read: it was read already in this row (a shortcut back up).
                                    listed.unwrap_or(Ok(Vec::new())).map(|more| {
                                        // The folder's contents join the row before this item counts
                                        // as done, so the row can't end in between.
                                        let bytes: u64 = more.iter().map(|w| if let Work::File { file, .. } = w { known_size(file) } else { 0 }).sum();
                                        p.size(st.total.fetch_add(bytes, Ordering::Relaxed) + bytes);
                                        st.left.fetch_add(more.len(), Ordering::Relaxed);
                                        p.add_items(more.len() as u64);
                                        undispatched.fetch_add(more.len(), Ordering::AcqRel);
                                        queue.add(more);
                                    })
                                }
                                Work::File { .. } => Ok(()),
                            };
                            match result {
                                Ok(()) => {}
                                Err(e) if e == CANCELLED => st.skipped.store(true, Ordering::Relaxed),
                                Err(e) => {
                                    if let Ok(mut first) = st.error.lock() {
                                        first.get_or_insert(e);
                                    }
                                }
                            }
                        }
                        dispatch_done();
                        p.item_done();
                        // The row's last piece of work ends it.
                        if st.left.fetch_sub(1, Ordering::Relaxed) == 1 {
                            finish_row(p, st, row, finish);
                        }
                    }
                }
            });
        }
    });
    batch.summary()
}

fn finish_row(p: &Progress, st: &Row, row: usize, finish: &Finish<'_>) {
    if st.row_skipped.load(Ordering::Relaxed) {
        p.skip();
        return;
    }
    let error = st.error.lock().ok().and_then(|e| e.clone());
    let made = st.made.lock().map(|m| m.clone()).unwrap_or_default();
    let created = st.created.load(Ordering::Relaxed);
    let kept = st.kept.load(Ordering::Relaxed);
    p.end(match error {
        Some(e) => Err(e),
        None if st.skipped.load(Ordering::Relaxed) => {
            // A cancelled folder row takes away what it created (never an existing merged folder).
            // Single files write to `.openexplorer-part` and rename atomically, so never unlink `made`.
            if created && st.is_dir && st.dir_created.load(Ordering::Relaxed) {
                let _ = std::fs::remove_dir_all(&made);
            }
            Err(CANCELLED.into())
        }
        None => finish(row, &made, created, kept),
    });
}

/// Reads the Drive folders `list` (each `(_, row, id, local folder, src_place)`): one listing for
/// all of them, or one each if Drive refuses that one.
fn read_folders(
    d: &Drive,
    list: &[(usize, usize, &str, &Path, &str)],
    names: &Names,
    resolver: Option<&Resolver>,
    state: &[Row],
    stop: &dyn Fn(usize) -> bool,
) -> Vec<Result<Vec<Work>, String>> {
    if list.len() > 1 {
        let ids: Vec<&str> = list.iter().map(|(_, _, id, ..)| *id).collect();
        let mut children: std::collections::HashMap<String, Vec<DriveFile>> = ids.iter().map(|id| (id.to_string(), Vec::new())).collect();
        let together = d.list_many(&ids, |page| {
            for (parent, f) in page {
                children.entry(parent).or_default().push(f);
            }
            true
        });
        match together {
            // Cloned, not taken: one folder may be here twice (a folder and a shortcut to it,
            // both selected), and each of its rows gets its contents.
            Ok(()) => {
                return list
                    .iter()
                    .map(|(_, row, id, dir, src_place)| works_in(*row, dir, src_place, children.get(*id).cloned().unwrap_or_default(), names, resolver, &state[*row], &|| stop(*row)))
                    .collect();
            }
            Err(e) => openexplorer_gdrive::log(&format!("download: {} pastas numa listagem só não deu ({e}); uma a uma", list.len())),
        }
    }
    list.iter().map(|(_, row, id, dir, src_place)| read_folder(d, *row, id, dir, src_place, names, resolver, &state[*row], &|| stop(*row))).collect()
}

/// Lists Drive folder `id`, makes its subfolders in `dir`, and gives the work for what's in it.
#[allow(clippy::too_many_arguments)]
fn read_folder(
    d: &Drive,
    row: usize,
    id: &str,
    dir: &Path,
    src_place: &str,
    names: &Names,
    resolver: Option<&Resolver>,
    st: &Row,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Work>, String> {
    let mut children = Vec::new();
    d.list(id, None, |page, _| {
        children.extend(page);
        true
    })?;
    works_in(row, dir, src_place, children, names, resolver, st, stop)
}

/// Makes local folder `dir` and the subfolders of `children` (a Drive folder's contents) in it,
/// and gives the work for what's in it. Shortcuts to files and Google's formats that can't be
/// exported (Forms, Sites) stay out: there's nothing to fetch.
#[allow(clippy::too_many_arguments)]
fn works_in(
    row: usize,
    dir: &Path,
    src_place: &str,
    children: Vec<DriveFile>,
    names: &Names,
    resolver: Option<&Resolver>,
    st: &Row,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Work>, String> {
    if let Some(parent) = dir.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| openexplorer_i18n::tr!("downloads.couldnt_create_the_folder_dir", dir = dir.display(), error = e))?;
    }
    let created_now = match std::fs::create_dir(dir) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => false,
        Err(e) => return Err(openexplorer_i18n::tr!("downloads.couldnt_create_the_folder_dir", dir = dir.display(), error = e)),
    };
    if created_now && st.is_dir && st.made.lock().ok().is_some_and(|m| *m == dir) {
        st.dir_created.store(true, Ordering::Relaxed);
    }
    let mut work = Vec::new();
    for f in children {
        if !f.is_dir && google(&f) && export_format(&f.mime).is_none() {
            openexplorer_gdrive::log(&format!("download: \"{}\" ({}) fica de fora: não tem o que baixar", f.name, f.mime));
            continue;
        }
        if f.is_dir {
            let raw_name = ops::windows_name(&f.name);
            let desired = dir.join(&raw_name);
            let to = if let Some(res) = resolver {
                if desired.is_dir() {
                    desired
                } else if desired.exists() {
                    let renamed = conflict::numbered_local(dir, &raw_name, true, &|_| false);
                    let renamed_name = renamed.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| raw_name.clone());
                    let dst_info = FileInfo::local(&desired).unwrap_or_else(|| FileInfo {
                        name: raw_name.clone(),
                        place: dir.display().to_string(),
                        is_dir: false,
                        size: None,
                        modified: None,
                        kind: conflict::kind_of(&raw_name, false, None),
                    });
                    match res.resolve(FileInfo::drive(&f, src_place.to_string()), dst_info, renamed_name, stop) {
                        Decision::Skip => {
                            st.kept.store(true, Ordering::Relaxed);
                            continue;
                        }
                        Decision::Cancel => return Err(CANCELLED.into()),
                        Decision::KeepBoth | Decision::Replace => names.claim_numbered(dir, &raw_name, true),
                    }
                } else if names.claim_exact(&desired) {
                    desired
                } else {
                    names.claim_numbered(dir, &raw_name, true)
                }
            } else {
                names.claim(dir, &f)
            };
            std::fs::create_dir_all(&to).map_err(|e| openexplorer_i18n::tr!("downloads.couldnt_create_the_folder_to", to = to.display(), error = e))?;
            let id = f.target.clone().unwrap_or_else(|| f.id.clone());
            work.push(Work::Folder { row, id, dir: to, src_place: child_place(src_place, &f.name) });
        } else if f.mime != FOLDER_MIME {
            let raw_name = ops::windows_name(&local_name(&f));
            work.push(Work::File {
                row,
                file: f,
                dir: dir.to_path_buf(),
                raw_name,
                src_place: src_place.to_string(),
                is_top: false,
            });
        }
    }
    Ok(work)
}

/// Fetches one file, keeping its row's bar in step. Returns the bytes written.
fn fetch(d: &Drive, file: &DriveFile, to: &Path, segmented: bool, p: &Progress) -> Result<u64, String> {
    let mut reported = 0u64;
    d.download(file, to, segmented, &mut |done| {
        if done > reported {
            p.add_bytes(done - reported);
        } else {
            p.sub_bytes(reported - done);
        }
        reported = done;
        !p.cancelled() && !p.is_paused()
    })
    .inspect_err(|_| p.sub_bytes(reported))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn item(name: &str, mime: &str, is_dir: bool) -> DriveFile {
        DriveFile { id: "x".into(), name: name.into(), is_dir, size: Some(1024), modified: None, mime: mime.into(), target: None, md5: None, starred: false, drive_id: None, owned_by_me: None }
    }

    #[test]
    fn names_are_claimed_once_and_follow_windows_rules() {
        let dir = std::env::temp_dir().join(format!("openexplorer-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ata.txt"), "").unwrap();
        let names = Names::default();
        let txt = item("ata.txt", "text/plain", false);
        // On the disk already, then claimed by a download under way.
        assert_eq!(names.claim(&dir, &txt), dir.join("ata - Cópia.txt"));
        assert_eq!(names.claim(&dir, &txt), dir.join("ata - Cópia (2).txt"));
        assert_eq!(names.claim(&dir, &item("Plano: 2027", "application/vnd.google-apps.document", false)), dir.join("Plano_ 2027.docx"));
        assert_eq!(names.claim(&dir, &item("Fotos.", FOLDER_MIME, true)), dir.join("Fotos"));
        // A Doc's listed size is its quota, not its export's.
        assert_eq!(known_size(&item("Plano", "application/vnd.google-apps.document", false)), 0);
        assert_eq!(known_size(&txt), 1024);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Downloads a small real folder (two levels, up to 50 MB) of the first connected account
    /// into a temp folder through the queue, checks every file arrived at its Drive size, and
    /// deletes the copy. Read-only for the account.
    /// `cargo test -p openexplorer real_folder -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_folder_downloads_whole() {
        use openexplorer_gdrive::{ClientConfig, store};
        let cfg = ClientConfig::load().unwrap();
        let account = store::accounts().into_iter().next().expect("uma conta conectada");
        let d = Drive::new(cfg, store::refresh_token(&account.email).unwrap());
        let list = |id: &str| {
            let mut out = Vec::new();
            d.list(id, None, |page, _| {
                out.extend(page);
                true
            })
            .unwrap();
            out
        };
        // A folder with a subfolder, nothing deeper, and little in it.
        let pick = list("root").into_iter().filter(|f| f.is_dir && f.target.is_none()).take(40).find_map(|folder| {
            let children = list(&folder.id);
            let subs: Vec<_> = children.iter().filter(|c| c.is_dir).collect();
            if subs.is_empty() || subs.len() > 3 || children.len() > 30 {
                return None;
            }
            let mut files: Vec<DriveFile> = children.iter().filter(|c| !c.is_dir).cloned().collect();
            for s in subs {
                let inner = list(&s.id);
                if inner.iter().any(|c| c.is_dir) || inner.len() > 30 {
                    return None;
                }
                files.extend(inner);
            }
            let bytes: u64 = files.iter().map(known_size).sum();
            (bytes <= 50 << 20).then_some((folder, files))
        });
        let Some((folder, files)) = pick else {
            println!("nenhuma pasta pequena com subpasta na raiz");
            return;
        };
        let dst = std::env::temp_dir().join(format!("openexplorer-real-folder-{}", std::process::id()));
        std::fs::create_dir_all(&dst).unwrap();
        let mut rows = Vec::new();
        let end = crate::transfers::End::local(&dst);
        let batch = crate::transfers::queue(&mut rows, None, crate::transfers::Op::Download, [(end.clone(), end)]);
        let out = run(&d, "", &batch, std::slice::from_ref(&folder), &dst, "", 4, true, &std::sync::Arc::new(crate::work::Slots::new(4)).register(), None, &|_, _, _, _| Ok(()));
        println!("{out:?}");
        let made: Vec<PathBuf> = walk(&dst);
        let p = &rows[0].progress;
        println!("{} arquivos no Drive, {} baixados, {} bytes", files.len(), made.len(), p.bytes.load(Ordering::Relaxed));
        assert_eq!(p.stage(), Stage::Done, "{}", p.error());
        let expected = files.iter().filter(|f| !google(f) || export_format(&f.mime).is_some()).count();
        assert_eq!(made.len(), expected);
        let ordinary: u64 = files.iter().map(known_size).sum();
        let on_disk: u64 = made.iter().map(|m| std::fs::metadata(m).unwrap().len()).sum();
        assert!(on_disk >= ordinary, "{on_disk} < {ordinary}");
        std::fs::remove_dir_all(&dst).unwrap();
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir).unwrap().flatten().flat_map(|e| if e.path().is_dir() { walk(&e.path()) } else { vec![e.path()] }).collect()
    }

    fn fake_drive_server(payload: &'static [u8]) -> (String, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(payload);
            }
        });
        (base, handle)
    }

    fn unique_tmp(tag: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "openexplorer-dl-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cancelling_paused_single_file_download_keeps_unrelated_file() {
        let dst = unique_tmp("cancel-paused");
        let (base, _srv) = fake_drive_server(b"from-drive");
        let d = Drive::for_test_server(base);
        let file = DriveFile {
            id: "f1".into(),
            name: "report.txt".into(),
            is_dir: false,
            size: Some(10),
            modified: None,
            mime: "text/plain".into(),
            target: None,
            md5: None,
            starred: false,
            drive_id: None,
            owned_by_me: None,
        };
        let mut rows = Vec::new();
        let end = crate::transfers::End::local(&dst);
        let batch = crate::transfers::queue(&mut rows, None, crate::transfers::Op::Download, [(end.clone(), end)]);
        let p = Arc::clone(&rows[0].progress);
        assert!(p.pause_manual());
        let slots = Arc::new(crate::work::Slots::new(1));
        let ticket = slots.register();

        let p_ctl = Arc::clone(&p);
        let dst_ctl = dst.clone();
        let ctl = std::thread::spawn(move || {
            // Wait until the row is parked on pause, then create an unrelated report.txt and cancel.
            std::thread::sleep(std::time::Duration::from_millis(80));
            std::fs::write(dst_ctl.join("report.txt"), b"browser copy").unwrap();
            p_ctl.cancel();
        });
        let _ = run(&d, "", &batch, &[file], &dst, "", 1, false, &ticket, None, &|_, _, _, _| Ok(()));
        ctl.join().unwrap();
        assert_eq!(std::fs::read(dst.join("report.txt")).unwrap(), b"browser copy");
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn resuming_paused_single_file_download_rechecks_free_destination_name() {
        let dst = unique_tmp("resume-paused");
        let (base, srv) = fake_drive_server(b"from-drive");
        let d = Drive::for_test_server(base);
        let file = DriveFile {
            id: "f2".into(),
            name: "report.txt".into(),
            is_dir: false,
            size: Some(10),
            modified: None,
            mime: "text/plain".into(),
            target: None,
            md5: None,
            starred: false,
            drive_id: None,
            owned_by_me: None,
        };
        let mut rows = Vec::new();
        let end = crate::transfers::End::local(&dst);
        let batch = crate::transfers::queue(&mut rows, None, crate::transfers::Op::Download, [(end.clone(), end)]);
        let p = Arc::clone(&rows[0].progress);
        assert!(p.pause_manual());
        let slots = Arc::new(crate::work::Slots::new(1));
        let ticket = slots.register();

        let p_ctl = Arc::clone(&p);
        let dst_ctl = dst.clone();
        let ctl = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            std::fs::write(dst_ctl.join("report.txt"), b"browser copy").unwrap();
            p_ctl.resume_manual();
        });
        let res = run(&d, "", &batch, &[file], &dst, "", 1, false, &ticket, None, &|_, _, _, _| Ok(()));
        ctl.join().unwrap();
        let _ = srv.join();
        assert!(res.is_ok(), "expected clean download, got {res:?}");
        assert_eq!(std::fs::read(dst.join("report.txt")).unwrap(), b"browser copy");
        let copy_files: Vec<PathBuf> = walk(&dst)
            .into_iter()
            .filter(|path| path.file_name().is_some_and(|n| n != "report.txt"))
            .collect();
        assert_eq!(copy_files.len(), 1, "expected downloaded copy beside report.txt: {copy_files:?}");
        assert_eq!(std::fs::read(&copy_files[0]).unwrap(), b"from-drive");
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn resuming_paused_single_file_download_prompts_resolver_when_name_taken() {
        let dst = unique_tmp("resume-resolver");
        let (base, srv) = fake_drive_server(b"from-drive");
        let d = Drive::for_test_server(base);
        let file = DriveFile {
            id: "f3".into(),
            name: "report.txt".into(),
            is_dir: false,
            size: Some(10),
            modified: None,
            mime: "text/plain".into(),
            target: None,
            md5: None,
            starred: false,
            drive_id: None,
            owned_by_me: None,
        };
        let mut rows = Vec::new();
        let end = crate::transfers::End::local(&dst);
        let batch = crate::transfers::queue(&mut rows, None, crate::transfers::Op::Download, [(end.clone(), end)]);
        let p = Arc::clone(&rows[0].progress);
        assert!(p.pause_manual());
        let slots = Arc::new(crate::work::Slots::new(1));
        let ticket = slots.register();

        let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let asked_cb = Arc::clone(&asked);
        let resolver = Resolver::new(
            crate::transfers::Op::Copy,
            false,
            Arc::new(move |prompt: conflict::Prompt| {
                asked_cb.store(true, Ordering::SeqCst);
                if let Some(reply) = prompt.reply {
                    let _ = reply.send(conflict::Reply::Choose { choice: conflict::Choice::KeepBoth, apply_all: false });
                }
            }),
            None,
        );

        let p_ctl = Arc::clone(&p);
        let dst_ctl = dst.clone();
        let ctl = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            std::fs::write(dst_ctl.join("report.txt"), b"browser copy").unwrap();
            p_ctl.resume_manual();
        });
        let res = run(&d, "", &batch, &[file], &dst, "", 1, false, &ticket, Some(&resolver), &|_, _, _, _| Ok(()));
        ctl.join().unwrap();
        let _ = srv.join();
        assert!(res.is_ok(), "expected clean download, got {res:?}");
        assert!(asked.load(Ordering::SeqCst), "resolver must be prompted on resume when report.txt appeared");
        assert_eq!(std::fs::read(dst.join("report.txt")).unwrap(), b"browser copy");
        let copy_files: Vec<PathBuf> = walk(&dst)
            .into_iter()
            .filter(|path| path.file_name().is_some_and(|n| n != "report.txt"))
            .collect();
        assert_eq!(copy_files.len(), 1, "expected renamed download beside report.txt: {copy_files:?}");
        assert_eq!(std::fs::read(&copy_files[0]).unwrap(), b"from-drive");
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn cancelling_folder_download_keeps_preexisting_dir_created_during_race() {
        let base = unique_tmp("folder-race");
        let dir = base.join("Photos");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("keep.txt"), b"unrelated").unwrap();
        let names = Names::default();
        let st = Row {
            left: AtomicUsize::new(0),
            skipped: AtomicBool::new(false),
            row_skipped: AtomicBool::new(false),
            kept: AtomicBool::new(false),
            is_dir: true,
            dir_created: AtomicBool::new(false),
            created: AtomicBool::new(true),
            error: Mutex::new(None),
            total: AtomicU64::new(0),
            made: Mutex::new(dir.clone()),
        };
        let res = works_in(0, &dir, "Drive", Vec::new(), &names, None, &st, &|| false);
        assert!(res.is_ok(), "works_in failed");
        assert!(!st.dir_created.load(Ordering::Relaxed), "pre-existing dir must not be marked dir_created");
        let mut rows = Vec::new();
        let end = crate::transfers::End::local(&base);
        let _batch = crate::transfers::queue(&mut rows, None, crate::transfers::Op::Download, [(end.clone(), end)]);
        let p = Arc::clone(&rows[0].progress);
        p.cancel();
        finish_row(&p, &st, 0, &|_, _, _, _| Ok(()));
        assert!(dir.is_dir(), "pre-existing folder must not be deleted on cancel");
        assert_eq!(std::fs::read(dir.join("keep.txt")).unwrap(), b"unrelated");
        let _ = std::fs::remove_dir_all(&base);
    }
}
