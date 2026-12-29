//! Custom URI scheme (`openexplorer://`) parser, security validation, and action dispatcher
//! (`open`, `search`, `accounts`, `batch-rename`, and `pinned`).

use std::fmt;
use std::path::{Component, Path, PathBuf};

use openexplorer_i18n::{t, tr};
use rune::Tx;

use crate::model::Location;
use crate::{MainTab, State};

/// Custom URI scheme name registered with the OS (`openexplorer://...`).
pub const SCHEME: &str = "openexplorer";

/// Single-instance application identifier passed to [`rune::single_instance`].
pub const INSTANCE_ID: &str = "io.github.openexplorer.app";

/// Maximum accepted raw URI byte length (matching Rune's `open_url` bound).
pub const MAX_URI_LEN: usize = 8192;

/// A validated navigation or action request decoded from an `openexplorer://` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UriAction {
    OpenPath {
        path: PathBuf,
        pane: Option<usize>,
        new_tab: bool,
    },
    Search {
        query: String,
        path: Option<PathBuf>,
    },
    OpenAccounts,
    OpenBatchRename,
    OpenPinned {
        id: String,
    },
}

/// Why an incoming URI could not be accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UriError {
    TooLong,
    WrongScheme,
    InvalidChars,
    EmptyTarget,
    UnknownRoute,
}

impl fmt::Display for UriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => f.write_str("URI exceeds maximum length"),
            Self::WrongScheme => f.write_str("URI does not use the openexplorer:// scheme"),
            Self::InvalidChars => f.write_str("URI contains invalid or control characters"),
            Self::EmptyTarget => f.write_str("URI is missing a target path or search query"),
            Self::UnknownRoute => f.write_str("URI specifies an unknown action"),
        }
    }
}

impl std::error::Error for UriError {}

/// Returns `true` if `arg` begins with `openexplorer://` (case-insensitive on the scheme).
pub fn is_uri_arg(arg: &str) -> bool {
    let prefix_len = SCHEME.len() + 3;
    arg.get(..SCHEME.len()).is_some_and(|s| s.eq_ignore_ascii_case(SCHEME))
        && arg.get(SCHEME.len()..prefix_len) == Some("://")
}

/// Returns `true` if `path` is a safe, absolute local filesystem path (rejecting UNC/network
/// shares, Windows device paths and reserved device names, relative paths, and `..` traversal).
pub fn is_safe_local_uri_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let raw = path.to_string_lossy();
    if raw.starts_with("\\\\") || raw.starts_with("//") {
        return false;
    }
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return false;
    }
    if raw.split(['/', '\\']).any(|seg| seg == ".." || is_windows_device_name(seg)) {
        return false;
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        let has_disk_prefix = path.components().any(|c| matches!(c, Component::Prefix(p) if matches!(p.kind(), Prefix::Disk(_))));
        let has_ads = path.components().any(|c| matches!(c, Component::Normal(s) if s.to_string_lossy().contains(':')));
        has_disk_prefix && !has_ads && path.is_absolute()
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

fn is_windows_device_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

/// Percent-encodes a query component per RFC 3986 unreserved characters (`A-Za-z0-9-_.~`),
/// guaranteeing no quotes, whitespace, delimiters, or control characters in generated URIs.
pub fn encode_query_component(raw: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// URI that switches the main window to the Accounts tab.
pub fn accounts_uri() -> &'static str {
    "openexplorer://accounts"
}

/// URI that opens the Batch rename window.
pub fn batch_rename_uri() -> &'static str {
    "openexplorer://batch-rename"
}

/// Builds a validated `openexplorer://open?path=...` URI for a safe local path.
pub fn open_path_uri(path: &Path) -> Option<String> {
    if !is_safe_local_uri_path(path) {
        return None;
    }
    let s = path.to_str()?;
    if s.chars().any(|c| c == '\0' || c.is_control()) {
        return None;
    }
    let uri = format!("{SCHEME}://open?path={}", encode_query_component(s));
    (uri.len() <= MAX_URI_LEN).then_some(uri)
}

/// Whether `id` is a safe pinned-bookmark identifier (`[A-Za-z0-9_-]{1,128}`).
pub fn is_valid_pinned_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Builds a validated `openexplorer://pinned?id=...` URI for a pinned bookmark.
pub fn pinned_uri(id: &str) -> Option<String> {
    if !is_valid_pinned_id(id) {
        return None;
    }
    Some(format!("{SCHEME}://pinned?id={id}"))
}

/// Parses and validates an `openexplorer://` URI into a [`UriAction`].
///
/// Supported routes:
/// - `openexplorer://open?path=<percent-encoded>[&pane=0|1][&new_tab=1|true]`
/// - `openexplorer://search?q=<percent-encoded>[&path=<percent-encoded>]`
/// - `openexplorer://accounts`
/// - `openexplorer://batch-rename`
/// - `openexplorer://pinned?id=<id>`
pub fn parse_uri(raw: &str) -> Result<UriAction, UriError> {
    if raw.len() > MAX_URI_LEN {
        return Err(UriError::TooLong);
    }
    if raw.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(UriError::InvalidChars);
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(UriError::WrongScheme);
    };
    if !scheme.eq_ignore_ascii_case(SCHEME) {
        return Err(UriError::WrongScheme);
    }

    let rest = rest.split('#').next().unwrap_or(rest);
    let (route_raw, query_raw) = rest.split_once('?').unwrap_or((rest, ""));
    let route = route_raw.trim_end_matches('/').to_ascii_lowercase();

    let params = parse_query(query_raw)?;

    match route.as_str() {
        "open" => {
            let mut path: Option<String> = None;
            let mut pane: Option<usize> = None;
            let mut new_tab = false;
            for (k, v) in params {
                match k.as_str() {
                    "path" => path = Some(v),
                    "pane" => {
                        pane = match v.as_str() {
                            "0" => Some(0),
                            "1" => Some(1),
                            _ => return Err(UriError::InvalidChars),
                        };
                    }
                    "new_tab" => {
                        new_tab = match v.to_ascii_lowercase().as_str() {
                            "1" | "true" => true,
                            "0" | "false" | "" => false,
                            _ => return Err(UriError::InvalidChars),
                        };
                    }
                    _ => {}
                }
            }
            let path = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).ok_or(UriError::EmptyTarget)?;
            let path = PathBuf::from(path);
            if !is_safe_local_uri_path(&path) {
                return Err(UriError::InvalidChars);
            }
            Ok(UriAction::OpenPath {
                path,
                pane,
                new_tab,
            })
        }
        "search" => {
            let mut query: Option<String> = None;
            let mut path: Option<String> = None;
            for (k, v) in params {
                match k.as_str() {
                    "q" => query = Some(v),
                    "path" => path = Some(v),
                    _ => {}
                }
            }
            let query = query.filter(|q| !q.trim().is_empty()).ok_or(UriError::EmptyTarget)?;
            let path = path.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).map(PathBuf::from);
            if let Some(ref p) = path
                && !is_safe_local_uri_path(p)
            {
                return Err(UriError::InvalidChars);
            }
            Ok(UriAction::Search { query, path })
        }
        "accounts" => Ok(UriAction::OpenAccounts),
        "batch-rename" => Ok(UriAction::OpenBatchRename),
        "pinned" => {
            let mut id: Option<String> = None;
            for (k, v) in params {
                if k == "id" {
                    id = Some(v);
                }
            }
            let id = id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).ok_or(UriError::EmptyTarget)?;
            if !is_valid_pinned_id(&id) {
                return Err(UriError::InvalidChars);
            }
            Ok(UriAction::OpenPinned { id })
        }
        _ => Err(UriError::UnknownRoute),
    }
}

fn parse_query(query: &str) -> Result<Vec<(String, String)>, UriError> {
    let mut out = Vec::new();
    if query.is_empty() {
        return Ok(out);
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode_query_component(raw_k)?;
        let val = decode_query_component(raw_v)?;
        out.push((key, val));
    }
    Ok(out)
}

fn decode_query_component(raw: &str) -> Result<String, UriError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(UriError::InvalidChars);
                }
                let hi = hex_val(bytes[i + 1]).ok_or(UriError::InvalidChars)?;
                let lo = hex_val(bytes[i + 2]).ok_or(UriError::InvalidChars)?;
                let decoded = (hi << 4) | lo;
                if decoded == 0 {
                    return Err(UriError::InvalidChars);
                }
                out.push(decoded);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    let s = String::from_utf8(out).map_err(|_| UriError::InvalidChars)?;
    if s.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(UriError::InvalidChars);
    }
    Ok(s)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Raises/focuses the main window and executes a validated, strictly read-only [`UriAction`].
pub fn apply_action(s: &mut State, action: UriAction, tx: &mut Tx) {
    if let Some(win) = &s.main_win {
        win.open();
        win.wake();
    }

    let pane_count = s.settings.pane_layout.count().clamp(1, crate::layout::MAX_PANES);
    let resolve_pane = |requested: Option<usize>, active: usize| -> usize {
        requested
            .filter(|&p| p < pane_count)
            .unwrap_or(if active < pane_count { active } else { 0 })
    };

    match action {
        UriAction::OpenPath { path, pane, new_tab } => {
            crate::set_main_tab(s, MainTab::Explore);
            let p = resolve_pane(pane, s.active);
            s.active = p;
            if path.is_dir() {
                open_location(s, p, Location::Local(path), new_tab);
                tx.focus(crate::pane_key(p), true);
                return;
            }
            if path.exists()
                && let (Some(parent), Some(name)) = (path.parent().filter(|d| d.is_dir()), path.file_name())
            {
                let name = name.to_string_lossy().into_owned();
                open_location(s, p, Location::Local(parent.to_path_buf()), new_tab);
                s.panes[p].set_reveal(Some((name.clone(), name)));
                tx.focus(crate::pane_key(p), true);
                return;
            }
            crate::fail(s, tr!("cli.path_not_found", path = path.display()));
            s.notify_main();
        }
        UriAction::Search { query, path } => {
            crate::set_main_tab(s, MainTab::Explore);
            let p = resolve_pane(None, s.active);
            s.active = p;
            if let Some(target) = path {
                if target.is_dir() {
                    open_location(s, p, Location::Local(target), false);
                } else if target.exists()
                    && let Some(parent) = target.parent().filter(|d| d.is_dir())
                {
                    open_location(s, p, Location::Local(parent.to_path_buf()), false);
                } else {
                    crate::fail(s, tr!("cli.path_not_found", path = target.display()));
                    s.notify_main();
                    return;
                }
            } else if s.tabs[p].is_picker() || (!s.panes[p].loc.is_local() && s.panes[p].loc != Location::Computer) {
                open_location(s, p, Location::Computer, false);
            }
            s.search[p] = rune::TextEdit::new(query);
            crate::actions::search(s, p);
            tx.focus(crate::pane_key(p), true);
        }
        UriAction::OpenAccounts => {
            crate::set_main_tab(s, MainTab::Accounts);
        }
        UriAction::OpenBatchRename => {
            crate::set_main_tab(s, MainTab::Explore);
            let p = resolve_pane(None, s.active);
            s.active = p;
            let groups = crate::actions::selected_groups(s, p);
            if groups.len() > 1 {
                crate::fail(s, t!("actions.multi_folder_not_supported").into());
                s.notify_main();
                return;
            }
            let (parent_loc, items) = match groups.into_iter().next() {
                Some(pair) => pair,
                None => (s.panes[p].loc.clone(), s.panes[p].entries.clone()),
            };
            crate::actions::open_batch_rename_group(s, p, parent_loc, items);
            if s.batch_rename.is_none() {
                s.notify_main();
            }
        }
        UriAction::OpenPinned { id } => {
            crate::set_main_tab(s, MainTab::Explore);
            let p = resolve_pane(None, s.active);
            s.active = p;
            let Some(entry) = s.bookmarks.pinned_by_id(&id).cloned() else {
                crate::fail(s, t!("uri.folder_not_found").into());
                s.notify_main();
                return;
            };
            if let crate::tree_bookmarks::BookmarkLocation::Local { ref path } = entry.target {
                if !is_safe_local_uri_path(path) {
                    crate::fail(s, t!("uri.invalid_link").into());
                    s.notify_main();
                    return;
                }
                if !path.is_dir() {
                    crate::fail(s, t!("uri.folder_not_found").into());
                    s.notify_main();
                    return;
                }
            }
            if s.tabs[p].is_picker() {
                crate::tree::open_pinned_in_new_tab(s, p, &id, tx);
            } else {
                crate::actions::open_pinned(s, p, &id, tx);
            }
        }
    }
}

fn open_location(s: &mut State, p: usize, loc: Location, new_tab: bool) {
    if new_tab || s.tabs[p].is_picker() {
        crate::tabs::open_new_tab(s, p, loc);
    } else {
        crate::navigate(s, p, loc);
    }
}

/// Callback for [`rune::App::on_open_url`]: parses `url`, verifies target existence, and runs
/// [`apply_action`], or reports a localized non-fatal status error on invalid/missing URIs.
#[allow(dead_code)]
pub fn handle_open_url(s: &mut State, url: &str, tx: &mut Tx) {
    if s.is_placeholder {
        return;
    }
    match parse_uri(url) {
        Ok(UriAction::OpenPath { ref path, .. }) if !path.exists() => {
            if let Some(win) = &s.main_win {
                win.open();
                win.wake();
            }
            crate::set_main_tab(s, MainTab::Explore);
            crate::fail(s, t!("uri.folder_not_found").into());
            s.notify_main();
        }
        Ok(UriAction::Search { path: Some(ref path), .. }) if !path.exists() => {
            if let Some(win) = &s.main_win {
                win.open();
                win.wake();
            }
            crate::set_main_tab(s, MainTab::Explore);
            crate::fail(s, t!("uri.folder_not_found").into());
            s.notify_main();
        }
        Ok(action) => apply_action(s, action, tx),
        Err(_) => {
            crate::fail(s, t!("uri.invalid_link").into());
            s.notify_main();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_open_uris() {
        #[cfg(windows)]
        {
            assert_eq!(
                parse_uri("openexplorer://open?path=C%3A%5CUsers%5Cdemo%5CPhotos"),
                Ok(UriAction::OpenPath {
                    path: PathBuf::from(r"C:\Users\demo\Photos"),
                    pane: None,
                    new_tab: false,
                })
            );
            assert_eq!(
                parse_uri("OPENEXPLORER://open?path=C%3A%5CUsers%5Cana%5CRelat%C3%B3rio+2025.pdf&pane=1&new_tab=1"),
                Ok(UriAction::OpenPath {
                    path: PathBuf::from(r"C:\Users\ana\Relatório 2025.pdf"),
                    pane: Some(1),
                    new_tab: true,
                })
            );
            assert_eq!(
                parse_uri("openexplorer://open/?path=C%3A%5Ctmp%5Cdocs&pane=0&new_tab=true"),
                Ok(UriAction::OpenPath {
                    path: PathBuf::from(r"C:\tmp\docs"),
                    pane: Some(0),
                    new_tab: true,
                })
            );
        }
        #[cfg(not(windows))]
        {
            assert_eq!(
                parse_uri("OPENEXPLORER://open?path=%2Fhome%2Fana%2FRelat%C3%B3rio+2025.pdf&pane=1&new_tab=1"),
                Ok(UriAction::OpenPath {
                    path: PathBuf::from("/home/ana/Relatório 2025.pdf"),
                    pane: Some(1),
                    new_tab: true,
                })
            );
            assert_eq!(
                parse_uri("openexplorer://open/?path=%2Ftmp%2Fdocs&pane=0&new_tab=true"),
                Ok(UriAction::OpenPath {
                    path: PathBuf::from("/tmp/docs"),
                    pane: Some(0),
                    new_tab: true,
                })
            );
        }
    }

    #[test]
    fn parses_valid_search_uris() {
        #[cfg(windows)]
        assert_eq!(
            parse_uri("openexplorer://search?q=relat%C3%B3rio%20anual&path=C%3A%5Chome%5Cana"),
            Ok(UriAction::Search {
                query: "relatório anual".into(),
                path: Some(PathBuf::from(r"C:\home\ana")),
            })
        );
        #[cfg(not(windows))]
        assert_eq!(
            parse_uri("openexplorer://search?q=relat%C3%B3rio%20anual&path=%2Fhome%2Fana"),
            Ok(UriAction::Search {
                query: "relatório anual".into(),
                path: Some(PathBuf::from("/home/ana")),
            })
        );
        assert_eq!(
            parse_uri("openexplorer://search?q=invoice+2026"),
            Ok(UriAction::Search {
                query: "invoice 2026".into(),
                path: None,
            })
        );
    }

    #[test]
    fn rejects_unc_device_relative_and_traversal_paths() {
        for bad in [
            r"\\server\share",
            "//server/share",
            r"\\?\UNC\server\share",
            r"\\.\COM1",
            r"C:\tmp\NUL",
            r"C:\tmp\CON.txt",
            "relative/path",
            "..",
            "a/../b",
            r"C:\a\..\b",
        ] {
            assert!(!is_safe_local_uri_path(Path::new(bad)), "must reject {bad}");
            assert_eq!(
                parse_uri(&format!("openexplorer://open?path={bad}")),
                Err(UriError::InvalidChars),
                "open must reject {bad}"
            );
            assert_eq!(
                parse_uri(&format!("openexplorer://search?q=test&path={bad}")),
                Err(UriError::InvalidChars),
                "search must reject {bad}"
            );
        }
    }

    #[test]
    fn rejects_invalid_oversized_wrong_scheme_and_control_uris() {
        let too_long = format!("openexplorer://open?path={}", "a".repeat(MAX_URI_LEN));
        assert_eq!(parse_uri(&too_long), Err(UriError::TooLong));

        assert_eq!(parse_uri("http://example.com/open?path=/tmp"), Err(UriError::WrongScheme));
        assert_eq!(parse_uri("javascript:alert(1)"), Err(UriError::WrongScheme));
        assert_eq!(parse_uri("/tmp/not-a-uri"), Err(UriError::WrongScheme));

        assert_eq!(parse_uri("openexplorer://open?path=%2Ftmp%00evil"), Err(UriError::InvalidChars));
        assert_eq!(parse_uri("openexplorer://open?path=/tmp\nevil"), Err(UriError::InvalidChars));
        assert_eq!(parse_uri("openexplorer://open?path=%ZZ"), Err(UriError::InvalidChars));
        assert_eq!(parse_uri("openexplorer://open?path=%FF"), Err(UriError::InvalidChars));
        assert_eq!(parse_uri("openexplorer://open?path=%2Ftmp&pane=9"), Err(UriError::InvalidChars));

        assert_eq!(parse_uri("openexplorer://open"), Err(UriError::EmptyTarget));
        assert_eq!(parse_uri("openexplorer://open?path="), Err(UriError::EmptyTarget));
        assert_eq!(parse_uri("openexplorer://search?q=%20%20"), Err(UriError::EmptyTarget));

        assert_eq!(parse_uri("openexplorer://delete?path=%2Ftmp"), Err(UriError::UnknownRoute));
        assert_eq!(parse_uri("openexplorer://exec?cmd=calc"), Err(UriError::UnknownRoute));
        assert_eq!(parse_uri("openexplorer://"), Err(UriError::UnknownRoute));
    }

    #[test]
    fn detects_uri_arguments_case_insensitively() {
        assert!(is_uri_arg("openexplorer://open?path=/tmp"));
        assert!(is_uri_arg("OpenExplorer://search?q=test"));
        assert!(!is_uri_arg("https://example.com"));
        assert!(!is_uri_arg("openexplorer"));
        assert!(!is_uri_arg("á"));
    }

    #[test]
    fn applies_open_dir_and_reveal_file_read_only() {
        let root = std::env::temp_dir().join(format!("oe-uri-scheme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("folder");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();

        let mut s = crate::init();
        s.main_tab = MainTab::Accounts;
        let mut tx = Tx::default();

        handle_open_url(&mut s, &format!("openexplorer://open?path={}", sub.display()), &mut tx);
        assert_eq!(s.main_tab, MainTab::Explore);
        assert_eq!(s.panes[0].loc, Location::Local(sub.clone()));

        apply_action(
            &mut s,
            UriAction::OpenPath {
                path: file.clone(),
                pane: Some(0),
                new_tab: true,
            },
            &mut tx,
        );
        assert_eq!(s.tabs[0].items.len(), 2);
        assert_eq!(s.panes[0].loc, Location::Local(sub.clone()));
        assert_eq!(s.panes[0].reveal, Some(("note.txt".into(), "note.txt".into())));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn encodes_and_round_trips_safe_jump_list_uris() {
        assert_eq!(parse_uri(accounts_uri()), Ok(UriAction::OpenAccounts));
        assert_eq!(parse_uri(batch_rename_uri()), Ok(UriAction::OpenBatchRename));

        let path = crate::test_path("Users/Ana/Relatório 2026 & \"Quotes\" #1%");
        let uri = open_path_uri(&path).expect("safe path should encode");
        assert!(!uri.contains('"'));
        assert!(!uri.contains(' '));
        assert_eq!(
            parse_uri(&uri),
            Ok(UriAction::OpenPath {
                path,
                pane: None,
                new_tab: false,
            })
        );

        assert_eq!(open_path_uri(Path::new(r"\\server\share")), None);
        assert_eq!(open_path_uri(Path::new("//server/share")), None);
        assert_eq!(open_path_uri(Path::new("relative/dir")), None);
        assert_eq!(open_path_uri(Path::new(r"C:\tmp\..\secret")), None);
        #[cfg(windows)]
        {
            assert!(!is_safe_local_uri_path(Path::new(r"C:\tmp\file.txt:ads")));
            assert_eq!(open_path_uri(Path::new(r"C:\tmp\file.txt:ads")), None);
        }

        let pin = pinned_uri("pin-123_abc").expect("valid pinned id");
        assert_eq!(parse_uri(&pin), Ok(UriAction::OpenPinned { id: "pin-123_abc".into() }));
        for bad in ["", "../etc", "pin/1", "pin?x=1", "pin 1", "pin\"1", &"a".repeat(129)] {
            assert_eq!(pinned_uri(bad), None, "must reject pinned id {bad:?}");
        }
        assert_eq!(parse_uri("openexplorer://pinned"), Err(UriError::EmptyTarget));
        assert_eq!(parse_uri("openexplorer://pinned?id="), Err(UriError::EmptyTarget));
        assert_eq!(parse_uri("openexplorer://pinned?id=..%2Fetc"), Err(UriError::InvalidChars));
        assert_eq!(parse_uri("openexplorer://pinned?id=pin%2F1"), Err(UriError::InvalidChars));
        assert_eq!(parse_uri("openexplorer://pinned?id=pin%00x"), Err(UriError::InvalidChars));
    }

    #[test]
    fn applies_accounts_batch_rename_and_pinned_actions() {
        let root = std::env::temp_dir().join(format!("oe-uri-routes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let mut s = crate::init();
        let mut tx = Tx::default();

        handle_open_url(&mut s, accounts_uri(), &mut tx);
        assert_eq!(s.main_tab, MainTab::Accounts);

        // Non-editable pane (Computer) refuses Batch rename instead of opening it.
        s.panes[0].loc = Location::Computer;
        handle_open_url(&mut s, batch_rename_uri(), &mut tx);
        assert_eq!(s.main_tab, MainTab::Explore);
        assert!(s.batch_rename.is_none());

        // Editable local folder opens Batch rename targeting that folder.
        s.panes[0].loc = Location::Local(root.clone());
        s.panes[0].set_entries(Ok(vec![]));
        handle_open_url(&mut s, batch_rename_uri(), &mut tx);
        assert_eq!(s.main_tab, MainTab::Explore);
        assert_eq!(s.batch_rename.as_ref().map(|b| &b.loc), Some(&Location::Local(root.clone())));
        s.close_batch_rename();

        // Expanded subfolder selection uses the subfolder's parent_loc, not the pane root.
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let child_entry = crate::model::Entry {
            id: "a.txt".into(),
            name: "a.txt".into(),
            is_dir: false,
            size: Some(1),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        };
        let other_entry = crate::model::Entry { id: "b.txt".into(), name: "b.txt".into(), ..child_entry.clone() };
        let sub_loc = Location::Local(sub.clone());
        s.settings.expandable_folders = true;
        s.panes[0].view_mode = crate::model::ViewMode::Details;
        s.panes[0].expand.nodes.insert(
            "sub".into(),
            crate::expand::ChildState::Ready {
                loc: sub_loc.clone(),
                entries: vec![child_entry.clone(), other_entry],
                folder_time: None,
            },
        );
        s.panes[0].expand.expanded.insert("sub".into());
        s.panes[0].expand.rows = vec![crate::expand::VisibleRow::Item {
            key: "sub/a.txt".into(),
            parent_loc: sub_loc.clone(),
            entry: child_entry,
            depth: 1,
            expanded: false,
            loading: false,
            show_spinner: false,
            expandable: false,
            ancestor_keys: vec!["sub".into()],
        }];
        s.panes[0].selected = ["sub/a.txt".into()].into();
        handle_open_url(&mut s, batch_rename_uri(), &mut tx);
        let br = s.batch_rename.as_ref().expect("batch rename opened for expanded subfolder");
        assert_eq!(br.loc, sub_loc);
        assert_eq!(br.other_names, vec!["b.txt".to_string()]);
        s.close_batch_rename();
        s.panes[0].selected.clear();

        let crate::tree_bookmarks::PinOutcome::Pinned(pin_id) = s.bookmarks.pin(
            "Valid".into(),
            crate::tree_bookmarks::BookmarkLocation::Local { path: root.clone() },
            100,
        ) else {
            panic!("expected Pinned");
        };
        // Opening a pinned folder while on the `+` picker tab exits picker mode.
        s.tabs[0].active = None;
        assert!(s.tabs[0].is_picker());
        handle_open_url(&mut s, &pinned_uri(&pin_id).unwrap(), &mut tx);
        assert!(!s.tabs[0].is_picker());
        assert_eq!(s.panes[0].loc, Location::Local(root.clone()));

        // A pinned local bookmark pointing to an unsafe path (e.g. crafted tree_bookmarks.json)
        // must be rejected without navigating.
        let crate::tree_bookmarks::PinOutcome::Pinned(bad_id) = s.bookmarks.pin(
            "Evil".into(),
            crate::tree_bookmarks::BookmarkLocation::Local { path: PathBuf::from(r"\\evil\share") },
            101,
        ) else {
            panic!("expected Pinned");
        };
        handle_open_url(&mut s, &pinned_uri(&bad_id).unwrap(), &mut tx);
        assert_eq!(s.panes[0].loc, Location::Local(root.clone()));
        assert_eq!(s.status, t!("uri.invalid_link"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
