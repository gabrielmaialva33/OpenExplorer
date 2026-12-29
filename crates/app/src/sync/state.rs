//! Sync UI state, virtual row filtering/search, background message handling, and folder browser.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use openexplorer_i18n::{t, tn, tr};
use rune::TextEdit;

use super::model::{
    ActionFilter, CompareRow, DateFilterMode, DateRule, DateUnit, FolderPair, RowStatus,
    SavedSync, SizeRule, SizeUnit, StatusFilter, SyncAction, SyncFilter, SyncLocation,
    SyncOptions, load_saved_syncs, save_syncs_to_disk,
};
use crate::model::{Location, Space};
use crate::{State, servers};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionsDropdown {
    LeftOnly,
    RightOnly,
    LeftNewer,
    RightNewer,
}

pub struct OptionsDialog {
    pub draft: SyncOptions,
    pub open_dropdown: Option<OptionsDropdown>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilterDropdown {
    OlderMode,
    OlderUnit,
    NewerMode,
    NewerUnit,
    SmallerUnit,
    LargerUnit,
}

pub struct FilterDialog {
    /// Kept so Cancelar returns to OptionsDialog and OK updates OptionsDialog's draft.
    pub parent_options: SyncOptions,
    pub exclude_edit: TextEdit,
    pub include_edit: TextEdit,
    pub older_enabled: bool,
    pub older_mode: DateFilterMode,
    pub older_val: TextEdit,
    pub older_unit: DateUnit,
    pub newer_enabled: bool,
    pub newer_mode: DateFilterMode,
    pub newer_val: TextEdit,
    pub newer_unit: DateUnit,
    pub smaller_enabled: bool,
    pub smaller_val: TextEdit,
    pub smaller_unit: SizeUnit,
    pub larger_enabled: bool,
    pub larger_val: TextEdit,
    pub larger_unit: SizeUnit,
    pub root_only: bool,
    pub skip_filtered_dirs: bool,
    pub open_dropdown: Option<FilterDropdown>,
}


fn date_rule_input(rule: &DateRule) -> String {
    match rule.mode {
        DateFilterMode::Period => rule.amount.to_string(),
        DateFilterMode::Date => rule.date.clone(),
    }
}

fn apply_date_rule(base: &DateRule, enabled: bool, mode: DateFilterMode, unit: DateUnit, val: &str) -> DateRule {
    let mut rule = base.clone();
    rule.enabled = enabled;
    rule.mode = mode;
    rule.unit = unit;
    match mode {
        DateFilterMode::Period => {
            if let Ok(v) = val.trim().parse::<u64>() {
                rule.amount = v;
            }
        }
        DateFilterMode::Date => rule.date = val.trim().to_string(),
    }
    rule
}

impl FilterDialog {
    pub fn from_options(parent_options: SyncOptions) -> Self {
        let f = &parent_options.filter;
        Self {
            exclude_edit: TextEdit::new(&f.exclude_patterns),
            include_edit: TextEdit::new(&f.include_patterns),
            older_enabled: f.exclude_older.enabled,
            older_mode: f.exclude_older.mode,
            older_val: TextEdit::new(date_rule_input(&f.exclude_older)),
            older_unit: f.exclude_older.unit,
            newer_enabled: f.exclude_newer.enabled,
            newer_mode: f.exclude_newer.mode,
            newer_val: TextEdit::new(date_rule_input(&f.exclude_newer)),
            newer_unit: f.exclude_newer.unit,
            smaller_enabled: f.exclude_smaller.enabled,
            smaller_val: TextEdit::new(f.exclude_smaller.amount.to_string()),
            smaller_unit: f.exclude_smaller.unit,
            larger_enabled: f.exclude_larger.enabled,
            larger_val: TextEdit::new(f.exclude_larger.amount.to_string()),
            larger_unit: f.exclude_larger.unit,
            root_only: f.root_only,
            skip_filtered_dirs: f.skip_filtered_dirs,
            open_dropdown: None,
            parent_options,
        }
    }

    pub fn into_filter(self) -> (SyncOptions, SyncFilter) {
        let f = &self.parent_options.filter;
        let older = apply_date_rule(&f.exclude_older, self.older_enabled, self.older_mode, self.older_unit, &self.older_val.text);
        let newer = apply_date_rule(&f.exclude_newer, self.newer_enabled, self.newer_mode, self.newer_unit, &self.newer_val.text);
        let smaller = SizeRule {
            enabled: self.smaller_enabled,
            amount: self.smaller_val.text.trim().parse::<u64>().unwrap_or(f.exclude_smaller.amount),
            unit: self.smaller_unit,
        };
        let larger = SizeRule {
            enabled: self.larger_enabled,
            amount: self.larger_val.text.trim().parse::<u64>().unwrap_or(f.exclude_larger.amount),
            unit: self.larger_unit,
        };

        let filter = SyncFilter {
            exclude_patterns: self.exclude_edit.text.clone(),
            include_patterns: self.include_edit.text.clone(),
            exclude_older: older,
            exclude_newer: newer,
            exclude_smaller: smaller,
            exclude_larger: larger,
            root_only: self.root_only,
            skip_filtered_dirs: self.skip_filtered_dirs,
        };
        (self.parent_options, filter)
    }
}

/// Procurar pasta: which side of which pair its window chooses the folder of (the window shows
/// pane [`crate::layout::PICKER_PANE`]).
pub struct BrowseDialog {
    pub pair_id: u64,
    pub side: Side,
    /// Why Selecionar esta pasta didn't choose the folder it was pressed for (shown while that
    /// one is still the folder chosen).
    pub error: Option<(Location, String)>,
}

pub struct SaveDialog {
    pub name_edit: TextEdit,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPhase {
    Idle,
    Comparing,
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarMenu {
    ActionFilter,
    StatusFilter,
    SavedList,
    BrowseQuick(u64, Side),
}

pub struct SyncState {
    pub active_saved_id: Option<String>,
    pub active_name: String,
    pub pairs: Vec<FolderPair>,
    pub next_pair_id: u64,
    pub options: SyncOptions,
    pub saved: Vec<SavedSync>,
    pub rows: Vec<CompareRow>,
    pub filtered_out_count: usize,
    /// Set when the last comparison hit [`MAX_DEPTH`] and skipped deeper subfolders.
    pub(crate) hit_max_depth: bool,
    pub phase: SyncPhase,
    pub progress_text: String,
    pub done_count: usize,
    pub total_count: usize,
    pub auto_scroll: bool,
    pub action_filter: ActionFilter,
    pub status_filter: StatusFilter,
    pub search: TextEdit,
    pub open_menu: Option<ToolbarMenu>,
    pub cancel: Option<Arc<AtomicBool>>,
    pub job_seq: u64,
    /// Procurar pasta, while open.
    pub browse: Option<Box<BrowseDialog>>,
    /// What's typed in a pair's folder field (a path pasted, say), by pair and side, until it
    /// becomes that side; a field with none shows the side's place.
    pub side_edits: HashMap<(u64, Side), TextEdit>,
    /// The folder field the keyboard is in.
    pub editing: Option<(u64, Side)>,
    /// The bytes the copies done so far in a run carried.
    pub bytes_done: u64,
    /// Bumped whenever `rows` are replaced.
    rows_gen: u64,
    /// Bumped whenever a row's status changes.
    status_gen: u64,
    /// What the table shows of `rows`, kept until what it was made from changes.
    shown: RefCell<Option<(ShownKey, Rc<Shown>)>>,
    /// What `rows` add up to, kept as they change: the foot of the table shows it on every frame.
    counts: Counts,
    /// A column of the table being dragged by its header: the place it is at, and the place
    /// it would land at now.
    pub col_drag: Option<(usize, usize)>,
    /// The rows' paths as a search reads them, made at the first search of a comparison.
    paths: RefCell<Option<Rc<Paths>>>,
    /// Each row's action and status as one byte (see [`tag`]), which is all a filter asks of a
    /// row: a megabyte to go through for a million rows, where the rows themselves are 250.
    /// Rows change only through [`SyncState::set_rows`], `toggle` and `set_status`, which keep it.
    tags: Vec<u8>,
}

const TAG_ACTIONS: [SyncAction; 5] = [SyncAction::CopyRight, SyncAction::CopyLeft, SyncAction::DeleteRight, SyncAction::DeleteLeft, SyncAction::None];

/// How many kinds of status a row has.
const STATUSES: usize = 7;

fn tag_statuses() -> [RowStatus; STATUSES] {
    [RowStatus::Pending, RowStatus::Running, RowStatus::Done, RowStatus::Skipped, RowStatus::Failed(String::new()), RowStatus::Idle, RowStatus::Filtered]
}

/// A row's action and status as one byte: their places in [`TAG_ACTIONS`] and [`tag_statuses`].
fn tag(action: SyncAction, status: &RowStatus) -> u8 {
    let action = TAG_ACTIONS.iter().position(|a| *a == action).unwrap_or(0);
    let status = match status {
        RowStatus::Pending => 0,
        RowStatus::Running => 1,
        RowStatus::Done => 2,
        RowStatus::Skipped => 3,
        RowStatus::Failed(_) => 4,
        RowStatus::Idle => 5,
        RowStatus::Filtered => 6,
    };
    (action * STATUSES + status) as u8
}

/// Which tags the filters let through.
fn passing(action: ActionFilter, status: StatusFilter) -> [bool; 5 * STATUSES] {
    let statuses = tag_statuses();
    std::array::from_fn(|tag| action.matches(TAG_ACTIONS[tag / STATUSES]) && status.matches(&statuses[tag % STATUSES]))
}

/// The rows the table shows, after its filters and search. A comparison has tens of thousands
/// of rows, so this is worked out when they or the filters change, not on every frame.
pub struct Shown {
    /// Indexes into [`SyncState::rows`], in order.
    pub rows: Rc<[u32]>,
}

/// How many rows there are of each action, leaving out the actions switched off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub copy_right: usize,
    pub copy_left: usize,
    pub delete: usize,
    pub same: usize,
    /// The bytes the copies carry, either way.
    pub copy_bytes: u64,
}

impl Counts {
    /// The actions Iniciar would run.
    pub fn planned(&self) -> usize {
        self.copy_right + self.copy_left + self.delete
    }

    fn of(&mut self, action: SyncAction) -> &mut usize {
        match action {
            SyncAction::CopyRight => &mut self.copy_right,
            SyncAction::CopyLeft => &mut self.copy_left,
            SyncAction::DeleteRight | SyncAction::DeleteLeft => &mut self.delete,
            SyncAction::None => &mut self.same,
        }
    }
}

/// `text` in lowercase, letter by letter: what a search is typed as and looked for in.
fn lower(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    lower_into(&mut out, text);
    // No NUL in what is looked for: [`Paths`] ends each path with one.
    out.retain(|c| c != '\0');
    out
}

pub(super) fn lower_into(out: &mut String, text: &str) {
    if text.is_ascii() {
        let from = out.len();
        out.push_str(text);
        out[from..].make_ascii_lowercase();
    } else {
        out.extend(text.chars().flat_map(char::to_lowercase));
    }
}

/// Every row's path in lowercase, one after the other with a NUL after each. A search reads
/// this one run of text, in a few parts at once, where making each path lowercase again on
/// every key typed took 40 ms of a million rows.
struct Paths {
    text: String,
    /// Where each row's path ends in `text`, at its NUL.
    ends: Vec<usize>,
}

impl Paths {
    fn of(rows: &[CompareRow]) -> Paths {
        let lowered = |rows: &[CompareRow]| {
            let mut text = String::with_capacity(rows.iter().map(|r| r.rel_path.len() + 1).sum());
            let mut ends = Vec::with_capacity(rows.len());
            for r in rows {
                lower_into(&mut text, &r.rel_path);
                ends.push(text.len());
                text.push('\0');
            }
            (text, ends)
        };
        let parts = if rows.len() < 50_000 { 1 } else { std::thread::available_parallelism().map_or(4, |c| c.get()).min(8) };
        if parts == 1 {
            let (text, ends) = lowered(rows);
            return Paths { text, ends };
        }
        // Many rows are made lowercase in parts at once, then put end to end: the first letter
        // of a search waits for this.
        let made: Vec<(String, Vec<usize>)> = std::thread::scope(|sc| {
            let work: Vec<_> = rows.chunks(rows.len().div_ceil(parts)).map(|part| sc.spawn(move || lowered(part))).collect();
            work.into_iter().map(|w| w.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
        });
        let mut text = String::with_capacity(made.iter().map(|(text, _)| text.len()).sum());
        let mut ends = Vec::with_capacity(rows.len());
        for (part, part_ends) in made {
            let from = text.len();
            text.push_str(&part);
            ends.extend(part_ends.into_iter().map(|end| from + end));
        }
        Paths { text, ends }
    }

    /// The rows of `part` whose path holds `query` (in lowercase, with no NUL) and that `fits`
    /// lets through, in order.
    fn holding(&self, query: &str, part: std::ops::Range<usize>, fits: impl Fn(usize) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        if part.is_empty() {
            return out;
        }
        let first = if part.start == 0 { 0 } else { self.ends[part.start - 1] + 1 };
        // A path's NUL keeps a match from running over two rows.
        let (mut row, mut seen) = (part.start, first);
        for (at, _) in self.text[first..self.ends[part.end - 1]].match_indices(query) {
            let at = first + at;
            // Another match in a row already taken.
            if at < seen {
                continue;
            }
            while self.ends[row] < at {
                row += 1;
            }
            if fits(row) {
                out.push(row as u32);
            }
            seen = self.ends[row] + 1;
        }
        out
    }
}

/// `pick` over `0..n` in a few parts at once when there is much to go through, its answers
/// put together in order: which rows a filter shows, of a million, in a few milliseconds.
fn in_parts(n: usize, pick: impl Fn(std::ops::Range<usize>) -> Vec<u32> + Sync) -> Vec<u32> {
    let parts = if n < 50_000 { 1 } else { std::thread::available_parallelism().map_or(4, |c| c.get()).min(8) };
    if parts == 1 {
        return pick(0..n);
    }
    let each = n.div_ceil(parts);
    std::thread::scope(|sc| {
        let pick = &pick;
        let work: Vec<_> = (0..parts).map(|p| sc.spawn(move || pick((p * each).min(n)..((p + 1) * each).min(n)))).collect();
        work.into_iter().flat_map(|w| w.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    })
}

#[derive(PartialEq)]
struct ShownKey {
    rows_gen: u64,
    /// Only while a status filter is on: nothing else shown depends on a row's status.
    status_gen: u64,
    action: ActionFilter,
    status: StatusFilter,
    query: String,
}

impl SyncState {
    /// Replaces the comparison's rows.
    pub fn set_rows(&mut self, rows: Vec<CompareRow>) {
        self.counts = Counts::default();
        // What the filter left out is no part of the comparison: it has its own total.
        for r in rows.iter().filter(|r| (r.enabled || r.action == SyncAction::None) && r.status != RowStatus::Filtered) {
            *self.counts.of(r.action) += 1;
            self.counts.copy_bytes += r.copied_bytes();
        }
        self.done_count = 0;
        self.total_count = 0;
        self.bytes_done = 0;
        self.tags = rows.iter().map(|r| tag(r.action, &r.status)).collect();
        self.rows = rows;
        self.rows_gen += 1;
        *self.paths.borrow_mut() = None;
    }

    /// Gives row `id` a new status; false when there's no such row.
    pub fn set_status(&mut self, id: usize, status: RowStatus) -> bool {
        let Some(row) = self.rows.get_mut(id).filter(|r| r.id == id) else { return false };
        self.tags[id] = tag(row.action, &status);
        if status == RowStatus::Done && row.status != RowStatus::Done {
            self.bytes_done += row.copied_bytes();
        }
        row.status = status;
        self.status_gen += 1;
        true
    }

    pub fn counts(&self) -> Counts {
        self.counts
    }

    fn paths(&self) -> Rc<Paths> {
        self.paths.borrow_mut().get_or_insert_with(|| Rc::new(Paths::of(&self.rows))).clone()
    }

    /// Switches the action of row `id` off, or on again. Nothing for a row with none.
    pub fn toggle(&mut self, id: usize) {
        let Some(row) = self.rows.get_mut(id).filter(|r| r.id == id && r.action != SyncAction::None) else { return };
        // A row the last run counted (done, failed, or a folder it kept, still switched on) is
        // no longer done once switched off or on again: the foot's progress leaves it.
        let counted = matches!(row.status, RowStatus::Done | RowStatus::Failed(_)) || (row.status == RowStatus::Skipped && row.enabled);
        if counted {
            self.done_count = self.done_count.saturating_sub(1);
        }
        if row.status == RowStatus::Done {
            self.bytes_done = self.bytes_done.saturating_sub(row.copied_bytes());
        }
        row.enabled = !row.enabled;
        row.status = if row.enabled { RowStatus::Pending } else { RowStatus::Skipped };
        let (on, action, bytes) = (row.enabled, row.action, row.copied_bytes());
        self.tags[id] = tag(action, &row.status);
        let n = self.counts.of(action);
        *n = if on { *n + 1 } else { n.saturating_sub(1) };
        self.counts.copy_bytes = if on { self.counts.copy_bytes + bytes } else { self.counts.copy_bytes.saturating_sub(bytes) };
        self.status_gen += 1;
    }

    pub fn clear_rows(&mut self) {
        self.set_rows(Vec::new());
    }


    /// What the table shows now.
    pub fn shown(&self) -> Rc<Shown> {
        let key = ShownKey {
            rows_gen: self.rows_gen,
            status_gen: if self.status_filter == StatusFilter::All { 0 } else { self.status_gen },
            action: self.action_filter,
            status: self.status_filter,
            query: lower(self.search.text.trim()),
        };
        let mut kept = self.shown.borrow_mut();
        if let Some((k, shown)) = &*kept
            && *k == key
        {
            return shown.clone();
        }
        let (tags, passes) = (&self.tags, passing(key.action, key.status));
        let fits = |i: usize| passes[tags[i] as usize];
        let rows: Vec<u32> = if key.query.is_empty() {
            // The paths made for a search are as much text again as the rows hold: not kept
            // once the search is cleared.
            *self.paths.borrow_mut() = None;
            in_parts(tags.len(), |part| part.filter(|&i| fits(i)).map(|i| i as u32).collect())
        } else {
            let paths = self.paths();
            let paths: &Paths = &paths;
            in_parts(tags.len(), |part| paths.holding(&key.query, part, fits))
        };
        let shown = Rc::new(Shown { rows: rows.into() });
        *kept = Some((key, shown.clone()));
        shown
    }

    pub fn empty() -> Self {
        Self {
            active_saved_id: None,
            active_name: String::new(),
            pairs: vec![FolderPair { id: 1, left: None, right: None }],
            next_pair_id: 2,
            options: SyncOptions::default(),
            saved: Vec::new(),
            rows: Vec::new(),
            filtered_out_count: 0,
            hit_max_depth: false,
            phase: SyncPhase::Idle,
            progress_text: String::new(),
            done_count: 0,
            total_count: 0,
            auto_scroll: true,
            action_filter: ActionFilter::All,
            status_filter: StatusFilter::All,
            search: TextEdit::new(""),
            open_menu: None,
            cancel: None,
            job_seq: 0,
            browse: None,
            side_edits: HashMap::new(),
            editing: None,
            bytes_done: 0,
            rows_gen: 0,
            status_gen: 0,
            shown: RefCell::new(None),
            counts: Counts::default(),
            col_drag: None,
            paths: RefCell::new(None),
            tags: Vec::new(),
        }
    }

    pub fn load() -> Self {
        Self { saved: load_saved_syncs(), ..Self::empty() }
    }

    pub fn is_busy(&self) -> bool {
        self.phase != SyncPhase::Idle
    }

    pub fn has_valid_pair(&self) -> bool {
        self.pairs.iter().any(|p| p.left.is_some() && p.right.is_some())
    }

    pub fn planned_action_count(&self) -> usize {
        self.counts.planned()
    }

    fn reset_for_pairs(&mut self, active_saved_id: Option<String>, active_name: String, pairs: Vec<FolderPair>) {
        self.active_saved_id = active_saved_id;
        self.active_name = active_name;
        self.next_pair_id = pairs.iter().map(|p| p.id).max().unwrap_or(0) + 1;
        self.pairs = pairs;
        self.side_edits.clear();
        self.clear_rows();
        self.filtered_out_count = 0;
        self.progress_text.clear();
        self.open_menu = None;
    }
}

// ---------------------------------------------------------------------------------------------
// Background messages

pub enum Answer {
    CompareProgress {
        job: u64,
        text: String,
    },
    CompareFinished {
        job: u64,
        result: Result<(Vec<CompareRow>, usize, bool), String>,
    },
    RowStatus {
        job: u64,
        row_id: usize,
        status: RowStatus,
        done: usize,
        total: usize,
    },
    /// What a run changed since it last said: several files go at a time, and thousands of
    /// small ones a second would each wake the window.
    RowStatuses {
        job: u64,
        changes: Vec<(usize, RowStatus)>,
        done: usize,
        total: usize,
    },
    SyncFinished {
        job: u64,
        ok: usize,
        failed: usize,
        cancelled: bool,
        /// Files a server dated itself, for want of a way to keep theirs.
        undated: usize,
        /// Folders left where they were, for something was still in them.
        kept: usize,
    },
}

pub fn arrived(s: &mut State, ans: Answer) -> bool {
    match ans {
        Answer::CompareProgress { job, text } => {
            if s.sync.job_seq == job && s.sync.phase == SyncPhase::Comparing {
                s.sync.progress_text = text;
                return true;
            }
            false
        }
        Answer::CompareFinished { job, result } => {
            if s.sync.job_seq != job {
                return false;
            }
            s.sync.phase = SyncPhase::Idle;
            s.sync.cancel = None;
            match result {
                Ok((rows, filtered_out, hit_max_depth)) => {
                    let planned = rows.iter().filter(|r| r.enabled && r.action != SyncAction::None).count();
                    let total = rows.len();
                    s.sync.set_rows(rows);
                    s.sync.filtered_out_count = filtered_out;
                    s.sync.hit_max_depth = hit_max_depth;
                    s.sync.progress_text = tr!("sync.comparison_complete", items = tn!("common.items", total), actions = tn!("sync.action_count", planned));
                    s.status = s.sync.progress_text.clone();
                }
                Err(e) => {
                    s.sync.progress_text = e.clone();
                    crate::fail(s, e);
                }
            }
            true
        }
        Answer::RowStatus { job, row_id, status, done, total } => {
            if s.sync.job_seq != job {
                return false;
            }
            s.sync.set_status(row_id, status);
            s.sync.done_count = done;
            s.sync.total_count = total;
            s.sync.progress_text = tr!("sync.syncing_done_of_total", done, total);
            true
        }
        Answer::RowStatuses { job, changes, done, total } => {
            if s.sync.job_seq != job {
                return false;
            }
            for (row_id, status) in changes {
                s.sync.set_status(row_id, status);
            }
            s.sync.done_count = done;
            s.sync.total_count = total;
            s.sync.progress_text = tr!("sync.syncing_done_of_total", done, total);
            true
        }
        Answer::SyncFinished { job, ok, failed, cancelled, undated, kept } => {
            if s.sync.job_seq != job {
                return false;
            }
            s.sync.phase = SyncPhase::Idle;
            s.sync.cancel = None;
            let msg = if cancelled {
                tr!("sync.sync_cancelled", completed = tn!("sync.completed_count", ok), errors = tn!("sync.error_count", failed))
            } else if failed > 0 {
                tr!("sync.sync_finished_with_errors", completed = tn!("sync.completed_count", ok), failed = tn!("sync.failed_count", failed))
            } else {
                tn!("sync.sync_complete", ok)
            };
            // A server with no way to keep a file's date gave these the date they arrived:
            // said, because the next comparison will find them newer on that side.
            let msg = if undated > 0 {
                tn!("sync.files_undated", undated, msg)
            } else {
                msg
            };
            // A folder to delete that still held something stayed, with what it held.
            let msg = if kept > 0 {
                tn!("sync.folders_kept", kept, msg)
            } else {
                msg
            };
            s.sync.progress_text = msg.clone();
            if failed > 0 {
                crate::fail(s, msg);
            } else {
                s.status = msg;
            }
            if !s.headless {
                crate::notify_badge::on_sync_finished(s, ok, failed, cancelled);
            }
            // Reload Explorer panes in case synced folders are currently visible.
            for p in 0..2 {
                if !s.tabs[p].is_picker() {
                    crate::refresh(s, p);
                }
            }
            true
        }
    }
}


// ---------------------------------------------------------------------------------------------
// Actions triggered from UI

pub fn new_sync(s: &mut State) {
    if s.sync.is_busy() {
        return;
    }
    s.sync.options = SyncOptions::default();
    s.sync.reset_for_pairs(None, String::new(), vec![FolderPair { id: 1, left: None, right: None }]);
}

/// Opens the `Sincronizar` tab pre-configured to sync the folder currently open in the left pane
/// with the folder currently open in the right pane.
pub fn open_from_panes(s: &mut State) {
    if !s.sync.is_busy() {
        let left = (!s.tabs[0].is_picker())
            .then(|| SyncLocation::from_location(&s.panes[0].loc))
            .flatten();
        let right = (!s.tabs[1].is_picker())
            .then(|| SyncLocation::from_location(&s.panes[1].loc))
            .flatten();
        s.sync.reset_for_pairs(None, String::new(), vec![FolderPair { id: 1, left, right }]);
    }
    crate::set_main_tab(s, crate::MainTab::Sync);
}

pub fn add_pair(s: &mut State) {
    if s.sync.is_busy() {
        return;
    }
    let id = s.sync.next_pair_id;
    s.sync.next_pair_id += 1;
    s.sync.pairs.push(FolderPair { id, left: None, right: None });
    s.sync.clear_rows();
}

pub fn remove_pair(s: &mut State, id: u64) {
    if s.sync.is_busy() || s.sync.pairs.len() <= 1 {
        return;
    }
    s.sync.pairs.retain(|p| p.id != id);
    s.sync.side_edits.retain(|(pair, _), _| *pair != id);
    s.sync.clear_rows();
}

pub fn swap_pair(s: &mut State, id: u64) {
    if s.sync.is_busy() {
        return;
    }
    if let Some(pair) = s.sync.pairs.iter_mut().find(|p| p.id == id) {
        std::mem::swap(&mut pair.left, &mut pair.right);
        s.sync.side_edits.retain(|(pair, _), _| *pair != id);
        s.sync.clear_rows();
    }
}

/// The place a side of a pair shows in its folder field.
pub fn side_text(loc: Option<&SyncLocation>) -> String {
    loc.map(SyncLocation::display_label).unwrap_or_default()
}

/// The text of a pair's folder field, kept from the first key typed (or path pasted) in it.
pub fn side_edit(s: &mut State, pair_id: u64, side: Side) -> &mut TextEdit {
    let shown = side_text(pair_side(s, pair_id, side));
    s.sync.side_edits.entry((pair_id, side)).or_insert_with(|| TextEdit::new(&shown))
}

fn pair_side(s: &State, pair_id: u64, side: Side) -> Option<&SyncLocation> {
    let pair = s.sync.pairs.iter().find(|p| p.id == pair_id)?;
    match side {
        Side::Left => pair.left.as_ref(),
        Side::Right => pair.right.as_ref(),
    }
}

/// The keyboard came to or left a pair's folder field; leaving it takes what was typed.
pub fn side_focus(s: &mut State, pair_id: u64, side: Side, on: bool) {
    if on {
        s.sync.editing = Some((pair_id, side));
        return;
    }
    if s.sync.editing == Some((pair_id, side)) {
        s.sync.editing = None;
    }
    side_typed(s, pair_id, side);
}

/// What was typed in a pair's folder field becomes that side: a folder of the computer, by its
/// path (pasted from Explorer, say, quotes and all), or nothing when the field is emptied.
/// A path that isn't a folder stays in the field, marked, and says why; places in the clouds
/// are chosen with Procurar.
pub fn side_typed(s: &mut State, pair_id: u64, side: Side) {
    let Some(edit) = s.sync.side_edits.get(&(pair_id, side)) else { return };
    let typed = edit.text.trim().to_string();
    if s.sync.is_busy() || typed == side_text(pair_side(s, pair_id, side)) {
        s.sync.side_edits.remove(&(pair_id, side));
        return;
    }
    if typed.is_empty() {
        s.sync.side_edits.remove(&(pair_id, side));
        if let Some(pair) = s.sync.pairs.iter_mut().find(|p| p.id == pair_id) {
            match side {
                Side::Left => pair.left = None,
                Side::Right => pair.right = None,
            }
        }
        s.sync.clear_rows();
        return;
    }
    let accounts: Vec<String> = s.accounts.iter().map(|a| a.email.clone()).collect();
    match crate::address::parse(&typed, &Location::Computer, &accounts) {
        // A full path only: a name alone would be read from wherever the app was started.
        Ok(crate::address::Target::Local(path)) if path.is_absolute() && path.is_dir() => set_pair_location(s, pair_id, side, SyncLocation::Local(path)),
        // A full path that isn't there; anything else (an address of a site, a name alone)
        // isn't a path of the computer at all.
        Ok(crate::address::Target::Local(path)) if path.is_absolute() && !typed.contains("://") => {
            s.status = tr!("sync.folder_not_found_dir", dir = path.display());
        }
        _ => {
            s.status = t!("sync.type_the_path_of_a_folder").into();
        }
    }
}

/// Whether a pair's folder field holds a path typed that isn't a folder.
pub fn side_invalid(s: &State, pair_id: u64, side: Side) -> bool {
    s.sync.editing != Some((pair_id, side)) && s.sync.side_edits.get(&(pair_id, side)).is_some_and(|e| e.text.trim() != side_text(pair_side(s, pair_id, side)))
}

pub fn set_pair_location(s: &mut State, pair_id: u64, side: Side, loc: SyncLocation) {
    s.sync.side_edits.remove(&(pair_id, side));
    if let Some(pair) = s.sync.pairs.iter_mut().find(|p| p.id == pair_id) {
        match side {
            Side::Left => pair.left = Some(loc),
            Side::Right => pair.right = Some(loc),
        }
        s.sync.clear_rows();
    }
    s.sync.open_menu = None;
}

pub fn use_pane_folder(s: &mut State, pair_id: u64, side: Side, pane: usize) {
    if s.tabs[pane].is_picker() {
        s.status = t!("sync.that_pane_doesnt_have_an").into();
        s.sync.open_menu = None;
        return;
    }
    if let Some(loc) = SyncLocation::from_location(&s.panes[pane].loc) {
        set_pair_location(s, pair_id, side, loc);
    } else {
        s.status = t!("sync.this_view_cant_be_synchronized").into();
        s.sync.open_menu = None;
    }
}

pub fn open_options(s: &mut State) {
    if s.sync.is_busy() {
        return;
    }
    s.sync.open_menu = None;
    s.dialog = Some(crate::actions::Dialog::SyncOptions(Box::new(OptionsDialog {
        draft: s.sync.options.clone(),
        open_dropdown: None,
    })));
}

pub fn open_filter(s: &mut State) {
    let parent_options = match &s.dialog {
        Some(crate::actions::Dialog::SyncOptions(opt)) => opt.draft.clone(),
        _ => s.sync.options.clone(),
    };
    s.dialog = Some(crate::actions::Dialog::SyncFilter(Box::new(FilterDialog::from_options(parent_options))));
}

pub fn open_save(s: &mut State) {
    s.sync.open_menu = None;
    let initial = if s.sync.active_name.is_empty() {
        match s.sync.pairs.first() {
            Some(FolderPair { left: Some(l), right: Some(r), .. }) => format!("{} ⇄ {}", l.short_label(), r.short_label()),
            _ => t!("sync.my_sync").into(),
        }
    } else {
        s.sync.active_name.clone()
    };
    s.dialog = Some(crate::actions::Dialog::SyncSave(Box::new(SaveDialog {
        name_edit: TextEdit::new(&initial),
        error: None,
    })));
}

pub fn commit_save(s: &mut State) {
    let name = match &mut s.dialog {
        Some(crate::actions::Dialog::SyncSave(d)) => {
            let trimmed = d.name_edit.text.trim().to_string();
            if trimmed.is_empty() {
                d.error = Some(t!("sync.enter_a_name_for_the").into());
                return;
            }
            trimmed
        }
        _ => return,
    };
    let id = s.sync.active_saved_id.clone().unwrap_or_else(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        format!("sync-{now}")
    });
    let item = SavedSync {
        id: id.clone(),
        name: name.clone(),
        pairs: s.sync.pairs.clone(),
        options: s.sync.options.clone(),
    };
    if let Some(existing) = s.sync.saved.iter_mut().find(|x| x.id == id) {
        *existing = item;
    } else {
        s.sync.saved.push(item);
    }
    save_syncs_to_disk(&s.sync.saved);
    s.sync.active_saved_id = Some(id);
    s.sync.active_name = name.clone();
    s.dialog = None;
    s.status = tr!("sync.sync_name_saved", name);
}

pub fn load_saved(s: &mut State, id: &str) {
    if s.sync.is_busy() {
        return;
    }
    let Some(saved) = s.sync.saved.iter().find(|x| x.id == id).cloned() else { return };
    let pairs = if saved.pairs.is_empty() {
        vec![FolderPair { id: 1, left: None, right: None }]
    } else {
        saved.pairs
    };
    s.sync.options = saved.options;
    s.sync.reset_for_pairs(Some(saved.id), saved.name, pairs);
}

pub fn delete_saved(s: &mut State, id: &str) {
    s.sync.saved.retain(|x| x.id != id);
    if s.sync.active_saved_id.as_deref() == Some(id) {
        s.sync.active_saved_id = None;
        s.sync.active_name.clear();
    }
    save_syncs_to_disk(&s.sync.saved);
}

pub fn cancel_current(s: &mut State) {
    if let Some(flag) = &s.sync.cancel {
        flag.store(true, Ordering::Relaxed);
        s.sync.progress_text = t!("sync.cancelling").into();
    }
    crate::power::sync_keep_awake(s);
}

pub fn toggle_row(s: &mut State, row_id: usize) {
    if s.sync.is_busy() {
        return;
    }
    s.sync.toggle(row_id);
}

// ---------------------------------------------------------------------------------------------
// Folder browser: Procurar pasta

/// Opens Procurar pasta for one side of a pair: a window of its own with a pane of the explorer
/// ([`crate::layout::PICKER_PANE`]) at `loc`, Este Computador or an account's or a server's
/// top, picked from the menu of Procurar.
pub fn open_browse_at(s: &mut State, pair_id: u64, side: Side, loc: Location) {
    s.sync.open_menu = None;
    s.plugin_browse = None;
    s.sync.browse = Some(Box::new(BrowseDialog { pair_id, side, error: None }));
    s.open_picker(loc);
}

/// The places Procurar's menu starts from, as Air Explorer's: Este Computador, then each
/// Google Drive account and each account or server added, as "name - service", each with its
/// icon (the system's, where it has one, else the app's) and its top.
pub fn browse_starts(s: &State) -> Vec<(String, Option<crate::sysicons::IconKey>, &'static rune::Icon, Location)> {
    let named = |name: &str, service: &str| {
        if name.trim().is_empty() || name.eq_ignore_ascii_case(service) { service.to_string() } else { format!("{name} - {service}") }
    };
    // Windows' own icon for Este Computador, as Explorer's.
    let mut out = vec![(t!("common.this_pc").to_string(), Some(crate::sysicons::IconKey::Computer), &crate::icons::COMPUTER as &'static rune::Icon, Location::Computer)];
    for a in &s.accounts {
        let name = if a.name.trim().is_empty() { &a.email } else { &a.name };
        out.push((named(name, "Google Drive"), None, &crate::icons::PROVIDER_GDRIVE, Location::drive(&a.email, Space::MyDrive)));
    }
    // Not the encrypted folders, which are found in the folders that hold them.
    for sv in s.servers.list.iter().filter(|sv| !crate::servers::is_encrypted(sv)) {
        let provider = servers::Provider::of_server(sv);
        out.push((named(&sv.name, provider.label()), None, servers::Provider::server_icon(sv), servers::folder(sv, Vec::new())));
    }
    out
}

/// Closes Procurar pasta, the pair as it was.
pub fn browse_close(s: &mut State) {
    s.close_picker();
}

/// The folder Selecionar esta pasta chooses: the one folder selected in Procurar pasta's list,
/// else the folder it shows.
pub fn browse_chosen(s: &State) -> Location {
    let pane = &s.panes[crate::layout::PICKER_PANE];
    let one = match pane.selected.len() {
        1 => pane.selected.iter().next().and_then(|id| pane.entry(id)).filter(|e| e.is_dir),
        _ => None,
    };
    match one {
        Some(e) => crate::encrypted::opened(s, crate::folder_in(&pane.loc, e)),
        None => pane.loc.clone(),
    }
}

/// Selecionar esta pasta: the folder chosen becomes that side of the pair, and the window
/// closes. A place that can't be a side (Este Computador, Drive's lists), or a comparison or
/// synchronization running, says so instead.
pub fn browse_confirm(s: &mut State) {
    let Some(b) = &s.sync.browse else { return };
    let (pair_id, side) = (b.pair_id, b.side);
    let chosen = SyncLocation::from_location(&browse_chosen(s)).filter(|l| l.reachable(s));
    let why = if s.sync.is_busy() {
        Some(t!("sync.wait_to_change_the_folder"))
    } else if !s.sync.pairs.iter().any(|p| p.id == pair_id) {
        Some(t!("sync.that_folder_pair_no_longer_exists"))
    } else if chosen.is_none() {
        Some(t!("common.this_place_cant_be_synchronized"))
    } else {
        None
    };
    match (why, chosen) {
        (None, Some(loc)) => {
            set_pair_location(s, pair_id, side, loc);
            s.close_picker();
        }
        (why, _) => {
            let at = browse_chosen(s);
            if let Some(b) = &mut s.sync.browse {
                b.error = why.map(|why| (at, why.to_string()));
            }
            s.notify_picker();
        }
    }
}

/// Whether a scheduled task runs, here or in a run with no window, which says so: one comparison
/// or run goes at a time.
pub(super) fn task_running(s: &mut State) -> bool {
    let running = s.tasks.sched.running.is_some() || s.tasks.sched.in_background();
    if running {
        s.status = t!("sync.a_scheduled_task_is_running").into();
    }
    running
}
