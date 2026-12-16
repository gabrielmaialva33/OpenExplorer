//! Sync configuration types, filters, locations, saved syncs, and comparison rows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{Datelike, NaiveDate, TimeZone, Utc};
use openexplorer_gdrive::{Drive, DriveFile};
use openexplorer_i18n::{t, tr};
use openexplorer_remote::Server;
use serde::{Deserialize, Serialize};

use crate::State;
use crate::model::{Location, Space};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncMode {
    #[default]
    Mirror,
    MirrorUpdate,
    Update,
    Bidirectional,
    Custom,
}

impl SyncMode {
    pub const ALL: [SyncMode; 5] = [
        SyncMode::Mirror,
        SyncMode::MirrorUpdate,
        SyncMode::Update,
        SyncMode::Bidirectional,
        SyncMode::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SyncMode::Mirror => t!("sync.mirror"),
            SyncMode::MirrorUpdate => t!("sync.mirror_update"),
            SyncMode::Update => t!("sync.update"),
            SyncMode::Bidirectional => t!("sync.bidirectional"),
            SyncMode::Custom => t!("sync.custom"),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            SyncMode::Mirror => t!("sync.replicate_left_side_to_right"),
            SyncMode::MirrorUpdate => t!("sync.replicate_left_side_to_right_without_overwriting"),
            SyncMode::Update => t!("sync.copy_new_and_newer_files"),
            SyncMode::Bidirectional => t!("sync.keep_both_sides_synchronized_with"),
            SyncMode::Custom => t!("sync.manually_choose_the_action_for"),
        }
    }

    pub fn preset_rules(self) -> Option<SyncRules> {
        Some(match self {
            SyncMode::Mirror => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::DeleteRight,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::CopyToRight,
            },
            SyncMode::MirrorUpdate => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::DeleteRight,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::DoNothing,
            },
            SyncMode::Update => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::DoNothing,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::DoNothing,
            },
            SyncMode::Bidirectional => SyncRules {
                left_only: LeftOnlyAction::CopyToRight,
                right_only: RightOnlyAction::CopyToLeft,
                left_newer: NewerAction::CopyToRight,
                right_newer: NewerAction::CopyToLeft,
            },
            SyncMode::Custom => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeftOnlyAction {
    #[default]
    CopyToRight,
    DeleteLeft,
    DoNothing,
}

impl LeftOnlyAction {
    pub const ALL: [LeftOnlyAction; 3] = [LeftOnlyAction::CopyToRight, LeftOnlyAction::DoNothing, LeftOnlyAction::DeleteLeft];

    pub fn label(self) -> &'static str {
        match self {
            LeftOnlyAction::CopyToRight => t!("sync.copy_to_right"),
            LeftOnlyAction::DeleteLeft => t!("sync.delete_from_left"),
            LeftOnlyAction::DoNothing => t!("sync.do_nothing"),
        }
    }

    pub fn to_sync_action(self) -> SyncAction {
        match self {
            LeftOnlyAction::CopyToRight => SyncAction::CopyRight,
            LeftOnlyAction::DeleteLeft => SyncAction::DeleteLeft,
            LeftOnlyAction::DoNothing => SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RightOnlyAction {
    CopyToLeft,
    #[default]
    DeleteRight,
    DoNothing,
}

impl RightOnlyAction {
    pub const ALL: [RightOnlyAction; 3] = [RightOnlyAction::CopyToLeft, RightOnlyAction::DoNothing, RightOnlyAction::DeleteRight];

    pub fn label(self) -> &'static str {
        match self {
            RightOnlyAction::CopyToLeft => t!("sync.copy_to_left"),
            RightOnlyAction::DeleteRight => t!("sync.delete_from_right"),
            RightOnlyAction::DoNothing => t!("sync.do_nothing"),
        }
    }

    pub fn to_sync_action(self) -> SyncAction {
        match self {
            RightOnlyAction::CopyToLeft => SyncAction::CopyLeft,
            RightOnlyAction::DeleteRight => SyncAction::DeleteRight,
            RightOnlyAction::DoNothing => SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NewerAction {
    #[default]
    CopyToRight,
    CopyToLeft,
    DoNothing,
}

impl NewerAction {
    pub const ALL: [NewerAction; 3] = [NewerAction::CopyToRight, NewerAction::DoNothing, NewerAction::CopyToLeft];
    /// The same choices in the order they are offered for a file newer on the right side.
    pub const FOR_RIGHT: [NewerAction; 3] = [NewerAction::DoNothing, NewerAction::CopyToRight, NewerAction::CopyToLeft];

    pub fn label(self) -> &'static str {
        match self {
            NewerAction::CopyToRight => t!("sync.copy_to_right"),
            NewerAction::CopyToLeft => t!("sync.copy_to_left"),
            NewerAction::DoNothing => t!("sync.do_nothing"),
        }
    }

    pub fn to_sync_action(self) -> SyncAction {
        match self {
            NewerAction::CopyToRight => SyncAction::CopyRight,
            NewerAction::CopyToLeft => SyncAction::CopyLeft,
            NewerAction::DoNothing => SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRules {
    pub left_only: LeftOnlyAction,
    pub right_only: RightOnlyAction,
    pub left_newer: NewerAction,
    pub right_newer: NewerAction,
}

impl Default for SyncRules {
    fn default() -> Self {
        SyncMode::Mirror.preset_rules().unwrap()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateFilterMode {
    #[default]
    Period,
    Date,
}

impl DateFilterMode {
    pub const ALL: [DateFilterMode; 2] = [DateFilterMode::Period, DateFilterMode::Date];

    pub fn label(self) -> &'static str {
        match self {
            DateFilterMode::Period => t!("sync.period"),
            DateFilterMode::Date => t!("common.date"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateUnit {
    Hours,
    #[default]
    Days,
    Weeks,
    Months,
    Years,
}

impl DateUnit {
    pub const ALL: [DateUnit; 5] = [DateUnit::Hours, DateUnit::Days, DateUnit::Weeks, DateUnit::Months, DateUnit::Years];

    pub fn label(self) -> &'static str {
        match self {
            DateUnit::Hours => t!("sync.hour_s"),
            DateUnit::Days => t!("sync.day_s"),
            DateUnit::Weeks => t!("sync.week_s"),
            DateUnit::Months => t!("sync.month_s"),
            DateUnit::Years => t!("sync.year_s"),
        }
    }

    pub fn to_duration(self, amount: u64) -> Duration {
        let secs = match self {
            DateUnit::Hours => amount.saturating_mul(3_600),
            DateUnit::Days => amount.saturating_mul(86_400),
            DateUnit::Weeks => amount.saturating_mul(7 * 86_400),
            DateUnit::Months => amount.saturating_mul(30 * 86_400),
            DateUnit::Years => amount.saturating_mul(365 * 86_400),
        };
        Duration::from_secs(secs)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SizeUnit {
    Bytes,
    KB,
    #[default]
    MB,
    GB,
    TB,
}

impl SizeUnit {
    pub const ALL: [SizeUnit; 5] = [SizeUnit::Bytes, SizeUnit::KB, SizeUnit::MB, SizeUnit::GB, SizeUnit::TB];

    pub fn label(self) -> &'static str {
        match self {
            SizeUnit::Bytes => "B",
            SizeUnit::KB => "KB",
            SizeUnit::MB => "MB",
            SizeUnit::GB => "GB",
            SizeUnit::TB => "TB",
        }
    }

    pub fn to_bytes(self, amount: u64) -> u64 {
        let mult: u64 = match self {
            SizeUnit::Bytes => 1,
            SizeUnit::KB => 1024,
            SizeUnit::MB => 1024 * 1024,
            SizeUnit::GB => 1024 * 1024 * 1024,
            SizeUnit::TB => 1024 * 1024 * 1024 * 1024,
        };
        amount.saturating_mul(mult)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateRule {
    pub enabled: bool,
    pub mode: DateFilterMode,
    pub amount: u64,
    pub unit: DateUnit,
    /// ISO date string (`YYYY-MM-DD`) when `mode == DateFilterMode::Date`.
    pub date: String,
}

impl Default for DateRule {
    fn default() -> Self {
        let today = Utc::now().date_naive();
        Self {
            enabled: false,
            mode: DateFilterMode::Period,
            amount: 7,
            unit: DateUnit::Days,
            date: format!("{:04}-{:02}-{:02}", today.year(), today.month(), today.day()),
        }
    }
}

impl DateRule {
    /// Resolves the cutoff `SystemTime` relative to `now`.
    pub fn cutoff(&self, now: SystemTime) -> Option<SystemTime> {
        match self.mode {
            DateFilterMode::Period => now.checked_sub(self.unit.to_duration(self.amount)),
            DateFilterMode::Date => {
                let d = NaiveDate::parse_from_str(self.date.trim(), "%Y-%m-%d").ok()?;
                let dt = Utc.from_utc_datetime(&d.and_hms_opt(0, 0, 0)?);
                let secs = dt.timestamp();
                if secs >= 0 {
                    Some(UNIX_EPOCH + Duration::from_secs(secs as u64))
                } else {
                    None
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeRule {
    pub enabled: bool,
    pub amount: u64,
    pub unit: SizeUnit,
}

impl SizeRule {
    pub fn bytes(&self) -> u64 {
        self.unit.to_bytes(self.amount)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFilter {
    /// One glob pattern per line to exclude.
    pub exclude_patterns: String,
    /// One glob pattern per line to include (when non-empty, only matching files are included).
    pub include_patterns: String,
    /// Exclude files older than period/date.
    pub exclude_older: DateRule,
    /// Exclude files newer than period/date.
    pub exclude_newer: DateRule,
    /// Exclude files smaller than size.
    pub exclude_smaller: SizeRule,
    /// Exclude files larger than size.
    pub exclude_larger: SizeRule,
    /// Do not synchronize subfolders, only the root folder.
    pub root_only: bool,
    /// Do not read and compare folders that are already excluded by filter.
    pub skip_filtered_dirs: bool,
}

impl Default for SyncFilter {
    fn default() -> Self {
        Self {
            exclude_patterns: String::new(),
            include_patterns: String::new(),
            exclude_older: DateRule::default(),
            exclude_newer: DateRule::default(),
            exclude_smaller: SizeRule { enabled: false, amount: 100, unit: SizeUnit::MB },
            exclude_larger: SizeRule { enabled: false, amount: 500, unit: SizeUnit::MB },
            root_only: false,
            skip_filtered_dirs: false,
        }
    }
}

impl SyncFilter {
    /// Counts how many filter clauses are active, for badge display on the `Filtro...` button.
    pub fn active_count(&self) -> usize {
        let mut n = 0;
        if parse_patterns(&self.exclude_patterns).next().is_some() {
            n += 1;
        }
        if parse_patterns(&self.include_patterns).next().is_some() {
            n += 1;
        }
        if self.exclude_older.enabled {
            n += 1;
        }
        if self.exclude_newer.enabled {
            n += 1;
        }
        if self.exclude_smaller.enabled {
            n += 1;
        }
        if self.exclude_larger.enabled {
            n += 1;
        }
        if self.root_only {
            n += 1;
        }
        if self.skip_filtered_dirs {
            n += 1;
        }
        n
    }

    /// Returns true if a directory at relative path `rel_path` (slash-separated, no leading `/`)
    /// is excluded by `exclude_patterns`.
    pub fn is_dir_excluded(&self, rel_path: &str) -> bool {
        let rel = rel_path.trim_matches('/');
        if rel.is_empty() {
            return false;
        }
        for pat in parse_patterns(&self.exclude_patterns) {
            if pattern_matches_dir(pat, rel) {
                return true;
            }
        }
        false
    }

    /// Returns true if a file with relative path `rel_path`, `size`, and `modified` passes all filters.
    #[cfg(test)]
    pub fn allows_file(&self, rel_path: &str, size: Option<u64>, modified: Option<SystemTime>, now: SystemTime) -> bool {
        self.allows_name(rel_path) && self.allows_date(modified, now) && self.allows_size(size)
    }

    /// Whether the names to leave out and to take let a file at `rel_path` through.
    pub fn allows_name(&self, rel_path: &str) -> bool {
        let rel = rel_path.trim_matches('/');

        // 1. Exclude patterns
        for pat in parse_patterns(&self.exclude_patterns) {
            if pattern_matches_file(pat, rel) {
                return false;
            }
        }

        // 2. Include patterns (if any are provided, file must match at least one)
        let mut include = parse_patterns(&self.include_patterns).peekable();
        if include.peek().is_some() {
            let matched = include.any(|pat| pattern_matches_file(pat, rel));
            if !matched {
                return false;
            }
        }
        true
    }

    /// Whether the dates to leave out let a file modified at `modified` through.
    pub fn allows_date(&self, modified: Option<SystemTime>, now: SystemTime) -> bool {
        if self.exclude_older.enabled
            && let (Some(m), Some(cutoff)) = (modified, self.exclude_older.cutoff(now))
            && m < cutoff
        {
            return false;
        }
        if self.exclude_newer.enabled
            && let (Some(m), Some(cutoff)) = (modified, self.exclude_newer.cutoff(now))
            && m > cutoff
        {
            return false;
        }
        true
    }

    /// Whether the sizes to leave out let a file of `size` bytes through.
    pub fn allows_size(&self, size: Option<u64>) -> bool {
        if self.exclude_smaller.enabled
            && let Some(sz) = size
            && sz < self.exclude_smaller.bytes()
        {
            return false;
        }
        if self.exclude_larger.enabled
            && let Some(sz) = size
            && sz > self.exclude_larger.bytes()
        {
            return false;
        }

        true
    }
}

fn parse_patterns(raw: &str) -> impl Iterator<Item = &str> {
    raw.lines().map(str::trim).filter(|l| !l.is_empty())
}

/// Glob matcher (`*` matches any sequence of chars, `?` matches one char), case-insensitive.
pub(super) fn glob_match(pattern: &str, text: &str) -> bool {
    // Plain ASCII, as most names and nearly all patterns are, is matched in place: a filter is
    // asked about every file of both sides, and the copies below were most of what it cost.
    if pattern.is_ascii() && text.is_ascii() {
        return glob(pattern.as_bytes(), text.as_bytes(), b'?', b'*', u8::eq_ignore_ascii_case);
    }
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    glob(&p, &t, '?', '*', char::eq)
}

/// [`glob_match`] over letters `same` tells alike: `one` stands for any one, `any` for any run.
pub(super) fn glob<T: Copy + PartialEq>(p: &[T], t: &[T], one: T, any: T, same: impl Fn(&T, &T) -> bool) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == one || same(&p[pi], &t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == any {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == any {
        pi += 1;
    }
    pi == p.len()
}

/// A pattern with `/` between its folders, however it was typed.
fn slashes(raw_pat: &str) -> std::borrow::Cow<'_, str> {
    if raw_pat.contains('\\') { raw_pat.replace('\\', "/").into() } else { raw_pat.into() }
}


fn glob_match_suffix(pat_clean: &str, rel: &str) -> bool {
    glob_match(pat_clean, rel) || rel.match_indices('/').any(|(idx, _)| glob_match(pat_clean, &rel[idx + 1..]))
}

pub(super) fn pattern_matches_dir(raw_pat: &str, rel_dir: &str) -> bool {
    let pat = slashes(raw_pat);
    let anchored = pat.starts_with('/');
    let pat_clean = pat.trim_matches('/');
    if pat_clean.is_empty() {
        return false;
    }
    if anchored {
        return glob_match(pat_clean, rel_dir);
    }
    if pat_clean.contains('/') {
        glob_match_suffix(pat_clean, rel_dir)
    } else {
        // Bare folder name pattern like `node_modules` or `temp*` matches any path component
        rel_dir.split('/').any(|seg| glob_match(pat_clean, seg))
    }
}

pub(super) fn pattern_matches_file(raw_pat: &str, rel_file: &str) -> bool {
    let pat = slashes(raw_pat);
    let dir_only = pat.ends_with('/');
    let anchored = pat.starts_with('/');
    let pat_clean = pat.trim_matches('/');
    if pat_clean.is_empty() {
        return false;
    }

    // If pattern ends with `/`, it targets a directory and everything inside it.
    if dir_only {
        if let Some((parent, _)) = rel_file.rsplit_once('/') {
            return pattern_matches_dir(&pat, parent);
        }
        return false;
    }

    if anchored {
        return glob_match(pat_clean, rel_file);
    }

    if pat_clean.contains('/') {
        glob_match_suffix(pat_clean, rel_file)
    } else {
        // Filename pattern like `*.ini` or `thumbs.db`
        let file_name = rel_file.rsplit('/').next().unwrap_or(rel_file);
        if glob_match(pat_clean, file_name) {
            return true;
        }
        // Also match if any parent directory matches bare folder name (e.g. `node_modules` or `.git`)
        if let Some((parent, _)) = rel_file.rsplit_once('/') {
            return parent.split('/').any(|seg| glob_match(pat_clean, seg));
        }
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncOptions {
    pub mode: SyncMode,
    pub rules: SyncRules,
    pub filter: SyncFilter,
    pub compare_hash: bool,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            mode: SyncMode::Mirror,
            rules: SyncRules::default(),
            filter: SyncFilter::default(),
            compare_hash: false,
        }
    }
}

impl SyncOptions {
    pub fn effective_rules(&self) -> SyncRules {
        self.mode.preset_rules().unwrap_or(self.rules)
    }
}

// ---------------------------------------------------------------------------------------------
// Serializable locations & folder pairs

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncLocation {
    Local(PathBuf),
    Drive {
        email: String,
        shared_drive_id: Option<String>,
        shared_drive_name: Option<String>,
        /// (id, name) segments from root down.
        path: Vec<(String, String)>,
    },
    Server {
        server_id: String,
        server_name: String,
        path: Vec<String>,
    },
}

/// The folder `path` is, whatever way it was written: links and `..` followed, and on Windows the
/// letters as the disk has them. Of a folder that isn't there yet, the part that is there is
/// read so and the rest is as written.
fn real_path(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(real, |path, name| path.join(name));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                at = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

impl SyncLocation {
    /// Whether the two are the same folder, or one is inside the other. A pair of such sides
    /// reads its own tree twice under two paths: a mirror would copy `sub/file` into
    /// `sub/sub/file` and then delete `sub/file`, moving what it was to keep. It asks the disk
    /// for folders of the computer, so not from the window's thread.
    ///
    /// What it can't see: a server saved twice, or one folder reached by a server and by a
    /// path of the computer.
    pub(super) fn overlaps(&self, other: &SyncLocation) -> bool {
        fn starts<T: PartialEq>(a: &[T], b: &[T]) -> bool {
            let n = a.len().min(b.len());
            a[..n] == b[..n]
        }
        match (self, other) {
            (SyncLocation::Local(a), SyncLocation::Local(b)) => {
                let (a, b) = (real_path(a), real_path(b));
                a.starts_with(&b) || b.starts_with(&a)
            }
            (SyncLocation::Drive { email: a, shared_drive_id: in_a, path: path_a, .. }, SyncLocation::Drive { email: b, shared_drive_id: in_b, path: path_b, .. }) => {
                let ids = |path: &[(String, String)]| path.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
                a == b && in_a == in_b && starts(&ids(path_a), &ids(path_b))
            }
            (SyncLocation::Server { server_id: a, path: path_a, .. }, SyncLocation::Server { server_id: b, path: path_b, .. }) => a == b && starts(path_a, path_b),
            _ => false,
        }
    }

    /// [`SyncLocation::overlaps`], a side in an encrypted folder of `list` taken where it's kept
    /// (the folder holding it, on its server): beside that folder, or one above or below it, it
    /// reads the same files.
    pub(super) fn overlaps_in(&self, other: &SyncLocation, list: &[Server]) -> bool {
        let kept = |side: &SyncLocation| match side {
            SyncLocation::Server { server_id, server_name, path } => match list.iter().find(|f| f.id == *server_id && crate::servers::is_encrypted(f)) {
                Some(f) => SyncLocation::Server { server_id: f.base_id.clone(), server_name: server_name.clone(), path: f.base_path.iter().chain(path).cloned().collect() },
                None => side.clone(),
            },
            _ => side.clone(),
        };
        kept(self).overlaps(&kept(other))
    }

    pub fn from_location(loc: &Location) -> Option<Self> {
        match loc {
            Location::Local(p) => Some(SyncLocation::Local(p.clone())),
            Location::Drive { email, space, path } => match space {
                Space::MyDrive => Some(SyncLocation::Drive {
                    email: email.clone(),
                    shared_drive_id: None,
                    shared_drive_name: None,
                    path: path.clone(),
                }),
                Space::Shared { id, name } => Some(SyncLocation::Drive {
                    email: email.clone(),
                    shared_drive_id: Some(id.clone()),
                    shared_drive_name: Some(name.clone()),
                    path: path.clone(),
                }),
                _ => None,
            },
            Location::Server { server, path, find: None } => Some(SyncLocation::Server {
                server_id: server.id.clone(),
                server_name: server.name.clone(),
                path: path.clone(),
            }),
            _ => None,
        }
    }

    /// Whether its account or server is still there.
    pub fn reachable(&self, s: &State) -> bool {
        match self {
            SyncLocation::Local(_) => true,
            SyncLocation::Drive { email, .. } => s.accounts.iter().any(|a| a.email == *email),
            SyncLocation::Server { server_id, .. } => s.servers.list.iter().any(|sv| sv.id == *server_id),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            SyncLocation::Local(p) => p.display().to_string(),
            SyncLocation::Drive { email, shared_drive_name, path, .. } => {
                let root = shared_drive_name.as_deref().unwrap_or(t!("common.my_drive"));
                if path.is_empty() {
                    format!("Google Drive ({email}) / {root}")
                } else {
                    let segs: Vec<&str> = path.iter().map(|(_, n)| n.as_str()).collect();
                    format!("Google Drive ({email}) / {root}/{}", segs.join("/"))
                }
            }
            SyncLocation::Server { server_name, path, .. } => {
                if path.is_empty() {
                    format!("{server_name} /")
                } else {
                    format!("{server_name} /{}", path.join("/"))
                }
            }
        }
    }

    pub fn short_label(&self) -> String {
        match self {
            SyncLocation::Local(p) => p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| p.display().to_string()),
            SyncLocation::Drive { shared_drive_name, path, .. } => path
                .last()
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| shared_drive_name.clone().unwrap_or_else(|| t!("common.my_drive").into())),
            SyncLocation::Server { server_name, path, .. } => path.last().cloned().unwrap_or_else(|| server_name.clone()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderPair {
    pub id: u64,
    pub left: Option<SyncLocation>,
    pub right: Option<SyncLocation>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSync {
    pub id: String,
    pub name: String,
    pub pairs: Vec<FolderPair>,
    pub options: SyncOptions,
}

fn syncs_file() -> PathBuf {
    openexplorer_gdrive::config_dir().join("syncs.json")
}

/// The syncs saved; in tests, none, and none written: those of whoever runs them stay.
pub fn load_saved_syncs() -> Vec<SavedSync> {
    if cfg!(test) {
        return Vec::new();
    }
    std::fs::read(syncs_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

pub fn save_syncs_to_disk(list: &[SavedSync]) {
    if cfg!(test) {
        return;
    }
    let Ok(bytes) = serde_json::to_vec_pretty(list) else { return };
    let _ = std::fs::create_dir_all(openexplorer_gdrive::config_dir());
    let _ = std::fs::write(syncs_file(), bytes);
}

// ---------------------------------------------------------------------------------------------
// Comparison result items & filters

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncAction {
    CopyRight,
    CopyLeft,
    DeleteRight,
    DeleteLeft,
    #[default]
    None,
}

impl CompareRow {
    /// The bytes its copy carries: the size of the file copied, none for a folder or for
    /// anything else.
    pub fn copied_bytes(&self) -> u64 {
        let from = match self.action {
            SyncAction::CopyRight => &self.left,
            SyncAction::CopyLeft => &self.right,
            _ => return 0,
        };
        if self.is_dir { 0 } else { from.as_ref().and_then(|m| m.size).unwrap_or(0) }
    }
}

impl SyncAction {
    pub fn label(self) -> &'static str {
        match self {
            SyncAction::CopyRight => t!("sync.copy_right"),
            SyncAction::CopyLeft => t!("sync.copy_left"),
            SyncAction::DeleteRight => t!("sync.delete_right"),
            SyncAction::DeleteLeft => t!("sync.delete_left"),
            SyncAction::None => t!("sync.same"),
        }
    }

    pub fn long_label(self) -> &'static str {
        match self {
            SyncAction::CopyRight => t!("sync.copy_to_right"),
            SyncAction::CopyLeft => t!("sync.copy_to_left"),
            SyncAction::DeleteRight => t!("sync.delete_from_right"),
            SyncAction::DeleteLeft => t!("sync.delete_from_left"),
            SyncAction::None => t!("sync.no_action"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RowStatus {
    /// Has an action that waits its turn: before Iniciar, and through the run until it is done.
    #[default]
    Pending,
    Running,
    Done,
    /// Its action was switched off in the table.
    Skipped,
    Failed(String),
    /// Nothing to do: the same on both sides, or the rules say to leave it.
    Idle,
    /// Left out by the filter (a name, a date, a size): shown, never synchronized.
    Filtered,
}

impl RowStatus {
    pub fn label(&self) -> String {
        match self {
            RowStatus::Pending => t!("sync.queued").into(),
            RowStatus::Running => t!("sync.syncing").into(),
            RowStatus::Done => t!("common.done").into(),
            RowStatus::Skipped => t!("common.skipped").into(),
            RowStatus::Failed(e) => tr!("sync.error_error", error = e),
            RowStatus::Idle => String::new(),
            RowStatus::Filtered => t!("sync.filtered").into(),
        }
    }

    /// What a row starts as: in the queue with something to do, idle with nothing.
    pub fn of(action: SyncAction) -> RowStatus {
        if action == SyncAction::None { RowStatus::Idle } else { RowStatus::Pending }
    }
}

#[derive(Clone, Debug)]
pub struct SideMeta {
    pub id: String,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub md5: Option<String>,
    /// Boxed: most rows are of files on the computer, and it would more than double each one.
    pub drive_file: Option<Box<DriveFile>>,
}

#[derive(Clone, Debug)]
pub struct CompareRow {
    pub id: usize,
    pub pair_index: usize,
    pub rel_path: String,
    pub is_dir: bool,
    pub left: Option<SideMeta>,
    pub right: Option<SideMeta>,
    pub action: SyncAction,
    /// User can click to disable/skip an individual planned action before starting.
    pub enabled: bool,
    pub status: RowStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ActionFilter {
    #[default]
    All,
    CopyRight,
    CopyLeft,
    DeleteRight,
    DeleteLeft,
    NoAction,
}

impl ActionFilter {
    pub const ALL: [ActionFilter; 6] = [
        ActionFilter::All,
        ActionFilter::CopyRight,
        ActionFilter::CopyLeft,
        ActionFilter::DeleteRight,
        ActionFilter::DeleteLeft,
        ActionFilter::NoAction,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ActionFilter::All => t!("sync.all_actions"),
            ActionFilter::CopyRight => t!("sync.copy_to_right"),
            ActionFilter::CopyLeft => t!("sync.copy_to_left"),
            ActionFilter::DeleteRight => t!("sync.delete_from_right"),
            ActionFilter::DeleteLeft => t!("sync.delete_from_left"),
            ActionFilter::NoAction => t!("sync.no_action"),
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.label() == s)
    }

    pub fn matches(self, action: SyncAction) -> bool {
        match self {
            ActionFilter::All => true,
            ActionFilter::CopyRight => action == SyncAction::CopyRight,
            ActionFilter::CopyLeft => action == SyncAction::CopyLeft,
            ActionFilter::DeleteRight => action == SyncAction::DeleteRight,
            ActionFilter::DeleteLeft => action == SyncAction::DeleteLeft,
            ActionFilter::NoAction => action == SyncAction::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusFilter {
    #[default]
    All,
    Pending,
    Done,
    Failed,
    Skipped,
    Filtered,
}

impl StatusFilter {
    pub const ALL: [StatusFilter; 6] = [
        StatusFilter::All,
        StatusFilter::Pending,
        StatusFilter::Done,
        StatusFilter::Failed,
        StatusFilter::Skipped,
        StatusFilter::Filtered,
    ];

    pub fn label(self) -> &'static str {
        match self {
            StatusFilter::All => t!("sync.all_states"),
            StatusFilter::Pending => t!("sync.queued"),
            StatusFilter::Done => t!("common.done"),
            StatusFilter::Failed => t!("common.error"),
            StatusFilter::Skipped => t!("common.skipped"),
            StatusFilter::Filtered => t!("sync.filtered"),
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|f| f.label() == s)
    }

    pub fn matches(self, status: &RowStatus) -> bool {
        match self {
            StatusFilter::All => true,
            StatusFilter::Pending => matches!(status, RowStatus::Pending | RowStatus::Running),
            StatusFilter::Done => matches!(status, RowStatus::Done),
            StatusFilter::Failed => matches!(status, RowStatus::Failed(_)),
            StatusFilter::Skipped => matches!(status, RowStatus::Skipped),
            StatusFilter::Filtered => matches!(status, RowStatus::Filtered),
        }
    }
}

pub(crate) fn local_join_rel(root: &Path, rel_path: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for seg in rel_path.split('/') {
        if !seg.is_empty() {
            p.push(seg);
        }
    }
    p
}

pub(super) fn find_server<'a>(servers_list: &'a [Server], server_id: &str) -> Result<&'a Server, String> {
    servers_list
        .iter()
        .find(|sv| sv.id == server_id)
        .ok_or_else(|| t!("sync.server_not_found").to_string())
}

pub(super) fn find_drive<'a>(drives: &'a HashMap<String, Arc<Drive>>, email: &str) -> Result<&'a Arc<Drive>, String> {
    drives
        .get(email)
        .ok_or_else(|| tr!("sync.account_not_connected_email", email))
}
