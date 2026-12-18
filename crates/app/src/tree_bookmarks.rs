//! Left navigation tree bookmarks: user-pinned folders and recently opened files, persisted
//! in `tree_bookmarks.json` under the config folder (never in tests).

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use openexplorer_i18n::t;
use serde::{Deserialize, Serialize};

use crate::model::{SHOWN_SEP, shown};

pub const MAX_PINNED: usize = 50;
pub const MAX_RECENT_STORED: usize = 20;
pub const MAX_RECENT_DISPLAYED: usize = 10;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id(prefix: &str, now_ms: i64) -> String {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{now_ms}-{seq}")
}

/// Current wall-clock timestamp in milliseconds since Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PinnedDriveSpace {
    MyDrive,
    Shared { drive_id: String, drive_name: String },
    SharedWithMe,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BookmarkLocation {
    Local { path: PathBuf },
    Drive {
        email: String,
        space: PinnedDriveSpace,
        /// Folder ID for pinned folders; file ID for recent files.
        item_id: String,
        /// Path segments from space root for display and fallback lookup.
        path_names: Vec<String>,
    },
    Server {
        server_id: String,
        path: Vec<String>,
        /// Fallback account/server display name if server is disconnected/removed.
        server_label: String,
    },
    Mock { path: Vec<String> },
}

impl BookmarkLocation {
    /// Human-readable full path for tooltips and accessibility labels.
    pub fn display_path(&self) -> String {
        match self {
            BookmarkLocation::Local { path } => path.display().to_string(),
            BookmarkLocation::Drive { email, space, path_names, .. } => {
                let mut parts: Vec<String> = vec![email.clone()];
                match space {
                    PinnedDriveSpace::MyDrive => parts.push(t!("common.my_drive").into()),
                    PinnedDriveSpace::Shared { drive_name, .. } => {
                        parts.push(t!("model.shared_drives").into());
                        parts.push(shown(drive_name));
                    }
                    PinnedDriveSpace::SharedWithMe => parts.push(t!("common.shared_with_me").into()),
                }
                parts.extend(path_names.iter().map(|n| shown(n)));
                parts.join("/")
            }
            BookmarkLocation::Server { path, server_label, .. } => {
                if path.is_empty() {
                    server_label.clone()
                } else {
                    format!("{server_label}{SHOWN_SEP}{}", path.join(SHOWN_SEP))
                }
            }
            BookmarkLocation::Mock { path } => {
                std::iter::once(t!("common.simulated_drive"))
                    .chain(path.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join("/")
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedFolder {
    pub id: String,
    pub label: String,
    pub target: BookmarkLocation,
    pub pinned_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentFile {
    pub id: String,
    pub name: String,
    pub target: BookmarkLocation,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub opened_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PinOutcome {
    Pinned(String),
    AlreadyPinned,
    LimitReached,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TreeBookmarks {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub pinned: Vec<PinnedFolder>,
    #[serde(default)]
    pub recent: Vec<RecentFile>,
    #[serde(default = "default_recent_collapsed")]
    pub recent_collapsed: bool,
    #[serde(default)]
    pub pinned_collapsed: bool,
    /// Where it is saved; `None` (tests) saves nothing.
    #[serde(skip)]
    file: Option<PathBuf>,
}

fn default_version() -> u32 {
    1
}

fn default_recent_collapsed() -> bool {
    true
}

impl Default for TreeBookmarks {
    fn default() -> Self {
        TreeBookmarks {
            version: 1,
            pinned: Vec::new(),
            recent: Vec::new(),
            recent_collapsed: true,
            pinned_collapsed: false,
            file: None,
        }
    }
}

/// Normalizes a local path for target comparison (strips trailing separators except roots,
/// lowercases when `ops::IGNORES_CASE` is true).
fn local_key(path: &std::path::Path) -> String {
    let normalized: PathBuf = path.components().collect();
    let s = normalized.to_string_lossy();
    if crate::ops::IGNORES_CASE { s.to_lowercase() } else { s.into_owned() }
}

/// Whether two bookmark targets refer to the same underlying folder or file.
pub fn same_target(a: &BookmarkLocation, b: &BookmarkLocation) -> bool {
    match (a, b) {
        (BookmarkLocation::Local { path: pa }, BookmarkLocation::Local { path: pb }) => local_key(pa) == local_key(pb),
        (
            BookmarkLocation::Drive { email: ea, space: sa, item_id: ia, path_names: pa },
            BookmarkLocation::Drive { email: eb, space: sb, item_id: ib, path_names: pb },
        ) => {
            if !ea.eq_ignore_ascii_case(eb) {
                return false;
            }
            if pa.is_empty() && pb.is_empty() && (ia.is_empty() || ib.is_empty() || ia == "root" || ib == "root") {
                return sa == sb;
            }
            if !ia.is_empty() && !ib.is_empty() {
                return ia == ib;
            }
            sa == sb && pa == pb
        }
        (
            BookmarkLocation::Server { server_id: sa, path: pa, .. },
            BookmarkLocation::Server { server_id: sb, path: pb, .. },
        ) => sa == sb && pa == pb,
        (BookmarkLocation::Mock { path: pa }, BookmarkLocation::Mock { path: pb }) => pa == pb,
        _ => false,
    }
}

impl TreeBookmarks {
    /// Loads from `file`, falling back cleanly to empty defaults on missing or corrupt JSON.
    pub fn at(file: Option<PathBuf>) -> TreeBookmarks {
        let mut bm = file
            .as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|bytes| serde_json::from_slice::<TreeBookmarks>(&bytes).ok())
            .unwrap_or_default();
        if bm.version == 0 {
            bm.version = 1;
        }
        bm.pinned.truncate(MAX_PINNED);
        bm.recent.truncate(MAX_RECENT_STORED);
        bm.file = file;
        bm
    }

    /// Loads the user's saved bookmarks; in tests, returns an in-memory instance that never
    /// touches `AppData`.
    pub fn load() -> TreeBookmarks {
        TreeBookmarks::at((!cfg!(test)).then(|| openexplorer_gdrive::config_dir().join("tree_bookmarks.json")))
    }

    /// Saves atomically to `<file>.tmp` then renames over `<file>`.
    pub fn save(&self) {
        let Some(file) = &self.file else { return };
        let Ok(json) = serde_json::to_vec_pretty(self) else { return };
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = file.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        if std::fs::rename(&tmp, file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }

    pub fn is_pinned(&self, target: &BookmarkLocation) -> bool {
        self.find_pinned(target).is_some()
    }

    pub fn find_pinned(&self, target: &BookmarkLocation) -> Option<&PinnedFolder> {
        self.pinned.iter().find(|p| same_target(&p.target, target))
    }

    pub fn pinned_by_id(&self, id: &str) -> Option<&PinnedFolder> {
        self.pinned.iter().find(|p| p.id == id)
    }

    pub fn recent_by_id(&self, id: &str) -> Option<&RecentFile> {
        self.recent.iter().find(|r| r.id == id)
    }

    /// Pins a folder idempotently, enforcing `MAX_PINNED`. Persists on change.
    pub fn pin(&mut self, label: String, target: BookmarkLocation, now_ms: i64) -> PinOutcome {
        if self.is_pinned(&target) {
            return PinOutcome::AlreadyPinned;
        }
        if self.pinned.len() >= MAX_PINNED {
            return PinOutcome::LimitReached;
        }
        let id = next_id("pin", now_ms);
        self.pinned.push(PinnedFolder {
            id: id.clone(),
            label,
            target,
            pinned_at_ms: now_ms,
        });
        self.save();
        PinOutcome::Pinned(id)
    }

    /// Unpins by bookmark `id`. Returns whether an entry was removed.
    pub fn unpin(&mut self, id: &str) -> bool {
        let before = self.pinned.len();
        self.pinned.retain(|p| p.id != id);
        let changed = self.pinned.len() != before;
        if changed {
            self.save();
        }
        changed
    }

    /// Unpins by `BookmarkLocation`. Returns whether an entry was removed.
    pub fn unpin_target(&mut self, target: &BookmarkLocation) -> bool {
        let before = self.pinned.len();
        self.pinned.retain(|p| !same_target(&p.target, target));
        let changed = self.pinned.len() != before;
        if changed {
            self.save();
        }
        changed
    }

    /// Records a file open in MRU order (index 0), deduplicating by `same_target` and capping
    /// stored history at `MAX_RECENT_STORED`.
    pub fn record_recent(
        &mut self,
        name: String,
        target: BookmarkLocation,
        mime: Option<String>,
        size: Option<u64>,
        now_ms: i64,
    ) -> String {
        let existing_id = self
            .recent
            .iter()
            .position(|r| same_target(&r.target, &target))
            .map(|idx| self.recent.remove(idx).id);
        let id = existing_id.unwrap_or_else(|| next_id("rec", now_ms));
        self.recent.insert(
            0,
            RecentFile {
                id: id.clone(),
                name,
                target,
                mime,
                size,
                opened_at_ms: now_ms,
            },
        );
        self.recent.truncate(MAX_RECENT_STORED);
        self.save();
        id
    }

    /// Removes a single recent file entry by `id`.
    pub fn remove_recent(&mut self, id: &str) -> bool {
        let before = self.recent.len();
        self.recent.retain(|r| r.id != id);
        let changed = self.recent.len() != before;
        if changed {
            self.save();
        }
        changed
    }

    /// Clears all recent files. Returns whether any entry was cleared.
    pub fn clear_recent(&mut self) -> bool {
        if self.recent.is_empty() {
            return false;
        }
        self.recent.clear();
        self.save();
        true
    }

    /// Up to `MAX_RECENT_DISPLAYED` most recent entries for rendering in the left tree.
    pub fn displayed_recent(&self) -> &[RecentFile] {
        let len = self.recent.len().min(MAX_RECENT_DISPLAYED);
        &self.recent[..len]
    }

    pub fn set_pinned_collapsed(&mut self, collapsed: bool) {
        if self.pinned_collapsed != collapsed {
            self.pinned_collapsed = collapsed;
            self.save();
        }
    }

    pub fn set_recent_collapsed(&mut self, collapsed: bool) {
        if self.recent_collapsed != collapsed {
            self.recent_collapsed = collapsed;
            self.save();
        }
    }

    /// Reorders a pinned folder from `from_index` to insertion slot `insert_at` (0..=pinned.len()).
    pub fn move_pinned(&mut self, from_index: usize, insert_at: usize) -> bool {
        let len = self.pinned.len();
        if from_index >= len {
            return false;
        }
        let clamped = insert_at.min(len);
        let dest = if clamped > from_index { clamped - 1 } else { clamped };
        if dest == from_index {
            return false;
        }
        let item = self.pinned.remove(from_index);
        self.pinned.insert(dest, item);
        self.save();
        true
    }

    /// Reorders pinned entries whose ids appear in `ordered_ids` to match that order while
    /// preserving any remaining entries at the end. Returns true when order changed.
    pub fn reorder_by_ids(&mut self, ordered_ids: &[&str]) -> bool {
        if self.pinned.len() <= 1 || ordered_ids.is_empty() {
            return false;
        }
        let orig_ids: Vec<String> = self.pinned.iter().map(|p| p.id.clone()).collect();
        let mut remaining: Vec<PinnedFolder> = std::mem::take(&mut self.pinned);
        let mut next = Vec::with_capacity(orig_ids.len());
        for &id in ordered_ids {
            if let Some(pos) = remaining.iter().position(|p| p.id == id) {
                next.push(remaining.remove(pos));
            }
        }
        next.extend(remaining);
        let changed = next.iter().zip(&orig_ids).any(|(p, orig)| p.id != *orig);
        self.pinned = next;
        if changed {
            self.save();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("openexplorer-bm-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("tree_bookmarks.json")
    }

    #[test]
    fn load_in_tests_never_touches_disk_and_corrupt_json_falls_back() {
        assert!(TreeBookmarks::load().file.is_none());

        let file = scratch_file("corrupt");
        std::fs::write(&file, b"{ not valid json !!!").unwrap();
        let bm = TreeBookmarks::at(Some(file.clone()));
        assert_eq!(bm.version, 1);
        assert!(bm.pinned.is_empty());
        assert!(bm.recent.is_empty());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn pin_deduplicates_respects_cap_and_persists_atomically() {
        let file = scratch_file("pin");
        let mut bm = TreeBookmarks::at(Some(file.clone()));

        let loc1 = BookmarkLocation::Local { path: crate::test_path("Users/Ana/Fotos") };
        let loc1_trailing = BookmarkLocation::Local {
            path: PathBuf::from(format!("{}/", crate::test_path("Users/Ana/Fotos").display())),
        };
        let PinOutcome::Pinned(id1) = bm.pin("Fotos".into(), loc1.clone(), 100) else {
            panic!("expected Pinned");
        };
        assert_eq!(bm.pin("Fotos".into(), loc1_trailing, 101), PinOutcome::AlreadyPinned);

        if crate::ops::IGNORES_CASE {
            let loc1_lower = BookmarkLocation::Local {
                path: PathBuf::from(crate::test_path("Users/Ana/Fotos").to_string_lossy().to_lowercase()),
            };
            assert_eq!(bm.pin("fotos".into(), loc1_lower, 102), PinOutcome::AlreadyPinned);
        }

        let drive_loc = BookmarkLocation::Drive {
            email: "Ana@Gmail.com".into(),
            space: PinnedDriveSpace::MyDrive,
            item_id: "folder-123".into(),
            path_names: vec!["Projetos".into()],
        };
        let drive_loc_same = BookmarkLocation::Drive {
            email: "ana@gmail.com".into(),
            space: PinnedDriveSpace::MyDrive,
            item_id: "folder-123".into(),
            path_names: vec!["Projetos".into()],
        };
        assert!(matches!(bm.pin("Projetos".into(), drive_loc, 103), PinOutcome::Pinned(_)));
        assert_eq!(bm.pin("Projetos".into(), drive_loc_same, 104), PinOutcome::AlreadyPinned);

        let srv_loc = BookmarkLocation::Server {
            server_id: "sftp-1".into(),
            path: vec!["var".into(), "logs".into()],
            server_label: "Prod".into(),
        };
        assert!(matches!(bm.pin("logs".into(), srv_loc.clone(), 105), PinOutcome::Pinned(_)));
        assert_eq!(bm.pin("logs".into(), srv_loc, 106), PinOutcome::AlreadyPinned);

        // Fill up to MAX_PINNED.
        for i in bm.pinned.len()..MAX_PINNED {
            assert!(matches!(
                bm.pin(format!("P{i}"), BookmarkLocation::Mock { path: vec![format!("P{i}")] }, 200 + i as i64),
                PinOutcome::Pinned(_)
            ));
        }
        assert_eq!(
            bm.pin("Extra".into(), BookmarkLocation::Mock { path: vec!["Extra".into()] }, 999),
            PinOutcome::LimitReached
        );

        // Unpin works and persists.
        assert!(bm.unpin(&id1));
        assert!(!bm.is_pinned(&loc1));

        let reloaded = TreeBookmarks::at(Some(file.clone()));
        assert_eq!(reloaded.pinned.len(), MAX_PINNED - 1);
        assert!(!file.with_extension("json.tmp").exists());
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn recent_files_keep_mru_order_cap_at_20_and_display_10() {
        let file = scratch_file("recent");
        let mut bm = TreeBookmarks::at(Some(file.clone()));

        for i in 0..25 {
            bm.record_recent(
                format!("f{i}.txt"),
                BookmarkLocation::Local { path: crate::test_path(&format!("Users/Ana/f{i}.txt")) },
                None,
                Some(i as u64),
                1000 + i as i64,
            );
        }
        assert_eq!(bm.recent.len(), MAX_RECENT_STORED);
        assert_eq!(bm.displayed_recent().len(), MAX_RECENT_DISPLAYED);
        assert_eq!(bm.recent[0].name, "f24.txt");
        assert_eq!(bm.recent.last().unwrap().name, "f5.txt");

        // Re-opening f10 moves it back to the top without duplicating.
        bm.record_recent(
            "f10.txt".into(),
            BookmarkLocation::Local { path: crate::test_path("Users/Ana/f10.txt") },
            Some("text/plain".into()),
            Some(42),
            2000,
        );
        assert_eq!(bm.recent.len(), MAX_RECENT_STORED);
        assert_eq!(bm.recent[0].name, "f10.txt");
        assert_eq!(bm.recent[0].size, Some(42));
        assert_eq!(bm.recent.iter().filter(|r| r.name == "f10.txt").count(), 1);

        // Removing the top item reveals item #10 from the stored 20.
        let top_id = bm.recent[0].id.clone();
        assert!(bm.remove_recent(&top_id));
        assert_eq!(bm.recent.len(), MAX_RECENT_STORED - 1);
        assert_eq!(bm.displayed_recent().len(), MAX_RECENT_DISPLAYED);

        // Reload from disk and clear.
        let mut reloaded = TreeBookmarks::at(Some(file.clone()));
        assert_eq!(reloaded.recent.len(), MAX_RECENT_STORED - 1);
        assert!(reloaded.clear_recent());
        assert!(!reloaded.clear_recent());
        assert!(reloaded.recent.is_empty());

        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn display_path_formats_all_bookmark_locations() {
        let drive = BookmarkLocation::Drive {
            email: "ana@gmail.com".into(),
            space: PinnedDriveSpace::Shared { drive_id: "0A".into(), drive_name: "Equipe/Tech".into() },
            item_id: "id1".into(),
            path_names: vec!["Docs".into()],
        };
        assert_eq!(drive.display_path(), "ana@gmail.com/Drives compartilhados/Equipe／Tech/Docs");

        let srv = BookmarkLocation::Server {
            server_id: "s1".into(),
            path: vec!["a".into(), "b.txt".into()],
            server_label: "NAS".into(),
        };
        assert_eq!(srv.display_path(), format!("NAS{SHOWN_SEP}a{SHOWN_SEP}b.txt"));
    }

    #[test]
    fn move_pinned_reorders_cleanly_and_persists() {
        let file = scratch_file("move-pinned");
        let mut bm = TreeBookmarks::at(Some(file.clone()));
        for name in ["A", "B", "C", "D"] {
            bm.pin(name.into(), BookmarkLocation::Mock { path: vec![name.into()] }, 100);
        }
        fn labels(b: &TreeBookmarks) -> Vec<&str> {
            b.pinned.iter().map(|p| p.label.as_str()).collect()
        }
        assert_eq!(labels(&bm), ["A", "B", "C", "D"]);

        // No-op when inserting right before or right after the same item.
        assert!(!bm.move_pinned(1, 1));
        assert!(!bm.move_pinned(1, 2));
        assert!(!bm.move_pinned(9, 0));

        // Move "B" (index 1) to the end (insert_at = 4 -> dest 3).
        assert!(bm.move_pinned(1, 4));
        assert_eq!(labels(&bm), ["A", "C", "D", "B"]);

        // Move "B" (index 3) to top (insert_at = 0).
        assert!(bm.move_pinned(3, 0));
        assert_eq!(labels(&bm), ["B", "A", "C", "D"]);

        let reloaded = TreeBookmarks::at(Some(file.clone()));
        assert_eq!(labels(&reloaded), ["B", "A", "C", "D"]);
        let _ = std::fs::remove_dir_all(file.parent().unwrap());
    }
}
