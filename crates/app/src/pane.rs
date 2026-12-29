//! Pane navigation, directory listing, Drive account bridge, view modes, and sort state.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::time::SystemTime;

use openexplorer_gdrive::store::{self, StoredAccount};
use openexplorer_gdrive::{ClientConfig, Drive, DriveFile, oauth};
use openexplorer_i18n::{t, tr};
use rune::{Key, Mods, Tx, Waker};

use crate::layout::{MAX_PANES, PICKER_PANE};
use crate::model::{Entry, Location, SortCol, Space};
use crate::{
    MainTab, Msg, Part, State, accounts, actions, anim, background, box_cloud, cache, catch_panic, dropbox,
    encrypted, fail, finder, layout, layouts, model, mounts, network, onedrive, plugins,
    scroll_anchor, servers, settings, tabs, tree, ui, watch,
};

pub(crate) fn entry_of(f: DriveFile) -> Entry {
    Entry { id: f.id, name: f.name, is_dir: f.is_dir, size: f.size, modified: f.modified, target: f.target, mime: Some(f.mime), md5: f.md5, starred: f.starred, drive_origin: None }
}

/// Builds the column-4 origin metadata for a Google Drive search hit.
pub(crate) fn make_drive_origin(email: &str, f: &DriveFile, sd_names: &HashMap<String, String>, include_account: bool) -> model::DriveOrigin {
    let (shared_drive, place) = if let Some(sd_id) = &f.drive_id {
        let raw_name = sd_names.get(sd_id).cloned().unwrap_or_else(|| t!("main.shared_drive").into());
        let shown_name = model::shown(&raw_name);
        (Some((sd_id.clone(), raw_name)), shown_name)
    } else if f.owned_by_me == Some(true) {
        (None, t!("common.my_drive").into())
    } else {
        (None, t!("common.shared_with_me").into())
    };
    let label = if include_account { format!("{email} · {place}") } else { place };
    model::DriveOrigin {
        email: email.to_string(),
        shared_drive,
        owned_by_me: f.owned_by_me.unwrap_or(false),
        label,
    }
}

/// Lists `email`'s shared drives on a thread of their own and sends their names
/// ([`Msg::SharedDrives`]), so a search's results don't wait for them: they show "Drive
/// compartilhado" until the names come, then take them ([`name_shared_drives`]).
pub(crate) fn learn_shared_drives(drive: &Arc<Drive>, email: &str, out: &Sender<Msg>, wake: &Option<Waker>) {
    let (drive, email, out, wake) = (drive.clone(), email.to_string(), out.clone(), wake.clone());
    std::thread::spawn(move || {
        if let Ok(list) = drive.shared_drives() {
            let roles = list.iter().map(|d| (d.id.clone(), d.capabilities.clone())).collect();
            let names = list.into_iter().map(|d| (d.id, d.name)).collect();
            let _ = out.send(Msg::SharedDrives { email, names, roles });
            if let Some(w) = wake {
                w();
            }
        }
    });
}

/// The results of Drive searches on screen take `email`'s shared drives' names, now known.
pub(crate) fn name_shared_drives(s: &mut State, email: &str) {
    let Some(names) = s.shared_drive_names.get(email) else { return };
    for pane in &mut s.panes {
        if !pane.loc.is_drive_search() {
            continue;
        }
        let every_account = matches!(pane.loc, Location::DriveSearch(_));
        let mut renamed = false;
        for e in &mut pane.entries {
            let Some(o) = e.drive_origin.as_deref_mut() else { continue };
            let Some((id, name)) = o.shared_drive.as_mut() else { continue };
            let Some(real) = names.get(id.as_str()) else { continue };
            if o.email != email || name == real {
                continue;
            }
            name.clone_from(real);
            let place = model::shown(real);
            o.label = if every_account { format!("{email} · {place}") } else { place };
            renamed = true;
        }
        if renamed {
            pane.sort_entries();
            pane.version += 1;
        }
    }
}

pub(crate) fn entry_of_search(email: &str, f: DriveFile, sd_names: &HashMap<String, String>, include_account: bool) -> Entry {
    let origin = make_drive_origin(email, &f, sd_names, include_account);
    Entry { drive_origin: Some(Box::new(origin)), ..entry_of(f) }
}

pub(crate) fn pane_key(p: usize) -> String {
    format!("pane-{p}")
}

/// Whether the focused element (its key, as [`rune::Tx::focused`] names it) is the name field
/// of a rename in place (see `ui::rename_field`).
pub(crate) fn rename_focused(focused: &str) -> bool {
    focused == "rename-input" || focused.ends_with("/rename-input")
}

pub(crate) fn row_key(id: &str) -> String {
    format!("r:{id}")
}

// ---------------------------------------------------------------------------------------------
// Accounts

/// Opens a stored account: reads the client file and the credential store, so it runs off the
/// UI thread.
pub(crate) fn open_drive(email: &str) -> Result<Arc<Drive>, String> {
    // The client it signed in with: its refresh token is that client's.
    let cfg = ClientConfig::for_account(&store::client_of(email))?;
    let token = store::refresh_token(email)?;
    Ok(Arc::new(Drive::new(cfg, token)))
}

/// An account as a background job reaches it: by e-mail, with the [`Drive`] the app already
/// keeps for it, if any. Taken on the UI thread, opened on the job's.
pub(crate) struct AccountRef {
    pub(crate) email: String,
    pub(crate) kept: Option<Arc<Drive>>,
}

impl AccountRef {
    pub(crate) fn of(s: &State, email: &str) -> AccountRef {
        AccountRef { email: email.to_string(), kept: s.drives.get(email).cloned() }
    }

    /// The account's Drive: the one kept, or one opened now and handed to `poll` through
    /// `emit` to keep, so the next job finds it.
    pub(crate) fn open(self, emit: &dyn Fn(Msg)) -> Result<Arc<Drive>, String> {
        if let Some(drive) = self.kept {
            return Ok(drive);
        }
        let drive = open_drive(&self.email)?;
        emit(Msg::Opened { email: self.email, drive: drive.clone() });
        Ok(drive)
    }
}

/// Keeps an account a background job had to open, if it's still connected.
pub(crate) fn keep_drive(s: &mut State, email: String, drive: Arc<Drive>) {
    if s.accounts.iter().any(|a| a.email == email) {
        s.drives.entry(email).or_insert(drive);
    }
}

/// [`drive_task`] with two accounts' Drives: `work` gets `a`'s, then `b`'s.
pub(crate) fn drive_task_two<T>(
    s: &State,
    a: &str,
    b: &str,
    doing: &'static str,
    work: impl FnOnce(&Drive, &Drive) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
) {
    let (first, second) = (AccountRef::of(s, a), AccountRef::of(s, b));
    background(s, move |emit| {
        let result = first.open(emit).and_then(|da| second.open(emit).and_then(|db| catch_panic(doing, || work(&da, &db))));
        emit(done(result));
    });
}

/// Runs `work` with `email`'s Drive on a background thread, then emits the message `done`
/// makes of what it gave. `doing` names the work in the error a panic in it ends with ("ler a
/// cota").
pub(crate) fn drive_task<T>(
    s: &State,
    email: &str,
    doing: &'static str,
    work: impl FnOnce(&Drive) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
) {
    let account = AccountRef::of(s, email);
    background(s, move |emit| {
        let result = account.open(emit).and_then(|drive| catch_panic(doing, || work(&drive)));
        emit(done(result));
    });
}

pub(crate) fn connect_with(s: &mut State, p: usize, cfg: ClientConfig, tx: &mut Tx) -> Result<(), String> {
    let pending = oauth::begin(&cfg)?;
    tx.open_url(&pending.url).map_err(|e| tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)))?;
    s.logins += 1;
    let attempt = s.logins;
    s.login = Some(attempt);
    s.status = t!("main.sign_in_in_the_browser").into();
    background(s, move |emit| {
        let result = catch_panic(t!("main.connect"), || {
            let tokens = pending.finish(&cfg)?;
            let client_id = cfg.client_id.clone();
            let drive = Drive::from_login(cfg, &tokens)?;
            let who = drive.about()?;
            let account = StoredAccount { email: who.email, name: who.name, client_id };
            store::save(account.clone(), drive.refresh_token())?;
            Ok((account, Arc::new(drive)))
        });
        emit(Msg::LoggedIn { pane: p, attempt, result });
    });
    Ok(())
}

pub(crate) fn disconnect(s: &mut State, email: &str) {
    if let Err(e) = store::remove(email) {
        fail(s, e);
        return;
    }
    s.drives.remove(email);
    s.shared_drive_names.remove(email);
    s.shared_drive_roles.remove(email);
    s.quotas.remove(email);
    s.cache.forget(email);
    s.tree.forget(email);
    s.watch.remove(email);
    s.accounts.retain(|a| a.email != email);
    let show_hidden = s.settings.show_hidden;
    let enabled = s.settings.expandable_folders;
    for p in 0..MAX_PANES {
        let gone = |l: &Location| matches!(l, Location::Drive { email: e, .. } if e == email);
        s.panes[p].back.retain(|l| !gone(l));
        s.panes[p].forward.retain(|l| !gone(l));
        crate::expand::purge_matching_locations(&mut s.panes[p], gone, show_hidden, enabled);
        let miller_root_gone = crate::miller::purge_matching_locations_live(s, p, gone);
        if !s.tabs[p].is_picker() {
            if miller_root_gone || matches!(&s.panes[p].loc, Location::Drive { email: e, .. } if e == email) {
                switch(s, p, Location::Mock(Vec::new()));
            } else if matches!(&s.panes[p].loc, Location::DriveSearch(_)) {
                if s.accounts.is_empty() {
                    switch(s, p, Location::Mock(Vec::new()));
                } else {
                    load(s, p);
                }
            }
        }
    }
    s.clip_extra.retain(|(l, _)| !matches!(l, Location::Drive { email: e, .. } if e == email));
    if s.accounts.is_empty() {
        s.clip_extra.retain(|(l, _)| !matches!(l, Location::DriveSearch(_)));
    }
    tabs::purge_locations(s, |l| matches!(l, Location::Drive { email: e, .. } if e == email), &Location::Mock(Vec::new()));
    if s.accounts.is_empty() {
        tabs::purge_locations(s, |l| matches!(l, Location::DriveSearch(_)), &Location::Mock(Vec::new()));
    }
    s.status = tr!("main.account_disconnected_email", email);
}

/// Asks Drive how much of `email`'s storage is used, on a background thread; the status bar
/// keeps showing the last answer meanwhile.
pub(crate) fn ask_quota(s: &mut State, email: &str) {
    if !s.accounts.iter().any(|a| a.email == email) {
        return;
    }
    s.quotas.entry(email.to_string()).or_insert(None);
    let who = email.to_string();
    drive_task(s, email, t!("common.read_the_storage_quota"), |d| d.quota(), move |result| Msg::Quota { email: who, result });
}

/// Ensures every connected cloud account has requested its storage quota at least once.
pub(crate) fn ensure_all_quotas(s: &mut State) {
    let emails: Vec<String> = s.accounts.iter().filter(|a| !s.quotas.contains_key(&a.email)).map(|a| a.email.clone()).collect();
    for email in emails {
        ask_quota(s, &email);
    }
    let pending: Vec<openexplorer_remote::Server> = s.servers.list.iter().filter(|sv| accounts::quota_unasked(s, sv)).cloned().collect();
    for sv in pending {
        accounts::ask_quota(s, &sv);
    }
}

/// Refreshes storage quotas for all connected cloud accounts.
pub(crate) fn refresh_all_quotas(s: &mut State) {
    let emails: Vec<String> = s.accounts.iter().map(|a| a.email.clone()).collect();
    for email in emails {
        ask_quota(s, &email);
    }
    let clouds: Vec<openexplorer_remote::Server> = s.servers.list.iter().filter(|sv| accounts::Account::of(sv).is_some()).cloned().collect();
    for sv in clouds {
        accounts::ask_quota(s, &sv);
    }
}

pub(crate) fn set_main_tab(s: &mut State, tab: MainTab) {
    s.main_tab = tab;
    s.view_menu_open = false;
    s.more_menu_open = false;
    s.view_mode_menu = None;
    s.pane_new_menu = None;
    s.pane_sort_menu = None;
    s.search_scope_menu = None;
    if tab != MainTab::Explore {
        s.sidebar_customize = None;
        s.sidebar_section_menu = None;
        s.place_drag = None;
        s.section_drag = None;
        s.sidebar_section_drag = None;
    }
    if tab == MainTab::Accounts {
        ensure_all_quotas(s);
    }
}

/// Switches between 1, 2, and 4 visible panes in `Explorar`, persisting the choice.
pub(crate) fn set_pane_layout(s: &mut State, layout: settings::PaneLayout) {
    let before = s.settings.pane_layout.count();
    s.settings.pane_layout = layout;
    s.settings.save();
    s.view_menu_open = false;
    s.view_mode_menu = None;
    s.pane_new_menu = None;
    s.pane_sort_menu = None;
    s.search_scope_menu = None;
    s.menu = None;
    s.tree_menu = None;
    s.sidebar_customize = None;
    s.sidebar_section_menu = None;
    s.place_drag = None;
    s.section_drag = None;
    s.sidebar_section_drag = None;
    s.address_menu = None;
    s.tab_menu = None;
    s.address_field_menu = None;
    let count = layout.count();
    if s.active >= count {
        s.active = 0;
    }
    // A pane shown again is read again: while hidden it wasn't watched (B2's polling skips it).
    for p in before..count {
        if !s.tabs[p].is_picker() {
            load(s, p);
            if s.panes[p].is_miller_split() {
                let _ = crate::miller::refresh_local_if_changed(s, p, false);
            } else if s.panes[p].shown_mode() == model::ViewMode::Details {
                let _ = crate::expand::refresh_local_if_changed(s, p, false);
            }
        }
    }
    if s.renaming.as_ref().is_some_and(|(p, _)| *p >= count) {
        actions::cancel_rename(s);
    }
    if s.lasso.as_ref().is_some_and(|l| l.pane >= count) {
        s.lasso = None;
    }
    s.main_tab = MainTab::Explore;
    sync_plugin_roots(s);
    crate::local_watch::sync(s);
}

/// Keeps plugin filesystem confinement aligned with the local folders whose plugin views are
/// currently visible on screen.
pub(crate) fn sync_plugin_roots(s: &State) {
    if !s.plugins.has_plugins() {
        s.plugins.sync_roots(&[], &[]);
        return;
    }
    if s.main_tab != MainTab::Explore {
        s.plugins.sync_roots(&[], &[]);
        return;
    }
    let count = s.settings.pane_layout.count();
    let mut views: Vec<&std::path::Path> = Vec::new();
    let mut locals: Vec<&std::path::Path> = Vec::new();
    for p in 0..count {
        if !s.tabs[p].is_picker()
            && let Location::Local(dir) = &s.panes[p].loc
        {
            locals.push(dir.as_path());
            if s.panes[p].has_active_plugin_view() {
                views.push(dir.as_path());
            }
        }
    }
    s.plugins.sync_roots(&views, &locals);
}

/// Sets how pane `p` shows its items (Details, List, or Cards or Grid at a size), picked by hand:
/// with Adaptive layout on, its folder keeps it. The view popover stays open: its slider and
/// switches are used on the layout just picked.
pub(crate) fn set_view_mode(s: &mut State, p: usize, mode: model::ViewMode) {
    s.active = p;
    // Este Computador always shows tiles: its folders keep the mode the user picked.
    if s.panes[p].loc == Location::Computer {
        return;
    }
    apply_view_mode(s, p, mode);
    remember_layout(s, p);
    let had_plugin_view = s.panes[p].plugin_view.take().is_some();
    if had_plugin_view
        && p != layout::PICKER_PANE
        && let Location::Local(dir) = s.panes[p].loc.clone()
    {
        s.plugins.remember_folder_view(&dir, None);
        s.plugins.sync_folder_view(&dir, &mut s.panes, &mut s.tabs);
    }
    sync_plugin_roots(s);
}

/// Pane `p` shows its items as `mode`. If side-by-side Miller columns are open, closes the split
/// cleanly so the pane returns to full-width rendering in `mode`.
pub(crate) fn apply_view_mode(s: &mut State, p: usize, mode: model::ViewMode) {
    let prev = s.panes[p].view_mode;
    if prev != mode && s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
        actions::cancel_rename(s);
    }
    if s.panes[p].is_miller_split() {
        crate::miller::close_split(s, p, None);
    }
    if prev == model::ViewMode::Details && mode != model::ViewMode::Details {
        s.panes[p].expand.clear();
        s.panes[p].prune_selection();
    }
    s.panes[p].view_mode = mode;
    if mode == model::ViewMode::Details {
        crate::expand::rebuild_pane(s, p);
    }
    // Page Up and Page Down move by the new layout's page at once, not the old one's until the
    // window is resized (a laid-out viewport only reports a change of its own size).
    let [_, _, w, h] = s.views[p].rect;
    if w > 0.0 && h > 0.0 {
        ui::fit_view(s, p);
    }
    if s.lasso.as_ref().is_some_and(|l| l.pane == p) {
        s.lasso = None;
    }
}

/// Toggles inline expandable folders in Details view, persisting the preference and rebuilding
/// every pane's visible tree rows.
pub(crate) fn toggle_expandable_folders(s: &mut State) {
    s.settings.expandable_folders = !s.settings.expandable_folders;
    s.settings.save();
    if !s.settings.expandable_folders
        && s.renaming_key.as_deref().is_some_and(crate::expand::is_nested_key)
    {
        actions::cancel_rename(s);
    }
    for p in 0..MAX_PANES {
        if !s.settings.expandable_folders {
            s.panes[p].expand.clear();
            s.panes[p].prune_selection();
            for slot in &mut s.tabs[p].items {
                if let Some(pane) = &mut slot.pane {
                    pane.expand.clear();
                    pane.prune_selection();
                }
            }
        }
        crate::expand::rebuild_pane(s, p);
        s.panes[p].version += 1;
    }
}

/// Toggles side-by-side Miller columns, persisting the preference and closing any open splits
/// across all active and stashed panes when turned off.
pub(crate) fn toggle_side_columns(s: &mut State, tx: &mut Tx) {
    s.settings.side_columns = !s.settings.side_columns;
    s.settings.save();
    for p in 0..MAX_PANES {
        if !s.settings.side_columns {
            if s.panes[p].is_miller_split() {
                crate::miller::close_split(s, p, Some(tx));
            }
            for slot in &mut s.tabs[p].items {
                if let Some(pane) = &mut slot.pane
                    && pane.is_miller_split()
                {
                    let (_, reload_root, _) = crate::miller::close_split_pane(pane);
                    if reload_root {
                        pane.loading = true;
                    }
                }
            }
        }
        s.panes[p].version += 1;
    }
}

/// Sets pane `p` to stop `stop` of the view popover's Size slider: Grid's or Cards' tile size, or
/// Details' row height (its zoom, gliding there when zoom animations are on). List has no sizes.
/// `done`: the slider let go (or a key's step), when Adaptive layout keeps Cards' or Grid's size.
pub(crate) fn set_view_size(s: &mut State, p: usize, stop: usize, done: bool, tx: &mut Tx) {
    if s.panes[p].loc == Location::Computer {
        return;
    }
    let stop = stop.min(model::ViewMode::GRID_STOPS - 1);
    let mode = s.panes[p].view_mode;
    // The layout before this gesture: where its drag began, or for a key's step, the one shown.
    let began = match s.size_from.take() {
        Some((from, before)) if from == p => before,
        _ => mode,
    };
    if !done {
        s.size_from = Some((p, began));
    }
    if done && mode.stop().is_some() {
        let picked = mode.at_stop(stop as u8);
        apply_view_mode(s, p, picked);
        // Kept only when the hand changed it: a release where the drag began keeps nothing (the
        // folder may show a guess).
        if picked != began {
            remember_layout(s, p);
        }
        return;
    }
    match mode {
        model::ViewMode::Grid(now) | model::ViewMode::Cards(now) if usize::from(now) != stop => apply_view_mode(s, p, mode.at_stop(stop as u8)),
        model::ViewMode::Details => {
            let moved = s.zoom[p].set_row_height(anim::DETAILS_STOPS[stop], s.now, s.settings.zoom_animated());
            if moved && s.zoom[p].is_animating() {
                tx.wake_after(std::time::Duration::ZERO);
            }
        }
        _ => {}
    }
}

/// With Adaptive layout on, pane `p`'s folder keeps the layout it was just given by hand, and
/// this visit's layout is settled: its listing coming in doesn't change it.
pub(crate) fn remember_layout(s: &mut State, p: usize) {
    if !s.settings.adaptive_layout || p == PICKER_PANE {
        return;
    }
    let pane = &mut s.panes[p];
    pane.adapted = Some(pane.moves);
    if let Some(key) = layouts::folder_key(&pane.loc) {
        s.layouts.remember(&key, pane.view_mode);
    }
}

/// Adaptive layout, as pane `p`'s folder's items come in: once a visit, the layout the folder was
/// last given by hand, or for one never given any, Grid when it holds mostly pictures and videos
/// and Details otherwise (`layouts::guess`). Nothing is remembered: only a hand's pick is. Not in
/// Select folder's pane, nor for a search's results or This PC.
pub(crate) fn adapt(s: &mut State, p: usize) {
    let pane = &s.panes[p];
    if !s.settings.adaptive_layout || p == PICKER_PANE || pane.adapted == Some(pane.moves) {
        return;
    }
    let Some(key) = layouts::folder_key(&pane.loc) else { return };
    let mode = s.layouts.get(&key).unwrap_or_else(|| layouts::guess(&pane.entries));
    s.panes[p].adapted = Some(s.panes[p].moves);
    if s.panes[p].view_mode != mode {
        if s.panes[p].is_miller_split() {
            s.panes[p].view_mode = mode;
        } else {
            apply_view_mode(s, p, mode);
        }
    }
}

/// Adaptive layout turned on: the folders in view take their layouts now; one still being read
/// takes its own when its items come in.
pub(crate) fn adapt_shown(s: &mut State) {
    for strip in &mut s.tabs {
        for slot in &mut strip.items {
            if let Some(pane) = &mut slot.pane {
                pane.adapted = None;
            }
        }
    }
    for p in 0..MAX_PANES {
        if p != PICKER_PANE {
            s.panes[p].adapted = None;
        }
    }
    for p in 0..s.settings.pane_layout.count() {
        if !s.panes[p].loading {
            adapt(s, p);
        }
    }
}

/// Opens `loc` in pane `p` (0 = left, 1 = right) and switches to `Explorar`.
pub(crate) fn open_account_in_pane(s: &mut State, p: usize, loc: Location) {
    s.main_tab = MainTab::Explore;
    if s.tabs[p].is_picker() {
        tabs::open_new_tab(s, p, loc);
    } else {
        navigate(s, p, loc);
    }
}

// ---------------------------------------------------------------------------------------------
// Navigation

/// Lists the pane's current folder again, whole: Atualizar, and every reload after a change.
pub(crate) fn load(s: &mut State, p: usize) {
    list(s, p, true);
}

/// Keeps visible local folders fresh: directories actively watched by [`crate::local_watch`]
/// update immediately via native OS notifications (skipping this check). Uncovered local folders
/// (removable USB drives, failed/unsupported watches) fall back to checking their modified time
/// once a second without holding open handles. Folders a server answers for have no time recorded
/// when listed (see [`mounts::on_local_disk`]) and keep Atualizar only, since asking a computer
/// that's off would hold the window. Whether a pane's listing was read again.
pub(crate) fn local_changed(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    if s.local_watch.is_paused() {
        return false;
    }
    let shown = 0..s.settings.pane_layout.count();
    let any_uncovered = shown.clone().any(|p| {
        if s.tabs[p].is_picker() {
            return false;
        }
        let pane = &s.panes[p];
        if pane.is_miller_split() {
            return pane.miller.has_uncovered_local(&s.local_watch);
        }
        let root_uncovered = matches!(
            (&pane.loc, &pane.folder_time),
            (Location::Local(dir), Some((read, _))) if read == dir && !s.local_watch.covers_dir(dir)
        );
        root_uncovered || pane.expand.has_uncovered_local(&s.local_watch)
    });
    if !any_uncovered {
        return false;
    }
    if now < s.local_check_at {
        tx.wake_at(s.local_check_at);
        return false;
    }
    s.local_check_at = now + 1.0;
    tx.wake_at(s.local_check_at);
    let mut changed = false;
    for p in shown {
        if s.tabs[p].is_picker() {
            continue;
        }
        if s.panes[p].is_miller_split() {
            changed |= crate::miller::refresh_local_if_changed(s, p, true);
            continue;
        }
        let pane = &s.panes[p];
        if let (Location::Local(dir), Some((read, time))) = (&pane.loc, &pane.folder_time)
            && read == dir
            && !s.local_watch.covers_dir(dir)
            && !crate::local_watch::is_dir_suppressed(s, dir)
            && !pane.loading
            && model::folder_time(dir) != *time
            && !crate::transfers::has_moving_in(&s.moving, &pane.loc)
        {
            scroll_anchor::capture_for_refresh(s, p, tx);
            load(s, p);
            changed = true;
        }
        changed |= crate::expand::refresh_local_if_changed(s, p, true);
    }
    changed
}

/// The disks or their names changed: the panes showing Este Computador list them again.
pub(crate) fn computer_changed(s: &mut State) {
    for p in 0..MAX_PANES {
        if s.panes[p].loc == Location::Computer {
            load(s, p);
        }
    }
}

/// Este Computador's rows: the disks the app keeps, by the names the system gave.
pub(crate) fn computer_entries(s: &State) -> Vec<Entry> {
    s.local_drives
        .iter()
        .map(|(root, kind)| {
            let id = mounts::disk_id(root);
            Entry { id, name: tree::disk_name(s, root, *kind), is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }
        })
        .collect()
}

/// Programmatic reload of pane `p`: keeps healthy OS watches and reset backoff intact.
pub(crate) fn refresh(s: &mut State, p: usize) {
    refresh_inner(s, p, false);
}

/// Explicit manual Atualizar (F5 / Ctrl+R / Reload button / context menu): also clears failed
/// watch marks and forces the watcher to re-arm.
pub(crate) fn refresh_manual(s: &mut State, p: usize) {
    refresh_inner(s, p, true);
}

fn refresh_inner(s: &mut State, p: usize, force_rearm: bool) {
    // Este Computador: the disks read again, a `subst` the system didn't tell about too.
    if s.panes[p].loc == Location::Computer {
        tree::read_drives(s);
        tree::read_drive_names(s);
        tree::read_space(s);
    }
    dropbox::forget_shown(s, p);
    onedrive::forget_shown(s, p);
    box_cloud::forget_shown(s, p);
    let mut local_dirs = Vec::new();
    if let Location::Local(dir) = &s.panes[p].loc {
        local_dirs.push(dir.clone());
    }
    local_dirs.extend(
        s.panes[p]
            .expand
            .expanded
            .iter()
            .filter_map(|key| match s.panes[p].expand.nodes.get(key) {
                Some(crate::expand::ChildState::Ready { loc: Location::Local(d), .. }
                | crate::expand::ChildState::Failed { loc: Location::Local(d), .. }) => Some(d.clone()),
                _ => None,
            })
            .chain(s.panes[p].miller.cols.iter().filter_map(|c| match &c.loc {
                Location::Local(d) => Some(d.clone()),
                _ => None,
            })),
    );
    for dir in &local_dirs {
        s.local_watch.on_self_reload(dir);
    }
    if force_rearm {
        s.local_watch.clear_failed_many(&local_dirs);
    }
    s.panes[p].expand.clear_cache();
    s.panes[p].miller.clear_cache();
    load(s, p);
    let mut dummy_tx = Tx::default();
    if s.panes[p].expand.has_expanded() {
        crate::expand::reload_all_expanded(s, &mut dummy_tx, p);
    }
    if s.panes[p].is_miller_split() {
        crate::miller::reload_all_cols(s, &mut dummy_tx, p, true);
    }
    if let Some(w) = &s.waker {
        w();
    }
}
/// Starts shared-drive name discovery alongside a Drive search when not cached yet.
fn init_shared_drives_discovery(
    cached_sd: Option<HashMap<String, String>>,
    drive: &Arc<Drive>,
    email: &str,
    out: &Sender<Msg>,
    wake: &Option<Waker>,
) -> (bool, HashMap<String, String>) {
    let asked = cached_sd.is_none();
    if asked {
        learn_shared_drives(drive, email, out, wake);
    }
    (asked, cached_sd.unwrap_or_default())
}

/// Triggers shared-drive discovery once a search page mentions a shared drive id not cached yet.
fn maybe_learn_shared_drives(
    asked: &mut bool,
    files: &[DriveFile],
    sd_names: &HashMap<String, String>,
    drive: &Arc<Drive>,
    email: &str,
    out: &Sender<Msg>,
    wake: &Option<Waker>,
) {
    if !*asked && files.iter().any(|f| f.drive_id.as_ref().is_some_and(|id| !sd_names.contains_key(id))) {
        *asked = true;
        learn_shared_drives(drive, email, out, wake);
    }
}


pub(crate) fn is_sync_listing(s: &State, loc: &Location) -> bool {
    match loc {
        Location::Computer | Location::Mock(_) => true,
        Location::Local(dir) => !network::is_remote(dir),
        Location::DriveSearch(_) => s.accounts.is_empty(),
        _ => false,
    }
}

/// Captures multi-anchor scroll position before refreshing pane `p`.
pub(crate) fn refresh_with_scroll(s: &mut State, p: usize, tx: &mut Tx) {
    let sync_listing = is_sync_listing(s, &s.panes[p].loc);
    scroll_anchor::capture_for_refresh_with_sync(s, p, sync_listing, tx);
    refresh_manual(s, p);
}

/// Closes tab `idx` on pane `p` and restores any saved scroll anchors for the incoming tab.
pub(crate) fn close_tab_with_scroll(s: &mut State, p: usize, idx: usize, tx: &mut Tx) {
    tabs::close_tab(s, p, idx);
    scroll_anchor::restore_if_pending(s, p, tx);
}

/// Closes the active tab on pane `p` and restores any saved scroll anchors for the incoming tab.
pub(crate) fn close_active_tab_with_scroll(s: &mut State, p: usize, tx: &mut Tx) {
    tabs::close_active_tab(s, p);
    scroll_anchor::restore_if_pending(s, p, tx);
}

/// Cancels the `"+"` new-tab picker and restores any saved scroll anchors for the returning tab.
pub(crate) fn cancel_picker_with_scroll(s: &mut State, p: usize, tx: &mut Tx) {
    tabs::cancel_picker(s, p);
    scroll_anchor::restore_if_pending(s, p, tx);
}

/// Captures the destination pane's outgoing scroll anchor, moves tab `idx` from `from` to `to`
/// at `at`, and restores any pending scroll anchors.
pub(crate) fn move_tab_to_pane_with_scroll(s: &mut State, from: usize, idx: usize, to: usize, at: usize, tx: &mut Tx) {
    if from != to
        && let Some(out_id) = tabs::active_tab_id(s, to)
    {
        scroll_anchor::capture_for_tab_switch(s, to, out_id, tx);
    }
    tabs::move_tab_to_pane(s, from, idx, to, at);
    scroll_anchor::restore_if_pending(s, from, tx);
    if to != from {
        scroll_anchor::restore_if_pending(s, to, tx);
    }
}

/// Drops a dragged tab and restores any pending scroll anchors on affected panes.
pub(crate) fn drop_tab_with_scroll(s: &mut State, drag: tabs::TabDrag, copy: bool, tx: &mut Tx) {
    let from = drag.from;
    let to = drag.to.map_or(from, |(q, _)| q);
    if to != from
        && let Some(out_id) = tabs::active_tab_id(s, to)
    {
        scroll_anchor::capture_for_tab_switch(s, to, out_id, tx);
    }
    tabs::drop_tab(s, drag, copy);
    scroll_anchor::restore_if_pending(s, from, tx);
    if to != from {
        scroll_anchor::restore_if_pending(s, to, tx);
    }
}

/// Captures outgoing tab scroll anchors before switching to `index` and restores any saved
/// anchors for the incoming tab.
pub(crate) fn select_tab_with_scroll(s: &mut State, p: usize, index: usize, tx: &mut Tx) {
    if let Some(id) = tabs::active_tab_id(s, p) {
        scroll_anchor::capture_for_tab_switch(s, p, id, tx);
    }
    tabs::select_tab(s, p, index);
    scroll_anchor::restore_if_pending(s, p, tx);
}

/// Captures outgoing tab scroll anchors before stepping tabs by `by` and restores any saved
/// anchors for the incoming tab.
pub(crate) fn step_tab_with_scroll(s: &mut State, p: usize, by: isize, tx: &mut Tx) {
    if let Some(id) = tabs::active_tab_id(s, p) {
        scroll_anchor::capture_for_tab_switch(s, p, id, tx);
    }
    tabs::step_tab(s, p, by);
    scroll_anchor::restore_if_pending(s, p, tx);
}

/// Captures outgoing tab scroll anchors before opening the `"+"` new-tab picker.
pub(crate) fn open_picker_with_scroll(s: &mut State, p: usize, tx: &mut Tx) {
    if let Some(id) = tabs::active_tab_id(s, p) {
        scroll_anchor::capture_for_tab_switch(s, p, id, tx);
    }
    tabs::open_picker(s, p);
}

/// The app changed the folders at `reload` itself, and Drive's change log may not show it yet:
/// their cached listings aren't trusted on the log's word until read again.
pub(crate) fn changed_here(s: &mut State, reload: &[Location]) {
    for k in reload.iter().filter_map(cache::key) {
        s.cache.unverify(&k);
    }
}

/// [`Msg::Placed`]: an item leaves the folder it was moved out of, or replaced in, and arrives
/// where Google put it, in the panes showing those folders and in the listings kept of them, as
/// soon as Google or the server answered, without reading the folders again. A renamed item's
/// new row takes the place of its old one: on Drive under the same id, on a server under its
/// new name, still selected and focused if the old one was. A folder moving also changes
/// the tree's folders there. A pane still reading that folder may get an answer from before
/// the change: it's read again at the job's end (see [`State::relist`]).
pub(crate) fn placed(s: &mut State, what: actions::Placed, tx: &mut Tx) {
    let mut folders = Vec::new();
    // The panes where what left was selected, or had the keyboard: a renamed server item
    // arrives under another id in the same pane, and keeps both.
    let mut held: Vec<(usize, bool, bool, bool)> = Vec::new();
    let left_info = what.left.as_ref().map(|(l, id)| (l.clone(), id.clone()));
    let arrived_info = what.arrived.as_ref().map(|(l, e)| (l.clone(), e.clone()));
    let left_at = what.left.as_ref().map(|(loc, _)| places_showing(s, loc));
    let arrived_at = what.arrived.as_ref().map(|(loc, _)| places_showing(s, loc));
    let left_id = what.left.as_ref().map(|(_, id)| id.as_str());
    let arrived_id = what.arrived.as_ref().map(|(_, e)| e.id.as_str());
    let mut anchors: Vec<(usize, scroll_anchor::SyncAnchor)> = Vec::new();
    for p in 0..MAX_PANES {
        let in_left = left_at.as_ref().is_some_and(|at| at.contains(&p));
        let in_arrived = arrived_at.as_ref().is_some_and(|at| at.contains(&p));
        if !in_left && !in_arrived {
            continue;
        }
        if let Some(a) = scroll_anchor::capture_sync(s, p, |eid| {
            (!in_left || left_id != Some(eid)) && (!in_arrived || arrived_id != Some(eid))
        }) {
            anchors.push((p, a));
        }
    }
    if let (Some((loc, id)), Some(at)) = (what.left, left_at) {
        let mut was_dir = false;
        for &p in &at {
            let pane = &mut s.panes[p];
            held.push((
                p,
                pane.selected.contains(&id),
                pane.cursor.as_deref() == Some(id.as_str()),
                pane.anchor.as_deref() == Some(id.as_str()),
            ));
            was_dir |= pane.entry(&id).is_some_and(|e| e.is_dir);
            pane.entries.retain(|e| e.id != id);
            pane.version += 1;
            pane.prune_selection();
            if pane.shown_mode() == model::ViewMode::Details {
                crate::expand::rebuild_pane(s, p);
            }
        }
        keep_placed(s, &loc, &at, |entries| entries.retain(|e| e.id != id));
        if was_dir {
            folders.push(loc);
        }
    }
    if let (Some((loc, entry)), Some(at)) = (what.arrived, arrived_at) {
        for &p in &at {
            let pane = &mut s.panes[p];
            pane.entries.retain(|e| e.id != entry.id);
            pane.append_entries(vec![entry.clone()]);
            if let Some(&(_, selected, cursor, anchor)) = held.iter().find(|h| h.0 == p) {
                if selected {
                    pane.selected.insert(entry.id.clone());
                }
                if cursor {
                    pane.cursor = Some(entry.id.clone());
                }
                if anchor {
                    pane.anchor = Some(entry.id.clone());
                }
            }
            if pane.shown_mode() == model::ViewMode::Details {
                crate::expand::rebuild_pane(s, p);
            }
        }
        keep_placed(s, &loc, &at, |entries| {
            entries.retain(|e| e.id != entry.id);
            entries.push(entry.clone());
        });
        if entry.is_dir {
            folders.push(loc);
        }
    }
    let left_ref = left_info.as_ref().map(|(l, id)| (l, id.as_str()));
    let arrived_ref = arrived_info.as_ref().map(|(l, e)| (l, e));
    for p in 0..MAX_PANES {
        let _ = crate::expand::apply_placed(s, p, left_ref, arrived_ref);
        if s.panes[p].is_miller_split() {
            let _ = crate::miller::apply_placed(s, p, left_ref, arrived_ref);
        }
    }
    for (p, anchor) in anchors {
        scroll_anchor::restore_sync(s, p, anchor, tx);
    }
    for loc in folders {
        tree::reread(s, &loc);
    }
}

/// Removes many moved source items from the panes showing their folders (and cached listings) in
/// one atomic pass with synchronous scroll anchoring.
pub(crate) fn remove_many(s: &mut State, lefts: Vec<(Location, String)>, tx: &mut Tx) {
    if lefts.is_empty() {
        return;
    }
    let mut by_loc: Vec<(Location, std::collections::HashSet<String>)> = Vec::new();
    for (loc, id) in lefts {
        if let Some((_, ids)) = by_loc.iter_mut().find(|(l, _)| *l == loc) {
            ids.insert(id);
        } else {
            by_loc.push((loc, [id].into_iter().collect()));
        }
    }
    let mut by_pane: [Option<std::collections::HashSet<String>>; MAX_PANES] = std::array::from_fn(|_| None);
    let mut loc_panes: Vec<(Location, Vec<usize>, std::collections::HashSet<String>)> = Vec::with_capacity(by_loc.len());
    for (loc, ids) in by_loc {
        let at = places_showing(s, &loc);
        for &p in &at {
            by_pane[p].get_or_insert_default().extend(ids.iter().cloned());
        }
        loc_panes.push((loc, at, ids));
    }
    let mut folders: Vec<Location> = Vec::new();
    for (p, removed) in by_pane.iter().enumerate() {
        let Some(removed) = removed else { continue };
        let anchor = scroll_anchor::capture_sync(s, p, |eid| !removed.contains(eid));
        let pane = &mut s.panes[p];
        let was_dir = pane.entries.iter().any(|e| removed.contains(&e.id) && e.is_dir);
        if was_dir {
            for (loc, at, ids) in &loc_panes {
                if at.contains(&p)
                    && !folders.contains(loc)
                    && pane.entries.iter().any(|e| ids.contains(&e.id) && e.is_dir)
                {
                    folders.push(loc.clone());
                }
            }
        }
        pane.entries.retain(|e| !removed.contains(&e.id));
        pane.version += 1;
        pane.prune_selection();
        if pane.shown_mode() == model::ViewMode::Details {
            crate::expand::rebuild_pane(s, p);
        }
        if let Some(a) = anchor {
            scroll_anchor::restore_sync(s, p, a, tx);
        }
    }
    for (loc, at, ids) in loc_panes {
        keep_placed(s, &loc, &at, |entries| entries.retain(|e| !ids.contains(&e.id)));
        for id in &ids {
            let left_ref = Some((&loc, id.as_str()));
            for p in 0..MAX_PANES {
                let _ = crate::expand::apply_placed(s, p, left_ref, None);
                if s.panes[p].is_miller_split() {
                    let _ = crate::miller::apply_placed(s, p, left_ref, None);
                }
            }
        }
    }
    for loc in folders {
        tree::reread(s, &loc);
    }
}

/// The panes showing the folder `loc` names: that place, or for Drive, the same folder of the
/// same account reached another way (as Drive names a moved item's folder, by its id alone).
/// Those still reading it are noted, to be read again (see [`State::relist`]).
pub(crate) fn places_showing(s: &mut State, loc: &Location) -> Vec<usize> {
    let folder = actions::drive_folder(loc);
    let at: Vec<usize> = (0..MAX_PANES).filter(|&p| s.panes[p].loc == *loc || (folder.is_some() && actions::drive_folder(&s.panes[p].loc) == folder)).collect();
    for &p in &at {
        if s.panes[p].loading && !s.relist.contains(&s.panes[p].loc) {
            s.relist.push(s.panes[p].loc.clone());
        }
    }
    at
}

/// The listings kept of `loc` and of the panes `at` showing its folder, if any, changed by
/// `change`; known valid at no point in the change log, so they're read again on opening.
pub(crate) fn keep_placed(s: &mut State, loc: &Location, at: &[usize], change: impl Fn(&mut Vec<Entry>)) {
    let mut keys: Vec<cache::Key> = std::iter::once(loc).chain(at.iter().map(|&p| &s.panes[p].loc)).filter_map(cache::key).collect();
    keys.dedup();
    for k in keys {
        let Some(listing) = s.cache.get(&k) else { continue };
        let mut entries = (*listing.entries).clone();
        change(&mut entries);
        s.cache.put(k, Arc::new(entries), None);
    }
}

/// For a Drive folder at `loc`: whether its cached listing may be kept on the change log's word
/// (only on opening it, not `fresh`), and whether a fresh listing of it records where in the
/// log it's valid (any [`watch::Provable`] folder).
pub(crate) fn checks(s: &State, loc: &Location, fresh: bool) -> (Option<watch::Provable>, Option<watch::Provable>) {
    let provable = watch::provable(&s.cache, loc);
    (provable.clone().filter(|_| !fresh), provable)
}

/// Seconds since 1970 by the system clock.
pub(crate) fn now_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Whether a Drive search reload should gather every page in the background and swap the list
/// once at the end, avoiding clearing and reordering results already on screen.
fn quiet_search_reload(fresh: bool, entries: &[Entry]) -> bool {
    fresh && !entries.is_empty()
}

/// Runs a single-account Drive search, either gathering pages into `gathered` until the last
/// one (`quiet`) or streaming each page as it lands. Updates `first` so a mid-search error keeps
/// results already shown.
#[allow(clippy::too_many_arguments)]
fn run_single_search(
    pane: usize,
    request: u64,
    quiet: bool,
    first: &mut bool,
    gathered: &mut Vec<Entry>,
    live: &std::sync::atomic::AtomicU64,
    emit: &impl Fn(Msg),
    search: impl FnOnce(&mut dyn FnMut(Vec<Entry>, bool) -> bool) -> Result<(), String>,
) -> Result<(), String> {
    let mut deliver = |entries: Vec<Entry>, more: bool| {
        if live.load(Ordering::Relaxed) != request {
            return false;
        }
        if quiet {
            gathered.extend(entries);
            if !more {
                emit(Msg::Listed { pane, request, part: Part::WHOLE, result: Ok(std::mem::take(gathered)), at: None });
            }
        } else {
            emit(Msg::Listed { pane, request, part: Part::Page { first: *first, more }, result: Ok(entries), at: None });
            *first = false;
        }
        live.load(Ordering::Relaxed) == request
    };
    search(&mut deliver)
}

/// Coordinates page delivery across concurrent account workers in a multi-account Drive search.
struct MultiSearchDelivery {
    pane: usize,
    request: u64,
    quiet: bool,
    sent_first: std::sync::Mutex<bool>,
    gathered: std::sync::Mutex<Vec<Entry>>,
}

impl MultiSearchDelivery {
    fn new(pane: usize, request: u64, quiet: bool) -> Self {
        Self { pane, request, quiet, sent_first: std::sync::Mutex::new(false), gathered: std::sync::Mutex::new(Vec::new()) }
    }

    fn push_page(&self, entries: Vec<Entry>, emit: &impl Fn(Msg)) {
        if entries.is_empty() {
            return;
        }
        if self.quiet {
            self.gathered.lock().unwrap().extend(entries);
        } else {
            // Hold `sent_first` across `emit` so the `first: true` page strictly precedes any `first: false` page.
            let mut first_guard = self.sent_first.lock().unwrap();
            let first = !*first_guard;
            *first_guard = true;
            emit(Msg::Listed { pane: self.pane, request: self.request, part: Part::Page { first, more: true }, result: Ok(entries), at: None });
        }
    }

    fn finish(&self, ok_count: usize, warns: Vec<(String, String)>, emit: &impl Fn(Msg)) {
        let first = !self.quiet && !*self.sent_first.lock().unwrap();
        if ok_count == 0 && !warns.is_empty() {
            let combined = warns.iter().map(|(e, msg)| format!("{e}: {msg}")).collect::<Vec<_>>().join(" · ");
            emit(Msg::Listed { pane: self.pane, request: self.request, part: Part::Page { first, more: false }, result: Err(combined), at: None });
        } else {
            if !warns.is_empty() {
                emit(Msg::DriveSearchWarnings { pane: self.pane, request: self.request, warnings: warns });
            }
            let (part, result) = if self.quiet {
                (Part::WHOLE, Ok(std::mem::take(&mut *self.gathered.lock().unwrap())))
            } else {
                (Part::Page { first, more: false }, Ok(Vec::new()))
            };
            emit(Msg::Listed { pane: self.pane, request: self.request, part, result, at: None });
        }
    }
}

/// Lists the pane's current folder: in place for local and simulated folders, in the
/// background for Drive. Unless `fresh`, a Drive folder whose cached listing the change log
/// proves unchanged keeps it instead of being read again.
pub(crate) fn list(s: &mut State, p: usize, fresh: bool) {
    // Every load gets a new number, so a Drive answer for a folder left since is dropped,
    // whatever the pane shows now.
    let request = s.live[p].fetch_add(1, Ordering::Relaxed) + 1;
    if s.panes[p].is_miller_split() {
        crate::miller::cancel_active_col_load(&mut s.panes[p]);
    }
    s.drive_search_warnings[p].clear();
    if s.panes[p].loc == Location::Computer {
        let entries = computer_entries(s);
        let pane = &mut s.panes[p];
        pane.free = None;
        pane.set_entries(Ok(entries));
        return;
    }
    // Multi-account Google Drive search across every connected account.
    if let Location::DriveSearch(q) = &s.panes[p].loc {
        let text = q.text.clone();
        if s.accounts.is_empty() {
            let pane = &mut s.panes[p];
            pane.loading = false;
            pane.error = Some(t!("main.connect_at_least_one_google").into());
            pane.entries.clear();
            pane.version += 1;
            return;
        }
        let targets: Vec<(AccountRef, Option<HashMap<String, String>>)> = s
            .accounts
            .iter()
            .map(|a| (AccountRef::of(s, &a.email), s.shared_drive_names.get(&a.email).cloned()))
            .collect();
        let pane = &mut s.panes[p];
        let quiet = quiet_search_reload(fresh, &pane.entries);
        pane.loading = true;
        pane.error = None;
        pane.free = None;
        let live = s.live[p].clone();
        let (out, wake) = (s.outbox.clone(), s.waker.clone());
        let per_account_workers = 16usize.div_ceil(targets.len().max(1)).clamp(4, 16);
        std::thread::spawn(move || {
            let send = |out: &Sender<Msg>, wake: &Option<Waker>, msg: Msg| {
                let _ = out.send(msg);
                if let Some(w) = wake {
                    w();
                }
            };
            let seen = std::sync::Mutex::new(std::collections::HashSet::<String>::new());
            let delivery = MultiSearchDelivery::new(p, request, quiet);
            let warnings = std::sync::Mutex::new(Vec::<(String, String)>::new());
            let succeeded = std::sync::atomic::AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for (account, cached_sd) in targets {
                    let email = account.email.clone();
                    let text = text.as_str();
                    let (out, wake) = (out.clone(), wake.clone());
                    let (live, seen, delivery, warnings, succeeded) = (&live, &seen, &delivery, &warnings, &succeeded);
                    scope.spawn(move || {
                        let emit = |msg: Msg| send(&out, &wake, msg);
                        let drive = match catch_panic(t!("main.open_account"), || account.open(&emit)) {
                            Ok(d) => d,
                            Err(e) => {
                                warnings.lock().unwrap().push((email, e));
                                return;
                            }
                        };
                        let (mut asked, sd_names) = init_shared_drives_discovery(cached_sd, &drive, &email, &out, &wake);
                        let res = catch_panic(t!("common.search_task"), || {
                            drive.search_with_workers(text, &openexplorer_gdrive::search::Within::Everything, per_account_workers, |files, _more| {
                                if live.load(Ordering::Relaxed) != request {
                                    return false;
                                }
                                maybe_learn_shared_drives(&mut asked, &files, &sd_names, &drive, &email, &out, &wake);
                                let entries: Vec<Entry> = {
                                    let mut guard = seen.lock().unwrap();
                                    files
                                        .into_iter()
                                        .filter(|f| guard.insert(f.id.clone()))
                                        .map(|f| entry_of_search(&email, f, &sd_names, true))
                                        .collect()
                                };
                                delivery.push_page(entries, &emit);
                                live.load(Ordering::Relaxed) == request
                            })
                        });
                        match res {
                            Ok(()) => {
                                succeeded.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => warnings.lock().unwrap().push((email, e)),
                        }
                    });
                }
            });
            if live.load(Ordering::Relaxed) != request {
                return;
            }
            let warns = warnings.into_inner().unwrap();
            let ok_count = succeeded.into_inner();
            let emit = |msg: Msg| send(&out, &wake, msg);
            delivery.finish(ok_count, warns, &emit);
        });
        return;
    }
    // A search of the computer asks the index service, on a thread: milliseconds.
    if let Location::Found(f) = &s.panes[p].loc {
        let (f, show_hidden) = ((**f).clone(), s.settings.show_hidden);
        let pane = &mut s.panes[p];
        pane.loading = true;
        pane.error = None;
        pane.free = None;
        // In WSL or on the network, where the index has nothing: read there, the results
        // coming in pages as they're found.
        if f.within.as_deref().is_some_and(finder::elsewhere) {
            s.found[p] = None;
            let live = s.live[p].clone();
            background(s, move |emit| {
                let alive = || live.load(Ordering::Relaxed) == request;
                let mut first = true;
                let result = catch_panic(t!("common.search_task"), || {
                    finder::search_elsewhere(&f, show_hidden, &alive, &mut |entries, more| {
                        emit(Msg::Listed { pane: p, request, part: Part::Page { first, more }, result: Ok(entries), at: None });
                        first = false;
                    })
                });
                if let Err(e) = result {
                    emit(Msg::Listed { pane: p, request, part: Part::Page { first, more: false }, result: Err(e), at: None });
                }
            });
            return;
        }
        background(s, move |emit| {
            let (result, info) = finder::search(&f, show_hidden);
            emit(Msg::Found { pane: p, request, result, info });
        });
        return;
    }
    // The network's folders on a thread: a computer that's off, or a distribution starting,
    // would hold the window for seconds.
    if let Location::Local(dir) = &s.panes[p].loc
        && network::is_remote(dir)
    {
        let (dir, show_hidden) = (dir.clone(), s.settings.show_hidden);
        let pane = &mut s.panes[p];
        pane.loading = true;
        pane.error = None;
        pane.free = None;
        background(s, move |emit| {
            let result = catch_panic(t!("common.list"), || model::read_local(&dir, show_hidden).map_err(|e| format!("{}: {e}", dir.display())));
            emit(Msg::Listed { pane: p, request, part: Part::WHOLE, result, at: None });
        });
        return;
    }
    // A cloud account's storage, the first time one of its folders opens.
    if let Location::Server { server, .. } = &s.panes[p].loc
        && accounts::quota_unasked(s, server)
    {
        let sv = (**server).clone();
        accounts::ask_quota(s, &sv);
    }
    if accounts::load(s, p, request, fresh) {
        return;
    }
    if let Location::Server { .. } = &s.panes[p].loc {
        return servers::load(s, p, request);
    }
    let Location::Drive { email, space, path } = s.panes[p].loc.clone() else {
        let show_hidden = s.settings.show_hidden;
        let State { panes, mock, .. } = s;
        panes[p].load_now(mock, show_hidden);
        if s.panes[p].is_miller_split() {
            crate::miller::sync_root_listed(&mut s.panes[p]);
        } else if s.panes[p].shown_mode() == model::ViewMode::Details {
            crate::expand::rebuild_pane(s, p);
        }
        drop_stale_rename(s, p);
        adapt(s, p);
        return;
    };
    // The account's storage, the first time one of its folders opens.
    if !s.quotas.contains_key(&email) {
        ask_quota(s, &email);
    }
    let account = AccountRef::of(s, &email);
    let cached_sd = s.shared_drive_names.get(&email).cloned();
    let (names_out, names_wake) = (s.outbox.clone(), s.waker.clone());
    let key = cache::key(&s.panes[p].loc);
    // A folder seen this session shows at once; the fresh listing then replaces it whole.
    let in_memory = key.as_ref().and_then(|k| s.cache.get(k)).cloned();
    // A folder in My Drive can keep its cached listing when the change log proves it unchanged
    // (see [`watch::verdict`]); such a listing then records where in the log it's valid. Atualizar
    // and every reload after a change read it whole all the same.
    let (check, provable) = checks(s, &s.panes[p].loc, fresh);
    let watched = provable.as_ref().and_then(|_| watch::token(s, &email));
    let pane = &mut s.panes[p];
    let mut quiet = in_memory.is_some() || (matches!(&space, Space::Search(_)) && path.is_empty() && quiet_search_reload(fresh, &pane.entries));
    if let Some(listing) = &in_memory {
        pane.set_entries(Ok(listing.entries.to_vec()));
    }
    pane.loading = true;
    pane.error = None;
    if in_memory.is_some() {
        adapt(s, p);
    }
    let live = s.live[p].clone();
    let folder = path.last().map(|(id, _)| id.clone());
    background(s, move |emit| {
        let listed = |part, result| Msg::Listed { pane: p, request, part, result, at: None };
        // Else one from an earlier run, read here off the UI thread.
        let mut cached = in_memory;
        if !quiet && let Some(listing) = key.as_ref().and_then(cache::load_disk) {
            emit(listed(Part::Cached, Ok(listing.entries.to_vec())));
            quiet = true;
            cached = Some(listing);
        }
        let drive = match account.open(emit) {
            Ok(d) => d,
            Err(e) => return emit(listed(Part::Page { first: !quiet, more: false }, Err(e))),
        };
        let started = now_secs();
        let mut token = None;
        if let Some(check) = &check {
            let verdict = catch_panic(t!("common.read_the_changes_in_drive"), || {
                Ok(watch::verdict(cached.as_ref(), check, started, |token, pages| drive.changes_within(token, pages), || drive.root_id()))
            });
            match (verdict, cached.take()) {
                (Ok(watch::Verdict::Unchanged(pos)), Some(listing)) => {
                    openexplorer_gdrive::log(&format!("  sem mudanças: {} itens mantidos do cache", listing.entries.len()));
                    return emit(Msg::Unchanged { pane: p, request, listing: cache::Listing { pos: Some(pos), ..listing } });
                }
                (Ok(watch::Verdict::Fetch(t)), _) => token = t,
                _ => {}
            }
        }
        drop(cached);
        // Where the listing about to be read is valid: a point in the log from before its first
        // page, so whatever changes while it's read is still ahead of it in the log.
        if provable.is_some() {
            token = token.or(watched).or_else(|| drive.start_page_token().ok());
        }
        let at = token.map(|token| cache::Pos { token, fetched: started });
        // Without a cached listing each page shows as soon as it lands, so a big folder fills
        // in instead of staying blank. With one, pages are gathered and replace it in one go,
        // so the list doesn't shrink to the first page and grow back.
        let mut first = true;
        let mut gathered = Vec::new();
        // A panic here (a bad value from Drive, say) must not leave the pane loading forever.
        let result = catch_panic(t!("common.list"), || {
            if let (Space::Search(q), None) = (&space, folder.as_deref()) {
                let (mut asked, sd_names) = init_shared_drives_discovery(cached_sd, &drive, &email, &names_out, &names_wake);
                return run_single_search(p, request, quiet, &mut first, &mut gathered, &live, &emit, |deliver| {
                    drive.search(&q.text, &q.within, |files, more| {
                        maybe_learn_shared_drives(&mut asked, &files, &sd_names, &drive, &email, &names_out, &names_wake);
                        let entries: Vec<Entry> = files.into_iter().map(|f| entry_of_search(&email, f, &sd_names, false)).collect();
                        deliver(entries, more)
                    })
                });
            }
            let mut page = |files: Vec<DriveFile>, more: bool| {
                let entries = files.into_iter().map(entry_of);
                if quiet {
                    gathered.extend(entries);
                    if !more {
                        emit(Msg::Listed { pane: p, request, part: Part::WHOLE, result: Ok(std::mem::take(&mut gathered)), at: at.clone() });
                    }
                } else {
                    emit(Msg::Listed { pane: p, request, part: Part::Page { first, more }, result: Ok(entries.collect()), at: if more { None } else { at.clone() } });
                    first = false;
                }
                live.load(Ordering::Relaxed) == request
            };
            match (&space, folder.as_deref()) {
            (Space::MyDrive, f) => drive.list(f.unwrap_or("root"), None, &mut page),
            (Space::Shared { id, .. }, f) => drive.list(f.unwrap_or(id), Some(id), &mut page),
            (Space::Trash, Some(f)) => drive.list_trashed(f, &mut page),
            // A folder opened from Compartilhados comigo, Com estrela or Recentes lists as any
            // folder, in whichever drive it sits.
            (Space::SharedWithMe | Space::Starred | Space::Recent | Space::Search(_), Some(f)) => drive.list(f, None, &mut page),
            (Space::Search(_), None) => unreachable!(),
            (Space::SharedWithMe | Space::Starred | Space::Recent | Space::Trash, None) => match space.view() {
                Some(v) => drive.view(v, &mut page),
                None => Ok(()),
            },
            // The shared drives show as folders.
            (Space::SharedDrives, _) => drive.shared_drives().map(|list| {
                let map: HashMap<String, String> = list.iter().map(|d| (d.id.clone(), d.name.clone())).collect();
                let roles = list.iter().map(|d| (d.id.clone(), d.capabilities.clone())).collect();
                emit(Msg::SharedDrives { email: email.clone(), names: map, roles });
                list.into_iter()
                    .map(|d| Entry {
                        name: if d.hidden { tr!("main.name_hidden", name = d.name) } else { d.name },
                        id: d.id,
                        is_dir: true,
                        size: None,
                        modified: None,
                        target: None,
                        mime: None,
                        md5: None,
                        starred: false,
                        drive_origin: None,
                    })
                    .collect::<Vec<_>>()
            }).map(|entries| emit(listed(Part::WHOLE, Ok(entries)))),
            }
        });
        if let Err(e) = result {
            // Over a cached or partly shown listing, keep it and only report the error.
            emit(listed(Part::Page { first: first && !quiet, more: false }, Err(e)));
        }
    });
}

pub(crate) fn switch(s: &mut State, p: usize, loc: Location) {
    s.active = p;
    s.search_scope_menu = None;
    s.search_scope[p] = match &loc {
        Location::DriveSearch(_) => model::DriveSearchScope::AllAccounts,
        Location::Drive { space: Space::Search(q), path, .. } if path.is_empty() => {
            if q.within == openexplorer_gdrive::search::Within::Everything {
                model::DriveSearchScope::Account
            } else {
                model::DriveSearchScope::Here
            }
        }
        _ => model::DriveSearchScope::Here,
    };
    if s.renaming.as_ref().is_some_and(|(rp, _)| *rp == p) {
        actions::cancel_rename(s);
    }
    if s.spring_load.as_ref().is_some_and(|sl| sl.pane == p) {
        s.spring_load = None;
    }
    // A keyboard glide or a sort's reorder from the folder left doesn't carry into the next one.
    s.kbd_sel[p].stop();
    s.row_reorder[p].clear();
    s.views[p].clear_hover();
    s.panes[p].go(loc);
    if p != layout::PICKER_PANE {
        s.plugins.apply_saved_view(&mut s.panes[p]);
    }
    list(s, p, false);
    sync_plugin_roots(s);
    crate::local_watch::sync(s);
    tree::follow(s, p);
}

/// Ends a rename whose item a reload took out of pane `p` (deleted or moved by another
/// operation): its field is gone, and the pane's keys would otherwise stay with it.
pub(crate) fn drop_stale_rename(s: &mut State, p: usize) {
    let Some((rp, item)) = &s.renaming else {
        return;
    };
    if *rp != p || s.panes[p].loading {
        return;
    }
    let pane = &s.panes[p];
    let alive = if let Some(rk) = s.renaming_key.as_deref()
        && crate::expand::is_nested_key(rk)
    {
        pane.shown_mode() == model::ViewMode::Details
            && pane.expand.has_expanded()
            && pane.expand.row_by_key(rk).is_some()
    } else if pane.is_miller_split() {
        pane.miller
            .cols
            .get(pane.miller.active_col)
            .is_some_and(|c| s.renaming_loc.as_ref().is_none_or(|rl| *rl == c.loc) && c.entry(&item.id).is_some())
    } else {
        s.renaming_loc.as_ref().is_none_or(|rl| *rl == pane.loc) && pane.entry(&item.id).is_some()
    };
    if !alive {
        actions::cancel_rename(s);
    }
}

/// Goes to `loc` as a step the reader can take back with Voltar.
pub(crate) fn navigate(s: &mut State, p: usize, loc: Location) {
    // The folder holding an encrypted folder opens it, once its password is known.
    let loc = encrypted::opened(s, loc);
    if encrypted::asks(s, p, &loc) {
        return;
    }
    let pane = &mut s.panes[p];
    if pane.loc == loc {
        s.active = p;
        return;
    }
    let from = std::mem::replace(&mut pane.loc, loc.clone());
    pane.back.push(from);
    pane.forward.clear();
    switch(s, p, loc);
}

pub(crate) fn handle_plugin_action(s: &mut State, mut action: plugins::PluginAction) {
    if !action.is_live() {
        action.settle_err("cancelled");
        return;
    }
    if s.dialog.is_some() {
        action.settle_err("a dialog is open");
        return;
    }
    let plugin_id = action.plugin_id().to_string();
    if !s.plugins.is_plugin_enabled(&plugin_id) {
        action.settle_err("plugin is disabled");
        return;
    }
    let roots = s.plugins.roots_for_plugin(&plugin_id);
    match &action {
        plugins::PluginAction::Navigate { path, .. } => {
            let clean = match plugins::check_action_confined_path(path, &roots, true) {
                Ok(p) => p,
                Err(e) => {
                    action.settle_err(&e);
                    return;
                }
            };
            let Ok(canon_target) = std::fs::canonicalize(&clean) else {
                action.settle_err("folder unavailable");
                return;
            };
            let pane_count = s.settings.pane_layout.count().min(MAX_PANES);
            let visible = |p: usize| p < pane_count && !s.tabs[p].is_picker();
            let matches_pane = |p: usize| {
                if let Location::Local(cur) = &s.panes[p].loc
                    && let Ok(canon_cur) = std::fs::canonicalize(cur)
                {
                    canon_target.starts_with(&canon_cur)
                } else {
                    false
                }
            };
            let target_pane = (visible(s.active)
                && s.panes[s.active].has_active_plugin_view()
                && matches_pane(s.active))
            .then_some(s.active)
            .or_else(|| {
                (0..pane_count).find(|&p| visible(p) && s.panes[p].has_active_plugin_view() && matches_pane(p))
            })
            .or_else(|| (visible(s.active) && matches_pane(s.active)).then_some(s.active));
            let Some(p) = target_pane else {
                action.settle_err("target folder is no longer open");
                return;
            };
            let expected = Location::Local(clean.clone());
            let same_loc = s.panes[p].loc == expected;
            navigate(s, p, Location::Local(clean));
            if s.panes[p].loc == expected {
                if same_loc {
                    s.panes[p].plugin_view = None;
                }
                sync_plugin_roots(s);
                action.settle_ok();
            } else {
                action.settle_err("navigation blocked");
            }
        }
        plugins::PluginAction::Open { path, .. } => {
            if !s.plugins.plugin_allows_open(&plugin_id) {
                action.settle_err("permission required: openFiles");
                return;
            }
            let clean = match plugins::check_action_confined_path(path, &roots, false) {
                Ok(p) => p,
                Err(e) => {
                    action.settle_err(&e);
                    return;
                }
            };
            match crate::ops::open(&clean) {
                Ok(()) => action.settle_ok(),
                Err(e) => action.settle_err(&e),
            }
        }
        plugins::PluginAction::PickFolder { .. } => {
            if !s.plugins.plugin_allows_write_remote(&plugin_id) {
                action.settle_err("permission required: writeRemote");
                return;
            }
            if s.sync.browse.is_some() || s.tasks.browse.is_some() || s.plugin_browse.is_some() {
                action.settle_err("folder picker is busy");
                return;
            }
            let Some(parts) = action.take_pick_folder() else {
                return;
            };
            let initial_loc = parts
                .initial_token
                .as_deref()
                .and_then(|tok| s.plugins.resolve_drive_destination(&parts.plugin_id, tok))
                .filter(|loc| loc.reachable(s))
                .and_then(|loc| plugins::drive_sync_to_location(&loc))
                .or_else(|| {
                    s.accounts
                        .first()
                        .map(|a| Location::drive(a.email.clone(), crate::model::Space::MyDrive))
                })
                .unwrap_or(Location::Computer);
            s.plugin_browse = Some(Box::new(plugins::PluginBrowse::new(
                parts.plugin_id,
                parts.title,
                parts.completer,
                parts.guard,
            )));
            s.open_picker(initial_loc);
        }
    }
}

pub(crate) fn go_back(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    if let Some(loc) = pane.back.pop() {
        pane.forward.push(pane.loc.clone());
        switch(s, p, loc);
    }
}

pub(crate) fn go_forward(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    if let Some(loc) = pane.forward.pop() {
        pane.back.push(pane.loc.clone());
        switch(s, p, loc);
    }
}

/// The mouse's side buttons over pane `p`: Voltar and Avançar, as in Explorer. Other extra
/// buttons (the wheel's press) are left to the system.
pub(crate) fn side_button(s: &mut State, p: usize, button: rune::PointerButton) -> bool {
    let side = matches!(button, rune::PointerButton::Back | rune::PointerButton::Forward);
    if s.tabs[p].is_picker() {
        return side;
    }
    match button {
        rune::PointerButton::Back => go_back(s, p),
        rune::PointerButton::Forward => go_forward(s, p),
        _ => return false,
    }
    true
}

/// The side buttons anywhere else in the window: the active pane's, while Explorar shows.
pub(crate) fn side_button_in_window(s: &mut State, button: rune::PointerButton) -> bool {
    let p = s.active;
    s.main_tab == MainTab::Explore && side_button(s, p, button)
}

/// The keyboard's Voltar and Avançar keys with the focus outside the panes (the toolbar, or
/// nothing focused): like the mouse's side buttons, the active pane's. Not while a new name is
/// typed in a list: the pane stays where the name goes.
pub(crate) fn browser_key_in_window(s: &mut State, key: &Key, tx: &Tx) -> bool {
    if s.renaming.is_some() && tx.focused().is_some_and(rename_focused) {
        return false;
    }
    match key {
        Key::BrowserBack => side_button_in_window(s, rune::PointerButton::Back),
        Key::BrowserForward => side_button_in_window(s, rune::PointerButton::Forward),
        _ => false,
    }
}

pub(crate) fn open(s: &mut State, p: usize, id: &str) {
    actions::remember_search(s, p);
    let expanded = s.panes[p].shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && s.panes[p].expand.has_expanded();
    let (parent_loc, e) = if expanded {
        let Some(found) = s.panes[p].expand.parent_and_entry_of(&s.panes[p], id) else { return };
        found
    } else {
        let pane = &s.panes[p];
        let Some(e) = pane.entry(id).cloned() else { return };
        (pane.loc.clone(), e)
    };
    if !e.is_dir {
        actions::record_recent_entry(s, &parent_loc, &e);
        if parent_loc == s.panes[p].loc {
            return actions::open_file(s, p, &e);
        }
        let saved = std::mem::replace(&mut s.panes[p].loc, parent_loc);
        actions::open_file(s, p, &e);
        s.panes[p].loc = saved;
        return;
    }
    if actions::found_folder(&parent_loc, &e).is_some() {
        return actions::open_found_folder(s, p, &e);
    }
    let loc = folder_in(&parent_loc, &e);
    navigate(s, p, loc);
}

/// A middle click on item `id` of pane `p`: a folder opens in a new tab behind the one in view,
/// as in Explorer; a file, nothing. Procurar pasta has no tabs.
pub(crate) fn open_behind(s: &mut State, p: usize, id: &str) {
    if p == PICKER_PANE {
        return;
    }
    let (parent_loc, e) = if s.panes[p].shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && s.panes[p].expand.has_expanded()
    {
        let Some(found) = s.panes[p].expand.parent_and_entry_of(&s.panes[p], id) else { return };
        found
    } else {
        let Some(e) = s.panes[p].entry(id).cloned() else { return };
        (s.panes[p].loc.clone(), e)
    };
    if !e.is_dir {
        return;
    }
    let loc = encrypted::opened(s, folder_in(&parent_loc, &e));
    tabs::open_tab_behind(s, p, loc);
}

/// Where folder `e` of `at` opens.
pub(crate) fn folder_in(at: &Location, e: &Entry) -> Location {
    let mut loc = at.clone();
    match &mut loc {
        // A folder found opens where it is.
        Location::Found(_) => loc = Location::Local(PathBuf::from(&e.id)),
        // A disk opens at its root.
        Location::Computer => loc = Location::Local(PathBuf::from(&e.id)),
        Location::Local(dir) => dir.push(&e.name),
        Location::Mock(segs) => segs.push(e.name.clone()),
        Location::Drive { space: space @ Space::SharedDrives, .. } => *space = Space::Shared { id: e.id.clone(), name: e.name.clone() },
        Location::Drive { path, .. } => path.push((e.target.clone().unwrap_or_else(|| e.id.clone()), e.name.clone())),
        // A folder found in every account opens where it sits (`actions::open_found_folder`).
        // Here is where it opens when that can't be found: as one found in its own account
        // does, under that account's search for the same words, so the address says where it
        // came from and Up goes back to the results.
        Location::DriveSearch(q) => {
            if let Some(o) = e.drive_origin.as_deref() {
                let target_id = e.target.clone().unwrap_or_else(|| e.id.clone());
                let search = model::Search { text: q.text.clone(), within: openexplorer_gdrive::search::Within::Everything, place: actions::all_of_drive() };
                loc = Location::Drive { email: o.email.clone(), space: Space::Search(Box::new(search)), path: vec![(target_id, e.name.clone())] };
            }
        }
        // A folder found opens where it is.
        Location::Server { server, .. } => {
            let segs = servers::segs_of(at, e);
            loc = servers::folder(server, segs);
        }
    }
    loc
}

pub(crate) fn go_up(s: &mut State, p: usize) {
    let mut loc = s.panes[p].loc.clone();
    // From a disk's top up to Este Computador, landing on the disk.
    if let Location::Local(dir) = &loc
        && mounts::is_disk_root(dir, &s.local_drives)
    {
        let id = mounts::disk_id(dir);
        navigate(s, p, Location::Computer);
        let pane = &mut s.panes[p];
        pane.selected = [id.clone()].into();
        pane.cursor = Some(id.clone());
        pane.anchor = Some(id);
        sync_selection_after_nav(s, p);
        return;
    }
    // From the top of an encrypted folder up to the folder it's kept in, landing on it.
    if let Some((parent, name)) = encrypted::up(&loc) {
        navigate(s, p, parent);
        let pane = &mut s.panes[p];
        pane.selected = [name.clone()].into();
        pane.cursor = Some(name.clone());
        pane.anchor = Some(name);
        sync_selection_after_nav(s, p);
        return;
    }
    // The folder we come out of, to land on it.
    let from = match &mut loc {
        Location::Local(dir) => {
            // From a shared folder up to its computer too, which `PathBuf::pop` doesn't do.
            let Some(up) = network::parent(dir) else { return };
            let name = network::name(dir);
            *dir = up;
            name
        }
        Location::Mock(segs) => segs.pop(),
        Location::Computer | Location::Found(_) | Location::DriveSearch(_) => None,
        // From a search's results back to the folder searched.
        Location::Server { find: find @ Some(_), .. } => {
            *find = None;
            return navigate(s, p, loc);
        }
        Location::Server { path, .. } => path.pop(),
        Location::Drive { space, path, .. } => match (path.pop(), &*space) {
            (Some((id, _)), _) => Some(id),
            // From the top of a shared drive up to the list of shared drives.
            (None, Space::Shared { id, .. }) => {
                let id = id.clone();
                *space = Space::SharedDrives;
                Some(id)
            }
            (None, _) => None,
        },
    };
    if from.is_none() {
        return;
    }
    navigate(s, p, loc);
    if let Some(id) = from {
        let pane = &mut s.panes[p];
        pane.selected = [id.clone()].into();
        pane.cursor = Some(id.clone());
        pane.anchor = Some(id);
        sync_selection_after_nav(s, p);
    }
}

fn sync_selection_after_nav(s: &mut State, p: usize) {
    if s.panes[p].is_miller_split() {
        crate::miller::sync_root_listed(&mut s.panes[p]);
    } else if s.panes[p].shown_mode() == model::ViewMode::Details {
        crate::expand::rebuild_pane(s, p);
    }
}

// ---------------------------------------------------------------------------------------------
// Selection and keys

pub(crate) fn click(s: &mut State, p: usize, id: &str, mods: Mods) {
    // A click on another row ends a rename in place, as leaving the field does in Explorer: the
    // name typed is kept (a name that can't be taken keeps the field open, and the click waits).
    if s.renaming.is_some() {
        actions::commit_rename(s);
        if s.renaming.is_some() {
            return;
        }
    }
    s.active = p;
    s.kbd_sel[p].stop();
    let expanded = s.panes[p].shown_mode() == model::ViewMode::Details
        && s.settings.expandable_folders
        && s.panes[p].expand.has_expanded();
    let pane = &mut s.panes[p];
    pane.expand.clear_hidden_selection();
    if mods.cmd {
        if !pane.selected.remove(id) {
            pane.selected.insert(id.to_string());
        }
        pane.anchor = Some(id.to_string());
    } else if mods.shift && pane.anchor.is_some() {
        if expanded {
            let a = pane.anchor.as_deref().and_then(|a| pane.expand.index_of_key(a));
            let b = pane.expand.index_of_key(id);
            if let (Some(a), Some(b)) = (a, b) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                pane.selected = pane.expand.rows[lo..=hi]
                    .iter()
                    .filter_map(|r| match r {
                        crate::expand::VisibleRow::Item { key, .. } => Some(key.clone()),
                        crate::expand::VisibleRow::Note { .. } => None,
                    })
                    .collect();
            }
        } else {
            let a = pane.anchor.as_deref().and_then(|a| pane.index_of(a));
            let b = pane.index_of(id);
            if let (Some(a), Some(b)) = (a, b) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                pane.selected = pane.entries[lo..=hi].iter().map(|e| e.id.clone()).collect();
            }
        }
    } else {
        pane.selected = [id.to_string()].into();
        pane.anchor = Some(id.to_string());
    }
    pane.cursor = Some(id.to_string());
}

pub(crate) fn new_tab_with_scroll(s: &mut State, p: usize, tx: &mut Tx) {
    let here = s.panes[p].loc.clone();
    let search = match &here {
        Location::Found(_) | Location::DriveSearch(_) | Location::Server { find: Some(_), .. } => true,
        Location::Drive { space: Space::Search(_), path, .. } => path.is_empty(),
        _ => false,
    };
    let folder = !s.tabs[p].is_picker() && !search;
    if folder {
        if let Some(id) = tabs::active_tab_id(s, p) {
            scroll_anchor::capture_for_tab_switch(s, p, id, tx);
        }
        tabs::open_new_tab(s, p, here);
    } else {
        open_picker_with_scroll(s, p, tx);
    }
}



pub(crate) fn set_sort(s: &mut State, p: usize, col: SortCol) {
    let next = if s.panes[p].sort.0 == col { (col, !s.panes[p].sort.1) } else { (col, true) };
    set_sort_exact(s, p, next.0, next.1);
}

pub(crate) fn set_sort_exact(s: &mut State, p: usize, col: SortCol, asc: bool) {
    s.kbd_sel[p].stop();
    let animate = s.settings.selection_animated() && !s.panes[p].entries.is_empty();
    let (old_indices, vis_start, vis_end) = if animate {
        let scroll = s.views[p].scroll.get();
        let row_h = s.zoom[p].row_height().max(1.0);
        let first = (scroll.y / row_h).floor().max(0.0) as usize;
        let vis_count = ((scroll.h / row_h).ceil().max(24.0) as usize).min(120);
        let len = s.panes[p].entries.len();
        let win_start = first.saturating_sub(40);
        let win_end = (first + vis_count + 40).min(len);
        let mut map = HashMap::with_capacity(win_end.saturating_sub(win_start));
        for (i, e) in s.panes[p].entries[win_start..win_end].iter().enumerate() {
            map.insert(e.id.clone(), win_start + i);
        }
        (map, win_start, win_end)
    } else {
        (HashMap::new(), 0, 0)
    };
    let (is_split, shown_mode) = {
        let pane = &mut s.panes[p];
        pane.sort = (col, asc);
        pane.sort_entries();
        (pane.is_miller_split(), pane.shown_mode())
    };
    if is_split {
        let pane = &mut s.panes[p];
        let sort = pane.sort;
        pane.miller.resort_all(sort);
        crate::miller::sync_to_pane(pane);
    } else if shown_mode == model::ViewMode::Details {
        crate::expand::rebuild_pane(s, p);
    }
    let pane = &s.panes[p];
    if animate && !old_indices.is_empty() {
        let end = vis_end.min(pane.entries.len());
        let mut deltas = HashMap::new();
        for (offset, e) in pane.entries[vis_start..end].iter().enumerate() {
            let new_i = vis_start + offset;
            if let Some(&old_i) = old_indices.get(&e.id)
                && old_i != new_i
            {
                let d = (old_i as f32 - new_i as f32).clamp(-24.0, 24.0);
                deltas.insert(e.id.clone(), d);
            }
        }
        s.row_reorder[p].start(deltas, s.now);
    } else {
        s.row_reorder[p].clear();
    }
}

// ---------------------------------------------------------------------------------------------
// Drag and drop

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            name: format!("{id}.mkv"),
            is_dir: false,
            size: Some(10),
            modified: None,
            target: None,
            mime: Some("video/x-matroska".into()),
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    type ListedRow = (Option<(bool, bool)>, Result<Vec<String>, String>);

    fn listed_msgs(msgs: Vec<Msg>) -> Vec<ListedRow> {
        msgs.into_iter()
            .filter_map(|m| match m {
                Msg::Listed { part, result, .. } => {
                    let kind = match part {
                        Part::Cached => None,
                        Part::Page { first, more } => Some((first, more)),
                    };
                    Some((kind, result.map(|v| v.into_iter().map(|e| e.id).collect())))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn reloading_a_populated_drive_search_gathers_quietly_into_one_update() {
        use std::sync::atomic::AtomicU64;
        let whole = Some((true, false));
        let sample = [entry("a")];
        assert!(quiet_search_reload(true, &sample));
        assert!(!quiet_search_reload(false, &sample));
        assert!(!quiet_search_reload(true, &[]));

        // Quiet reload gathers multiple pages and emits exactly one `Part::WHOLE`.
        let live = AtomicU64::new(7);
        let msgs = RefCell::new(Vec::new());
        let (mut first, mut gathered) = (true, Vec::new());
        run_single_search(0, 7, true, &mut first, &mut gathered, &live, &|m| msgs.borrow_mut().push(m), |deliver| {
            assert!(deliver(vec![entry("a")], true));
            assert!(deliver(vec![entry("b"), entry("c")], true));
            assert!(deliver(vec![], false));
            Ok(())
        })
        .unwrap();
        assert_eq!(listed_msgs(msgs.into_inner()), vec![(whole, Ok(vec!["a".into(), "b".into(), "c".into()]))]);

        // Quiet reload with zero results still emits one empty `Part::WHOLE` to clear the old list.
        let msgs = RefCell::new(Vec::new());
        let (mut first, mut gathered) = (true, Vec::new());
        run_single_search(0, 7, true, &mut first, &mut gathered, &live, &|m| msgs.borrow_mut().push(m), |deliver| {
            assert!(deliver(vec![], false));
            Ok(())
        })
        .unwrap();
        assert_eq!(listed_msgs(msgs.into_inner()), vec![(whole, Ok(vec![]))]);

        // If the request is superseded mid-search, nothing is emitted.
        let live = AtomicU64::new(7);
        let msgs = RefCell::new(Vec::new());
        let (mut first, mut gathered) = (true, Vec::new());
        run_single_search(0, 7, true, &mut first, &mut gathered, &live, &|m| msgs.borrow_mut().push(m), |deliver| {
            assert!(deliver(vec![entry("a")], true));
            live.store(8, Ordering::Relaxed);
            assert!(!deliver(vec![entry("b")], false));
            Ok(())
        })
        .unwrap();
        assert!(msgs.into_inner().is_empty());

        // Non-quiet search keeps live streaming and clears `first` so later errors keep shown items.
        let live = AtomicU64::new(7);
        let msgs = RefCell::new(Vec::new());
        let (mut first, mut gathered) = (true, Vec::new());
        run_single_search(0, 7, false, &mut first, &mut gathered, &live, &|m| msgs.borrow_mut().push(m), |deliver| {
            assert!(deliver(vec![entry("a")], true));
            assert!(deliver(vec![entry("b")], false));
            Ok(())
        })
        .unwrap();
        assert!(!first);
        assert_eq!(
            listed_msgs(msgs.into_inner()),
            vec![
                (Some((true, true)), Ok(vec!["a".into()])),
                (Some((false, false)), Ok(vec!["b".into()])),
            ]
        );
    }

    #[test]
    fn reloading_a_multi_account_search_gathers_quietly_into_one_update() {
        let whole = Some((true, false));
        // Quiet reload emits no intermediate pages and one final `Part::WHOLE`.
        let delivery = MultiSearchDelivery::new(1, 9, true);
        let msgs = RefCell::new(Vec::new());
        let emit = |m: Msg| msgs.borrow_mut().push(m);
        delivery.push_page(vec![entry("a")], &emit);
        delivery.push_page(vec![entry("b"), entry("c")], &emit);
        assert!(msgs.borrow().is_empty());
        delivery.finish(2, vec![("x@y".into(), "falha".into())], &emit);
        let out = msgs.into_inner();
        assert!(out.iter().any(|m| matches!(m, Msg::DriveSearchWarnings { pane: 1, request: 9, .. })));
        assert_eq!(listed_msgs(out), vec![(whole, Ok(vec!["a".into(), "b".into(), "c".into()]))]);

        // Quiet reload where every account fails reports `first: false` so shown results stay.
        let delivery = MultiSearchDelivery::new(1, 9, true);
        let msgs = RefCell::new(Vec::new());
        let emit = |m: Msg| msgs.borrow_mut().push(m);
        delivery.finish(0, vec![("a@b".into(), "sem rede".into())], &emit);
        assert_eq!(listed_msgs(msgs.into_inner()), vec![(Some((false, false)), Err("a@b: sem rede".into()))]);

        // Streaming (non-quiet) search still emits pages as they arrive.
        let delivery = MultiSearchDelivery::new(1, 9, false);
        let msgs = RefCell::new(Vec::new());
        let emit = |m: Msg| msgs.borrow_mut().push(m);
        delivery.push_page(vec![entry("a")], &emit);
        delivery.push_page(vec![entry("b")], &emit);
        delivery.finish(1, vec![], &emit);
        assert_eq!(
            listed_msgs(msgs.into_inner()),
            vec![
                (Some((true, true)), Ok(vec!["a".into()])),
                (Some((false, true)), Ok(vec!["b".into()])),
                (Some((false, false)), Ok(vec![])),
            ]
        );
    }
}
