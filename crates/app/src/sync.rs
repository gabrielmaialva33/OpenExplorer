//! Folder synchronization: configure 2 or more folder pairs (local or cloud/server),
//! choose a sync preset or custom rules, filter by name/date/size/subfolders, compare
//! differences with optional MD5 hash verification, and execute the sync plan.

use std::time::Duration;

mod compare;
mod execute;
mod model;
mod state;
#[cfg(test)]
mod tests;

/// Tolerance when comparing modification timestamps across filesystems / cloud providers.
pub(crate) const TIME_TOLERANCE: Duration = Duration::from_secs(2);

/// Maximum directory recursion depth to guard against symlink cycles.
pub(crate) const MAX_DEPTH: usize = 64;

#[allow(unused_imports)]
pub use compare::{Setup, compare, start_compare};
#[allow(unused_imports)]
pub(crate) use compare::{Scanned, ScannedItem, decide_by_time, scan_location_limited};
#[allow(unused_imports)]
pub use execute::{AtOnce, RunEnd, run, start_sync};
#[allow(unused_imports)]
pub use model::{
    ActionFilter, CompareRow, DateFilterMode, DateRule, DateUnit, FolderPair, LeftOnlyAction,
    NewerAction, RightOnlyAction, RowStatus, SavedSync, SideMeta, SizeRule, SizeUnit, StatusFilter,
    SyncAction, SyncFilter, SyncLocation, SyncMode, SyncOptions, SyncRules, load_saved_syncs,
    save_syncs_to_disk,
};
#[allow(unused_imports)]
pub(crate) use model::local_join_rel;
#[allow(unused_imports)]
pub use state::{
    Answer, BrowseDialog, Counts, FilterDialog, FilterDropdown, OptionsDialog, OptionsDropdown,
    SaveDialog, Shown, Side, SyncPhase, SyncState, ToolbarMenu, add_pair, arrived, browse_chosen,
    browse_close, browse_confirm, browse_starts, cancel_current, commit_save, delete_saved,
    load_saved, new_sync, open_browse_at, open_filter, open_from_panes, open_options, open_save,
    remove_pair, set_pair_location, side_edit, side_focus, side_invalid, side_text, side_typed,
    swap_pair, toggle_row, use_pane_folder,
};
