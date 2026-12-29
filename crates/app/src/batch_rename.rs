//! Batch rename ("Renomear em massa"): independent resizable window for search & replace
//! (literal or regex, first or all occurrences, case-sensitive or case-insensitive) with live
//! before/after comparison, per-item selection, conflict validation and single-step undo across
//! local disk, Google Drive and remote servers.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tn, tr};
use regex::{NoExpand, Regex, RegexBuilder};
use rune::{TextEdit, Tx};

use crate::actions;
use crate::media_rename::{self, MediaState};
use crate::model::{Entry, Location, shown, typed};
use crate::undo::{self, Step};
use crate::{State, ops, servers};

mod ui;
#[cfg(test)]
mod tests;

pub use ui::{batch_rename_window_view, window_title};
pub(crate) use ui::close_popup;

/// Checkbox ID in the "Add folders..." OS dialog: walk chosen folders recursively when checked.
pub const CB_INCLUDE_SUBFOLDERS: &str = "include_subfolders";
/// Checkbox ID in the "Add folders..." OS dialog: lock Batch Rename to preview/dry-run only.
pub const CB_READ_ONLY: &str = "read_only";

/// Active tab inside the "Renomear em massa" window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Simple,
    Media,
    Rules,
}

/// State of the independent "Renomear em massa" window.
pub struct BatchRename {
    /// A number no other batch of this run has: what is kept for a batch's items (the preview
    /// table's rows) is kept by it.
    pub serial: u64,
    pub mode: Mode,
    pub loc: Location,
    pub items: Vec<Entry>,
    /// Whether each item in `items` is included in the batch rename.
    pub checked: Vec<bool>,
    /// Names of sibling items in the same folder that are not part of `items`, used to detect
    /// collisions in the live preview.
    pub other_names: Vec<String>,
    pub search: TextEdit,
    pub replace: TextEdit,
    pub replace_all: bool,
    pub case_insensitive: bool,
    pub use_regex: bool,
    pub simple_analyze_open: bool,
    pub simple_analyze_input: TextEdit,
    /// When true, Batch Rename is locked to read-only preview mode (`can_submit` and `submit` refuse).
    pub read_only: bool,
    /// State for the advanced "Mídia · TMDB / TVDB" tab.
    pub media: MediaState,
    /// State for the composable ReNamer-style "Regras (Avançado)" tab.
    pub rules: crate::rules_rename::RulesState,
}

/// Live preview of a single row in the batch rename table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowPreview {
    pub current: String,
    pub next: String,
    pub changed: bool,
    pub error: Option<String>,
    /// Why a checked item is left as it is, when that isn't plain: it doesn't stop the batch.
    pub note: Option<String>,
}

/// Computed preview for the entire batch rename window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub regex_error: Option<String>,
    /// Shared: the table builds its rows from them after the view that made them returns.
    pub rows: Rc<Vec<RowPreview>>,
    pub changed_count: usize,
    pub error_count: usize,
    /// Meta tags (hashes) still being computed in the background: the names aren't final yet.
    pub waiting: bool,
    pub read_only: bool,
}

impl Preview {
    pub fn can_submit(&self) -> bool {
        !self.read_only && self.regex_error.is_none() && self.changed_count > 0 && self.error_count == 0 && !self.waiting
    }
}

enum Matcher {
    Literal,
    LiteralCi(Regex),
    Regex(Regex),
}

impl BatchRename {
    pub fn new(loc: Location, items: Vec<Entry>, other_names: Vec<String>) -> Self {
        let media = MediaState::new(&items);
        Self::with(loc, items, other_names, media, crate::rules_rename::RulesState::new())
    }

    /// An empty batch for the windows to draw while there is none (as they close): built
    /// without the credential store and the presets file a real one reads.
    pub fn placeholder() -> Self {
        let media = MediaState::with_keys(&[], media_rename::MediaKeys::default());
        Self::with(Location::Local(PathBuf::new()), Vec::new(), Vec::new(), media, crate::rules_rename::RulesState::with_presets(Vec::new()))
    }

    fn with(loc: Location, items: Vec<Entry>, other_names: Vec<String>, media: MediaState, rules: crate::rules_rename::RulesState) -> Self {
        let n = items.len();
        let mut search = TextEdit::new("");
        search.focused = true;
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        Self {
            serial: SERIAL.fetch_add(1, Ordering::Relaxed),
            mode: Mode::Simple,
            loc,
            items,
            checked: vec![true; n],
            other_names,
            search,
            replace: TextEdit::new(""),
            replace_all: false,
            case_insensitive: false,
            use_regex: false,
            simple_analyze_open: false,
            simple_analyze_input: TextEdit::new(""),
            read_only: false,
            media,
            rules,
        }
    }

    pub fn analyze_simple_sample(&self, sample: &str) -> Vec<(String, String, Option<String>)> {
        let mode_str = format!(
            "{} · {} · {}",
            if self.use_regex { t!("batch_rename.regular_expression") } else { t!("batch_rename.literal_text") },
            if self.replace_all { t!("batch_rename.all_occurrences") } else { t!("batch_rename.1st_occurrence") },
            if self.case_insensitive { t!("batch_rename.case_insensitive") } else { t!("batch_rename.case_sensitive") },
        );

        let search = self.search.text.as_str();
        let replace = self.replace.text.as_str();
        let mut steps = vec![(t!("batch_rename.configuration").into(), mode_str, None)];

        if search.is_empty() {
            steps.push((
                t!("batch_rename.search").into(),
                t!("batch_rename.empty_search_term_no_change").into(),
                None,
            ));
            steps.push((t!("common.result").into(), sample.to_string(), None));
            return steps;
        }

        let (matcher, count) = if self.use_regex {
            match RegexBuilder::new(search).case_insensitive(self.case_insensitive).build() {
                Ok(re) => {
                    let c = re.find_iter(sample).count();
                    (Matcher::Regex(re), c)
                }
                Err(e) => {
                    steps.push((t!("batch_rename.search").into(), String::new(), Some(format_regex_error(&e))));
                    steps.push((t!("common.result").into(), sample.to_string(), None));
                    return steps;
                }
            }
        } else if self.case_insensitive {
            match RegexBuilder::new(&regex::escape(search)).case_insensitive(true).build() {
                Ok(re) => {
                    let c = re.find_iter(sample).count();
                    (Matcher::LiteralCi(re), c)
                }
                Err(_) => (Matcher::Literal, sample.matches(search).count()),
            }
        } else {
            (Matcher::Literal, sample.matches(search).count())
        };

        steps.push((
            t!("batch_rename.search").into(),
            tn!("batch_rename.search_replace_matches", count, search, replace),
            None,
        ));

        let next = apply_replace(sample, search, replace, self.replace_all, &matcher);
        let name_err = actions::name_problem(&self.loc, next.trim());
        steps.push((t!("common.result").into(), next, name_err));
        steps
    }

    /// Computes the live before/after preview and validates invalid names and collisions.
    pub fn preview(&self) -> Preview {
        crate::rules_meta::begin_pass();
        let mut rows: Vec<RowPreview> = match self.mode {
            Mode::Simple => {
                let search = self.search.text.as_str();
                let replace = self.replace.text.as_str();

                let matcher = if search.is_empty() {
                    Matcher::Literal
                } else if self.use_regex {
                    match RegexBuilder::new(search).case_insensitive(self.case_insensitive).build() {
                        Ok(re) => Matcher::Regex(re),
                        Err(e) => {
                            let rows = self
                                .items
                                .iter()
                                .map(|item| {
                                    let current = shown(&item.name);
                                    RowPreview { next: current.clone(), current, changed: false, error: None, note: None }
                                })
                                .collect();
                            return Preview { regex_error: Some(format_regex_error(&e)), rows: Rc::new(rows), changed_count: 0, error_count: 0, waiting: false, read_only: self.read_only };
                        }
                    }
                } else if self.case_insensitive {
                    match RegexBuilder::new(&regex::escape(search)).case_insensitive(true).build() {
                        Ok(re) => Matcher::LiteralCi(re),
                        Err(_) => Matcher::Literal,
                    }
                } else {
                    Matcher::Literal
                };

                self.items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let current = shown(&item.name);
                        let included = self.checked.get(i).copied().unwrap_or(false);
                        if !included || search.is_empty() {
                            return RowPreview { next: current.clone(), current, changed: false, error: None, note: None };
                        }
                        let next = apply_replace(&current, search, replace, self.replace_all, &matcher);
                        let changed = next != current;
                        RowPreview { current, next, changed, error: None, note: None }
                    })
                    .collect()
            }
            Mode::Media => self
                .items
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let current = shown(&item.name);
                    let included = self.checked.get(i).copied().unwrap_or(false);
                    if !included {
                        return RowPreview { next: current.clone(), current, changed: false, error: None, note: None };
                    }
                    match self.media.format_item(i, &self.loc) {
                        Some(next) => {
                            let changed = next != current;
                            RowPreview { current, next, changed, error: None, note: None }
                        }
                        None => RowPreview { next: current.clone(), current, changed: false, error: None, note: self.media.skipped_note(i) },
                    }
                })
                .collect(),
            Mode::Rules => crate::rules_rename::evaluate_rules(&self.rules.rules, &self.items, &self.checked, &self.loc)
                .into_iter()
                .enumerate()
                .map(|(i, (next, error))| {
                    let current = shown(&self.items[i].name);
                    let changed = next != current;
                    RowPreview { current, next, changed, error, note: None }
                })
                .collect(),
        };

        // Windows drops the dots and spaces a name ends with: the preview shows the name the
        // item will really have, and it's that name the checks below judge.
        if cfg!(windows) && matches!(self.loc, Location::Local(_) | Location::Found(_)) {
            for row in rows.iter_mut().filter(|row| row.changed) {
                let kept = row.next.trim_end_matches(['.', ' ']).len();
                row.next.truncate(kept);
                row.changed = row.next != row.current;
            }
        }

        // Hashes still on their way: the names will change, so no conflict is judged yet.
        if crate::rules_meta::waited() {
            let changed_count = rows.iter().enumerate().filter(|(i, r)| self.checked.get(*i).copied().unwrap_or(false) && r.changed).count();
            return Preview { regex_error: None, rows: Rc::new(rows), changed_count, error_count: 0, waiting: true, read_only: self.read_only };
        }

        // Collision & validity checks.
        let case_insensitive_fs = ops::IGNORES_CASE && matches!(self.loc, Location::Local(_) | Location::Found(_));
        let norm = |name: &str| -> String {
            let trimmed = name.trim();
            if case_insensitive_fs {
                trimmed.to_lowercase()
            } else if matches!(self.loc, Location::Drive { .. } | Location::DriveSearch(_)) {
                typed(trimmed)
            } else {
                trimmed.to_string()
            }
        };

        let group_of = |item: &Entry| -> Option<PathBuf> {
            if matches!(self.loc, Location::Found(_)) {
                self.loc.local_path(item).and_then(|p| p.parent().map(|d| d.to_path_buf()))
            } else {
                None
            }
        };

        // Names that will remain occupied by items NOT being renamed (siblings + unchecked or unchanged items).
        let mut occupied: HashSet<(Option<PathBuf>, String)> = HashSet::new();
        if !matches!(self.loc, Location::Found(_)) {
            for name in &self.other_names {
                occupied.insert((None, norm(name)));
            }
        }
        for (i, item) in self.items.iter().enumerate() {
            let included = self.checked.get(i).copied().unwrap_or(false);
            if !included || !rows[i].changed {
                occupied.insert((group_of(item), norm(&rows[i].current)));
            }
        }

        // Count target names among active renames to catch duplicates within the batch.
        let mut target_counts: HashMap<(Option<PathBuf>, String), usize> = HashMap::new();
        for (i, item) in self.items.iter().enumerate() {
            let included = self.checked.get(i).copied().unwrap_or(false);
            if included && rows[i].changed {
                let key = (group_of(item), norm(&rows[i].next));
                *target_counts.entry(key).or_insert(0) += 1;
            }
        }

        // Servers rename one item at a time and refuse a name that's still taken, so a swap or a
        // chain (`a` → `b` while `b` → `c`) would stop halfway: the names the batch frees count
        // as taken there.
        let server = matches!(self.loc, Location::Server { .. });
        let freed: HashSet<(Option<PathBuf>, String)> = if server {
            self.items
                .iter()
                .enumerate()
                .filter(|(i, _)| self.checked.get(*i).copied().unwrap_or(false) && rows[*i].changed)
                .map(|(i, item)| (group_of(item), norm(&rows[i].current)))
                .collect()
        } else {
            HashSet::new()
        };

        // The folders the batch renames, where items come from many folders (a search's
        // results, on the computer or on a server): an item inside one of them would have its
        // path change under it, and neither the batch nor its undo would find it.
        let renamed_folders: HashSet<String> = self
            .items
            .iter()
            .enumerate()
            .filter(|(i, item)| item.is_dir && self.checked.get(*i).copied().unwrap_or(false) && rows[*i].changed)
            .filter_map(|(_, item)| self.found_path(item))
            .collect();
        let in_renamed_folder = |item: &Entry| {
            !renamed_folders.is_empty()
                && self.found_path(item).is_some_and(|path| std::iter::successors(path.rsplit_once('/'), |(dir, _)| dir.rsplit_once('/')).any(|(dir, _)| renamed_folders.contains(dir)))
        };

        let mut changed_count = 0;
        let mut error_count = 0;
        for (i, item) in self.items.iter().enumerate() {
            let included = self.checked.get(i).copied().unwrap_or(false);
            if included && rows[i].error.is_some() {
                error_count += 1;
                continue;
            }
            if !included || !rows[i].changed {
                continue;
            }
            changed_count += 1;
            let trimmed = rows[i].next.trim();
            let err = if let Some(why) = actions::name_problem(&self.loc, trimmed) {
                Some(why)
            } else if in_renamed_folder(item) {
                Some(t!("batch_rename.its_in_a_folder_this").into())
            } else {
                let key = (group_of(item), norm(trimmed));
                if target_counts.get(&key).copied().unwrap_or(0) > 1 {
                    Some(t!("batch_rename.duplicate_name").into())
                } else if occupied.contains(&key) {
                    Some(t!("batch_rename.already_exists").into())
                } else if freed.contains(&key) && key.1 != norm(&rows[i].current) {
                    Some(t!("batch_rename.name_swap_do_it_in").into())
                } else {
                    None
                }
            };
            if err.is_some() {
                error_count += 1;
                rows[i].error = err;
            }
        }

        Preview { regex_error: None, rows: Rc::new(rows), changed_count, error_count, waiting: false, read_only: self.read_only }
    }
}

impl BatchRename {
    /// Where `item` is, with `/` between folders, when the batch lists a search's results: its
    /// items come from many folders, and one can be inside another. `None` in a plain folder.
    fn found_path(&self, item: &Entry) -> Option<String> {
        match &self.loc {
            Location::Found(_) => self.loc.local_path(item).map(|path| ops::path_key(&path).replace(std::path::MAIN_SEPARATOR, "/")),
            Location::Server { find: Some(_), .. } => servers::path_of(&self.loc, item),
            _ => None,
        }
    }

    /// Appends local file entries returned by [`collect_folder_entries`], deduplicating by path
    /// and migrating single-folder `Location::Local` batches to `Location::Found` when files span
    /// multiple folders or subfolders.
    pub fn append_folder_items(&mut self, entries: Vec<(PathBuf, Entry)>) {
        if entries.is_empty() {
            return;
        }
        let target_found = match &self.loc {
            Location::Local(dir) if !dir.as_os_str().is_empty() => {
                entries.iter().any(|(path, _)| path.parent() != Some(dir.as_path()))
            }
            Location::Local(_) => true,
            Location::Found(_) => true,
            _ if self.items.is_empty() => true,
            _ => return,
        };

        if target_found {
            if let Location::Local(dir) = &self.loc {
                for item in &mut self.items {
                    item.id = dir.join(&item.name).to_string_lossy().into_owned();
                }
                self.other_names.clear();
            }
            if !matches!(self.loc, Location::Found(_)) {
                self.loc = Location::Found(Box::new(crate::model::Found {
                    text: String::new(),
                    within: None,
                    place: String::new(),
                }));
            }
        }

        let mut seen: HashSet<String> = self
            .items
            .iter()
            .filter_map(|e| self.loc.local_path(e))
            .map(|p| ops::path_key(&p))
            .collect();

        let mut added_names: HashSet<String> = HashSet::new();
        for (path, mut entry) in entries {
            let key = ops::path_key(&path);
            if !seen.insert(key) {
                continue;
            }
            if matches!(self.loc, Location::Local(_)) {
                entry.id = entry.name.clone();
                added_names.insert(if ops::IGNORES_CASE {
                    entry.name.to_lowercase()
                } else {
                    entry.name.clone()
                });
            } else {
                entry.id = path.to_string_lossy().into_owned();
            }
            self.media.parsed.push(media_rename::parse_filename(&shown(&entry.name), entry.is_dir));
            self.items.push(entry);
            self.checked.push(true);
        }

        if !added_names.is_empty() {
            self.other_names.retain(|n| {
                let norm = if ops::IGNORES_CASE { n.to_lowercase() } else { n.clone() };
                !added_names.contains(&norm)
            });
        }
    }
}

/// Collects non-directory files from `folders` (deduplicated by path, skipping symlinks,
/// junctions, hidden entries, and directory loops). Walks subdirectories only when
/// `include_subfolders` is `true`.
pub fn collect_folder_entries(folders: &[PathBuf], include_subfolders: bool) -> Vec<(PathBuf, Entry)> {
    const MAX_DEPTH: usize = 64;
    let mut visited_dirs: HashSet<String> = HashSet::new();
    let mut visited_canon: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut out: Vec<(PathBuf, Entry)> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = folders.iter().rev().map(|p| (p.clone(), 0)).collect();

    while let Some((dir, depth)) = stack.pop() {
        let Ok(dir_meta) = std::fs::symlink_metadata(&dir) else { continue };
        if !dir_meta.is_dir() || is_link_or_reparse(&dir_meta) {
            continue;
        }
        if !visited_dirs.insert(ops::path_key(&dir)) {
            continue;
        }
        if let Ok(canon) = std::fs::canonicalize(&dir)
            && !visited_canon.insert(canon)
        {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for item in read.flatten() {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
            if is_link_or_reparse(&meta) || crate::model::is_hidden(&name, Some(&meta)) {
                continue;
            }
            if meta.is_dir() {
                if include_subfolders && depth < MAX_DEPTH {
                    subdirs.push(path);
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let key = ops::path_key(&path);
            if !seen_files.insert(key) {
                continue;
            }
            let entry = Entry {
                id: path.to_string_lossy().into_owned(),
                name,
                is_dir: false,
                size: Some(meta.len()),
                modified: meta.modified().ok(),
                target: None,
                mime: None,
                md5: None,
                starred: false,
                drive_origin: None,
            };
            out.push((path, entry));
        }
        if include_subfolders {
            subdirs.sort_by_key(|p| ops::path_key(p));
            for sub in subdirs.into_iter().rev() {
                stack.push((sub, depth + 1));
            }
        }
    }

    out.sort_by_key(|(p, _)| ops::path_key(p));
    out
}

fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Opens the native multi-folder picker dialog with `include_subfolders` and `read_only`
/// checkboxes (both defaulting to `false`) and appends the selected folders' files to the
/// active [`BatchRename`] session.
pub fn open_folder_dialog(tx: &mut Tx) {
    let options = rune::FileDialogOptions {
        title: t!("batch_rename.add_folders").into(),
        ..Default::default()
    }
    .checkbox(CB_INCLUDE_SUBFOLDERS, t!("dialog.include_subfolders"), false)
    .checkbox(CB_READ_ONLY, t!("dialog.read_only"), false);

    tx.show_file_dialog(rune::FileDialogRequest::open_folders(options), |s: &mut State, res, _| {
        let choice = match res {
            Ok(Some(choice)) => choice,
            Ok(None) => return,
            Err(err) => {
                crate::fail(s, tr!("common.couldnt_open_local_error", local = t!("common.folders"), error = err));
                return;
            }
        };
        if choice.paths.is_empty() {
            return;
        }
        let include_subfolders = choice.is_checked(CB_INCLUDE_SUBFOLDERS);
        let read_only = choice.is_checked(CB_READ_ONLY);
        let entries = collect_folder_entries(&choice.paths, include_subfolders);
        if let Some(br) = &mut s.batch_rename {
            br.append_folder_items(entries);
            br.read_only |= read_only;
        }
    });
}

fn apply_replace(input: &str, search: &str, replace: &str, replace_all: bool, matcher: &Matcher) -> String {
    match matcher {
        Matcher::Regex(re) => {
            if replace_all {
                re.replace_all(input, replace).into_owned()
            } else {
                re.replace(input, replace).into_owned()
            }
        }
        Matcher::LiteralCi(re) => {
            if replace_all {
                re.replace_all(input, NoExpand(replace)).into_owned()
            } else {
                re.replace(input, NoExpand(replace)).into_owned()
            }
        }
        Matcher::Literal => {
            if replace_all {
                input.replace(search, replace)
            } else {
                input.replacen(search, replace, 1)
            }
        }
    }
}

fn format_regex_error(err: &regex::Error) -> String {
    let raw = err.to_string();
    let concise = raw.lines().last().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(&raw);
    tr!("batch_rename.invalid_regex_concise", concise)
}

/// Opens the independent batch rename window for `items` in pane `p`.
pub fn open(s: &mut State, p: usize, items: Vec<Entry>) {
    let loc = s.panes[p].loc.clone();
    let selected_ids: HashSet<&str> = items.iter().map(|e| e.id.as_str()).collect();
    let other_names: Vec<String> = if matches!(loc, Location::Found(_) | Location::DriveSearch(_)) {
        Vec::new()
    } else {
        s.panes[p].entries.iter().filter(|e| !selected_ids.contains(e.id.as_str())).map(|e| shown(&e.name)).collect()
    };
    s.open_batch_rename(BatchRename::new(loc, items, other_names));
}

/// Applies all checked, changed renames in a single background job with undo support.
pub fn submit(s: &mut State) {
    let Some(br) = &s.batch_rename else { return };
    if br.read_only {
        return;
    }
    let preview = br.preview();
    if !preview.can_submit() {
        return;
    }
    let Some(br) = s.batch_rename.take() else { return };
    s.close_batch_rename();

    let pairs: Vec<(Entry, String)> = br
        .items
        .into_iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let included = br.checked.get(i).copied().unwrap_or(false);
            let row = &preview.rows[i];
            if included && row.changed && row.error.is_none() {
                Some((item, row.next.trim().to_string()))
            } else {
                None
            }
        })
        .collect();

    if pairs.is_empty() {
        return;
    }

    let loc = br.loc;

    // Follow renamed folders if any open tab or pane is inside them.
    if !matches!(loc, Location::Mock(_) | Location::Found(_) | Location::Computer | Location::DriveSearch(_)) {
        for (item, shown_name) in &pairs {
            if item.is_dir {
                let raw = if matches!(loc, Location::Drive { .. }) { typed(shown_name) } else { shown_name.clone() };
                let from = crate::folder_in(&loc, item);
                if crate::tabs::any_inside(s, &from) {
                    let to = crate::folder_in(&loc, &Entry { name: raw, ..item.clone() });
                    s.renamed.push((loc.clone(), from, to));
                }
            }
        }
    }

    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let jobs: Vec<(PathBuf, String)> = pairs
                .into_iter()
                .filter_map(|(item, name)| loc.local_path(&item).map(|from| (from, name)))
                .collect();
            if jobs.is_empty() {
                return;
            }
            let (sub_guard, release) = s
                .local_watch
                .suspend_subtrees(jobs.iter().map(|(from, _)| from.clone()).collect());
            undo::local_job(
                s,
                vec![loc.clone()],
                move |n| tr!("batch_rename.batch_rename_items", items = undo::items(n)),
                move |rec| {
                    let _sub_guard = sub_guard;
                    release.wait();
                    run_local_batch(jobs, rec)
                },
            );
        }
        Location::Drive { email, .. } => {
            let (who, tell, here) = (email.clone(), actions::teller(s), loc.clone());
            let reload = actions::account_panes_and(s, email, &loc);
            undo::drive_job(
                s,
                email,
                reload,
                move |n| tr!("batch_rename.batch_rename_items", items = undo::items(n)),
                move |d, rec| rename_on_drive(pairs, &here, &who, rec, &tell, |id, name| d.rename(id, name)),
            );
        }
        Location::Server { server, .. } => {
            let at = openexplorer_remote::Server::clone(server);
            let moves: Vec<ServerRename> = pairs
                .into_iter()
                .filter_map(|(item, name)| {
                    let from = servers::path_of(&loc, &item)?;
                    let dir = from.rsplit_once('/').map_or("", |(d, _)| d);
                    let to = servers::child(dir, &name);
                    Some(ServerRename { item, name, from, to })
                })
                .collect();
            if moves.is_empty() {
                return;
            }
            let (tell, here) = (actions::teller(s), loc.clone());
            undo::server_job(
                s,
                server,
                vec![loc.clone()],
                move |n| tr!("batch_rename.batch_rename_items", items = undo::items(n)),
                move |c, rec| {
                    // Only Dropbox renames many in one request; the others go one by one
                    // whatever their batches (Telegram's are for sending files).
                    let most = if at.protocol == openexplorer_remote::Protocol::Dropbox { c.batches().0 } else { 1 };
                    rename_on_server(moves, &here, &at, rec, &tell, most, |req| c.rename_many(req))
                },
            );
        }
        Location::DriveSearch(_) => {
            let mut by_account: Vec<(String, Vec<(Entry, String)>)> = Vec::new();
            for (item, shown_name) in pairs {
                let Some(email) = actions::item_account(&loc, &item).map(str::to_string) else { continue };
                if let Some((_, group)) = by_account.iter_mut().find(|(e, _)| *e == email) {
                    group.push((item, shown_name));
                } else {
                    by_account.push((email, vec![(item, shown_name)]));
                }
            }
            for (email, group) in by_account {
                let (who, tell, here) = (email.clone(), actions::teller(s), loc.clone());
                let reload = actions::account_panes_and(s, &email, &loc);
                undo::drive_job(
                    s,
                    &email,
                    reload,
                    move |n| tr!("batch_rename.batch_rename_items", items = undo::items(n)),
                    move |d, rec| rename_on_drive(group, &here, &who, rec, &tell, |id, name| d.rename(id, name)),
                );
            }
        }
        Location::Mock(_) | Location::Computer => {
            s.status = t!("batch_rename.items_cant_be_renamed_here").into();
        }
    }
    s.notify_main();
}

/// Executes local disk batch renames safely, using a two-phase temporary rename whenever a target
/// path overlaps another source path in the same batch (e.g. `a -> b` and `b -> c`, or swaps).
fn run_local_batch(jobs: Vec<(PathBuf, String)>, rec: &undo::Rec) -> Result<String, String> {
    let source_keys: HashSet<String> = jobs.iter().map(|(from, _)| ops::path_key(from)).collect();
    let needs_staging = jobs.iter().any(|(from, name)| {
        let to_key = ops::path_key(&from.with_file_name(name.trim()));
        ops::path_key(from) != to_key && source_keys.contains(&to_key)
    });
    // The preview refuses a folder together with an item inside it; nothing is touched if one
    // comes all the same: renaming the folder would leave the rest of the batch half done.
    if let Some((inside, _)) = jobs.iter().find(|(from, _)| from.ancestors().skip(1).any(|dir| source_keys.contains(&ops::path_key(dir)))) {
        return Err(tr!("batch_rename.inside_is_in_a_folder", inside = inside.display()));
    }

    if !needs_staging {
        let mut done = 0usize;
        for (from, name) in jobs {
            let label = from.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            let to = ops::rename(&from, &name).map_err(|e| batch_err(done, &label, &e))?;
            rec.add([Step::Move { from: to, to: from }]);
            done += 1;
        }
        return Ok(batch_done_msg(done));
    }

    // Swaps and chains go together through temporary names; a failure puts every item back.
    let n = jobs.len();
    let moves: Vec<(PathBuf, PathBuf)> = jobs.into_iter().map(|(from, name)| {
        let to = from.with_file_name(name.trim());
        (from, to)
    }).collect();
    ops::rename_together(&moves)?;
    // One step takes them all back, as separate moves would each find their name still taken.
    rec.add_items([Step::MoveMany { moves: moves.into_iter().map(|(from, to)| (to, from)).collect() }], n);
    Ok(batch_done_msg(n))
}

/// Renames each Drive item of `pairs`, listed in `loc` of account `who`, to its new name as
/// shown, one after another through `rename` (Google's answer). Each new name shows in the
/// panes as soon as Google answers it, not when the whole batch is over; a folder whose every
/// item went isn't read again at the end (see `actions::rename_settled`), one where an item
/// failed is.
fn rename_on_drive(
    pairs: Vec<(Entry, String)>,
    loc: &Location,
    who: &str,
    rec: &undo::Rec,
    tell: &impl Fn(crate::Msg),
    mut rename: impl FnMut(&str, &str) -> Result<openexplorer_gdrive::DriveFile, String>,
) -> Result<String, String> {
    let mut done = 0usize;
    for (item, shown_name) in pairs {
        let file = rename(&item.id, &typed(&shown_name)).map_err(|e| batch_err(done, &shown(&item.name), &e))?;
        rec.add([Step::DriveRename { email: who.to_string(), id: item.id.clone(), from: file.name.clone(), to: item.name.clone() }]);
        tell(actions::renamed_on_drive(loc, &item, file));
        done += 1;
    }
    if let Some(msg) = actions::rename_settled(loc) {
        tell(msg);
    }
    Ok(batch_done_msg(done))
}

/// One item of a batch rename on a server: the row, its new name, and its path before and after.
struct ServerRename {
    item: Entry,
    name: String,
    from: String,
    to: String,
}

/// Renames each of `moves`, listed in server location `loc`, through `rename_many` (the
/// server's own), `most` at a time: as many as the server takes in one request (Dropbox's
/// batches), else one by one. Each new name shows in the panes as soon as the server answers
/// it, not when the whole batch is over. An item that fails leaves the others to go on; the
/// folder is read again at the end only then (see `servers::rename_settled`).
fn rename_on_server(
    moves: Vec<ServerRename>,
    loc: &Location,
    at: &openexplorer_remote::Server,
    rec: &undo::Rec,
    tell: &impl Fn(crate::Msg),
    most: usize,
    mut rename_many: impl FnMut(&[(String, String)]) -> Vec<Result<(), String>>,
) -> Result<String, String> {
    let mut done = 0usize;
    let mut first_err: Option<(String, String)> = None;
    for group in moves.chunks(most.max(1)) {
        let req: Vec<(String, String)> = group.iter().map(|m| (m.from.clone(), m.to.clone())).collect();
        for (m, res) in group.iter().zip(rename_many(&req)) {
            match res {
                Ok(()) => {
                    rec.add([Step::ServerMove { server: at.clone(), from: m.to.clone(), to: m.from.clone() }]);
                    tell(servers::renamed_on_server(loc, &m.item, &m.name));
                    done += 1;
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some((m.item.name.clone(), e));
                    }
                }
            }
        }
    }
    if let Some((label, e)) = first_err {
        return Err(batch_err(done, &label, &e));
    }
    if let Some(msg) = servers::rename_settled(loc) {
        tell(msg);
    }
    Ok(batch_done_msg(done))
}

fn batch_done_msg(done: usize) -> String {
    if done == 1 {
        t!("batch_rename.renamed_1_item").into()
    } else {
        tn!("batch_rename.renamed_items", done)
    }
}

fn batch_err(done: usize, item: &str, err: &str) -> String {
    if done == 0 {
        tr!("batch_rename.couldnt_rename_item_error", item, error = err)
    } else {
        tr!("batch_rename.couldnt_rename_item_error_already", item, error = err, done)
    }
}
