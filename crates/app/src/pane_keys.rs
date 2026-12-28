//! Pane keyboard shortcuts, tab/window key capture, and keyboard reveal/menu helpers.

use rune::{Key, KeyEvent, Mods, Tx};

use crate::layout::PICKER_PANE;
use crate::model::Location;
use crate::{
    MainTab, State, actions, cancel_picker_with_scroll, click, close_active_tab_with_scroll,
    compare, go_back, go_forward, go_up, keyboard, lasso, model, new_tab_with_scroll,
    open_new_window, pane_key, preview, refresh_with_scroll, rename_focused, row_key,
    select_tab_with_scroll, set_view_mode, step_tab_with_scroll, tabs, ui, undo,
};

pub(crate) fn handle_pane_tab(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !matches!(ev.key, Key::Tab) || ev.mods.ctrl || ev.mods.cmd || ev.mods.alt {
        return false;
    }
    match keyboard::pane_tab_action(s, p, ev.mods.shift, tx.focused()) {
        keyboard::TabAction::Yield => false,
        keyboard::TabAction::Focus(target) => {
            if let Some(next_p) = target.strip_prefix("pane-").and_then(|n| n.parse::<usize>().ok()) {
                s.active = next_p;
            }
            tx.focus(target, true);
            true
        }
    }
}


/// The digit 1 to 9 a Ctrl (Cmd) chord's key sits on in the keyboard's top row, wherever the
/// layout and Shift move its character (Ctrl+Shift+6 types no "6", AZERTY's 1 key types "&"):
/// its place, or for a key with no place (a script's) the digit itself.
pub(crate) fn digit_key(ev: &KeyEvent, tx: &Tx) -> Option<usize> {
    use rune::PhysicalKeyCode as K;
    let Key::Command(c) = ev.key else { return None };
    let n = match tx.physical_key() {
        None => c.to_digit(10)? as usize,
        Some(code) => [K::Digit1, K::Digit2, K::Digit3, K::Digit4, K::Digit5, K::Digit6, K::Digit7, K::Digit8, K::Digit9].iter().position(|&d| d == code)? + 1,
    };
    (1..=9).contains(&n).then_some(n)
}

/// The main window's own keys, before whatever has the focus (a text field, the tree, a
/// button) takes them, as Explorer's and browsers' work wherever the focus is: the tabs' and
/// windows' (`tab_keys`) and the pane's own that Explorer takes anywhere in its window
/// (`pane_keys_anywhere`), while Explorar shows with nothing over it. They go to the pane the
/// focus is in (its tree, its tabs, its bars), else the active one (a toolbar button, nothing).
pub(crate) fn main_key_capture(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if !s.is_placeholder && s.licenses.is_none() && !s.quit_asked && s.compare.is_some() {
        return compare::key(s, ev, tx);
    }
    // A menu or a question showing acts on the pane under it: its keys come first.
    let covered = s.dialog.is_some() || s.compare.is_some() || s.preview.is_some() || s.licenses.is_some() || s.quit_asked
        || s.menu.is_some() || s.tree_menu.is_some() || s.sidebar_section_menu.is_some() || s.address_menu.is_some() || s.address_field_menu.is_some()
        || s.popup.is_some() || s.transfer_menu.is_some() || s.more_menu_open || s.tab_menu.is_some()
        // A tab's name being typed keeps every key.
        || s.tab_rename.is_some();
    if s.is_placeholder || s.main_tab != MainTab::Explore || s.active == PICKER_PANE || covered {
        return false;
    }
    let p = (0..s.settings.pane_layout.count()).find(|&q| tx.focus_within(&format!("pane-wrap-{q}"))).unwrap_or(s.active);
    let text = tx.text_focused();
    tab_keys(s, p, ev, tx) || pane_keys_anywhere(s, p, ev, tx, text)
}

/// The pane's keys that work wherever the focus is, as in Explorer: new tab (Ctrl+T), close it
/// (Ctrl+W), reload (F5, Ctrl+R), the search box (Ctrl+F, Ctrl+E, F3), the address (Ctrl+L, F4,
/// Alt+D) and Back, Forward and Up (Alt+arrows). They go to `key()`, as from inside the pane.
/// A focused text field (`text`) keeps what it types or moves with: Alt+D and Option+arrows on
/// macOS, Ctrl+Alt (AltGr) chords, the address's own half-typed text, and every key while a name
/// is typed in place.
pub(crate) fn pane_keys_anywhere(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx, text: bool) -> bool {
    let m = ev.mods;
    if ev.key == Key::Function(6) && !m.ctrl && !m.cmd && !m.alt {
        return keyboard::switch_pane_f6(s, p, m.shift, tx);
    }
    let chord = |c: char| ev.is_command(c) && !m.alt;
    // F3, F4 and F5 alone: Alt+F4 closes the window.
    let plain = !(m.alt || m.cmd || m.ctrl || m.shift);
    let ours = match &ev.key {
        _ if chord('t') || chord('w') || chord('r') || chord('f') || chord('e') => true,
        Key::Function(3 | 5) => plain,
        // The address field takes them for itself: they'd put back the folder's own address.
        _ if chord('l') => s.address[p].is_none(),
        Key::Function(4) => plain && s.address[p].is_none(),
        Key::Text(t) if m.alt && !m.cmd && !m.ctrl && t.eq_ignore_ascii_case("d") => !text,
        Key::Left | Key::Right | Key::Up if m.alt && !m.cmd && !m.ctrl && !m.shift => !text,
        _ => false,
    };
    if !ours || (text && s.renaming.is_some()) {
        return false;
    }
    // A name being typed in place is kept, as a click elsewhere keeps it; one that can't be
    // taken keeps the field, and the key does nothing.
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return true;
        }
    }
    key(s, p, ev, tx)
}

/// The tabs' and windows' keys, as in Explorer and browsers: Ctrl+Tab and Ctrl+Shift+Tab step
/// through pane `p`'s tabs, Ctrl+1 to Ctrl+9 go to that tab, Ctrl+N opens another window on its
/// folder. Ctrl+Tab is the Control key on macOS too (Cmd+Tab is the system's).
pub(crate) fn tab_keys(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Ctrl+Shift+N is New folder. One window for a key held down, not one per repeat.
    if ev.is_command('n') && !ev.mods.shift && !ev.mods.alt {
        if !tx.key_repeat() {
            open_new_window(s, p);
        }
        return true;
    }
    let step = (ev.key == Key::Tab && ev.mods.ctrl && !ev.mods.alt).then_some(if ev.mods.shift { -1 } else { 1 });
    let pick = (ev.mods.cmd && !ev.mods.shift && !ev.mods.alt).then(|| digit_key(ev, tx)).flatten();
    if step.is_none() && pick.is_none() {
        return false;
    }
    // A name being typed in place is kept, as a click elsewhere keeps it; one that can't be
    // taken keeps the field, and the tab stays.
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return true;
        }
    }
    match (step, pick) {
        (Some(by), _) => step_tab_with_scroll(s, p, by, tx),
        (_, Some(n)) => select_tab_with_scroll(s, p, n - 1, tx),
        _ => {}
    }
    true
}

/// Ctrl+Shift+1 to Ctrl+Shift+9's view, as Explorer numbers them: 1 extra large icons, 2 large,
/// 3 medium, 5 list, 6 details. Small icons (4), tiles (7) and content (8) aren't views here.
fn view_of_digit(n: usize) -> Option<model::ViewMode> {
    use model::ViewMode as V;
    Some(match n {
        1 => V::Grid(4),
        2 => V::Grid(2),
        3 => V::Grid(0),
        5 => V::List,
        6 => V::Details,
        _ => return None,
    })
}


pub(crate) fn key(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // F2 renames a tab only right after a press on it: any other key (an arrow to a file, say)
    // gives F2 back to the files.
    if !matches!(ev.key, Key::Function(2)) {
        s.tab_armed = None;
    }
    // Procurar pasta's pane has no tabs to open or close.
    if p == PICKER_PANE && (ev.is_command('t') || ev.is_command('w')) {
        return true;
    }
    // One tab for a key held down, not one per repeat.
    if ev.is_command('t') && ev.mods.shift {
        if !tx.key_repeat() {
            tabs::reopen_closed(s, p);
        }
        return true;
    }
    if ev.is_command('t') {
        new_tab_with_scroll(s, p, tx);
        return true;
    }
    if ev.is_command('w') && !s.tabs[p].is_picker() {
        close_active_tab_with_scroll(s, p, tx);
        return true;
    }
    if s.tabs[p].is_picker() {
        if matches!(ev.key, Key::Escape) {
            if s.tabs[p].picker.filter_open {
                s.tabs[p].picker.filter_open = false;
            } else {
                cancel_picker_with_scroll(s, p, tx);
            }
            return true;
        }
        return false;
    }
    // Keys belong to the name field while renaming. Once the focus left it (a click in a row,
    // in the other pane), the rename ends as leaving the field does, and the key goes on: else
    // both panes' keys would stay with a field no one is typing in.
    if s.renaming.is_some() {
        if tx.focused().is_some_and(rename_focused) {
            return false;
        }
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return false;
        }
    }
    let n = s.panes[p].entries.len();
    let at = s.panes[p].cursor.as_deref().and_then(|c| s.panes[p].index_of(c));
    let step = |d: isize| -> Option<usize> {
        if n == 0 {
            return None;
        }
        Some(match at {
            None => 0,
            Some(i) => (i as isize + d).clamp(0, n as isize - 1) as usize,
        })
    };
    let page = keyboard::page(s.page_rows[p]) as isize;
    let flow = s.views[p].flow.get();
    let (across, down) = flow.steps();
    let owns = keyboard::list_has_keys(s, p, tx.focused());
    // Any other key ends a name being typed: Enter into a folder and a letter starts anew.
    let plain = !(ev.mods.cmd || ev.mods.ctrl || ev.mods.alt);
    if !(plain && matches!(ev.key, Key::Text(_))) {
        s.typeahead.clear();
    }
    if ev.mods.cmd && ev.mods.shift && !ev.mods.alt
        && let Some(view) = digit_key(ev, tx).and_then(view_of_digit)
    {
        set_view_mode(s, p, view);
        return true;
    }
    let plugin_view = s.panes[p].has_active_plugin_view();
    if let Some(handled) = pane_level_key(s, p, ev, tx, plugin_view) {
        return handled;
    }
    if plugin_view {
        return false;
    }
    if s.panes[p].is_miller_split()
        && let Some(handled) = miller_key(s, p, ev, tx, page, owns, plain)
    {
        return handled;
    }
    if s.panes[p].shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && !flow.sideways()
        && let Some(handled) = details_expand_key(s, p, ev, tx, page, owns, plain)
    {
        return handled;
    }
    if s.panes[p].shown_mode() == model::ViewMode::Details
        && !s.settings.expandable_folders
        && s.settings.side_columns
        && !flow.sideways()
        && p != PICKER_PANE
        && plain
        && !ev.mods.shift
        && owns
        && matches!(ev.key, Key::Right)
        && s.dialog.is_none()
        && s.renaming.is_none()
    {
        return crate::miller::open_focused_and_enter_side_column(s, tx, p) || s.dialog.is_some();
    }
    let to = match &ev.key {
        // Ctrl+Shift+C first: `is_command('c')` matches Shift too.
        _ if ev.is_command('c') && ev.mods.shift && !ev.mods.alt => {
            actions::copy_path(s, p, tx);
            return true;
        }
        _ if ev.is_command('c') => {
            actions::pick_up(s, p, actions::ClipMode::Copy);
            return true;
        }
        // Ctrl+Shift+D: Duplicate (`Ctrl+D` stays Delete as in Windows Explorer).
        _ if ev.is_command('d') && ev.mods.shift && !ev.mods.alt => {
            actions::duplicate(s, p);
            return true;
        }
        _ if ev.is_command('x') => {
            actions::pick_up(s, p, actions::ClipMode::Cut);
            return true;
        }
        _ if ev.is_command('n') && ev.mods.alt && !ev.mods.shift => {
            actions::ask_new_file(s, p, tx);
            return true;
        }
        // Not from the search box or the address: a field may not take these, and they'd reach
        // the files.
        Key::Delete if ev.mods.shift => {
            if owns {
                actions::ask_delete_forever(s, p);
            }
            return owns;
        }
        Key::Delete => {
            actions::ask_delete(s, p);
            return true;
        }
        _ if ev.is_command('d') => {
            if owns {
                actions::ask_delete(s, p);
            }
            return owns;
        }
        // Ctrl+Space adds the cursor's item to the selection or takes it away, as in Explorer.
        _ if ev.is_command(' ') => {
            let pane = &mut s.panes[p];
            if let Some(c) = pane.cursor.clone()
                && pane.index_of(&c).is_some()
            {
                if !pane.selected.remove(&c) {
                    pane.selected.insert(c.clone());
                }
                pane.anchor = Some(c);
            }
            return true;
        }
        // Space on an image or a text file shows it over the window, unless it's part of a name being typed.
        Key::Text(t) if t == " " && plain && !ev.mods.shift && owns && !s.typeahead.typing(p, s.now) && preview::open(s, p) => {
            tx.focus(rune_kit::image_zoom::KEY, false);
            return true;
        }
        // Typing a name's start goes to it.
        Key::Text(t) if plain && owns => {
            let Some(query) = s.typeahead.push(p, t, s.now) else { return false };
            if let Some(i) = keyboard::find(&s.panes[p].entries, at, query) {
                let id = s.panes[p].entries[i].id.clone();
                click(s, p, &id, Mods::default());
                reveal(s, p, i, &id, tx);
            }
            return true;
        }
        // Ctrl+0 resets list zoom; Ctrl+= / Ctrl++ zooms in; Ctrl+- zooms out.
        _ if ev.is_command('0') => {
            if s.zoom[p].reset(s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_after(std::time::Duration::ZERO);
            }
            return true;
        }
        _ if ev.is_command('=') || ev.is_command('+') => {
            if s.zoom[p].step_by(1.0, s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_after(std::time::Duration::ZERO);
            }
            return true;
        }
        _ if ev.is_command('-') => {
            if s.zoom[p].step_by(-1.0, s.now, s.settings.zoom_animated()) && s.zoom[p].is_animating() {
                tx.wake_after(std::time::Duration::ZERO);
            }
            return true;
        }
        // Esc lets go of the selection (the cursor stays), or clears a pending copy/cut.
        Key::Escape if owns && !s.panes[p].selected.is_empty() => {
            s.panes[p].selected.clear();
            return true;
        }
        Key::Escape if owns && (s.clip.is_some() || !s.clip_extra.is_empty()) => {
            s.clip = None;
            s.clip_extra.clear();
            return true;
        }
        Key::Enter if ev.mods.alt => {
            actions::properties(s, p);
            return true;
        }
        // The arrows follow the items as the view laid them out: tiles in rows, List's
        // columns, Details' rows (where Left and Right don't move).
        Key::Left if flow.sideways() => step(-across),
        Key::Right if flow.sideways() => step(across),
        Key::Up => step(-down),
        Key::Down => step(down),
        Key::PageUp => step(-page),
        Key::PageDown => step(page),
        Key::Home => step(-(n as isize)),
        Key::End => step(n as isize),
        Key::Enter => {
            if let [one] = actions::selected(s, p).as_slice()
                && !one.is_dir
            {
                let loc = s.panes[p].loc.clone();
                actions::record_recent_entry(s, &loc, one);
            }
            actions::open(s, p, tx);
            return true;
        }
        _ if ev.is_command('a') => {
            let pane = &mut s.panes[p];
            pane.selected = pane.entries.iter().map(|e| e.id.clone()).collect();
            return true;
        }
        _ => return false,
    };
    if let Some(i) = to {
        let prev_single = (!ev.mods.cmd && !ev.mods.shift && s.panes[p].selected.len() == 1)
            .then_some(at)
            .flatten();
        let id = s.panes[p].entries[i].id.clone();
        // With Ctrl the cursor moves alone and the selection stays, as in Explorer.
        if ev.mods.cmd && !ev.mods.shift {
            s.active = p;
            s.kbd_sel[p].stop();
            s.panes[p].cursor = Some(id.clone());
        } else {
            click(s, p, &id, Mods { shift: ev.mods.shift, ..Mods::default() });
            if let Some(from_i) = prev_single
                && from_i != i
                && s.settings.selection_animated()
            {
                s.kbd_sel[p].start(from_i, i, s.now);
                tx.wake_after(std::time::Duration::ZERO);
            }
        }
        reveal(s, p, i, &id, tx);
    }
    true
}

/// Miller Columns keyboard navigation and selection shortcuts.
fn miller_key(
    s: &mut State,
    p: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
    page: isize,
    owns: bool,
    plain: bool,
) -> Option<bool> {
    match &ev.key {
        Key::Text(t) if t == " " && plain && !ev.mods.shift && owns && !s.typeahead.typing(p, s.now) => {
            if preview::open(s, p) {
                tx.focus(rune_kit::image_zoom::KEY, false);
                return Some(true);
            }
            return None;
        }
        Key::Text(t) if plain && owns => {
            let Some(query) = s.typeahead.push(p, t, s.now) else {
                return Some(false);
            };
            crate::miller::ensure_root_pane(&mut s.panes[p]);
            let col_idx = s.panes[p]
                .miller
                .active_col
                .min(s.panes[p].miller.cols.len().saturating_sub(1));
            let col = &s.panes[p].miller.cols[col_idx];
            let at = col.cursor.as_deref().and_then(|c| col.index_of(c));
            if let Some(i) = keyboard::find(&col.entries, at, query) {
                let id = col.entries[i].id.clone();
                crate::miller::click_row(s, tx, p, col_idx, &id, false, false);
                tx.scroll_into_view_in(
                    crate::miller::col_key(p, col_idx),
                    crate::miller::col_row_key(col_idx, &id),
                );
            }
            return Some(true);
        }
        Key::Escape if owns => {
            if !s.panes[p].selected.is_empty() {
                crate::miller::click_empty(s, p, s.panes[p].miller.active_col);
                return Some(true);
            }
            if s.clip.is_some() || !s.clip_extra.is_empty() {
                s.clip = None;
                s.clip_extra.clear();
                return Some(true);
            }
            crate::miller::close_split(s, p, Some(tx));
            return Some(true);
        }
        Key::Up if !ev.mods.alt && !ev.mods.cmd => {
            crate::miller::key_up_down(s, tx, p, -1, ev.mods.shift);
            return Some(true);
        }
        Key::Down if !ev.mods.alt && !ev.mods.cmd => {
            crate::miller::key_up_down(s, tx, p, 1, ev.mods.shift);
            return Some(true);
        }
        Key::PageUp if !ev.mods.alt && !ev.mods.cmd => {
            crate::miller::key_up_down(s, tx, p, -page, ev.mods.shift);
            return Some(true);
        }
        Key::PageDown if !ev.mods.alt && !ev.mods.cmd => {
            crate::miller::key_up_down(s, tx, p, page, ev.mods.shift);
            return Some(true);
        }
        Key::Home if !ev.mods.alt && !ev.mods.cmd => {
            let n = s.panes[p].entries.len() as isize;
            crate::miller::key_up_down(s, tx, p, -n, ev.mods.shift);
            return Some(true);
        }
        Key::End if !ev.mods.alt && !ev.mods.cmd => {
            let n = s.panes[p].entries.len() as isize;
            crate::miller::key_up_down(s, tx, p, n, ev.mods.shift);
            return Some(true);
        }
        Key::Right if plain && !ev.mods.shift && owns => {
            crate::miller::key_right(s, tx, p);
            return Some(true);
        }
        Key::Left if plain && !ev.mods.shift && owns => {
            crate::miller::key_left(s, tx, p);
            return Some(true);
        }
        Key::Enter if !ev.mods.alt => {
            crate::miller::key_enter(s, tx, p);
            return Some(true);
        }
        _ if ev.is_command('a') => {
            crate::miller::select_all_active(s, p);
            return Some(true);
        }
        _ => {}
    }
    None
}

/// Handles Right (expand / enter first child) and Left (collapse / jump to parent) in Details view.
fn details_expand_sideways(
    s: &mut State,
    p: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
    owns: bool,
    plain: bool,
) -> Option<bool> {
    if !plain || ev.mods.shift || !owns {
        return None;
    }
    if matches!(ev.key, Key::Right) {
        if s.panes[p].expand.rows.is_empty() && !s.panes[p].entries.is_empty() {
            crate::expand::rebuild_pane(s, p);
        }
        let cursor = s.panes[p].cursor.clone()?;
        let row_info = s.panes[p].expand.row_by_key(&cursor).map(|r| match r {
            crate::expand::VisibleRow::Item { expandable, expanded, .. } => (*expandable, *expanded),
            crate::expand::VisibleRow::Note { .. } => (false, false),
        });
        let Some((expandable, expanded)) = row_info else { return Some(true) };
        if expandable && !expanded {
            crate::expand::expand_node(s, tx, p, &cursor);
            return Some(true);
        }
        if expanded
            && let Some(idx) = s.panes[p].expand.index_of_key(&cursor)
            && let Some(crate::expand::VisibleRow::Item { key: child_key, .. }) = s.panes[p].expand.rows.get(idx + 1)
            && crate::expand::is_descendant_key(child_key, &cursor)
        {
            let child_key = child_key.clone();
            click(s, p, &child_key, Mods::default());
            reveal(s, p, idx + 1, &child_key, tx);
        }
        return Some(true);
    }
    if matches!(ev.key, Key::Left) {
        let cursor = s.panes[p].cursor.clone()?;
        if s.panes[p].expand.expanded.contains(&cursor) {
            crate::expand::collapse_node(s, p, &cursor);
            return Some(true);
        }
        if let Some(parent) = crate::expand::parent_key_of(&cursor).map(str::to_string) {
            let idx = s.panes[p].expand.index_of_key(&parent).unwrap_or(0);
            click(s, p, &parent, Mods::default());
            reveal(s, p, idx, &parent, tx);
        }
        return Some(true);
    }
    None
}

/// Inline-expandable Details view keyboard navigation: Right expands / enters child, Left collapses /
/// jumps to parent, and vertical arrows / typeahead / Ctrl+A / Enter walk `VisibleRow::Item` rows.
fn details_expand_key(
    s: &mut State,
    p: usize,
    ev: &KeyEvent,
    tx: &mut Tx,
    page: isize,
    owns: bool,
    plain: bool,
) -> Option<bool> {
    if let Some(handled) = details_expand_sideways(s, p, ev, tx, owns, plain) {
        return Some(handled);
    }

    if !s.panes[p].expand.has_expanded() || s.panes[p].expand.rows.is_empty() {
        return None;
    }

    // Collect navigable item indices (skipping synthetic Note rows).
    let item_rows: Vec<usize> = s.panes[p]
        .expand
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| matches!(r, crate::expand::VisibleRow::Item { .. }).then_some(i))
        .collect();
    let item_count = item_rows.len();
    let cur_row = s.panes[p].cursor.as_deref().and_then(|c| s.panes[p].expand.index_of_key(c));
    let cur_pos = cur_row.and_then(|ri| item_rows.iter().position(|&r| r == ri));

    let step_item = |delta: isize| -> Option<usize> {
        if item_count == 0 {
            return None;
        }
        let pos = match cur_pos {
            None => 0,
            Some(i) => (i as isize + delta).clamp(0, item_count as isize - 1) as usize,
        };
        Some(item_rows[pos])
    };

    let target_row = match &ev.key {
        _ if ev.is_command(' ') => {
            let pane = &mut s.panes[p];
            if let Some(c) = pane.cursor.clone()
                && pane.expand.index_of_key(&c).is_some()
            {
                if !pane.selected.remove(&c) {
                    pane.selected.insert(c.clone());
                }
                pane.anchor = Some(c);
                pane.expand.clear_hidden_selection();
            }
            return Some(true);
        }
        Key::Text(t) if t == " " && plain && !ev.mods.shift && owns && !s.typeahead.typing(p, s.now) => {
            return None;
        }
        Key::Text(t) if plain && owns => {
            let Some(query) = s.typeahead.push(p, t, s.now) else {
                return Some(false);
            };
            let rows = &s.panes[p].expand.rows;
            if let Some(pos) = keyboard::find_by(item_count, cur_pos, query, |idx, out| {
                if let Some(e) = rows[item_rows[idx]].entry() {
                    openexplorer_index::fold::fold_into(&model::shown(&e.name), out);
                }
            }) {
                let row_idx = item_rows[pos];
                let key = rows[row_idx].key().to_string();
                click(s, p, &key, Mods::default());
                reveal(s, p, row_idx, &key, tx);
            }
            return Some(true);
        }
        Key::Up => step_item(-1),
        Key::Down => step_item(1),
        Key::PageUp => step_item(-page),
        Key::PageDown => step_item(page),
        Key::Home => step_item(-(item_count as isize)),
        Key::End => step_item(item_count as isize),
        Key::Enter if !ev.mods.alt => {
            let key = if s.panes[p].selected.len() == 1 {
                s.panes[p].selected.iter().next().cloned()
            } else if s.panes[p].selected.is_empty() {
                s.panes[p].cursor.clone()
            } else {
                s.status = openexplorer_i18n::t!("actions.select_just_one_item_to").into();
                None
            };
            if let Some(k) = key {
                crate::open(s, p, &k);
            }
            return Some(true);
        }
        _ if ev.is_command('a') => {
            let pane = &mut s.panes[p];
            pane.selected = pane
                .expand
                .rows
                .iter()
                .filter_map(|r| match r {
                    crate::expand::VisibleRow::Item { key, .. } => Some(key.clone()),
                    crate::expand::VisibleRow::Note { .. } => None,
                })
                .collect();
            pane.expand.clear_hidden_selection();
            return Some(true);
        }
        _ => return None,
    };

    if let Some(row_idx) = target_row {
        let prev_single = (!ev.mods.cmd && !ev.mods.shift && s.panes[p].selected.len() == 1)
            .then_some(cur_row)
            .flatten();
        let key = s.panes[p].expand.rows[row_idx].key().to_string();
        if ev.mods.cmd && !ev.mods.shift {
            s.active = p;
            s.kbd_sel[p].stop();
            s.panes[p].cursor = Some(key.clone());
        } else {
            click(s, p, &key, Mods { shift: ev.mods.shift, ..Mods::default() });
            if let Some(from_i) = prev_single
                && from_i != row_idx
                && s.settings.selection_animated()
            {
                s.kbd_sel[p].start(from_i, row_idx, s.now);
                tx.wake_after(std::time::Duration::ZERO);
            }
        }
        reveal(s, p, row_idx, &key, tx);
    }
    Some(true)
}

/// Pane-level shortcuts shared by normal file listings and active plugin views.
pub(crate) fn pane_level_key(s: &mut State, p: usize, ev: &KeyEvent, tx: &mut Tx, plugin_view: bool) -> Option<bool> {
    match &ev.key {
        Key::ContextMenu | Key::Function(10) if menu_key(ev) => {
            menu_from_keys(s, p, tx);
            Some(true)
        }
        _ if ev.is_command('v') => {
            actions::paste(s, p);
            Some(true)
        }
        // Ctrl+Shift+Z first: `is_command` matches whatever else is held.
        _ if ev.is_command('y') || (ev.is_command('z') && ev.mods.shift) => {
            undo::undo(s, true);
            Some(true)
        }
        _ if ev.is_command('z') => {
            undo::undo(s, false);
            Some(true)
        }
        _ if ev.is_command('n') && ev.mods.shift => {
            actions::ask_new_folder(s, p, tx);
            Some(true)
        }
        // Right after a press on a tab, F2 renames that tab while it's the one in view, not the
        // file selected in the list. While a plugin view replaces the list, only tab rename runs.
        Key::Function(2) => {
            let in_view = s.tabs[p].active.and_then(|i| s.tabs[p].items.get(i)).map(|t| t.id);
            match s.tab_armed.filter(|&(q, id)| q == p && in_view == Some(id)) {
                Some((_, id)) => {
                    tabs::start_rename(s, p, id);
                    Some(true)
                }
                None if plugin_view => Some(false),
                None => {
                    s.tab_armed = None;
                    actions::ask_rename(s, p, tx);
                    Some(true)
                }
            }
        }
        // The address, to edit, as in Explorer. Alt+F4 stays the window's close: Rune hands it
        // to the focused element first.
        Key::Function(4) if !ev.mods.alt => {
            actions::edit_address(s, p);
            Some(true)
        }
        // F5 reloads the focused pane's current folder, as in Explorer.
        Key::Function(5) => {
            refresh_with_scroll(s, p, tx);
            Some(true)
        }
        _ if ev.is_command('l') => {
            actions::edit_address(s, p);
            Some(true)
        }
        Key::Text(t) if ev.mods.alt && t.eq_ignore_ascii_case("d") => {
            actions::edit_address(s, p);
            Some(true)
        }
        // The keyboard's own Voltar and Avançar keys (multimedia keyboards, some laptops) too.
        Key::BrowserBack => {
            go_back(s, p);
            Some(true)
        }
        Key::BrowserForward => {
            go_forward(s, p);
            Some(true)
        }
        Key::Left if ev.mods.alt => {
            go_back(s, p);
            Some(true)
        }
        Key::Right if ev.mods.alt => {
            if s.settings.side_columns
                && !plugin_view
                && p != PICKER_PANE
                && (crate::miller::open_focused_in_side_column(s, tx, p)
                    || s.dialog.is_some()
                    || s.renaming.is_some())
            {
                return Some(true);
            }
            go_forward(s, p);
            Some(true)
        }
        Key::Up if ev.mods.alt => {
            go_up(s, p);
            Some(true)
        }
        // Voltar, as in Explorer; Alt+Up goes up.
        Key::Backspace => {
            go_back(s, p);
            Some(true)
        }
        _ if handle_pane_tab(s, p, ev, tx) => Some(true),
        // Ctrl+F, Ctrl+E and F3 go to the search box, as in Explorer.
        _ if (ev.is_command('f') || ev.is_command('e') || ev.key == Key::Function(3)) && !matches!(s.panes[p].loc, Location::Mock(_)) => {
            tx.focus(ui::search_key(p), true);
            Some(true)
        }
        _ if ev.is_command('r') => {
            refresh_with_scroll(s, p, tx);
            Some(true)
        }
        _ => None,
    }
}

/// Brings item `i` (id `id`) of pane `p` into view. List builds only the columns in sight, so its
/// items are reached by scrolling to where they sit; the other views reveal the row (or the
/// virtual line) that holds them.
pub(crate) fn reveal(s: &State, p: usize, i: usize, id: &str, tx: &mut Tx) {
    let flow = s.views[p].flow.get();
    if flow.rows {
        tx.scroll_into_view_in(pane_key(p), flow.reveal_key(i, row_key(id)));
    } else {
        let view = &s.views[p];
        let w = view.rect[2];
        if w > 0.0 {
            let scroll = view.scroll.get();
            let [left, _] = flow.at(i);
            let item_w = flow.item[0];
            let left_edge = (left - flow.origin[0]).max(0.0);
            let to_x = if left < scroll.x {
                left_edge
            } else if left + item_w + flow.origin[0] > scroll.x + w {
                (left + item_w + flow.origin[0] - w).min(left_edge).max(0.0)
            } else {
                scroll.x
            };
            if (to_x - scroll.x).abs() > 0.5 {
                tx.scroll_to_instant(ui::list_key(p), to_x, 0.0);
            }
        }
    }
}

/// The Menu key, or Shift+F10, with nothing else held: the context menu from the keyboard.
pub(crate) fn menu_key(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    let plain = !m.cmd && !m.ctrl && !m.alt && !m.logo;
    plain && (ev.key == Key::ContextMenu || (ev.key == Key::Function(10) && m.shift))
}

/// Opens pane `p`'s context menu as a right click would: on the selection, under the cursor's
/// row (or the first selected row, when the cursor is elsewhere), or on the folder at the top
/// of the list when nothing is selected. The pane's focus is a parent of the list, so Rune's
/// own handling of these keys never reaches the list's right-click handler.
pub(crate) fn menu_from_keys(s: &mut State, p: usize, tx: &mut Tx) {
    s.active = p;
    if s.panes[p].has_active_plugin_view() {
        s.panes[p].selected.clear();
    }
    let pane = &s.panes[p];
    let row = if pane.selected.is_empty() {
        None
    } else if pane.shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty()
    {
        let cursor = pane
            .cursor
            .as_deref()
            .filter(|c| pane.selected.contains(*c))
            .and_then(|c| pane.expand.index_of_key(c));
        cursor.or_else(|| pane.expand.rows.iter().position(|r| pane.selected.contains(r.key())))
    } else {
        let cursor = pane.cursor.as_deref().filter(|c| pane.selected.contains(*c)).and_then(|c| pane.index_of(c));
        cursor.or_else(|| pane.entries.iter().position(|e| pane.selected.contains(&e.id)))
    };
    let (at, scroll) = lasso::menu_point(&s.views[p], row);
    if let Some([x, y]) = scroll {
        tx.scroll_to_instant(ui::list_key(p), x, y);
    }
    actions::open_context_menu(s, p, at);
}
