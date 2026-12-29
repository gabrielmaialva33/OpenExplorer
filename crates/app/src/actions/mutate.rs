//! Delete, the trashes and stars, rename, new folder and new file.

use super::*;

/// Resolves a folder `loc` to its parent folder and its own `Entry`, when it is a subfolder
/// that can be copied, cut, renamed, deleted, or inspected via Propriedades.
pub fn parent_and_entry(loc: &Location) -> Option<(Location, Entry)> {
    match loc {
        Location::Local(path) => {
            let parent = path.parent()?;
            let name = path.file_name()?.to_string_lossy().into_owned();
            let modified = std::fs::symlink_metadata(path).ok().and_then(|m| m.modified().ok());
            Some((
                Location::Local(parent.to_path_buf()),
                Entry { id: name.clone(), name, is_dir: true, size: None, modified, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            ))
        }
        Location::Drive { email, space, path } if !path.is_empty() => {
            let (id, name) = path.last()?.clone();
            let parent_path = path[..path.len() - 1].to_vec();
            Some((
                Location::Drive { email: email.clone(), space: space.clone(), path: parent_path },
                Entry { id, name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            ))
        }
        Location::Server { server, path, find: None } if !path.is_empty() => {
            let name = path.last()?.clone();
            let parent_path = path[..path.len() - 1].to_vec();
            Some((
                Location::Server { server: server.clone(), path: parent_path, find: None },
                Entry { id: name.clone(), name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None },
            ))
        }
        // An encrypted folder's top: the folder it's kept in, as its row there.
        Location::Server { find: None, .. } => {
            let (parent, name) = crate::encrypted::up(loc)?;
            Some((parent, Entry { id: name.clone(), name, is_dir: true, size: None, modified: None, target: None, mime: None, md5: None, starred: false, drive_origin: None }))
        }
        _ => None,
    }
}

/// Copies or cuts a folder directly from the navigation tree.
pub fn pick_up_item(s: &mut State, parent: Location, item: Entry, mode: ClipMode) {
    if mode == ClipMode::Cut && !editable(&parent) {
        return;
    }
    if !items_editable(&parent) {
        return;
    }
    let what = shown(&item.name);
    s.clip = Some(Clip { mode, from: parent, items: vec![item], picked_at: s.now });
    s.clip_extra.clear();
    s.status = match mode {
        ClipMode::Copy => tr!("actions.copied_what", what),
        ClipMode::Cut => tr!("actions.cut_what", what),
    };
}

/// Whether deleting in `loc` is permanent (no Recycle Bin or cloud trash): local disk with
/// `skip_recycle_bin`, a network/WSL share, a server without a trash (FTP/SFTP/WebDAV, Telegram),
/// or MEGA's Rubbish Bin / incoming shares. Shared between the GUI and the CLI.
pub fn deletes_for_good(s: &State, loc: &Location) -> bool {
    if loc.is_local() && s.settings.skip_recycle_bin {
        return true;
    }
    if let Location::Local(dir) = loc
        && crate::network::is_remote(dir)
    {
        return true;
    }
    if matches!(loc, Location::Server { .. }) && !accounts::keeps_deleted(loc) {
        return true;
    }
    crate::mega::deletes_for_good(loc)
}

fn dedup_locations(locs: impl IntoIterator<Item = Location>) -> Vec<Location> {
    let mut out = Vec::new();
    for loc in locs {
        if !out.contains(&loc) {
            out.push(loc);
        }
    }
    out
}

/// Asks to delete a folder right-clicked in the navigation tree.
pub fn ask_delete_item(s: &mut State, p: usize, parent: Location, item: Entry) {
    if !items_editable(&parent) {
        return not_here(s, p);
    }
    if holds_a_share(&parent, std::slice::from_ref(&item)) {
        s.status = share_stays().into();
        return;
    }
    let remote = parent.local_path(&item).is_some_and(|path| crate::network::is_remote(&path));
    if deletes_for_good(s, &parent) || remote {
        s.dialog = Some(Dialog::Purge { loc: parent, items: vec![item] });
        return;
    }
    s.dialog = Some(Dialog::Delete { pane: p, loc: parent, items: vec![item] });
}

/// Opens the Rename modal for a folder right-clicked in the navigation tree.
pub fn ask_rename_item(s: &mut State, p: usize, parent: Location, item: Entry) {
    if !items_editable(&parent) {
        return not_here(s, p);
    }
    s.name_edit = name_field(&item);
    s.dialog = Some(Dialog::Rename { pane: p, loc: parent, item, error: None });
}

/// Opens Nova pasta for a folder right-clicked in the navigation tree; the pane stays where it is.
pub fn ask_new_folder_in(s: &mut State, p: usize, target: Location, _: &mut Tx) {
    if !editable(&target) {
        return not_here(s, p);
    }
    new_folder_dialog(s, p, target);
}

pub fn ask_delete(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    if groups.is_empty() {
        return;
    }
    if groups.len() == 1 {
        let (loc, items) = groups.into_iter().next().unwrap();
        // In Lixeira, Del deletes for good, after asking.
        if in_trash(&loc) {
            s.dialog = Some(Dialog::Purge { loc, items });
            return;
        }
        if !items_editable(&loc) {
            s.status = why_not(&loc);
            return;
        }
        if holds_a_share(&loc, &items) {
            s.status = share_stays().into();
            return;
        }
        // The network and WSL have no Lixeira: Del deletes for good there, after asking (as
        // Explorer does). By the items' own paths, so a search's results there count too.
        if deletes_for_good(s, &loc)
            || items.iter().filter_map(|e| loc.local_path(e)).any(|path| crate::network::is_remote(&path))
        {
            s.dialog = Some(Dialog::Purge { loc, items });
            return;
        }
        s.dialog = Some(Dialog::Delete { pane: p, loc, items });
        return;
    }

    let mut any_purge = false;
    let mut any_trash = false;
    for (loc, items) in &groups {
        if in_trash(loc) {
            any_purge = true;
            continue;
        }
        if !items_editable(loc) {
            s.status = why_not(loc);
            return;
        }
        if holds_a_share(loc, items) {
            s.status = share_stays().into();
            return;
        }
        if deletes_for_good(s, loc)
            || items.iter().filter_map(|e| loc.local_path(e)).any(|path| crate::network::is_remote(&path))
        {
            any_purge = true;
        } else {
            any_trash = true;
        }
    }
    // Never escalate trashable items (e.g. Backblaze B2, MEGA, Recycle Bin) to permanent purge
    // just because a permanent-only folder (e.g. an encrypted folder or UNC share) is also selected.
    if any_purge && any_trash {
        s.status = t!("actions.multi_folder_not_supported").into();
        return;
    }
    s.dialog = Some(if any_purge {
        Dialog::PurgeMulti { groups }
    } else {
        Dialog::DeleteMulti { pane: p, groups }
    });
}

pub fn delete(s: &mut State) {
    let (pane, groups) = match s.dialog.take() {
        Some(Dialog::Delete { pane, loc, items }) => (pane, vec![(loc, items)]),
        Some(Dialog::DeleteMulti { pane, groups }) => (pane, groups),
        _ => return,
    };
    delete_groups(s, pane, groups);
}

fn delete_groups(s: &mut State, pane: usize, groups: Vec<(Location, Vec<Entry>)>) {
    for (loc, items) in &groups {
        leave_deleted(s, loc, items);
    }
    let n: usize = groups.iter().map(|(_, items)| items.len()).sum();
    if n == 0 {
        return;
    }
    let reload = dedup_locations(groups.iter().map(|(l, _)| l.clone()));
    if groups.iter().all(|(l, _)| matches!(l, Location::Local(_) | Location::Found(_))) {
        let paths: Vec<PathBuf> = groups
            .iter()
            .flat_map(|(loc, items)| items.iter().filter_map(|e| loc.local_path(e)))
            .collect();
        let (sub_guard, release) = s.local_watch.suspend_subtrees(paths.clone());
        undo::local_job(s, reload, to_the_trash, move |rec| {
            let _sub_guard = sub_guard;
            release.wait();
            // The Recycle Bin dates items to the second.
            let since = undo::now_secs() - 1;
            let sent = ops::to_recycle_bin(&paths);
            // What left, even if the rest failed, can come back.
            for path in paths.iter().filter(|p| std::fs::symlink_metadata(p).is_err()) {
                rec.add([Step::Unrecycle { path: path.clone(), since }]);
            }
            sent.map(|_| tr!("actions.moved_to_the_recycle_bin", items = count(n)))
        });
        s.status = tr!("actions.deleting_items", items = count(n));
        return;
    }
    if groups.iter().all(|(l, _)| matches!(l, Location::Drive { .. } | Location::DriveSearch(_))) {
        let mut by_email: Vec<(String, Vec<Entry>)> = Vec::new();
        for (loc, items) in &groups {
            for (email, group) in group_by_account(loc, items.clone()) {
                if let Some((_, list)) = by_email.iter_mut().find(|(e, _)| *e == email) {
                    list.extend(group);
                } else {
                    by_email.push((email, group));
                }
            }
        }
        for (email, group) in by_email {
            let gn = group.len();
            let who = email.clone();
            let mut drive_reload = account_panes(s, &email);
            for l in &reload {
                if !drive_reload.contains(l) {
                    drive_reload.push(l.clone());
                }
            }
            undo::drive_job(s, &email, drive_reload, to_the_drive_trash, move |d, rec| {
                for e in group {
                    d.trash(&e.id)?;
                    rec.add([Step::DriveRestore { email: who.clone(), id: e.id, name: e.name, empty: false }]);
                }
                Ok(tr!("actions.moved_to_the_google_drive", items = count(gn)))
            });
        }
        s.status = tr!("actions.deleting_items", items = count(n));
        return;
    }
    for (loc, items) in groups {
        match &loc {
            Location::Server { .. } => {
                // In a bin the encrypted folders in folders deleted stay kept, for Desfazer to bring
                // them back whole; deleted for good, they're forgotten once those are gone.
                if let Err(items) = accounts::delete(s, &loc, items) {
                    let gone = crate::encrypted::deleting(s, &loc, &items);
                    crate::servers::delete(s, &loc, items, vec![loc.clone()], gone);
                }
            }
            Location::Computer | Location::Mock(_) => return not_here(s, pane),
            Location::Local(_) | Location::Found(_) | Location::Drive { .. } | Location::DriveSearch(_) => {
                delete_groups(s, pane, vec![(loc, items)]);
            }
        }
    }
    s.status = tr!("actions.deleting_items", items = count(n));
}

/// Desfazer's words for sending `n` items to the Recycle Bin.
pub(super) fn to_the_trash(n: usize) -> String {
    tr!("actions.move_items_to_the_recycle", items = count(n))
}

/// Desfazer's words for sending `n` items to the Drive trash.
pub(super) fn to_the_drive_trash(n: usize) -> String {
    tr!("actions.move_items_to_the_trash", items = count(n))
}

// ---------------------------------------------------------------------------------------------
// Lixeira and stars

/// Restaurar: the selected items in Lixeira go back where they were.
pub fn restore(s: &mut State, p: usize) {
    if accounts::restore(s, p) {
        return;
    }
    let Ok(Some((loc, items))) = selected_single_group(s, p) else { return };
    let (false, true, Some(email)) = (items.is_empty(), in_trash(&loc), account(&loc)) else { return };
    let n = items.len();
    let email = email.to_string();
    let reload = account_panes(s, &email);
    drive_job(s, &email, reload, move |d| {
        for e in &items {
            d.restore(&e.id)?;
        }
        Ok(tr!("common.restored_items", items = count(n)))
    });
    s.status = tr!("common.restoring_items", items = count(n));
}

/// Shift+Del: the selection deleted for good after asking, not sent to Lixeira, as in Explorer:
/// on this computer and on Google Drive. Elsewhere it is Del, which asks the same where Del
/// already deletes for good (a server, a bin): a cloud account's own bin can't be skipped the
/// same way on every service, nor a search across every Drive account.
pub fn ask_delete_forever(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    if groups.is_empty() {
        return;
    }
    let all_purgeable = groups
        .iter()
        .all(|(loc, _)| (loc.is_local() || matches!(loc, Location::Drive { .. })) && !in_trash(loc));
    if !all_purgeable {
        return ask_delete(s, p);
    }
    for (loc, items) in &groups {
        if !items_editable(loc) {
            s.status = why_not(loc);
            return;
        }
        if holds_a_share(loc, items) {
            s.status = share_stays().into();
            return;
        }
    }
    if groups.len() == 1 {
        let (loc, items) = groups.into_iter().next().unwrap();
        s.dialog = Some(Dialog::Purge { loc, items });
    } else {
        s.dialog = Some(Dialog::PurgeMulti { groups });
    }
}

/// Excluir permanentemente: asks first, as it can't be undone.
pub fn ask_purge(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    if groups.is_empty() {
        return;
    }
    if groups.len() == 1 {
        let (loc, items) = groups.into_iter().next().unwrap();
        if in_trash(&loc) {
            s.dialog = Some(Dialog::Purge { loc, items });
        }
    } else if groups.iter().all(|(loc, _)| in_trash(loc)) {
        s.dialog = Some(Dialog::PurgeMulti { groups });
    }
}

/// The confirmed Excluir permanentemente.
pub fn purge(s: &mut State) {
    let groups = match s.dialog.take() {
        Some(Dialog::Purge { loc, items }) => vec![(loc, items)],
        Some(Dialog::PurgeMulti { groups }) => groups,
        _ => return,
    };
    purge_groups(s, groups);
}

fn purge_groups(s: &mut State, groups: Vec<(Location, Vec<Entry>)>) {
    for (loc, items) in &groups {
        leave_deleted(s, loc, items);
    }
    let n: usize = groups.iter().map(|(_, items)| items.len()).sum();
    if n == 0 {
        return;
    }
    let reload = dedup_locations(groups.iter().map(|(l, _)| l.clone()));
    if groups.iter().all(|(l, _)| l.is_local()) {
        let paths: Vec<PathBuf> = groups
            .iter()
            .flat_map(|(loc, items)| items.iter().filter_map(|e| loc.local_path(e)))
            .collect();
        let (sub_guard, release) = s.local_watch.suspend_subtrees(paths.clone());
        local_job(s, reload, move || {
            let _sub_guard = sub_guard;
            release.wait();
            ops::delete_forever(&paths).map(|_| tr!("common.deleted_forever_items", items = count(n)))
        });
        s.status = tr!("actions.deleting_forever_items", items = count(n));
        return;
    }
    if groups.iter().all(|(l, _)| matches!(l, Location::Drive { .. })) {
        let mut by_email: Vec<(String, Vec<Entry>)> = Vec::new();
        for (loc, items) in &groups {
            let Some(email) = account(loc) else { continue };
            if let Some((_, list)) = by_email.iter_mut().find(|(e, _)| e == email) {
                list.extend(items.iter().cloned());
            } else {
                by_email.push((email.to_string(), items.clone()));
            }
        }
        for (email, group) in by_email {
            let gn = group.len();
            let mut drive_reload = account_panes(s, &email);
            for l in &reload {
                if !drive_reload.contains(l) {
                    drive_reload.push(l.clone());
                }
            }
            drive_job(s, &email, drive_reload, move |d| {
                for (i, e) in group.iter().enumerate() {
                    // Say how far it got: what went before an error is gone for good.
                    d.delete_forever(&e.id).map_err(|err| {
                        if i == 0 {
                            err
                        } else {
                            tr!("actions.error_already_deleted_forever_items", error = err, items = count(i))
                        }
                    })?;
                }
                Ok(tr!("common.deleted_forever_items", items = count(gn)))
            });
        }
        s.status = tr!("actions.deleting_forever_items", items = count(n));
        return;
    }
    for (loc, items) in groups {
        match &loc {
            Location::Server { .. } => {
                // The encrypted folders in folders deleted are forgotten once those are gone.
                let gone = crate::encrypted::deleting(s, &loc, &items);
                // A cloud account may delete for good its own way; if not, the servers' deleting does.
                if let Err(items) = accounts::purge(s, &loc, items, gone.clone()) {
                    crate::servers::delete(s, &loc, items, vec![loc.clone()], gone);
                }
            }
            Location::Local(_) | Location::Found(_) | Location::Drive { .. } => {
                purge_groups(s, vec![(loc, items)]);
            }
            Location::Computer | Location::DriveSearch(_) | Location::Mock(_) => {}
        }
    }
    s.status = tr!("actions.deleting_forever_items", items = count(n));
}

/// Esvaziar lixeira: asks first, as it can't be undone.
pub fn ask_empty_trash(s: &mut State, p: usize) {
    let loc = &s.panes[p].loc;
    if let Some(id) = accounts::bin_of(loc) {
        s.dialog = Some(Dialog::EmptyTrash { email: id });
        return;
    }
    if let (true, Some(email)) = (in_trash(loc), account(loc)) {
        s.dialog = Some(Dialog::EmptyTrash { email: email.to_string() });
    }
}

/// The confirmed Esvaziar lixeira: Drive deletes for good everything in the account's My Drive
/// trash.
pub fn empty_trash(s: &mut State) {
    let Some(Dialog::EmptyTrash { email }) = s.dialog.take() else { return };
    if accounts::empty_bin(s, &email) {
        return;
    }
    drive_job(s, &email, account_panes(s, &email), |d| d.empty_trash().map(|_| t!("actions.trash_emptied").into()));
    s.status = t!("actions.emptying_the_trash").into();
}

/// Whether the star item adds stars: unless every selected item has one already.
pub fn stars_to_add(s: &State, p: usize) -> bool {
    !selected_groups(s, p).iter().flat_map(|(_, items)| items.iter()).all(|e| e.starred)
}

/// Adicionar estrela or Remover estrela on the selection, as [`stars_to_add`] says.
pub fn star(s: &mut State, p: usize) {
    let groups = selected_groups(s, p);
    if groups.is_empty() || !groups.iter().all(|(loc, _)| items_editable(loc)) {
        return;
    }
    let mut by_email: Vec<(String, Vec<Entry>)> = Vec::new();
    let reload_extra: Vec<Location> = groups.iter().map(|(l, _)| l.clone()).collect();
    for (loc, items) in groups {
        for (email, group) in group_by_account(&loc, items) {
            if let Some((_, list)) = by_email.iter_mut().find(|(e, _)| *e == email) {
                list.extend(group);
            } else {
                by_email.push((email, group));
            }
        }
    }
    if by_email.is_empty() {
        return;
    }
    let on = stars_to_add(s, p);
    for (email, group) in by_email {
        let n = group.len();
        let mut reload = account_panes(s, &email);
        for l in &reload_extra {
            if !reload.contains(l) {
                reload.push(l.clone());
            }
        }
        drive_job(s, &email, reload, move |d| {
            for e in &group {
                d.set_starred(&e.id, on)?;
            }
            let n = count(n);
            Ok(if on { tr!("actions.star_added_items", items = n) } else { tr!("actions.star_removed_items", items = n) })
        });
    }
}

// ---------------------------------------------------------------------------------------------
// Rename, new folder

/// Starts renaming the selected item in place, as Explorer does: its name turns into a field
/// with the part before the extension selected. Enter or a click elsewhere renames, Esc cancels.
pub fn ask_rename(s: &mut State, p: usize, tx: &mut Tx) {
    let keyed = selected_with_keys(s, p);
    if keyed.is_empty() {
        return;
    }
    if keyed.len() == 1 {
        let (row_key, parent_loc, item) = keyed.into_iter().next().unwrap();
        if !items_editable(&parent_loc) {
            s.status = why_not(&parent_loc);
            return;
        }
        if holds_a_share(&parent_loc, std::slice::from_ref(&item)) {
            s.status = share_stays().into();
            return;
        }
        s.name_edit = name_field(&item);
        s.renaming = Some((p, item.clone()));
        let is_split = s.panes[p].is_miller_split();
        let mode = s.panes[p].shown_mode();
        let expanded_details = !is_split
            && mode == crate::model::ViewMode::Details
            && s.settings.expandable_folders
            && s.panes[p].expand.has_expanded();
        if is_split {
            s.renaming_loc = Some(parent_loc);
            s.renaming_key = None;
            let col_idx = s.panes[p].miller.active_col;
            tx.scroll_into_view_in(
                crate::miller::col_key(p, col_idx),
                crate::miller::col_row_key(col_idx, &item.id),
            );
        } else if expanded_details {
            s.renaming_loc = Some(parent_loc);
            s.renaming_key = Some(row_key.clone());
            tx.scroll_into_view_in(crate::pane_key(p), crate::row_key(&row_key));
        } else {
            s.renaming_loc = None;
            s.renaming_key = None;
            tx.scroll_into_view_in(crate::pane_key(p), crate::row_key(&item.id));
        }
        return;
    }
    let groups = selected_groups(s, p);
    if groups.len() > 1 {
        s.status = t!("actions.multi_folder_not_supported").into();
        return;
    }
    let Some((parent_loc, items)) = groups.into_iter().next() else { return };
    open_batch_rename_group(s, p, parent_loc, items);
}

/// Validates editability and share restrictions, then opens Batch rename for `items` in
/// `parent_loc` (handling expanded subfolder selections whose `parent_loc != s.panes[p].loc`).
pub(crate) fn open_batch_rename_group(s: &mut State, p: usize, parent_loc: Location, items: Vec<Entry>) {
    if !items_editable(&parent_loc) {
        s.status = why_not(&parent_loc);
        return;
    }
    if holds_a_share(&parent_loc, &items) {
        s.status = share_stays().into();
        return;
    }
    if parent_loc == s.panes[p].loc {
        crate::batch_rename::open(s, p, items);
    } else {
        let selected_ids: std::collections::HashSet<&str> = items.iter().map(|e| e.id.as_str()).collect();
        let other_names: Vec<String> = s.panes[p]
            .expand
            .nodes
            .values()
            .find_map(|st| match st {
                crate::expand::ChildState::Ready { loc, entries, .. } if *loc == parent_loc => Some(entries),
                _ => None,
            })
            .map(|entries| {
                entries
                    .iter()
                    .filter(|e| !selected_ids.contains(e.id.as_str()))
                    .map(|e| shown(&e.name))
                    .collect()
            })
            .unwrap_or_default();
        s.open_batch_rename(crate::batch_rename::BatchRename::new(parent_loc, items, other_names));
    }
}

/// The field Renomear (and Propriedades' name) starts with: the name as shown, its stem
/// selected.
pub(crate) fn name_field(item: &Entry) -> TextEdit {
    let name = shown(&item.name);
    let mut edit = TextEdit::new(name.clone());
    edit.set_selection(0, stem_len(&name, item.is_dir));
    edit
}

/// How much of a name Renomear selects, in bytes (`set_selection` takes byte offsets: "Relatório"
/// is 10 bytes for 9 letters): the part before the extension, as in Explorer, or all of a
/// folder's name or of a name that starts with its only dot (".bashrc").
pub(super) fn stem_len(name: &str, is_dir: bool) -> usize {
    match name.rfind('.') {
        Some(i) if i > 0 && !is_dir => i,
        _ => name.len(),
    }
}

/// Why `name` can't name an item in `loc`, or `None`. Windows refuses characters such as `:`
/// and `?` that Google Drive accepts, so its rules apply only on the local disk.
pub(crate) fn name_problem(loc: &Location, name: &str) -> Option<String> {
    match loc {
        Location::Local(_) | Location::Found(_) => ops::invalid_name(name),
        Location::Server { .. } if name.contains('/') => Some(t!("common.the_name_cant_have").into()),
        Location::Server { .. } if matches!(name.trim(), "." | "..") => Some(t!("common.that_name_cant_be_used").into()),
        _ if name.trim().is_empty() => Some(t!("common.the_name_cant_be_empty").into()),
        _ => None,
    }
}

/// Renames to the name typed in place. A name the system won't take keeps the field open and
/// says why.
pub fn commit_rename(s: &mut State) {
    let Some((pane, item)) = s.renaming.clone() else { return };
    let loc = s.renaming_loc.clone().unwrap_or_else(|| s.panes[pane].loc.clone());
    let name = s.name_edit.text.trim().to_string();
    if let Some(why) = name_problem(&loc, &name) {
        s.status = why;
        return;
    }
    s.renaming = None;
    s.renaming_loc = None;
    s.renaming_key = None;
    apply_name_in(s, pane, loc, Some(item), name);
}

pub fn cancel_rename(s: &mut State) {
    s.renaming = None;
    s.renaming_loc = None;
    s.renaming_key = None;
}

pub fn ask_new_folder(s: &mut State, p: usize, tx: &mut Tx) {
    if !editable(&s.panes[p].loc) {
        return not_here(s, p);
    }
    let loc = s.panes[p].loc.clone();
    // Folder picker ("Procurar pasta") keeps its compact modal dialog; regular local panes
    // create the folder immediately with a collision-free name and enter inline rename.
    if p != crate::layout::PICKER_PANE
        && let Location::Local(dir) = &loc
    {
        let base = t!("common.new_folder");
        let candidate = ops::unique_in(dir, base);
        let Some(name) = candidate.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        match ops::new_folder(dir, &name) {
            Ok(path) => {
                let what = tr!("common.create_the_folder_name", name);
                s.undo.push(undo::Record {
                    what,
                    steps: vec![Step::RemoveDir { path }],
                    reload: vec![loc.clone()],
                });
                s.status = tr!("common.folder_name_created", name);
                if s.panes[p].is_miller_split() {
                    crate::miller::reload_matching_location(s, tx, p, &loc);
                } else {
                    crate::refresh(s, p);
                }
                s.local_watch.on_self_reload(dir);
                if p < s.panes.len() && s.panes[p].loc == loc {
                    s.panes[p].set_reveal(Some((name.clone(), name)));
                    s.panes[p].rename_after_reveal = true;
                }
                for q in 0..s.panes.len() {
                    if q != p {
                        if s.panes[q].loc == loc {
                            crate::refresh(s, q);
                        }
                        crate::expand::reload_matching_location(s, tx, q, &loc);
                        crate::miller::reload_matching_location(s, tx, q, &loc);
                    }
                }
            }
            Err(why) => crate::fail(s, why),
        }
        return;
    }
    new_folder_dialog(s, p, loc);
}

/// Computes a collision-free name against the pane's currently listed remote entries (`foo.txt`,
/// `foo (2).txt`, `foo (3).txt`, …).
pub(crate) fn unique_entry_name(entries: &[Entry], base: &str) -> String {
    let taken = |cand: &str| entries.iter().any(|e| e.name.eq_ignore_ascii_case(cand));
    if !taken(base) {
        return base.to_string();
    }
    let (stem, ext) = match base.rfind('.') {
        Some(i) if i > 0 => (&base[..i], &base[i..]),
        _ => (base, ""),
    };
    for n in 2..=10_000 {
        let cand = format!("{stem} ({n}){ext}");
        if !taken(&cand) {
            return cand;
        }
    }
    format!("{stem} (copy){ext}")
}

/// Creates a new file from an OS-registered template (local panes) or creates a unique empty
/// `.txt` file (cloud/server panes), then selects it and starts inline rename when appropriate.
pub fn create_from_template(s: &mut State, p: usize, tpl: crate::shell_new::NewTemplate) {
    let loc = s.panes[p].loc.clone();
    create_from_template_in(s, p, loc, tpl);
}

/// [`create_from_template`] targeting an explicit folder `loc` (e.g. an expanded folder's menu).
pub fn create_from_template_in(s: &mut State, p: usize, loc: Location, tpl: crate::shell_new::NewTemplate) {
    if !can_new_file(&loc) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("actions.new_file_not_supported"))
        };
        return;
    }
    let prefix = t!("shell_new.new_prefix").to_string();
    match loc.clone() {
        Location::Local(dir) => {
            let loc_clone = loc.clone();
            let watch_guard = s.local_watch.suppress_dir(dir.clone());
            crate::background(s, move |emit| {
                let _watch_guard = watch_guard;
                let result = crate::shell_new::create_in_local_dir(&dir, &tpl, &prefix);
                emit(crate::Msg::TemplateCreated { pane: p, loc: loc_clone, result });
            });
        }
        Location::Drive { .. } | Location::Server { .. } if tpl.ext.eq_ignore_ascii_case("txt") => {
            let stem = if prefix.is_empty() || tpl.label.to_lowercase().starts_with(&prefix.to_lowercase()) {
                tpl.label.clone()
            } else {
                format!("{prefix} {}", tpl.label)
            };
            let base = format!("{stem}.txt");
            let existing = if s.panes[p].loc == loc {
                s.panes[p].entries.as_slice()
            } else {
                s.panes[p]
                    .expand
                    .nodes
                    .values()
                    .find_map(|st| match st {
                        crate::expand::ChildState::Ready { loc: l, entries, .. } if *l == loc => {
                            Some(entries.as_slice())
                        }
                        _ => None,
                    })
                    .unwrap_or(&[])
            };
            let name = unique_entry_name(existing, &base);
            if p < s.panes.len() && s.panes[p].loc == loc {
                s.panes[p].rename_after_reveal = !tpl.dont_rename;
            }
            create_remote_new_file(s, p, loc, name, false);
        }
        _ => {
            s.status = t!("actions.new_file_not_supported").into();
        }
    }
}

/// Opens the Options dialog directly on `tab`.
pub fn open_options_tab(s: &mut State, tab: crate::settings::OptionsTab) {
    s.dialog = Some(Dialog::Options(Box::new(crate::settings::OptionsView::open(tab, &s.settings))));
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `…` when shortened.
pub fn truncate_label(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub(super) fn new_folder_dialog(s: &mut State, p: usize, loc: Location) {
    let name = t!("common.new_folder");
    let mut edit = TextEdit::new(name);
    edit.set_selection(0, name.len());
    s.name_edit = edit;
    s.dialog = Some(Dialog::NewFolder { pane: p, loc, error: None });
}

/// Confirms Nova pasta or Renomear (from the tree) with the name typed.
pub fn submit_name(s: &mut State) {
    let name = s.name_edit.text.trim().to_string();
    match &mut s.dialog {
        Some(Dialog::NewFolder { pane, loc, error }) => {
            if let Some(why) = name_problem(loc, &name) {
                *error = Some(why);
                return;
            }
            let (pane, loc) = (*pane, loc.clone());
            s.dialog = None;
            apply_name_in(s, pane, loc, None, name);
        }
        Some(Dialog::Rename { pane, loc, item, error }) => {
            if let Some(why) = name_problem(loc, &name) {
                *error = Some(why);
                return;
            }
            let (pane, loc, item) = (*pane, loc.clone(), item.clone());
            s.dialog = None;
            apply_name_in(s, pane, loc, Some(item), name);
        }
        Some(Dialog::NewFile { .. }) => {
            submit_new_file(s);
        }
        _ => {}
    }
}

pub(crate) fn drive_shared_id(loc: &Location) -> Option<String> {
    match loc {
        Location::Drive { space: Space::Shared { id, .. }, .. } => Some(id.clone()),
        _ => None,
    }
}

pub fn in_any_trash(loc: &Location) -> bool {
    match loc {
        Location::Drive { space: Space::Trash, .. } => true,
        Location::Server { server, .. } => {
            (server.is_mega() && crate::mega::in_bin(loc))
                || (server.is_onedrive() && crate::onedrive::in_bin(loc))
                || (server.is_box() && crate::box_cloud::in_bin(loc))
        }
        _ => false,
    }
}

pub(super) fn why_not_or(loc: &Location, fallback: &str) -> String {
    let w = why_not(loc);
    if w.is_empty() { fallback.to_string() } else { w }
}

pub fn can_new_file(loc: &Location) -> bool {
    editable(loc) && !in_any_trash(loc)
}

pub fn ask_new_file(s: &mut State, p: usize, _: &mut Tx) {
    let loc = s.panes[p].loc.clone();
    ask_new_file_in(s, p, loc);
}

pub fn ask_new_file_in(s: &mut State, p: usize, loc: Location) {
    if !can_new_file(&loc) {
        s.status = if in_any_trash(&loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(&loc, t!("actions.new_file_not_supported"))
        };
        return;
    }
    let mut edit = TextEdit::new("");
    edit.focused = true;
    s.name_edit = edit;
    s.dialog = Some(Dialog::NewFile { pane: p, loc, error: None });
}

pub(super) fn names_equal(a: &str, b: &str) -> bool {
    if crate::ops::IGNORES_CASE {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

pub fn new_file_problem(s: &State, pane: usize, loc: &Location, raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty() {
        return Some(t!("common.the_name_cant_be_empty").into());
    }
    if !can_new_file(loc) {
        return Some(if in_any_trash(loc) {
            t!("actions.in_trash_read_only").into()
        } else {
            why_not_or(loc, t!("actions.new_file_not_supported"))
        });
    }
    let check_name = match loc {
        Location::Local(_) => {
            if let Some(why) = crate::ops::invalid_file_name(name) {
                return Some(why);
            }
            name.to_string()
        }
        Location::Drive { .. } => {
            let typed_name = typed(name);
            if let Some(why) = name_problem(loc, name) {
                return Some(why);
            }
            typed_name
        }
        Location::Server { .. } => {
            if let Some(why) = name_problem(loc, name) {
                return Some(why);
            }
            name.to_string()
        }
        _ => return Some(t!("actions.new_file_not_supported").into()),
    };
    if let Some(pane_state) = s.panes.get(pane)
        && pane_state.loc == *loc
    {
        let collision = pane_state.entries.iter().any(|e| match loc {
            Location::Local(_) => names_equal(&e.name, &check_name),
            _ => e.name == check_name,
        });
        if collision {
            return Some(tr!("actions.already_exists_name", name = shown(&check_name)));
        }
    }
    None
}

pub fn submit_new_file(s: &mut State) {
    let raw = s.name_edit.text.trim().to_string();
    let Some(Dialog::NewFile { pane, loc, .. }) = &s.dialog else { return };
    let (pane, loc) = (*pane, loc.clone());
    if let Some(why) = new_file_problem(s, pane, &loc, &raw) {
        s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(why) });
        return;
    }
    if pane < s.panes.len() {
        s.panes[pane].rename_after_reveal = false;
    }
    match loc.clone() {
        Location::Local(dir) => match crate::ops::new_file(&dir, &raw) {
            Ok(_) => {
                s.dialog = None;
                s.status = tr!("actions.file_shown_name_created", shown_name = &raw);
                crate::refresh(s, pane);
                let mut dummy_tx = Tx::default();
                for q in 0..s.panes.len() {
                    if q != pane {
                        if s.panes[q].loc == loc {
                            crate::refresh(s, q);
                        } else {
                            crate::expand::reload_matching_location(s, &mut dummy_tx, q, &loc);
                            crate::miller::reload_matching_location(s, &mut dummy_tx, q, &loc);
                        }
                    }
                }
                s.local_watch.on_self_reload(&dir);
                if pane < s.panes.len() && s.panes[pane].loc == loc {
                    s.panes[pane].set_reveal(Some((raw.clone(), raw)));
                }
            }
            Err(why) => {
                s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(why) });
            }
        },
        Location::Drive { .. } | Location::Server { .. } => {
            create_remote_new_file(s, pane, loc, raw, true);
        }
        _ => {
            s.dialog = Some(Dialog::NewFile {
                pane,
                loc,
                error: Some(t!("actions.new_file_not_supported").into()),
            });
        }
    }
}

pub(super) fn create_remote_new_file(s: &mut State, pane: usize, loc: Location, raw: String, from_dialog: bool) {
    match loc.clone() {
        Location::Drive { email, .. } => {
            let typed_name = typed(&raw);
            let shown_name = shown(&typed_name);
            let Some((_, parent_id)) = drive_folder(&loc) else {
                let msg: String = t!("actions.new_file_not_supported").into();
                if from_dialog {
                    s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(msg) });
                } else {
                    crate::fail(s, msg);
                }
                return;
            };
            let shared_drive = drive_shared_id(&loc);
            if !s.accounts.iter().any(|a| a.email == email) {
                let msg = tr!("actions.bookmark_account_missing", account = &email);
                if from_dialog {
                    s.dialog = Some(Dialog::NewFile { pane, loc, error: Some(msg) });
                } else {
                    crate::fail(s, msg);
                }
                return;
            }
            if from_dialog {
                s.dialog = None;
            }
            s.status = tr!("actions.creating_file_shown_name", shown_name = &shown_name);
            let aref = crate::AccountRef::of(s, &email);
            let loc_clone = loc.clone();
            crate::background(s, move |emit| {
                let mut entry_id = String::new();
                let res = (|| -> Result<(), String> {
                    let drive = aref.open(emit)?;
                    if drive
                        .child_named(&parent_id, shared_drive.as_deref(), &typed_name)
                        .map_err(|e| e.to_string())?
                        .is_some()
                    {
                        return Err(tr!("actions.already_exists_name", name = &shown_name));
                    }
                    let stage = TempDirGuard::new("oe-drv-newfile")?;
                    let empty_path = stage.path().join("empty");
                    std::fs::File::create(&empty_path)
                        .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                    let uploaded = drive
                        .upload(&empty_path, &parent_id, &typed_name, &mut |_| true)
                        .map_err(|e| e.to_string())?;
                    entry_id = uploaded.id;
                    Ok(())
                })();
                emit(crate::Msg::NewFileDone {
                    pane,
                    loc: loc_clone,
                    entry_id,
                    name: shown_name,
                    res,
                });
            });
        }
        Location::Server { .. } => {
            if from_dialog {
                s.dialog = None;
            }
            crate::servers::new_file(s, pane, &loc, raw);
        }
        _ => {}
    }
}

pub(super) struct TempDirGuard(std::path::PathBuf);

impl TempDirGuard {
    pub(super) fn new(prefix: &str) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir)
            .map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
        Ok(Self(dir))
    }

    pub(super) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Renames `item` to `name`, or with no item creates folder `name`, in pane `pane`'s folder.
/// Renames `item` (or makes a new folder, `None`) to `name` as typed over the shown one: in
/// Drive each `／` goes back to the `/` it shows (see [`crate::model::NAME_SLASH`]).
#[cfg(test)]
pub fn apply_name(s: &mut State, pane: usize, item: Option<Entry>, name: String) {
    let loc = s.panes[pane].loc.clone();
    apply_name_in(s, pane, loc, item, name);
}

pub fn apply_name_in(s: &mut State, pane: usize, loc: Location, item: Option<Entry>, name: String) {
    let shown_name = name.clone();
    let name = if matches!(loc, Location::Drive { .. } | Location::DriveSearch(_)) { typed(&name) } else { name };
    // Unchanged as shown (a real `／` kept), or the same name typed with `/`.
    if item.as_ref().is_some_and(|i| shown(&i.name) == shown_name || i.name == name) {
        return;
    }
    // A pane or a tab in a folder renamed follows it once the rename is done.
    if let Some(dir) = item.as_ref().filter(|i| i.is_dir && !matches!(loc, Location::Mock(_) | Location::Found(_))) {
        let from = crate::folder_in(&loc, dir);
        if crate::tabs::any_inside(s, &from) {
            let to = crate::folder_in(&loc, &Entry { name: name.clone(), ..dir.clone() });
            s.renamed.push((loc.clone(), from, to));
        }
    }
    match (&loc, item) {
        (Location::Local(_) | Location::Found(_), Some(item)) => {
            let Some(from) = loc.local_path(&item) else { return };
            let what = tr!("common.rename_name_to_new_name", name = item.name, new_name = name);
            let (tell, here) = (teller(s), loc.clone());
            let (sub_guard, release) = s.local_watch.suspend_subtrees(vec![from.clone()]);
            undo::local_job(s, vec![loc.clone()], move |_| what, move |rec| {
                let _sub_guard = sub_guard;
                release.wait();
                let to = ops::rename(&from, &name)?;
                let id = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
                rec.add([Step::Move { from: to, to: from }]);
                if !here.finds() {
                    tell(Msg::RevealOnDone(crate::PendingReveal { pane, loc: here, id, name: name.clone() }));
                }
                Ok(tr!("common.renamed_to_name", name))
            });
        }
        (Location::Local(dir), None) => {
            let dir = dir.clone();
            let what = tr!("common.create_the_folder_name", name);
            let (tell, here) = (teller(s), loc.clone());
            undo::local_job(s, vec![loc.clone()], move |_| what, move |rec| {
                let path = ops::new_folder(&dir, &name)?;
                let id = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
                rec.add([Step::RemoveDir { path }]);
                tell(Msg::RevealOnDone(crate::PendingReveal { pane, loc: here, id, name: name.clone() }));
                Ok(tr!("common.folder_name_created", name))
            });
        }
        (Location::Drive { .. } | Location::DriveSearch(_), Some(item)) => {
            let email = match &loc {
                Location::Drive { email, .. } => Some(email.clone()),
                _ => item_account(&loc, &item).map(str::to_string),
            };
            let Some(email) = email else { return };
            let what = tr!("actions.rename_shown_to_shown_name", shown = shown(&item.name), shown_name);
            let (who, tell, here) = (email.clone(), teller(s), loc.clone());
            undo::drive_job(s, &email, account_panes_and(s, &email, &loc), move |_| what, move |d, rec| {
                let file = d.rename(&item.id, &name)?;
                let id = file.id.clone();
                rec.add([Step::DriveRename { email: who, id: item.id.clone(), from: file.name.clone(), to: item.name.clone() }]);
                if !here.is_drive_search() {
                    tell(Msg::RevealOnDone(crate::PendingReveal { pane, loc: here.clone(), id, name: shown_name.clone() }));
                }
                tell(renamed_on_drive(&here, &item, file));
                if let Some(msg) = rename_settled(&here) {
                    tell(msg);
                }
                Ok(tr!("actions.renamed_to_shown_name", shown_name))
            });
        }
        (Location::Drive { .. }, None) => {
            let Some((email, folder)) = drive_folder(&loc) else { return not_here(s, pane) };
            let what = tr!("actions.create_the_folder_shown_name", shown_name);
            let (who, tell, here) = (email.clone(), teller(s), loc.clone());
            undo::drive_job(s, &email, vec![loc.clone()], move |_| what, move |d, rec| {
                let made = d.create_folder(&name, &folder)?;
                rec.add([Step::DriveTrash { email: who, id: made.id.clone(), name: made.name.clone(), empty: true }]);
                let entry = crate::entry_of(made);
                let id = entry.id.clone();
                tell(Msg::RevealOnDone(crate::PendingReveal { pane, loc: here.clone(), id, name: shown_name.clone() }));
                tell(Msg::Placed(Box::new(Placed { left: None, arrived: Some((here.clone(), entry)) })));
                tell(Msg::Settled(vec![here.clone()]));
                Ok(tr!("actions.folder_shown_name_created", shown_name))
            });
        }
        (Location::Server { find: None, .. }, None) => crate::servers::name(s, pane, &loc, None, name),
        (Location::Server { .. }, Some(item)) => crate::servers::name(s, pane, &loc, Some(item), name),
        (Location::Computer | Location::Mock(_) | Location::Found(_) | Location::DriveSearch(_) | Location::Server { .. }, _) => not_here(s, pane),
    }
}
