//! Native taskbar Jump List (Windows) and Dock menu (macOS) populated with quick actions and
//! the user's pinned folders. Picks route through [`crate::uri_scheme`] as validated
//! `openexplorer://` URIs.

use std::collections::HashSet;

use openexplorer_i18n::t;
use rune::{JumpItem, JumpList};

use crate::State;
use crate::tree_bookmarks::{BookmarkLocation, PinnedFolder};
use crate::uri_scheme;

/// Maximum number of pinned folders included in the taskbar / Dock jump list.
pub const MAX_PINNED_ITEMS: usize = 10;

/// Strips control characters and collapses internal line breaks/tabs so labels and tooltips are
/// safe for shell jump-list entries and menus.
fn sanitize_label(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Builds the [`JumpList`] payload from the user's pinned folders.
///
/// Tasks (Accounts, Batch rename) are always included. Unsafe local paths (UNC shares, relative
/// paths, `..` traversal, Windows device names, NTFS streams), mock bookmarks, invalid bookmark
/// IDs, and duplicate target URIs are excluded.
pub fn build(pinned: &[PinnedFolder]) -> JumpList {
    let mut list = JumpList::new()
        .task(
            JumpItem::new(t!("jump_list.open_accounts"), uri_scheme::accounts_uri())
                .description(t!("jump_list.open_accounts_desc")),
        )
        .task(
            JumpItem::new(t!("jump_list.batch_rename"), uri_scheme::batch_rename_uri())
                .description(t!("jump_list.batch_rename_desc")),
        );

    let mut seen = HashSet::new();
    let mut items = Vec::new();
    for pin in pinned {
        if items.len() >= MAX_PINNED_ITEMS {
            break;
        }
        let label = sanitize_label(&pin.label);
        if label.is_empty() {
            continue;
        }
        let arg = match &pin.target {
            BookmarkLocation::Local { path } => uri_scheme::open_path_uri(path),
            BookmarkLocation::Drive { .. } | BookmarkLocation::Server { .. } => {
                uri_scheme::pinned_uri(&pin.id)
            }
            BookmarkLocation::Mock { .. } => None,
        };
        let Some(arg) = arg else { continue };
        if !seen.insert(arg.clone()) {
            continue;
        }
        let desc = sanitize_label(&pin.target.display_path());
        items.push(JumpItem::new(label, arg).description(desc));
    }
    if !items.is_empty() {
        list = list.category(t!("jump_list.pinned_folders"), items);
    }
    list
}

/// Updates the OS taskbar Jump List (Windows) or Dock menu (macOS) from current pinned folders.
/// Skipped in tests, headless runs, scenes, and secondary Ctrl+N windows.
pub fn sync(s: &State) {
    if cfg!(test) || rune::is_headless() || crate::in_scene() || crate::new_window() {
        return;
    }
    rune::set_jump_list(build(&s.bookmarks.pinned));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use crate::tree_bookmarks::PinnedDriveSpace;
    use crate::uri_scheme::{UriAction, parse_uri};

    fn local_pin(id: &str, label: &str, path: PathBuf) -> PinnedFolder {
        PinnedFolder {
            id: id.into(),
            label: label.into(),
            target: BookmarkLocation::Local { path },
            pinned_at_ms: 1,
        }
    }

    #[test]
    fn empty_pinned_list_has_only_quick_action_tasks() {
        let list = build(&[]);
        assert_eq!(list.tasks.len(), 2);
        assert_eq!(list.tasks[0].title, t!("jump_list.open_accounts"));
        assert_eq!(parse_uri(&list.tasks[0].argument), Ok(UriAction::OpenAccounts));
        assert_eq!(list.tasks[0].description, t!("jump_list.open_accounts_desc"));
        assert_eq!(list.tasks[1].title, t!("jump_list.batch_rename"));
        assert_eq!(parse_uri(&list.tasks[1].argument), Ok(UriAction::OpenBatchRename));
        assert_eq!(list.tasks[1].description, t!("jump_list.batch_rename_desc"));
        assert!(list.categories.is_empty());
    }

    #[test]
    fn builds_valid_pinned_category_and_filters_unsafe_or_mock_entries() {
        let safe_a = crate::test_path("Users/Ana/Projetos");
        let safe_b = crate::test_path("Users/Ana/Relatório 2026");
        let pins = vec![
            local_pin("pin-1", "Projetos\n\t", safe_a.clone()),
            // Duplicate target path should be deduplicated.
            local_pin("pin-2", "Projetos copy", safe_a.clone()),
            // Unsafe local paths must be skipped.
            local_pin("pin-unc", "Share", PathBuf::from(r"\\server\share")),
            local_pin("pin-sl", "Slash", PathBuf::from("//server/share")),
            local_pin("pin-rel", "Rel", PathBuf::from("relative/folder")),
            local_pin("pin-trav", "Trav", PathBuf::from(r"C:\tmp\..\secret")),
            local_pin("pin-dev", "Null", PathBuf::from(r"C:\tmp\NUL")),
            // Blank/control-only label skipped.
            local_pin("pin-empty", "\r\n\t", safe_b.clone()),
            // Safe Unicode local folder.
            local_pin("pin-3", "Relatório", safe_b.clone()),
            // Drive folder uses pinned id URI.
            PinnedFolder {
                id: "pin-drive-1".into(),
                label: "Drive Docs".into(),
                target: BookmarkLocation::Drive {
                    email: "ana@example.com".into(),
                    space: PinnedDriveSpace::MyDrive,
                    item_id: "folder-abc".into(),
                    path_names: vec!["Docs".into()],
                },
                pinned_at_ms: 2,
            },
            // Invalid Drive pinned id must be skipped.
            PinnedFolder {
                id: "../evil".into(),
                label: "Evil".into(),
                target: BookmarkLocation::Drive {
                    email: "ana@example.com".into(),
                    space: PinnedDriveSpace::MyDrive,
                    item_id: "id".into(),
                    path_names: vec![],
                },
                pinned_at_ms: 3,
            },
            // Server folder uses pinned id URI.
            PinnedFolder {
                id: "pin-srv-1".into(),
                label: "Logs".into(),
                target: BookmarkLocation::Server {
                    server_id: "sftp-1".into(),
                    path: vec!["var".into(), "log".into()],
                    server_label: "Prod".into(),
                },
                pinned_at_ms: 4,
            },
            // Mock folders are never emitted to the OS jump list.
            PinnedFolder {
                id: "pin-mock".into(),
                label: "Mock".into(),
                target: BookmarkLocation::Mock { path: vec!["Test".into()] },
                pinned_at_ms: 5,
            },
        ];

        let list = build(&pins);
        assert_eq!(list.categories.len(), 1);
        let (cat_name, items) = &list.categories[0];
        assert_eq!(cat_name, t!("jump_list.pinned_folders"));
        assert_eq!(items.len(), 4);

        assert_eq!(items[0].title, "Projetos");
        assert_eq!(parse_uri(&items[0].argument), Ok(UriAction::OpenPath { path: safe_a, pane: None, new_tab: false }));
        assert_eq!(items[1].title, "Relatório");
        assert_eq!(parse_uri(&items[1].argument), Ok(UriAction::OpenPath { path: safe_b, pane: None, new_tab: false }));
        assert_eq!(items[2].title, "Drive Docs");
        assert_eq!(parse_uri(&items[2].argument), Ok(UriAction::OpenPinned { id: "pin-drive-1".into() }));
        assert_eq!(items[3].title, "Logs");
        assert_eq!(parse_uri(&items[3].argument), Ok(UriAction::OpenPinned { id: "pin-srv-1".into() }));
    }

    #[test]
    fn caps_pinned_items_at_max() {
        let pins: Vec<_> = (0..15)
            .map(|i| local_pin(&format!("pin-{i}"), &format!("Folder {i}"), crate::test_path(&format!("tmp/f{i}"))))
            .collect();
        let list = build(&pins);
        assert_eq!(list.categories.len(), 1);
        assert_eq!(list.categories[0].1.len(), MAX_PINNED_ITEMS);
    }
}
