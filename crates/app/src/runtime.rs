//! Main event loop, message dispatch (`handle_msg`), polling, notices, and power/memory hooks.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use openexplorer_i18n::tr;
use rune::{LiveRegion, Tx};

use crate::layout::{MAX_PANES, PICKER_PANE};
use crate::model::{Location, Space};
use crate::windows::{MICA_ASKED, MICA_FADE, MICA_OFF_AT, PENDING_MAIN_FOCUS, PENDING_NETWORK, PENDING_POWER};
use crate::{
    MainTab, Msg, Part, State, accounts, actions, adapt, anim, ask_quota,
    autoscroll, b2, box_cloud, cache, caches, changed_here, compare, drag_scrolled, dragged_away,
    drop_stale_rename, dropbox, encrypted, expand, finder, handle_plugin_action, in_scene, is_sync_listing,
    keep_drive, lasso, load, local_changed, local_watch, media_rename, mega, miller, name_shared_drives, navigate,
    notify_badge, onedrive, ops, placed, plugin_catalog, power, preview, refresh,
    refresh_drive_map, reveal, s3, scroll_anchor, scrollbars, seafile, servers, sharing,
    shell_new_icon_keys, sync, sync_plugin_roots, sysicons, tabs, tasks, telegram, tips, transfers,
    tray_memory, tree, ui, undo, updater, watch, window_place,
};
#[cfg(windows)]
use crate::{ROW_H, drive_drag_at, drive_drag_ended};

/// Runs `f`, turning a panic into an error that names it (and logging it), so background work
/// that hits a bug still ends with a message instead of never answering. `doing` says what it
/// was ("listar", "conectar").
pub(crate) fn catch_panic<T>(doing: &str, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|p| {
        let what = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
        openexplorer_gdrive::log(&format!("pânico ao {doing}: {what}"));
        Err(tr!("main.internal_error_trying_to_doing", doing, what))
    })
}

/// Runs `work` on a new thread. Each message it emits reaches `poll` at once.
pub(crate) fn background(s: &State, work: impl FnOnce(&dyn Fn(Msg)) + Send + 'static) {
    let (out, wake) = (s.outbox.clone(), s.waker.clone());
    std::thread::spawn(move || {
        work(&|msg| {
            let _ = out.send(msg);
            if let Some(w) = &wake {
                w();
            }
        })
    });
}

/// Which window hosts a `ToastRegion` (each Rune window has its own `wall_start` clock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeWindow {
    Main = 0,
    Picker = 1,
}

/// One toast notification kept inside [`Notices`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct NoticeToast {
    pub(crate) message: String,
    pub(crate) alert: bool,
    pub(crate) duration: f64,
}

/// Bounded stack of in-window toast notices backed by [`rune_kit::ToastStack`].
/// Anchors all deadlines on the main window's clock timeline so main and picker windows stay
/// synchronized, and tracks pointer hover and keyboard focus per window so timers pause while
/// the user reads or interacts with a toast and resume cleanly even if the picker closes.
#[derive(Default)]
pub(crate) struct Notices {
    stack: rune_kit::ToastStack<NoticeToast>,
    hovered: [bool; 2],
    focused: [bool; 2],
    main_clock: Option<(std::time::Instant, f64)>,
}

impl Notices {
    pub(crate) fn entries(&self) -> &[rune_kit::ToastEntry<NoticeToast>] {
        self.stack.entries()
    }

    pub(crate) fn front(&self) -> Option<&rune_kit::ToastEntry<NoticeToast>> {
        self.stack.front()
    }

    #[cfg(test)]
    pub(crate) fn next_due(&self) -> Option<f64> {
        self.stack.next_due()
    }

    #[cfg(test)]
    pub(crate) fn is_paused(&self) -> bool {
        self.stack.stack().expanded()
    }

    fn is_held(&self) -> bool {
        self.hovered[0] || self.hovered[1] || self.focused[0] || self.focused[1]
    }

    pub(crate) fn record_main_clock(&mut self, now: f64) {
        self.main_clock = Some((std::time::Instant::now(), now));
    }

    pub(crate) fn main_now(&self, fallback: f64) -> f64 {
        self.main_clock.map_or(fallback, |(at, base)| base + at.elapsed().as_secs_f64())
    }

    pub(crate) fn clock_for(&self, window: NoticeWindow, win_now: f64) -> f64 {
        match window {
            NoticeWindow::Main => win_now,
            NoticeWindow::Picker => self.main_now(win_now),
        }
    }

    pub(crate) fn schedule_wake(&self, now: f64, tx: &mut Tx) {
        if let Some(due) = self.stack.next_due() {
            let rem = due - now;
            if rem.is_finite() {
                tx.wake_after(std::time::Duration::from_secs_f64(rem.max(0.0)));
            }
        }
    }

    pub(crate) fn push(&mut self, message: String, alert: bool, secs: f64, now: f64) {
        if !self.stack.entries().iter().any(|e| e.key == message)
            && self.stack.entries().len() >= rune_kit::toast_stack::VISIBLE
            && let Some(oldest) = self.stack.entries().first().map(|e| e.id)
        {
            self.stack.step(rune_kit::ToastEvent::Dismissed { id: Some(oldest), now });
        }
        self.stack.step(rune_kit::ToastEvent::Shown {
            key: message.clone(),
            options: NoticeToast { message, alert, duration: secs },
            secs: Some(secs),
            now,
        });
        if self.is_held() {
            self.stack.step(rune_kit::ToastEvent::PointerOver { now });
        }
    }

    pub(crate) fn tick(&mut self, now: f64) -> bool {
        let effects = self.stack.step(rune_kit::ToastEvent::Tick { now });
        let closed = effects.into_iter().any(|ef| matches!(ef, rune_kit::ToastEffect::Closed(_)));
        if self.stack.entries().is_empty() {
            self.hovered = [false; 2];
            self.focused = [false; 2];
            self.stack.step(rune_kit::ToastEvent::PointerLeft { now });
        }
        closed
    }

    pub(crate) fn dismiss(&mut self, id: u64, now: f64) {
        self.stack.step(rune_kit::ToastEvent::Dismissed { id: Some(id), now });
        if self.stack.entries().is_empty() {
            self.hovered = [false; 2];
            self.focused = [false; 2];
            self.stack.step(rune_kit::ToastEvent::PointerLeft { now });
        } else if self.is_held() {
            // Keep the last remaining toast paused while the pointer or focus is still inside it.
            self.stack.step(rune_kit::ToastEvent::PointerOver { now });
        }
    }

    pub(crate) fn set_hovered(&mut self, window: NoticeWindow, over: bool, win_now: f64, tx: &mut Tx) {
        self.hovered[window as usize] = over;
        let now = self.clock_for(window, win_now);
        self.sync_pause(now, tx);
    }

    pub(crate) fn set_focused(&mut self, window: NoticeWindow, within: bool, win_now: f64, tx: &mut Tx) {
        self.focused[window as usize] = within;
        let now = self.clock_for(window, win_now);
        self.sync_pause(now, tx);
    }

    pub(crate) fn clear_window(&mut self, window: NoticeWindow, fallback_now: f64) -> bool {
        self.hovered[window as usize] = false;
        self.focused[window as usize] = false;
        if !self.is_held() && self.stack.stack().expanded() && !self.stack.entries().is_empty() {
            let now = self.main_now(fallback_now);
            self.stack.step(rune_kit::ToastEvent::PointerLeft { now });
            return true;
        }
        false
    }

    fn sync_pause(&mut self, now: f64, tx: &mut Tx) {
        if self.stack.entries().is_empty() {
            self.hovered = [false; 2];
            self.focused = [false; 2];
            self.stack.step(rune_kit::ToastEvent::PointerLeft { now });
            return;
        }
        if self.is_held() {
            self.stack.step(rune_kit::ToastEvent::PointerOver { now });
        } else {
            self.stack.step(rune_kit::ToastEvent::PointerLeft { now });
            self.schedule_wake(now, tx);
        }
    }

    /// Pushes a paused toast with a fixed remaining fraction for deterministic headless scenes.
    pub(crate) fn push_scene_paused(&mut self, message: String, alert: bool, total_secs: f64, remaining_secs: f64, now: f64) {
        self.push(message, alert, remaining_secs, now);
        if let Some(front) = self.stack.entries_mut().last_mut() {
            front.options.duration = total_secs;
        }
        self.stack.step(rune_kit::ToastEvent::PointerOver { now });
    }
}

fn clear_status_if_gone(s: &mut State) {
    if !s.status.is_empty() && !s.notices.entries().iter().any(|e| e.options.message == s.status) {
        s.status.clear();
        s.status_seen.clear();
    }
    if !s.status_alert.is_empty()
        && !s.notices.entries().iter().any(|e| e.options.alert && e.options.message == s.status_alert)
    {
        s.status_alert.clear();
    }
}

fn notify_other_notice_window(s: &mut State, window: NoticeWindow) {
    match window {
        NoticeWindow::Main if s.picker_shown => s.notify_picker(),
        NoticeWindow::Main => {}
        NoticeWindow::Picker => s.notify_main(),
    }
}

pub(crate) fn dismiss_notice(s: &mut State, window: NoticeWindow, id: u64) {
    let had = s.notices.entries().iter().any(|e| e.id == id);
    let now = s.notices.clock_for(window, s.now);
    s.notices.dismiss(id, now);
    clear_status_if_gone(s);
    if had {
        notify_other_notice_window(s, window);
    }
}

pub(crate) fn set_notice_hovered(s: &mut State, window: NoticeWindow, over: bool, tx: &mut Tx) {
    let was_held = s.notices.is_held();
    s.notices.set_hovered(window, over, tx.clock(), tx);
    if s.notices.is_held() != was_held {
        notify_other_notice_window(s, window);
    }
}

pub(crate) fn set_notice_focused(s: &mut State, window: NoticeWindow, within: bool, tx: &mut Tx) {
    let was_held = s.notices.is_held();
    s.notices.set_focused(window, within, tx.clock(), tx);
    if s.notices.is_held() != was_held {
        notify_other_notice_window(s, window);
    }
}

/// Starts a toast notice for a new message, and removes expired ones when their time is up;
/// callers schedule wakes via [`Notices::schedule_wake`]. The same message said again later
/// shows again once the previous toast has closed.
///
/// Each message the notice starts for is handed to `say` once, for a screen reader: at once
/// (assertive) when it's the error [`State::status_alert`] names, else when the reader is idle.
/// Each toast itself keeps `LiveRegion::Off` so nothing says it twice.
pub(crate) fn notice(s: &mut State, now: f64, say: &mut dyn FnMut(String, LiveRegion)) -> bool {
    s.notices.record_main_clock(now);
    notice_at(s, now, true, say)
}

/// Picker-window variant of [`notice`] that maps onto the main window's clock timeline without
/// overwriting `s.now` with the picker's independent Rune clock.
pub(crate) fn notice_picker(s: &mut State, picker_now: f64, say: &mut dyn FnMut(String, LiveRegion)) -> (bool, f64) {
    let now = s.notices.main_now(picker_now);
    (notice_at(s, now, false, say), now)
}

fn notice_at(s: &mut State, now: f64, update_main_now: bool, say: &mut dyn FnMut(String, LiveRegion)) -> bool {
    if update_main_now {
        s.now = now;
    }
    let mut changed = false;
    if s.status != s.status_seen {
        let prev = std::mem::replace(&mut s.status_seen, s.status.clone());
        let alert = !s.status.is_empty() && s.status == s.status_alert;
        // Keep `status_alert` intact while this alert toast is active so non-headless `poll()`
        // callers inspecting `s.status_alert` still detect failures raised inside `handle_msg`.
        if !alert {
            s.status_alert.clear();
        }
        if !s.status.is_empty() {
            say(s.status.clone(), if alert { LiveRegion::Assertive } else { LiveRegion::Polite });
            s.notices.push(s.status.clone(), alert, NOTICE_SECS, now);
        } else if let Some(id) = s.notices.front().filter(|e| e.options.message == prev).map(|e| e.id) {
            // Never resurrect older stacked toasts into `s.status` when callers clear it.
            s.notices.dismiss(id, now);
        }
        changed = true;
    }
    if s.notices.tick(now) {
        changed = true;
        clear_status_if_gone(s);
    }
    changed
}

/// Shows `msg` in the notice as an error (see [`State::status_alert`]).
pub(crate) fn fail(s: &mut State, msg: String) {
    s.status_alert = msg.clone();
    s.status = msg;
}

/// Seconds a message stays on screen.
pub(crate) const NOTICE_SECS: f64 = 5.0;

/// How long the keys must pause before what's typed is searched, in seconds.
pub(crate) const TYPING_PAUSE: f64 = 0.12;
/// How often a search is asked again while a disk is still being read, in seconds.
pub(crate) const FOUND_AGAIN: f64 = 1.5;

/// The main window got or lost the focus.
pub(crate) fn main_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    accounts::window_focus(s, focused, tx);
    // Back from Procurar pasta: the toolbar and F5 act on the main window's pane again.
    if focused && s.active == PICKER_PANE {
        s.active = s.main_active;
    }
    // A mount the system doesn't tell about (`subst`) shows once the user is back.
    if focused {
        s.main_dirty |= tree::read_drives(s);
        tree::read_space(s);
    }
}

/// The system slept, woke, locked or unlocked the screen, or switched user (`App::on_power`). Before the
/// window's state is made, it waits for the first frame.
pub(crate) fn main_power(s: &mut State, event: rune::PowerEvent, tx: &mut Tx) {
    if s.is_placeholder {
        PENDING_POWER.with(|c| c.borrow_mut().push(event));
    } else {
        power::event(s, event, tx);
    }
}

/// Network reachability changed (`App::on_network_change`). Before the window's state is made,
/// it waits for the first frame.
pub(crate) fn main_network(s: &mut State, status: rune::NetworkStatus, tx: &mut Tx) {
    if s.is_placeholder {
        PENDING_NETWORK.with(|c| c.borrow_mut().push(status));
    } else {
        power::network_event(s, status, tx);
    }
}

/// The system is tight on memory (`App::on_memory_warning`): drop icons of folders no longer
/// shown and downloaded batch-rename posters when that window is closed.
pub(crate) fn main_memory_warning(s: &mut State, _: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    let keep = s
        .panes
        .iter()
        .flat_map(|p| sysicons::keys_of(&p.entries, &p.loc))
        .chain(shell_new_icon_keys(&s.shell_new_templates))
        .collect();
    s.icons.trim_memory(keep);
    let keep_thumbs = s.thumbs.active_keys();
    s.thumbs.trim(&keep_thumbs);
    s.previews.trim_scrub_memory();
    if !s.batch_rename_shown && s.batch_rename.is_none() {
        s.posters.clear();
    }
    false
}

/// Process-wide GPU texture residency budget for [`rune::ImageCache`].
///
/// Kept `None` (Rune's default draw-only texture lifetime): with a finite `GpuBudget`, Rune's
/// off-UI-thread uploader registers standalone heads with `atlas_id: None`, so on non-purgeable
/// backends (Windows D3D12/Vulkan, Linux Vulkan — and on macOS past `volatile`) any image whose
/// mipmapped head exceeds `resident` (e.g. a 7 MP 2316×3088 photo at ~36.4 MiB vs 32 MiB) is
/// evicted and destroyed right before or after draw submission, causing an infinite upload-evict-
/// redraw flicker loop (or a wgpu validation panic on a destroyed standalone texture). Draw-only
/// lifetime frees closed previews on the next frame, bounds off-screen shelves to Rune's 40 MiB
/// default, and evicts unshown slots at rest.
pub(crate) fn main_image_gpu_budget() -> Option<rune::GpuBudget> {
    None
}

/// Headless CLI poll: blocks on `s.inbox` for up to `wait` so transfer completion and conflict
/// dialogs wake immediately without paying 10–15 ms timer sleep ticks.
pub(crate) fn poll_wait(s: &mut State, now: f64, tx: &mut Tx, wait: std::time::Duration) -> bool {
    let mut changed = false;
    let mut for_picker = false;
    if let Ok(msg) = s.inbox.try_recv() {
        handle_msg(s, msg, now, tx, &mut changed, &mut for_picker);
        while let Ok(msg) = s.inbox.try_recv() {
            handle_msg(s, msg, now, tx, &mut changed, &mut for_picker);
        }
    } else if let Ok(msg) = s.inbox.recv_timeout(wait) {
        handle_msg(s, msg, now, tx, &mut changed, &mut for_picker);
        while let Ok(msg) = s.inbox.try_recv() {
            handle_msg(s, msg, now, tx, &mut changed, &mut for_picker);
        }
    }
    dismiss_and_advance_dialogs(s, &mut changed);
    changed
}

pub(crate) fn dismiss_and_advance_dialogs(s: &mut State, changed: &mut bool) {
    // Dismiss a conflict, plugin move, plugin transfer, or plugin folder picker if cancelled externally.
    if matches!(&s.dialog, Some(actions::Dialog::Conflict(p)) if p.is_stale())
        || matches!(&s.dialog, Some(actions::Dialog::PluginMove(p)) if p.is_stale())
        || matches!(&s.dialog, Some(actions::Dialog::PluginTransfer(p)) if p.is_stale())
    {
        s.dialog = None;
        *changed = true;
    }
    if s.plugin_browse.as_ref().is_some_and(|b| !b.is_live()) {
        s.close_picker();
        *changed = true;
    }
    // A transfer conflict or plugin prompt waiting for another dialog to close.
    if s.dialog.is_none() && !s.conflict_waiting.is_empty() {
        actions::next_conflict(s);
        *changed = true;
    }
    if s.dialog.is_none() && !s.plugin_move_waiting.is_empty() {
        actions::next_plugin_move(s);
        *changed = true;
    }
    if s.dialog.is_none() && !s.plugin_transfer_waiting.is_empty() {
        actions::next_plugin_transfer(s);
        *changed = true;
    }
}

pub(crate) fn handle_msg(s: &mut State, msg: Msg, now: f64, tx: &mut Tx, changed: &mut bool, for_picker: &mut bool) {
    *changed = true;
    *for_picker = true;
    match msg {
        Msg::Opened { email, drive } => keep_drive(s, email, drive),
        Msg::TreeKids { id, hidden, result } => tree::arrived(s, id, hidden, result),
        Msg::Servers { found, done } => tree::servers_found(s, found, done),
        Msg::DrivesMoved => *changed |= tree::read_drives(s),
        Msg::DriveNames(names) => {
            tree::drive_names(s, names);
            *changed = true;
        }
        Msg::DiskSpace(disk, space) => *changed |= tree::space_read(s, disk, space),
        Msg::ServerChecked { attempt, result, secret } => servers::checked(s, attempt, result, secret),
        Msg::Encrypted(answer) => encrypted::arrived(s, answer),
        Msg::ExpandListed { pane, moves, key, request, part, result } => {
            expand::on_listed(s, tx, pane, moves, key, request, part, result);
        }
        Msg::MillerListed { pane, moves, col, request, part, result } => {
            miller::on_listed(s, tx, pane, moves, col, request, part, result);
        }
        Msg::Listed { pane, request, part, result, at } => {
            if s.live[pane].load(Ordering::Relaxed) != request {
                return;
            }
            let is_cached = part == Part::Cached;
            let (first, more) = match part {
                Part::Cached => (true, true),
                Part::Page { first, more } => (first, more),
            };
            let ok = result.is_ok();
            let locked = match &result {
                Err(e) if first => Some(e.clone()),
                _ => None,
            };
            let p = &mut s.panes[pane];
            // The selection (the folder just left, say) may be on a page still to come, and
            // so may the cursor's item.
            let held = (p.selected.clone(), p.cursor.clone(), p.anchor.clone());
            match result {
                r if first => p.set_entries(r),
                Ok(page) => p.append_entries(page),
                // A later page, or the refresh of a cached listing, failed: keep what the pane
                // shows and say so.
                Err(e) => fail(s, tr!("main.couldnt_finish_the_listing_showing", error = e)),
            }
            let p = &mut s.panes[pane];
            p.loading = ok && more;
            if p.loading {
                (p.selected, p.cursor, p.anchor) = held;
            } else {
                p.prune_selection();
            }
            if first && ok {
                adapt(s, pane);
            }
            // An encrypted folder whose password isn't here asks for it.
            if let Some(e) = locked {
                encrypted::listing_failed(s, pane, &e);
            }
            let mut miller_redo = false;
            if s.panes[pane].is_miller_split() {
                miller_redo = miller::sync_root_listed(&mut s.panes[pane]);
            } else if ok && s.panes[pane].shown_mode() == crate::model::ViewMode::Details {
                expand::rebuild_pane(s, pane);
            }
            // A complete fresh listing replaces the cached one unless a mid-load mutation marked it dirty.
            if ok
                && !more
                && !is_cached
                && !miller_redo
                && let Some(k) = cache::key(&s.panes[pane].loc)
            {
                let entries = Arc::new(s.panes[pane].entries.clone());
                s.cache.put(k, entries, at);
            }
            drop_stale_rename(s, pane);
            if ok {
                scroll_anchor::restore_on_listing(s, pane, is_cached, more, tx);
            }
            if miller_redo {
                let loc = s.panes[pane].loc.clone();
                s.panes[pane].miller.evict_cache(&loc);
                load(s, pane);
            }
        }
        Msg::Unchanged { pane, request, listing } => {
            if s.live[pane].load(Ordering::Relaxed) != request {
                return;
            }
            // The pane already shows the cached listing: it only stops loading.
            let p = &mut s.panes[pane];
            p.loading = false;
            p.prune_selection();
            adapt(s, pane);
            let mut miller_redo = false;
            if s.panes[pane].is_miller_split() {
                miller_redo = miller::sync_root_listed(&mut s.panes[pane]);
            } else if s.panes[pane].shown_mode() == crate::model::ViewMode::Details {
                expand::rebuild_pane(s, pane);
            }
            drop_stale_rename(s, pane);
            if !miller_redo && let Some(k) = cache::key(&s.panes[pane].loc) {
                s.cache.keep(k, listing);
            }
            scroll_anchor::restore_on_listing(s, pane, false, false, tx);
            if miller_redo {
                let loc = s.panes[pane].loc.clone();
                s.panes[pane].miller.evict_cache(&loc);
                load(s, pane);
            }
        }
        Msg::Placed(what) => placed(s, *what, tx),
        Msg::LeftMany(lefts) => crate::pane::remove_many(s, lefts, tx),
        Msg::Settled(folders) => s.settled.extend(folders),
        Msg::RevealOnDone(pending) => s.pending_reveals.push(pending),
        Msg::Done { reload, result } => {
            changed_here(s, &reload);
            let ok = result.is_ok();
            match &result {
                Ok(msg) => openexplorer_gdrive::log(&format!("operação: {msg}")),
                Err(msg) => openexplorer_gdrive::log(&format!("erro: {msg}")),
            }
            if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
                opt.refresh_logs();
            }
            match result {
                Ok(msg) => s.status = msg,
                Err(msg) => fail(s, msg),
            }
            if s.headless {
                s.renamed.clear();
                s.settled.retain(|l| !reload.contains(l));
                s.relist.clear();
                s.pending_reveals.retain(|r| !reload.contains(&r.loc));
                return;
            }
            for (parent, from, to) in std::mem::take(&mut s.renamed) {
                if !reload.contains(&parent) {
                    s.renamed.push((parent, from, to));
                } else if ok {
                    tabs::repoint(s, &from, Some(&to));
                }
            }
            for r in std::mem::take(&mut s.pending_reveals) {
                if !reload.contains(&r.loc) {
                    s.pending_reveals.push(r);
                } else if ok {
                    arm_reveal(s, r.pane, &r.loc, r.id, r.name);
                }
            }
            for p in 0..MAX_PANES {
                // A folder whose panes took every change as Google answered it isn't read
                // again, unless a listing of it was still coming in (it may predate them).
                let loc = s.panes[p].loc.clone();
                let reloaded_pane =
                    reload.contains(&loc) && (s.panes[p].loading || !s.settled.contains(&loc)) || s.relist.contains(&loc);
                if reloaded_pane {
                    if s.panes[p].reveal.is_some() {
                        s.panes[p].pending_scroll_restore = false;
                    } else {
                        let sync_listing = is_sync_listing(s, &loc);
                        scroll_anchor::capture_for_refresh_with_sync(s, p, sync_listing, tx);
                    }
                    load(s, p);
                }
                for target in &reload {
                    if s.panes[p].expand.has_expanded() {
                        expand::reload_matching_location(s, tx, p, target);
                    }
                    if s.panes[p].is_miller_split() {
                        let skip_active = reloaded_pane && *target == loc;
                        miller::reload_matching_location_inner(s, tx, p, target, skip_active);
                    }
                }
            }
            s.settled.retain(|l| !reload.contains(l));
            s.relist.clear();
            local_watch::on_self_reload_locs(s, &reload);
            tabs::changed(s, &reload);
            // A folder no pane shows (one changed from the tree's menu) is read again for
            // the tree; a pane's listing tells the tree itself.
            for l in &reload {
                if !s.panes.iter().any(|p| &p.loc == l) {
                    tree::reread(s, l);
                }
            }
            // An upload, a copy or a delete there changes what the account uses.
            let mut touched: Vec<&String> = reload.iter().filter_map(|l| if let Location::Drive { email, .. } = l { Some(email) } else { None }).collect();
            touched.dedup();
            for email in touched {
                ask_quota(s, email);
            }
            // So does one in a cloud account: each asked once.
            let mut seen = std::collections::HashSet::new();
            let clouds: Vec<openexplorer_remote::Server> = reload
                .iter()
                .filter_map(|l| match l {
                    Location::Server { server, .. } if accounts::Account::of(server).is_some() && seen.insert(server.id.clone()) => Some((**server).clone()),
                    _ => None,
                })
                .collect();
            for sv in clouds {
                accounts::ask_quota(s, &sv);
            }
            // And one on a disk changes its free space.
            if reload.iter().any(Location::is_local) {
                tree::read_space(s);
            }
        }
        Msg::Undo(answer) => undo::arrived(s, answer),
        #[cfg(windows)]
        Msg::DragWheel { delta } => {
            if autoscroll::wheel(&s.autoscroll, &s.edges, |p| (ui::list_key(p), ui::tree_key(p)), delta, ROW_H, tx) {
                drag_scrolled(s);
            }
        }
        Msg::Mega(answer) => mega::arrived(s, answer, tx, now),
        Msg::Dropbox(answer) => dropbox::arrived(s, answer, tx, now),
        Msg::B2(answer) => b2::arrived(s, answer),
        Msg::Box(answer) => box_cloud::arrived(s, answer, tx, now),
        Msg::OneDrive(answer) => onedrive::arrived(s, answer, tx, now),
        Msg::Telegram(answer) => telegram::arrived(s, answer),
        Msg::S3(answer) => s3::arrived(s, answer),
        Msg::Seafile(answer) => seafile::arrived(s, answer),
        Msg::Caches(answer) => caches::arrived(s, answer),
        Msg::Sync(answer) => {
            *changed |= sync::arrived(s, answer);
        }
        Msg::Media(answer) => media_rename::arrived(s, answer),
        Msg::LoginItem { status, error } => {
            if let Some(e) = &error {
                openexplorer_gdrive::log(&format!("erro: abrir com o sistema: {e}"));
            }
            s.login_item = Some(status);
            s.login_item_error = error.is_some();
            *changed = true;
        }
        Msg::RunTask { id } => tasks::run_now(s, &id),
        Msg::StopTask { id } => tasks::stop(s, &id),
        Msg::Task(answer) => *changed |= tasks::arrived(s, answer),
        Msg::Changes { email, result } => watch::arrived(s, email, result, now, tx),
        Msg::Quota { email, result } => {
            if s.accounts.iter().any(|a| a.email == email) {
                match result {
                    Ok(q) => {
                        s.quotas.insert(email, Some(q));
                        // Its bar under Contas in the tree.
                        s.tree.version += 1;
                    }
                    // Only the status bar misses it: logged, not shown.
                    Err(e) => openexplorer_gdrive::log(&format!("cota de {email}: {e}")),
                }
            }
        }
        Msg::Share { item, update } => sharing::update(s, &item, update),
        Msg::Link(answer) => sharing::link_answer(s, answer, tx),
        #[cfg(windows)]
        Msg::DragEnded { from, groups, ended } => drive_drag_ended(s, from, groups, ended),
        #[cfg(windows)]
        Msg::DriveDragAt { at } => drive_drag_at(s, at, tx),
        Msg::SharedDrives { email, names, roles } => {
            if s.accounts.iter().any(|a| a.email == email) {
                s.shared_drive_names.insert(email.clone(), names);
                s.shared_drive_roles.insert(email.clone(), roles);
                name_shared_drives(s, &email);
            }
        }
        Msg::DriveSearchWarnings { pane, request, warnings } => {
            if s.live[pane].load(Ordering::Relaxed) == request {
                s.drive_search_warnings[pane] = warnings;
            }
        }
        Msg::Preview { seq, result } => preview::arrived(s, seq, result),
        Msg::PreviewDoc { seq, result } => preview::arrived_doc(s, seq, result),
        Msg::PreviewFind { seq, search_id, result } => preview::arrived_find(s, seq, search_id, result, tx),
        Msg::PreviewPdf { seq, got } => preview::arrived_pdf(s, seq, got),
        Msg::PreviewMedia { seq, result } => preview::arrived_media(s, seq, result),
        Msg::PreviewMediaInfo { seq, info } => preview::arrived_media_info(s, seq, info),
        Msg::PreviewWaveform { seq, result } => preview::arrived_waveform(s, seq, result),
        Msg::PreviewStream { seq, result } => preview::arrived_stream(s, seq, result),
        Msg::PreviewOffice { seq, result } => preview::arrived_office(s, seq, result),
        Msg::CompareLoaded { seq, result } => compare::arrived(s, seq, result),
        Msg::WebpSaved { seq, path, result } => preview::webp_saved(s, seq, path, result),
        Msg::WebpReadyForCopy { seq, result } => preview::webp_ready_for_copy(s, seq, result, tx),
        #[cfg(not(target_os = "macos"))]
        Msg::PreviewPrinted { seq, result } => preview::printed(s, seq, result),
        Msg::Found { pane, request, result, info } => {
            if s.live[pane].load(Ordering::Relaxed) != request {
                return;
            }
            s.panes[pane].set_entries(result);
            if s.panes[pane].is_miller_split() {
                miller::sync_root_listed(&mut s.panes[pane]);
            } else if s.panes[pane].shown_mode() == crate::model::ViewMode::Details {
                expand::rebuild_pane(s, pane);
            }
            // Partial: asked again until every disk is read.
            if !info.indexing.is_empty() || info.service == finder::Service::Starting {
                s.found_again[pane] = now + FOUND_AGAIN;
                tx.wake_at(s.found_again[pane]);
            }
            s.found[pane] = Some(info);
            drop_stale_rename(s, pane);
        }
        Msg::Installed { reload, result } => {
            s.installing_finder = false;
            match result {
                Ok(m) => s.status = m,
                Err(m) => fail(s, m),
            }
            for p in 0..MAX_PANES {
                if reload.contains(&s.panes[p].loc) {
                    load(s, p);
                }
            }
        }
        Msg::Prop { id, update } => actions::props_update(s, id, update),
        Msg::Icon { key, rgba } => s.icons.arrived(key, rgba),
        Msg::Conflict(prompt) => actions::enqueue_conflict(s, *prompt),
        Msg::PluginMove(prompt) => actions::enqueue_plugin_move(s, *prompt),
        Msg::PluginTransfer(prompt) => actions::enqueue_plugin_transfer(s, *prompt),
        Msg::PluginCatalog(answer) => plugin_catalog::arrived(s, answer),
        Msg::PluginAction(action) => handle_plugin_action(s, *action),
        Msg::LoggedIn { pane, attempt, result } => {
            let current = s.login == Some(attempt);
            if current {
                s.login = None;
                s.notify_account();
            } else if result.is_err() {
                return;
            }
            match result {
                Ok((account, drive)) => {
                    openexplorer_gdrive::log(&format!("conta Google conectada: {}", account.email));
                    s.status = tr!("main.account_connected_email", email = account.email);
                    s.drives.insert(account.email.clone(), drive);
                    s.tree.account_added(&account.email);
                    let email = account.email.clone();
                    match s.accounts.iter_mut().find(|a| a.email == account.email) {
                        Some(a) => *a = account,
                        None => s.accounts.push(account),
                    }
                    navigate(s, pane, Location::drive(email, Space::MyDrive));
                }
                Err(e) => {
                    openexplorer_gdrive::log(&format!("erro login Google: {e}"));
                    fail(s, e);
                }
            }
        }
        Msg::Reached { pane, moves, result } => {
            // The pane moved on while the place was looked for.
            if s.panes[pane].moves != moves {
                return;
            }
            s.history.reached(pane, moves, result.is_ok());
            match result {
                Ok(to) => {
                    s.status.clear();
                    actions::arrive(s, pane, to);
                }
                Err(e) => fail(s, e),
            }
        }
        Msg::BookmarkMissing { id, message } => {
            actions::mark_bookmark_missing(s, &id);
            s.status = message;
        }
        Msg::BookmarkOk { id } => {
            actions::clear_bookmark_missing(s, &id);
        }
        Msg::NewFileDone { pane, loc, entry_id, name, res } => match res {
            Ok(()) => {
                let reveal_id = if entry_id.is_empty() { name.clone() } else { entry_id };
                finish_created_item(s, pane, &loc, Some((reveal_id, name)), None);
            }
            Err(e) => {
                if pane < MAX_PANES {
                    s.panes[pane].rename_after_reveal = false;
                }
                fail(s, e);
            }
        },
        Msg::ShellNewLoaded(templates) => {
            s.shell_new_templates = templates;
            let fixed = tree::fixed_icons(&s.places, &s.local_drives)
                .into_iter()
                .chain(sysicons::home_key())
                .chain(shell_new_icon_keys(&s.shell_new_templates));
            s.icons.refix(fixed, []);
        }
        Msg::TemplateCreated { pane, loc, result } => match result {
            Ok(created) => {
                let reveal = created.name.map(|name| (name.clone(), name));
                finish_created_item(s, pane, &loc, reveal, Some(created.should_rename));
            }
            Err(e) => fail(s, e),
        },
        Msg::Update(ans) => match ans {
            updater::Answer::Checked { manual, result } => {
                s.updater.checking = false;
                s.updater.checked_once = true;
                let now_unix = updater::now_unix();
                s.updater.last_checked = Some(now_unix);
                updater::record_check(now_unix);
                match result {
                    Ok(Some(rel)) => {
                        openexplorer_gdrive::log(&format!("atualização disponível: v{}", rel.version));
                        let already_staged_same = matches!(
                            &s.updater.download,
                            updater::DownloadState::Ready(st) if st.version == rel.version
                        );
                        // A download or install under way stays: a second one would write
                        // the same file.
                        let busy = matches!(s.updater.download, updater::DownloadState::Downloading { .. } | updater::DownloadState::Installing);
                        s.updater.release = Some(rel);
                        if !already_staged_same && !busy {
                            s.updater.download = updater::DownloadState::Idle;
                            if s.updater.support.is_ok()
                                && s.updater.offer(s.settings.auto_update) == Some(updater::Offer::Automatic)
                            {
                                actions::download_update(s);
                            }
                        }
                    }
                    Ok(None) => {
                        s.updater.check_error = None;
                        if manual {
                            s.status = tr!("main.youre_already_on_the_latest", version = updater::VERSION);
                        }
                    }
                    Err(e) => {
                        openexplorer_gdrive::log(&format!("erro verificar atualizações: {e}"));
                        s.updater.check_error = Some(e.clone());
                        if manual {
                            fail(s, e);
                        }
                    }
                }
            }
            updater::Answer::Progress { received, total } => {
                s.updater.download = updater::DownloadState::Downloading { received, total };
            }
            updater::Answer::Downloaded(result) => match result {
                Ok(staged) => {
                    openexplorer_gdrive::log(&format!("atualização baixada e verificada: v{}", staged.version));
                    s.updater.download = updater::DownloadState::Ready(staged);
                }
                Err(e) => {
                    openexplorer_gdrive::log(&format!("erro baixar atualização: {e}"));
                    s.updater.download = updater::DownloadState::Failed(e);
                }
            },
        },
    }
}

/// Action `poll` applies to the main window when Mica settings change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MicaSync {
    /// Set the theme color scheme first, then request the Windows backdrop material.
    Apply { scheme: rune::ColorScheme, backdrop: rune::WindowBackdrop },
    /// Fade-out finished: clear the Windows backdrop without reverting transparency.
    Clear,
    /// Wake again at the given clock timestamp once the fade-out finishes.
    WakeAt(f64),
}

/// Syncs the main window's Mica / Mica Alt / Acrylic backdrop state with `Opções`.
///
/// Turned on or switched between materials, the theme's color scheme is returned alongside the
/// backdrop so `poll` sends it first and a newly promoted transparent HWND gets the right tint.
/// Turned off, clearing waits `MICA_FADE` so the solid page fill fades in over it without flashing.
pub(crate) fn sync_mica_backdrop(
    want_mica: bool,
    material: crate::settings::Material,
    theme: crate::settings::Theme,
    now: f64,
) -> Option<MicaSync> {
    let want = want_mica.then_some(material);
    let asked = MICA_ASKED.with(std::cell::Cell::get);
    if let Some(material) = want {
        MICA_OFF_AT.with(|t| t.set(None));
        if asked != Some(material) {
            MICA_ASKED.with(|a| a.set(Some(material)));
            return Some(MicaSync::Apply { scheme: theme.color_scheme(), backdrop: material.backdrop() });
        }
    } else if asked.is_some() {
        let at = MICA_OFF_AT.with(|t| {
            let at = t.get().unwrap_or(now + MICA_FADE);
            t.set(Some(at));
            at
        });
        if now >= at {
            MICA_OFF_AT.with(|t| t.set(None));
            MICA_ASKED.with(|a| a.set(None));
            return Some(MicaSync::Clear);
        }
        return Some(MicaSync::WakeAt(at));
    }
    None
}

pub(crate) fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.is_placeholder {
        return false;
    }
    if s.headless {
        let mut changed = false;
        let mut for_picker = false;
        while let Ok(msg) = s.inbox.try_recv() {
            handle_msg(s, msg, now, tx, &mut changed, &mut for_picker);
        }
        dismiss_and_advance_dialogs(s, &mut changed);
        return changed;
    }
    if let Some(focused) = PENDING_MAIN_FOCUS.with(|c| c.take()) {
        main_focus(s, focused, tx);
    }
    for event in PENDING_POWER.with(|c| std::mem::take(&mut *c.borrow_mut())) {
        power::event(s, event, tx);
    }
    for status in PENDING_NETWORK.with(|c| std::mem::take(&mut *c.borrow_mut())) {
        power::network_event(s, status, tx);
    }
    window_place::write_when_rested(s, tx);
    // Mica follows Opções while the window lives; turning it on promotes the window to transparent
    // on Windows 11. Turned off, the view paints the window's own background at once and fades it
    // in over Mica, and Mica goes once that's done: taking it away first left a frame with nothing
    // behind the window, a flash. Another material takes the old one's place at once: the view
    // stays transparent meanwhile.
    match sync_mica_backdrop(s.settings.mica && cfg!(windows), s.settings.material, s.settings.theme, now) {
        Some(MicaSync::Apply { scheme, backdrop }) => {
            tx.set_color_scheme(scheme);
            tx.set_window_backdrop(backdrop);
        }
        Some(MicaSync::Clear) => tx.set_window_backdrop(rune::WindowBackdrop::None),
        Some(MicaSync::WakeAt(at)) => tx.wake_at(at),
        None => {}
    }
    // Each listing's file types get their icons asked for once.
    let versions = s.panes.each_ref().map(|p| p.version);
    if s.icons_for != versions {
        let relisted: Vec<usize> = (0..MAX_PANES).filter(|&p| s.icons_for[p] != versions[p]).collect();
        s.icons_for = versions;
        let keys = s.panes.iter().flat_map(|p| sysicons::keys_of(&p.entries, &p.loc)).collect();
        s.icons.show(keys);
        // The trees take in the folders a new listing shows.
        for p in relisted {
            tree::learn(s, p);
        }
    }
    // The 256 px icons only while a pane in view draws its icons past the 48 pt of the large
    // ones: Grid past its smallest size, Cards' two largest, or a smaller one zoomed by the
    // system's text size.
    let picker = s.picker_shown.then(|| &s.panes[PICKER_PANE]);
    let big = s.panes[..s.settings.pane_layout.count()].iter().chain(picker).any(|p| sysicons::wants_jumbo(p.shown_mode().tile_metrics().2, ui::text_zoom()));
    s.icons.set_big(big);
    let icons_came = s.icons.settle();
    if icons_came && !s.transfers.is_empty() {
        s.queue_version = s.queue_version.wrapping_add(1);
    }
    let mut changed = std::mem::take(&mut s.main_dirty) | icons_came;
    sync_plugin_roots(s);
    changed |= s.plugins.poll(now, tx);
    if let Some(err) = s.plugins.take_error() {
        fail(s, err);
        changed = true;
    }
    // What came for Procurar pasta's window (its pane's listing, its tree's folders, icons) is
    // taken in here: it's woken to draw it.
    let mut for_picker = icons_came;
    // List scrolled sideways to columns its view didn't build.
    for view in &s.views {
        changed |= view.columns_stale.replace(false);
    }
    // A viewport's content became wider or narrower than it: its bottom scroll bar comes or goes.
    changed |= scrollbars::take_stale();
    let notice_changed = notice(s, now, &mut |text, how| tx.announce(text, how));
    changed |= notice_changed;
    for_picker |= notice_changed;
    // The task editor's tip opens and closes on its own time.
    if s.tasks.editor.is_some() {
        changed |= tips::poll(&mut s.tasks.tip, now, tx);
    }
    if let Some(actions::Dialog::Options(opt)) = &mut s.dialog {
        changed |= opt.log_copy.poll(now);
    }
    if !s.dialog_in_picker
        && let Some(actions::Dialog::Share(sh)) = &mut s.dialog
    {
        changed |= sh.link_copy.poll(now);
    }
    // Smooth Ctrl+wheel / pinch zoom, keyboard selection glide, and sort row reorder animations.
    let mut anim_wake = false;
    for p in 0..MAX_PANES {
        changed |= s.zoom[p].tick(now);
        anim_wake |= s.zoom[p].is_animating();
        changed |= s.kbd_sel[p].tick(now);
        anim_wake |= s.kbd_sel[p].is_active();
        changed |= s.row_reorder[p].tick(now);
        anim_wake |= s.row_reorder[p].is_active();
        changed |= s.panes[p].expand.anim.tick(now);
        anim_wake |= s.panes[p].expand.anim.is_active();
    }
    if let Some(fade) = s.lasso_fade {
        changed = true;
        if fade.done(now) {
            s.lasso_fade = None;
        } else {
            anim_wake = true;
        }
    }
    // Clipboard Copy/Cut icon wiggle: it runs for a moment after the pick-up, and wakes only
    // while copied/cut items are visible in an open pane. A copy stays picked up after Colar,
    // so a wiggle without an end would redraw the window for as long as it shows them.
    if s.main_tab == MainTab::Explore
        && s.settings.clipboard_animated()
        && let Some(clip) = &s.clip
        && !clip.items.is_empty()
        && now - clip.picked_at < anim::WIGGLE_TOTAL
        && {
            let ids: std::collections::HashSet<&str> = clip.items.iter().map(|c| c.id.as_str()).collect();
            (0..s.settings.pane_layout.count()).any(|p| !s.tabs[p].is_picker() && s.panes[p].loc == clip.from && s.panes[p].entries.iter().any(|e| ids.contains(e.id.as_str())))
        }
    {
        changed = true;
        anim_wake = true;
    }
    if anim_wake {
        tx.wake_after(std::time::Duration::ZERO);
    }
    // A rectangle selection held past the list's edge scrolls it.
    if s.lasso.as_ref().is_some_and(|l| l.pane != PICKER_PANE) {
        changed |= lasso::step(s, now, tx);
    }
    // A local pane searches the computer as its field is typed in, once the keys pause.
    for p in 0..MAX_PANES {
        if s.search[p].text != s.typed[p].0 {
            s.typed[p] = (s.search[p].text.clone(), now + TYPING_PAUSE);
            tx.wake_at(now + TYPING_PAUSE);
        } else if s.typed[p].1 > 0.0 && now >= s.typed[p].1 {
            s.typed[p].1 = 0.0;
            if s.search[p].text != s.searched[p] {
                if s.panes[p].loc.is_local() || s.panes[p].loc == Location::Computer {
                    actions::search_computer(s, p);
                    changed = true;
                } else if let Location::Server { .. } = s.panes[p].loc {
                    actions::search_server(s, p);
                    changed = true;
                }
            }
        }
        if s.found_again[p] > 0.0 && now >= s.found_again[p] {
            s.found_again[p] = 0.0;
            if matches!(s.panes[p].loc, Location::Found(_)) && !s.panes[p].loading {
                load(s, p);
            }
        }
    }
    // Rows done leave the queue when Opções says so (the status line says how the job went);
    // cancelled and failed ones stay to be seen. While any runs, its thread wakes the window a few times a second.
    // A redraw is due while any row moves, and once more when the last one stops.
    let rows = s.transfers.len();
    if s.settings.clear_completed {
        s.transfers.retain(|t| !matches!(t.progress.stage(), ops::Stage::Done | ops::Stage::Skipped));
    }
    // The queue's menu goes with its row, and with the queue when that empties and hides.
    let gone = match &s.transfer_menu {
        Some((Some(row), _)) => !s.transfers.iter().any(|t| Arc::ptr_eq(&t.progress, row)),
        Some((None, _)) => s.transfers.is_empty(),
        None => false,
    };
    if gone {
        s.transfer_menu = None;
    }
    // Rows moving on change only their live values; the queue is built again when a row comes,
    // goes or changes stage.
    let live = s.transfers.iter().filter(|t| !t.progress.over()).count();
    let looks_changed = transfers::sync_looks(&s.transfers, &mut s.queue_looks);
    if looks_changed {
        s.queue_version += 1;
    }
    transfers::refresh(&s.transfers, &s.queue_totals, transfers::bar_width(s.layout.queue_cols[5]));
    changed |= looks_changed || live != s.transfers_live || s.transfers.len() != rows;
    s.transfers_live = live;
    changed |= actions::quit_question_done(s);
    while let Ok(msg) = s.inbox.try_recv() {
        handle_msg(s, msg, now, tx, &mut changed, &mut for_picker);
    }
    let moving_before = s.moving.len();
    s.moving.retain(transfers::Moving::is_active);
    if s.moving.len() != moving_before {
        s.moving_version += 1;
        changed = true;
    }
    let notice_changed = notice(s, now, &mut |text, how| tx.announce(text, how));
    changed |= notice_changed;
    for_picker |= notice_changed;
    s.notices.schedule_wake(now, tx);
    // Accounts on screen are asked what changed elsewhere, every few seconds; after the
    // messages, so a listing that just ended is read again here if changes came during it.
    if let Some(at) = power::poll(s, now) {
        tx.wake_at(at);
    }
    changed |= std::mem::take(&mut s.main_dirty);
    changed |= watch::tick(s, now, tx);
    // Scheduled tasks whose time came start, after the messages: a run that just ended frees
    // the way for the next.
    changed |= tasks::tick(s, tx, now);
    accounts::tick(s, now);
    if let Some(at) = accounts::next_ask(s) {
        tx.wake_at(at);
    }
    let (lw_changed, lw_picker) = local_watch::poll(s, now, tx);
    changed |= lw_changed;
    for_picker |= lw_picker;
    changed |= local_changed(s, now, tx);
    changed |= expand::tick_timers(s, tx, now);
    if let Some(at) = expand::next_timer_at(s) {
        tx.wake_at(at);
    }
    changed |= miller::tick_timers(s, tx, now);
    changed |= tick_spring_load(s, now, tx);
    // Procurar pasta's pane scrolls in its own window (see `poll_picker_window`).
    for p in (0..MAX_PANES).filter(|&p| p != PICKER_PANE) {
        changed |= bring_into_view(s, p, tx);
    }
    changed |= dragged_away(s, now, tx);
    changed |= preview::tick(s, now, tx);
    s.thumbs.sync_panes(&s.panes, s.previews.missing_codecs());
    let thumbs_came = s.thumbs.tick();
    changed |= thumbs_came;
    for_picker |= thumbs_came;
    s.previews.merge_missing_codecs(s.thumbs.missing_codecs());
    changed |= compare::tick(s, now, tx);
    if !s.is_placeholder && !in_scene() {
        if s.tray_memory.take_icon_resync() {
            s.icons_for = [u64::MAX; MAX_PANES];
            changed = true;
        }
        let now_inst = std::time::Instant::now();
        if s.tray_memory.should_trim(now_inst) {
            tray_memory::trim_caches(s);
            s.tray_memory.mark_trimmed();
        } else if let Some(delay) = s.tray_memory.next_poll_delay(now_inst) {
            tx.wake_after(delay);
        }
    }
    refresh_drive_map(s);
    // A drag of files held near the edge of a list or tree scrolls it.
    if autoscroll::tick(&mut s.autoscroll, &s.edges, |p| (ui::list_key(p), ui::tree_key(p)), ui::HEADER_H, now, tx) {
        changed |= drag_scrolled(s);
    }
    dismiss_and_advance_dialogs(s, &mut changed);
    notify_badge::poll(s);
    power::sync_keep_awake(s);
    if for_picker && s.picker_shown {
        s.notify_picker();
    }
    changed
}

/// Spring-loaded folder hover during drag-and-drop: after 600 ms over a collapsed Details folder
/// or a Miller folder, opens it automatically.
fn tick_spring_load(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    const SPRING_LOAD_SECS: f64 = 0.60;
    let Some(sl) = &s.spring_load else {
        return false;
    };
    let due = sl.hovered_since + SPRING_LOAD_SECS;
    if now < due {
        tx.wake_at(due);
        return false;
    }
    let Some(sl) = s.spring_load.take() else {
        return false;
    };
    if sl.pane >= MAX_PANES || s.panes[sl.pane].moves != sl.moves || s.tabs[sl.pane].is_picker() {
        return false;
    }
    let is_split = s.panes[sl.pane].is_miller_split();
    let mode = s.panes[sl.pane].shown_mode();
    if is_split {
        let (col_idx, entry_id) = match crate::dnd::parse_miller_spring_key(&sl.key) {
            Some((c, id)) => (c, id),
            None => (s.panes[sl.pane].miller.active_col, sl.key.as_str()),
        };
        if let Some(entry) = s.panes[sl.pane]
            .miller
            .cols
            .get(col_idx)
            .and_then(|c| c.entry(entry_id))
            .filter(|e| e.is_dir)
            .cloned()
        {
            if s.settings.animations {
                tx.animated();
            }
            miller::open_folder_at(s, tx, sl.pane, col_idx, &entry, false);
            return true;
        }
    } else if mode == crate::model::ViewMode::Details
        && s.settings.expandable_folders
        && !s.panes[sl.pane].expand.expanded.contains(&sl.key)
    {
        expand::expand_node(s, tx, sl.pane, &sl.key);
        return true;
    }
    false
}

/// What pane `p` brings into view once it shows it, in the window `tx` draws (the main
/// window's, or Procurar pasta's for its pane): the item of Mostrar na pasta once its folder
/// lists it, and the tree's node of the folder shown. Also closes the address field the
/// keyboard left. Whether anything changed.
pub(crate) fn bring_into_view(s: &mut State, p: usize, tx: &mut Tx) -> bool {
    let mut changed = false;
    // The address field closes when the keyboard leaves it (a click elsewhere), not for its own
    // right-click menu, which holds the keyboard while it shows.
    let its_menu = s.address_field_menu.is_some_and(|(mp, _)| mp == p);
    if !its_menu && s.address[p].as_ref().is_some_and(|a| !a.focused) {
        s.address[p] = None;
        changed = true;
    }
    // Mostrar na pasta: the item is selected and brought into view once its folder lists it.
    let reveal_target = s.panes[p].reveal.clone();
    if let Some((id, name)) = reveal_target {
        if let Some(i) = s.panes[p].index_of(&id) {
            let pane = &mut s.panes[p];
            let start_rename = std::mem::take(&mut pane.rename_after_reveal);
            let entry_for_rename = start_rename.then(|| pane.entries[i].clone());
            pane.reveal = None;
            pane.pending_scroll_restore = false;
            pane.selected = [id.clone()].into();
            pane.cursor = Some(id.clone());
            pane.anchor = Some(id.clone());
            s.kbd_sel[p].stop();
            if pane.is_miller_split() {
                let active_col = pane.miller.active_col;
                if let Some(col) = pane.miller.cols.get_mut(active_col) {
                    col.selected = [id.clone()].into();
                    col.cursor = Some(id.clone());
                    col.anchor = Some(id.clone());
                    col.version += 1;
                }
                tx.scroll_into_view_in(miller::col_key(p, active_col), miller::col_row_key(active_col, &id));
            } else {
                reveal(s, p, i, &id, tx);
            }
            if let Some(entry) = entry_for_rename {
                s.name_edit = actions::name_field(&entry);
                s.renaming_loc = Some(s.panes[p].loc.clone());
                s.renaming_key = None;
                s.renaming = Some((p, entry));
            } else if s.dialog.is_none()
                && s.renaming.is_none()
                && s.address[p].is_none()
                && ((s.main_tab == MainTab::Explore && s.active == p) || p == PICKER_PANE)
                && !tx.text_focused()
            {
                tx.focus(crate::pane_key(p), false);
            }
            changed = true;
        } else if !s.panes[p].loading {
            let pane = &mut s.panes[p];
            pane.reveal = None;
            pane.rename_after_reveal = false;
            if pane.error.is_none() {
                s.status = tr!("main.name_is_no_longer_in", name);
                changed = true;
            }
        }
    }
    // The tree brings the folder its pane shows into view, once that's in the tree.
    if tree::following(s, p) {
        let lines = tree::lines(s, p);
        if let Some(key) = tree::to_reveal(s, p, &lines) {
            tx.scroll_into_view_in(ui::tree_key(p), format!("t:{key}"));
            changed = true;
        }
    }
    changed
}

/// Arms `pane.reveal` when a background create/rename finishes on `pane` while it still shows `loc`.
fn arm_reveal(s: &mut State, pane: usize, loc: &Location, id: String, name: String) {
    if pane >= MAX_PANES || s.panes[pane].loc != *loc {
        return;
    }
    if loc.finds() || loc.is_drive_search() {
        return;
    }
    if !s.settings.show_hidden && name.starts_with('.') && (loc.is_local() || matches!(loc, Location::Server { .. })) {
        return;
    }
    let target = &mut s.panes[pane];
    target.set_reveal(Some((id, name)));
    target.rename_after_reveal = false;
}

/// Sincronizar's Procurar pasta window: placed and sized as it opens, its pane's views kept in
/// Invalidates the cache for `loc`, refreshes all panes showing it, and optionally sets status,
/// reveal target, and `rename_after_reveal` on `pane`.
fn finish_created_item(
    s: &mut State,
    pane: usize,
    loc: &Location,
    reveal: Option<(String, String)>,
    rename_after_reveal: Option<bool>,
) {
    changed_here(s, std::slice::from_ref(loc));
    local_watch::on_self_reload_locs(s, std::slice::from_ref(loc));
    if let Some((reveal_id, name)) = reveal {
        s.status = tr!("actions.file_shown_name_created", shown_name = &name);
        if pane < MAX_PANES && s.panes[pane].loc == *loc {
            refresh(s, pane);
            s.panes[pane].set_reveal(Some((reveal_id, name)));
            if let Some(should_rename) = rename_after_reveal {
                s.panes[pane].rename_after_reveal = should_rename;
            }
        }
        for q in 0..MAX_PANES {
            if q != pane && s.panes[q].loc == *loc {
                refresh(s, q);
            }
        }
    } else {
        for q in 0..MAX_PANES {
            if s.panes[q].loc == *loc {
                refresh(s, q);
            }
        }
    }
}

