//! Multi-anchor scroll position capture and restoration across folder refreshes and tab switches.
//!
//! Captures up to [`ANCHOR_CAPTURE_LIMIT`] visible item anchors from the active virtual list
//! (`"rows"`, `"rows-grid"`, or `"rows-list-virt"`) plus a `[x, y]` scroll-offset fallback for
//! non-virtual horizontal `ViewMode::List` (`n <= LIST_HORIZ_MAX`). Every restored anchor key is
//! qualified with the target pane scope (`"pane-0/..."` / `"pane-1/..."`) so dual panes showing
//! the same folder never scroll each other.

use rune::{ScrollAnchor, Tx};

use crate::model::{Entry, Pane, ViewMode};
use crate::State;

/// Number of visible anchors captured per scroll snapshot so deleting or renaming the top visible
/// item still restores cleanly to the next surviving item.
pub const ANCHOR_CAPTURE_LIMIT: usize = 5;

/// Must match `ui::LIST_HORIZ_MAX`.
pub const LIST_HORIZ_MAX: usize = 2000;

/// Returns the child virtual-list element key for `pane`, or `None` when `pane` uses the
/// non-virtual horizontal `ViewMode::List` (`n <= LIST_HORIZ_MAX`).
pub fn active_list_key(pane: &Pane) -> Option<&'static str> {
    if pane.is_miller_split() {
        return None;
    }
    match pane.shown_mode() {
        ViewMode::Details => Some("rows"),
        ViewMode::Grid(_) | ViewMode::Cards(_) | ViewMode::Tiles => Some("rows-grid"),
        ViewMode::List if pane.entries.len() > LIST_HORIZ_MAX => Some("rows-list-virt"),
        ViewMode::List => None,
    }
}

/// Returns the contiguous keyed selector path for `Tx::read_anchors` on `pane_idx`, matching
/// `ui::view`'s element hierarchy (`viewport-{p}/table/...`).
pub fn scoped_list_key(pane: &Pane, pane_idx: usize) -> Option<String> {
    let child = active_list_key(pane)?;
    let vp = crate::ui::list_key(pane_idx);
    if pane.shown_mode() == ViewMode::Tiles {
        Some(format!("{vp}/table/drives-view/{child}"))
    } else {
        Some(format!("{vp}/table/{child}"))
    }
}

/// Qualifies `raw_key` with `scope` (`"{scope}/{raw_key}"`) unless empty or already scoped.
pub fn qualify_key(scope: &str, raw_key: &str) -> String {
    if scope.is_empty() {
        return raw_key.to_string();
    }
    let prefix = format!("{scope}/");
    if raw_key.starts_with(&prefix) {
        raw_key.to_string()
    } else {
        format!("{prefix}{raw_key}")
    }
}

/// Strips any leading pane/list scope prefix (`"pane-0/"` or `"viewport-0/table/rows/"`) from
/// `key`, preserving `"r:<id>"` even when `<id>` itself contains `'/'` (such as `Location::Found`
/// full-path IDs).
pub fn unqualify_key(key: &str) -> &str {
    if let Some(pos) = key.find("/r:") {
        return &key[pos + 1..];
    }
    if key.starts_with("r:") {
        return key;
    }
    match key.rsplit_once('/') {
        Some((_, rest)) => rest,
        None => key,
    }
}

/// Picks the first anchor in `anchors` whose entry still exists in `entries`, and returns it
/// qualified with `scope` for `Tx::scroll_to_anchor`.
pub fn resolve_best_anchor(
    anchors: &[ScrollAnchor],
    entries: &[Entry],
    scope: &str,
) -> Option<ScrollAnchor> {
    for anchor in anchors {
        let raw = unqualify_key(anchor.key());
        let id = raw.strip_prefix("r:").unwrap_or(raw);
        let exists = entries
            .iter()
            .any(|e| e.id == id || crate::row_key(&e.id) == raw);
        if exists {
            return Some(ScrollAnchor::new(qualify_key(scope, raw), anchor.local_offset()));
        }
    }
    None
}

/// Picks the first anchor in `anchors` whose key still exists in `pane` (including expanded
/// inline Details tree rows when present) and qualifies it with `scope`.
pub fn resolve_best_anchor_in_pane(
    anchors: &[ScrollAnchor],
    pane: &Pane,
    scope: &str,
) -> Option<ScrollAnchor> {
    if pane.shown_mode() == ViewMode::Details
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty()
    {
        for anchor in anchors {
            let raw = unqualify_key(anchor.key());
            let id = raw.strip_prefix("r:").unwrap_or(raw);
            let exists = pane
                .expand
                .rows
                .iter()
                .any(|r| r.key() == id || crate::row_key(r.key()) == raw);
            if exists {
                return Some(ScrollAnchor::new(qualify_key(scope, raw), anchor.local_offset()));
            }
        }
        return None;
    }
    resolve_best_anchor(anchors, &pane.entries, scope)
}

fn capture_for_pane(
    s: &mut State,
    pane: usize,
    tab_id: Option<u64>,
    sync_listing: bool,
    tx: &mut Tx,
) {
    let Some(p) = s.panes.get(pane) else { return };
    if let Some(list_key) = scoped_list_key(p, pane) {
        tx.read_anchors(list_key, ANCHOR_CAPTURE_LIMIT, move |s: &mut State, anchors, tx| {
            tx.live_only();
            if let Some(id) = tab_id {
                crate::tabs::store_anchors_for_tab(s, pane, id, anchors);
            } else if let Some(target) = s.panes.get_mut(pane) {
                target.scroll_anchors = anchors;
                if !target.scroll_anchors.is_empty() && target.reveal.is_none() {
                    target.pending_scroll_restore = true;
                }
            }
        });
    } else if let Some(id) = tab_id {
        crate::tabs::store_anchors_for_tab(s, pane, id, Vec::new());
    } else if let Some(target) = s.panes.get_mut(pane) {
        target.scroll_anchors.clear();
    }

    tx.read_scroll_offset(crate::ui::list_key(pane), move |s: &mut State, pos, tx| {
        if let Some(pos) = pos {
            if let Some(id) = tab_id {
                crate::tabs::store_fallback_xy_for_tab(s, pane, id, pos.offset);
            } else if let Some(target) = s.panes.get_mut(pane) {
                target.scroll_fallback_xy = [pos.offset[0].max(0.0), pos.offset[1].max(0.0)];
                if target.reveal.is_none() {
                    target.pending_scroll_restore = true;
                }
            }
        }
        let should_restore = sync_listing
            && s.panes.get(pane).is_some_and(|p| {
                !p.loading
                    && p.pending_scroll_restore
                    && tab_id.is_none_or(|id| crate::tabs::active_tab_id(s, pane) == Some(id))
            });
        if !(should_restore && restore_if_pending(s, pane, tx)) {
            tx.live_only();
        }
    });
}

/// Captures visible anchors and fallback scroll offset for the active tab of `pane` prior to a
/// folder refresh. When `sync_listing` is `true` and the refresh updated `pane` synchronously
/// (`!pane.loading`), the callback immediately restores anchors against the refreshed entries.
pub fn capture_for_refresh_with_sync(
    s: &mut State,
    pane: usize,
    sync_listing: bool,
    tx: &mut Tx,
) {
    if let Some(p) = s.panes.get_mut(pane)
        && p.reveal.is_some()
    {
        p.pending_scroll_restore = false;
        return;
    }
    let tab_id = crate::tabs::active_tab_id(s, pane);
    capture_for_pane(s, pane, tab_id, sync_listing, tx);
}

/// Captures visible anchors and fallback scroll offset for the active tab of `pane` prior to a
/// folder refresh (auto-restoring inside the callback when the refresh completes synchronously).
pub fn capture_for_refresh(s: &mut State, pane: usize, tx: &mut Tx) {
    capture_for_refresh_with_sync(s, pane, true, tx);
}

/// Captures visible anchors and fallback scroll offset for outgoing `tab_id` on `pane` before
/// `tabs::stash_active` swaps it out.
pub fn capture_for_tab_switch(s: &mut State, pane: usize, tab_id: u64, tx: &mut Tx) {
    capture_for_pane(s, pane, Some(tab_id), false, tx);
}

/// Restores a pending scroll position on `pane` using the best surviving anchor (or fallback
/// offset). Returns `true` if a scroll request was queued.
pub fn restore_if_pending(s: &mut State, pane: usize, tx: &mut Tx) -> bool {
    let more = s.panes.get(pane).is_some_and(|p| p.loading);
    restore_on_listing(s, pane, false, more, tx)
}

/// Snapshot of the first visible surviving item before an in-place `pane.entries` edit.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncAnchor {
    scroll_x: f32,
    scroll_y: f32,
    per_line: usize,
    step_y: f32,
    id: String,
    old_line: usize,
}

/// Captures the first visible surviving entry synchronously from `s.views[p]` before an in-place
/// mutation of `s.panes[p].entries`.
pub fn capture_sync(s: &State, p: usize, survives: impl Fn(&str) -> bool) -> Option<SyncAnchor> {
    let pane = s.panes.get(p)?;
    if pane.reveal.is_some()
        || s.pending_reveals.iter().any(|r| r.pane == p && r.loc == pane.loc)
    {
        return None;
    }
    if pane.is_miller_split()
        || (pane.shown_mode() == ViewMode::Details && pane.expand.has_expanded())
    {
        return None;
    }
    let scroll = s.views.get(p)?.scroll.get();
    if scroll.y <= 0.0 || pane.entries.is_empty() {
        return None;
    }
    let (per_line, origin_y, step_y) = match pane.shown_mode() {
        ViewMode::Details => (1, 0.0, s.zoom[p].row_height()),
        ViewMode::Grid(_) | ViewMode::Cards(_) => {
            let flow = s.views[p].flow.get();
            if !flow.rows || flow.step[1] <= 0.0 {
                return None;
            }
            (flow.per_line.max(1), flow.origin[1], flow.step[1])
        }
        ViewMode::List if pane.entries.len() > LIST_HORIZ_MAX => {
            let flow = s.views[p].flow.get();
            if !flow.rows || flow.step[1] <= 0.0 {
                return None;
            }
            (flow.per_line.max(1), flow.origin[1], flow.step[1])
        }
        _ => return None,
    };
    if step_y <= 0.0 {
        return None;
    }
    let first_line = ((scroll.y - origin_y).max(0.0) / step_y).floor() as usize;
    let start_idx = first_line.saturating_mul(per_line).min(pane.entries.len());
    let (offset, entry) = pane.entries[start_idx..].iter().enumerate().find(|(_, e)| survives(&e.id))?;
    Some(SyncAnchor {
        scroll_x: scroll.x,
        scroll_y: scroll.y,
        per_line,
        step_y,
        id: entry.id.clone(),
        old_line: (start_idx + offset) / per_line,
    })
}

/// Adjusts `s.views[p].scroll` and emits `tx.scroll_to_instant` so `anchor.id` stays at its
/// previous viewport Y offset after an in-place mutation of `s.panes[p].entries`.
pub fn restore_sync(s: &mut State, p: usize, anchor: SyncAnchor, tx: &mut Tx) -> bool {
    let Some(pane) = s.panes.get(p) else {
        return false;
    };
    // Crossing downward out of virtual List mode switches to horizontal columns where `new_y` is meaningless.
    if pane.shown_mode() == ViewMode::List && pane.entries.len() <= LIST_HORIZ_MAX {
        return false;
    }
    let Some(new_idx) = pane.entries.iter().position(|e| e.id == anchor.id) else {
        return false;
    };
    let new_line = new_idx / anchor.per_line.max(1);
    if new_line == anchor.old_line {
        return false;
    }
    let delta = (new_line as isize - anchor.old_line as isize) as f32 * anchor.step_y;
    let new_y = (anchor.scroll_y + delta).max(0.0);
    let mut cur = s.views[p].scroll.get();
    cur.y = new_y;
    s.views[p].scroll.set(cur);
    tx.scroll_to_instant(crate::ui::list_key(p), anchor.scroll_x, new_y);
    true
}

/// Restores a pending scroll position on `pane` during `Msg::Listed` / `Msg::Unchanged`.
///
/// `Part::Cached` (`is_cached == true`) applies the best match for the cached listing while keeping
/// `pending_scroll_restore = true` so the live listing still restores accurately once it arrives.
pub fn restore_on_listing(
    s: &mut State,
    pane: usize,
    is_cached: bool,
    more: bool,
    tx: &mut Tx,
) -> bool {
    let Some(p) = s.panes.get_mut(pane) else { return false };
    if !p.pending_scroll_restore {
        return false;
    }
    if p.reveal.is_some() {
        p.pending_scroll_restore = false;
        return false;
    }
    if p.entries.is_empty() && (is_cached || more || p.loading) {
        return false;
    }

    let scope = scoped_list_key(p, pane).unwrap_or_else(|| crate::pane_key(pane));
    let mut restored = false;
    if let Some(anchor) = resolve_best_anchor_in_pane(&p.scroll_anchors, p, &scope) {
        tx.scroll_to_anchor(anchor);
        restored = true;
    } else if (!is_cached && !more) || p.scroll_anchors.is_empty() {
        let [x, y] = p.scroll_fallback_xy;
        tx.scroll_to_instant(crate::ui::list_key(pane), x, y);
        restored = true;
    }

    if !is_cached && !more {
        p.pending_scroll_restore = false;
    }
    restored
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Location, SortCol};

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            name: id.into(),
            is_dir: false,
            size: Some(128),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    #[test]
    fn active_list_key_maps_every_view_mode() {
        let mut pane = Pane::new(Location::Mock(Vec::new()));
        pane.view_mode = ViewMode::Details;
        assert_eq!(active_list_key(&pane), Some("rows"));
        assert_eq!(
            scoped_list_key(&pane, 1).as_deref(),
            Some("viewport-1/table/rows")
        );

        pane.view_mode = ViewMode::Grid(2);
        assert_eq!(active_list_key(&pane), Some("rows-grid"));

        pane.view_mode = ViewMode::Cards(1);
        assert_eq!(active_list_key(&pane), Some("rows-grid"));

        pane.loc = Location::Computer;
        assert_eq!(active_list_key(&pane), Some("rows-grid"));
        assert_eq!(
            scoped_list_key(&pane, 0).as_deref(),
            Some("viewport-0/table/drives-view/rows-grid")
        );

        pane.loc = Location::Mock(Vec::new());
        pane.view_mode = ViewMode::List;
        pane.entries = (0..10).map(|i| entry(&format!("f{i}"))).collect();
        assert_eq!(active_list_key(&pane), None);
        assert_eq!(scoped_list_key(&pane, 0), None);

        pane.entries = (0..=LIST_HORIZ_MAX).map(|i| entry(&format!("f{i}"))).collect();
        assert_eq!(active_list_key(&pane), Some("rows-list-virt"));
        assert_eq!(
            scoped_list_key(&pane, 0).as_deref(),
            Some("viewport-0/table/rows-list-virt")
        );
    }

    #[test]
    fn qualify_and_unqualify_isolate_panes_and_preserve_path_ids() {
        assert_eq!(qualify_key("pane-0", "r:item"), "pane-0/r:item");
        assert_eq!(qualify_key("pane-0", "pane-0/r:item"), "pane-0/r:item");
        assert_eq!(qualify_key("pane-1", "r:/dir/sub/file.txt"), "pane-1/r:/dir/sub/file.txt");

        assert_eq!(unqualify_key("pane-0/r:item"), "r:item");
        assert_eq!(unqualify_key("pane-1/r:/dir/sub/file.txt"), "r:/dir/sub/file.txt");
        assert_eq!(unqualify_key("r:/dir/sub/file.txt"), "r:/dir/sub/file.txt");
        assert_eq!(unqualify_key("pane-1/row-5"), "row-5");
    }

    #[test]
    fn resolve_best_anchor_falls_back_when_top_items_deleted_or_renamed() {
        let anchors = vec![
            ScrollAnchor::new("r:item-1", 12.0),
            ScrollAnchor::new("r:item-2", -10.0),
            ScrollAnchor::new("r:item-3", -32.0),
        ];

        // Top item deleted: resolves to item-2 qualified for pane-1.
        let entries_after_delete = vec![entry("item-0"), entry("item-2"), entry("item-3")];
        assert_eq!(
            resolve_best_anchor(&anchors, &entries_after_delete, "pane-1"),
            Some(ScrollAnchor::new("pane-1/r:item-2", -10.0))
        );

        // Both item-1 and item-2 deleted/renamed: falls back to item-3.
        let entries_after_two = vec![entry("item-0"), entry("item-2-renamed"), entry("item-3")];
        assert_eq!(
            resolve_best_anchor(&anchors, &entries_after_two, "pane-0"),
            Some(ScrollAnchor::new("pane-0/r:item-3", -32.0))
        );

        // None survive: returns None so caller uses scroll_fallback_xy.
        let empty: Vec<Entry> = vec![entry("other")];
        assert_eq!(resolve_best_anchor(&anchors, &empty, "pane-0"), None);
    }

    #[test]
    fn dual_pane_same_folder_scopes_anchors_independently() {
        let entries = vec![entry("alpha"), entry("beta"), entry("gamma")];
        let anchors_p0 = vec![ScrollAnchor::new("r:alpha", 4.0)];
        let anchors_p1 = vec![ScrollAnchor::new("r:gamma", 8.0)];

        let a0 = resolve_best_anchor(&anchors_p0, &entries, "pane-0").unwrap();
        let a1 = resolve_best_anchor(&anchors_p1, &entries, "pane-1").unwrap();
        assert_eq!(a0.key(), "pane-0/r:alpha");
        assert_eq!(a1.key(), "pane-1/r:gamma");
        assert_ne!(a0.key(), a1.key());
    }

    #[test]
    fn part_cached_preserves_pending_scroll_restore_until_live_page_settles() {
        let mut s = crate::State::placeholder();
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].entries = vec![entry("a"), entry("b"), entry("c")];
        s.panes[0].scroll_anchors = vec![ScrollAnchor::new("r:b", 5.0)];
        s.panes[0].scroll_fallback_xy = [0.0, 22.0];
        s.panes[0].pending_scroll_restore = true;
        s.panes[0].sort = (SortCol::Name, true);

        let mut tx = Tx::default();
        // Part::Cached restores cached position, but MUST keep pending_scroll_restore = true.
        assert!(restore_on_listing(&mut s, 0, true, true, &mut tx));
        assert!(s.panes[0].pending_scroll_restore);

        // Streaming page (more: true) also preserves pending_scroll_restore.
        assert!(restore_on_listing(&mut s, 0, false, true, &mut tx));
        assert!(s.panes[0].pending_scroll_restore);

        // Final live page (is_cached: false, more: false) clears pending_scroll_restore.
        assert!(restore_on_listing(&mut s, 0, false, false, &mut tx));
        assert!(!s.panes[0].pending_scroll_restore);
    }

    #[test]
    fn runtime_captures_multiple_anchors_and_restores_across_top_deletion_in_dual_panes() {
        use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

        struct DualState {
            panes: [Vec<String>; 2],
            version: [u64; 2],
            saved: [Vec<ScrollAnchor>; 2],
        }

        fn dual_view(st: &DualState, _: &mut Cx<DualState>) -> El {
            let pane_el = |p: usize| {
                let entries = &st.panes[p];
                col()
                    .key(format!("pane-{p}"))
                    .size(200.0, 200.0)
                    .child(
                        col()
                            .key(format!("viewport-{p}"))
                            .size(200.0, 200.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(
                                col().key("table").w_full().child(
                                    col()
                                        .key("rows")
                                        .w_full()
                                        .growth(GrowthSpec::default())
                                        .virtual_rows_version(st.version[p])
                                        .virtual_rows(
                                            entries.len(),
                                            80.0,
                                            move |s: &DualState, i| format!("r:{}", s.panes[p][i]).into(),
                                            |_, _| el().w_full().h(80.0),
                                        ),
                                ),
                            ),
                    )
            };
            row().size(400.0, 200.0).child(pane_el(0)).child(pane_el(1))
        }

        let items: Vec<String> = (0..25).map(|i| format!("f{i:02}")).collect();
        let st = DualState {
            panes: [items.clone(), items],
            version: [1, 1],
            saved: [Vec::new(), Vec::new()],
        };
        let mut rt = Runtime::new(st, dual_view, (400.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);

        // Scroll pane 0 to 100 (f01 @ -20, f02 @ +60) and pane 1 to 820 (f10 @ -20, f11 @ +60, f12 @ +140).
        rt.update(|_, tx| {
            tx.scroll_to_instant("viewport-0", 0.0, 100.0);
            tx.scroll_to_instant("viewport-1", 0.0, 820.0);
        });
        rt.frame(0.0);

        rt.update(|_, tx| {
            tx.read_anchors("viewport-0/table/rows", ANCHOR_CAPTURE_LIMIT, |s: &mut DualState, a, tx| {
                tx.live_only();
                s.saved[0] = a;
            });
            tx.read_anchors("viewport-1/table/rows", ANCHOR_CAPTURE_LIMIT, |s: &mut DualState, a, tx| {
                tx.live_only();
                s.saved[1] = a;
            });
        });

        assert_eq!(rt.state.saved[0][0].key(), "r:f01");
        assert_eq!(rt.state.saved[1][0].key(), "r:f10");
        assert_eq!(rt.state.saved[1][1].key(), "r:f11");

        // Delete f10 from pane 1 only, reset pane 1 scroll to 0, then restore using resolve_best_anchor.
        rt.update(|s, tx| {
            s.panes[1].remove(10);
            s.version[1] += 1;
            tx.instant();
            tx.scroll_to_instant("viewport-1", 0.0, 0.0);
        });
        rt.frame(0.0);

        let entries_p1: Vec<Entry> = rt.state.panes[1].iter().map(|id| entry(id)).collect();
        let best = resolve_best_anchor(&rt.state.saved[1], &entries_p1, "viewport-1/table/rows")
            .expect("surviving anchor");
        assert_eq!(best.key(), "viewport-1/table/rows/r:f11");

        rt.update(move |_, tx| {
            tx.scroll_to_anchor(best);
        });
        rt.frame(0.0);

        // Pane 0 stayed untouched at f01, while pane 1 landed on f11 at +60.0 (offset 740).
        let (p0_rect, _) = rt.presented("viewport-0/table/rows/r:f01").expect("pane-0 f01");
        let (p1_rect, _) = rt.presented("viewport-1/table/rows/r:f11").expect("pane-1 f11");
        assert!((p0_rect[1] - (-20.0)).abs() < 1e-3, "pane 0 moved unexpectedly: {p0_rect:?}");
        assert!((p1_rect[1] - 60.0).abs() < 1e-3, "expected pane 1 f11 at +60.0, got {p1_rect:?}");
    }

    #[test]
    fn synchronous_local_refresh_restores_anchor_when_top_item_is_deleted_on_disk() {
        use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

        let dir = std::env::temp_dir().join(format!(
            "oe-scroll-sync-refresh-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..25 {
            std::fs::write(dir.join(format!("item_{i:02}.txt")), b"x").unwrap();
        }

        fn local_view(s: &State, _: &mut Cx<State>) -> El {
            let entries = &s.panes[0].entries;
            col()
                .key("pane-0")
                .size(200.0, 200.0)
                .child(
                    col()
                        .key("viewport-0")
                        .size(200.0, 200.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            col().key("table").w_full().child(
                                col()
                                    .key("rows")
                                    .w_full()
                                    .growth(GrowthSpec::default())
                                    .virtual_rows_version(s.panes[0].version)
                                    .virtual_rows(
                                        entries.len(),
                                        80.0,
                                        |s: &State, i| format!("r:{}", s.panes[0].entries[i].id).into(),
                                        |_, _| el().w_full().h(80.0),
                                    ),
                            ),
                        ),
                )
        }

        let mut s = State::placeholder();
        s.panes[0] = Pane::new(Location::Local(dir.clone()));
        s.panes[0].load_now(&s.mock, true);
        assert_eq!(s.panes[0].entries.len(), 25);

        let mut rt = Runtime::new(s, local_view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);

        // Scroll to 820: item_10 at -20, item_11 at +60, item_12 at +140.
        rt.update(|_, tx| tx.scroll_to_instant("viewport-0", 0.0, 820.0));
        rt.frame(0.0);
        let (r10, _) = rt.presented("viewport-0/table/rows/r:item_10.txt").expect("item_10 visible");
        assert!((r10[1] - (-20.0)).abs() < 1e-3);

        // Delete item_10.txt from disk and simulate synchronous F5 / Ctrl+R refresh:
        // capture_for_refresh + synchronous load_now + instant scroll reset (as if list shrunk/reset).
        std::fs::remove_file(dir.join("item_10.txt")).unwrap();
        rt.update(|s, tx| {
            capture_for_refresh(s, 0, tx);
            s.panes[0].load_now(&s.mock, true);
            assert!(!s.panes[0].loading);
            tx.instant();
            tx.scroll_to_instant("viewport-0", 0.0, 0.0);
        });
        rt.frame(0.0);

        let (r11, _) = rt
            .presented("viewport-0/table/rows/r:item_11.txt")
            .expect("item_11 visible after synchronous local refresh restore");
        assert!(
            (r11[1] - 60.0).abs() < 1e-3,
            "expected item_11.txt anchored at +60.0 after item_10 deletion, got {r11:?}"
        );
        assert!(!rt.state.panes[0].pending_scroll_restore);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_anchor_keeps_viewport_steady_when_items_are_removed_or_inserted_above() {
        let mut s = crate::init();
        s.cache = crate::cache::Cache::memory_only();
        let loc = Location::Drive {
            email: "t@t".into(),
            space: crate::model::Space::MyDrive,
            path: vec![("src".into(), "Animes".into())],
        };
        s.panes[0] = Pane::new(loc.clone());
        s.panes[0].view_mode = ViewMode::Details;
        s.panes[0].sort = (SortCol::Name, true);
        let items: Vec<Entry> = (0..100)
            .map(|i| Entry { name: format!("ep_{i:03}.mkv"), ..entry(&format!("id_{i:03}")) })
            .collect();
        s.cache.put(crate::cache::key(&loc).unwrap(), std::sync::Arc::new(items.clone()), None);
        s.panes[0].set_entries(Ok(items));

        let mut rt = rune::Runtime::new(s, crate::ui::view, (1280.0, 800.0), rune::Env::new(false, 1.0));
        let row_h = rt.state.zoom[0].row_height();
        let start_y = 50.0 * row_h;
        rt.update(|_, tx| {
            tx.scroll_to_instant(crate::ui::list_key(0), 0.0, start_y);
        });
        rt.frame(0.0);
        let vp_top = rt.presented(&crate::ui::list_key(0)).expect("viewport presented").0[1];
        let y_of = |rt: &rune::Runtime<State>, id: &str| {
            rt.presented(&format!("viewport-0/table/rows/r:{id}"))
                .unwrap_or_else(|| panic!("row {id} not presented"))
                .0[1]
                - vp_top
        };
        let ep50_before = y_of(&rt, "id_050");

        // Remove 10 items above via Msg::LeftMany / pane::remove_many -> ep_050 stays at exact same Y
        // and cache drops the removed IDs.
        let lefts: Vec<(Location, String)> = (0..10).map(|i| (loc.clone(), format!("id_{i:03}"))).collect();
        rt.update(|s, tx| {
            crate::pane::remove_many(s, lefts, tx);
        });
        rt.frame(0.0);
        assert!(
            (y_of(&rt, "id_050") - ep50_before).abs() < 1e-2,
            "ep_050 jumped after remove_many: before={ep50_before}, after={}",
            y_of(&rt, "id_050")
        );
        let cached = rt.state.cache.get(&crate::cache::key(&loc).unwrap()).unwrap();
        assert_eq!(cached.entries.len(), 90);
        assert!(!cached.entries.iter().any(|e| e.id == "id_000"));

        // Insert 3 items that sort before ep_050.mkv -> ep_050 stays at exact same Y.
        rt.update(|s, tx| {
            for i in 0..3 {
                let new_item = Entry { name: format!("a_new_{i}.mkv"), ..entry(&format!("new_{i}")) };
                crate::pane::placed(
                    s,
                    crate::actions::Placed { left: None, arrived: Some((loc.clone(), new_item)) },
                    tx,
                );
            }
        });
        rt.frame(0.0);
        assert!(
            (y_of(&rt, "id_050") - ep50_before).abs() < 1e-2,
            "ep_050 jumped after placed inserts: before={ep50_before}, after={}",
            y_of(&rt, "id_050")
        );

        // In-place rename of the top visible item (same id, sorts to end) must anchor on its
        // neighbor (id_051) instead of chasing the renamed item to the bottom.
        let first_visible = rt.state.panes[0]
            .entries
            .iter()
            .filter_map(|e| {
                let y = rt.presented(&format!("viewport-0/table/rows/r:{}", e.id))?.0[1] - vp_top;
                (y >= 0.0 && y < row_h).then(|| (e.id.clone(), y))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("visible top row")
            .0;
        let top_idx = rt.state.panes[0].entries.iter().position(|e| e.id == first_visible).unwrap();
        let neighbor_id = rt.state.panes[0].entries[top_idx + 1].id.clone();
        let neighbor_before = y_of(&rt, &neighbor_id);
        let scroll_before = rt.state.views[0].scroll.get().y;
        rt.update(|s, tx| {
            let renamed = Entry { name: "zzz_renamed.mkv".into(), ..entry(&first_visible) };
            crate::pane::placed(
                s,
                crate::actions::Placed { left: None, arrived: Some((loc.clone(), renamed)) },
                tx,
            );
        });
        rt.frame(0.0);
        assert!(
            (y_of(&rt, &neighbor_id) - neighbor_before).abs() < 1e-2,
            "neighbor jumped on in-place rename: before={neighbor_before}, after={}",
            y_of(&rt, &neighbor_id)
        );
        assert!((rt.state.views[0].scroll.get().y - (scroll_before - row_h)).abs() < 1e-2);
    }

    #[test]
    fn reveal_cancels_scroll_anchor_capture_and_restore() {
        let mut s = crate::State::placeholder();
        s.panes[0] = Pane::new(Location::Mock(Vec::new()));
        s.panes[0].entries = vec![entry("a"), entry("b"), entry("c")];
        s.panes[0].scroll_anchors = vec![ScrollAnchor::new("r:b", 5.0)];
        s.panes[0].scroll_fallback_xy = [0.0, 22.0];
        s.panes[0].pending_scroll_restore = true;

        s.panes[0].set_reveal(Some(("c".into(), "c".into())));
        assert!(!s.panes[0].pending_scroll_restore);

        let mut tx = Tx::default();
        s.panes[0].pending_scroll_restore = true;
        capture_for_refresh_with_sync(&mut s, 0, true, &mut tx);
        assert!(!s.panes[0].pending_scroll_restore);

        s.panes[0].pending_scroll_restore = true;
        assert!(!restore_on_listing(&mut s, 0, false, false, &mut tx));
        assert!(!s.panes[0].pending_scroll_restore);
    }
}
