//! Cut, copy and paste, and the transfers they start: on the disk, in Drive, between
//! accounts and servers, with their conflicts and the queue's controls.

use super::*;

pub fn pick_up(s: &mut State, p: usize, mode: ClipMode) {
    let groups = selected_groups(s, p);
    if groups.is_empty() {
        return;
    }
    for (loc, _) in &groups {
        // A cut needs the folder the items leave, or Drive to tell it; a copy only the items.
        let ok = if mode == ClipMode::Cut { cuttable(loc) } else { items_editable(loc) };
        if !ok {
            s.status = why_not(loc);
            return;
        }
    }
    let total: usize = groups.iter().map(|(_, items)| items.len()).sum();
    let n = count(total);
    s.status = if mode == ClipMode::Cut {
        tr!("actions.cut_items_use_paste_ctrl", items = n)
    } else {
        tr!("actions.copied_items_use_paste_ctrl", items = n)
    };
    let mut iter = groups.into_iter();
    let (from, items) = iter.next().unwrap();
    s.clip = Some(Clip { mode, from, items, picked_at: s.now });
    s.clip_extra = iter.collect();
}

/// Whether items of `from` can be copied or moved into `to` as it is: same disk, a Drive folder
/// of any account, from the computer up to a Drive folder, or from a Drive folder down to the
/// computer.
pub(super) fn fits(from: &Location, to: &Location) -> bool {
    match (from, to) {
        (Location::Local(_) | Location::Found(_), Location::Local(_)) => true,
        (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => drive_folder(to).is_some(),
        // Downloads only need the items, so any listing of them will do (Com estrela...),
        // except the shared drives list and Lixeira.
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Local(_)) => items_editable(from),
        // Another account's folder too: on Google's side when one account sees both, else the
        // app carries the files across (see `drive_acting`).
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Drive { .. }) => drive_folder(to).is_some(),
        (Location::Local(_) | Location::Found(_), Location::Server { .. }) => crate::servers::target(to).is_some(),
        (Location::Server { .. }, Location::Local(dst)) => !crate::network::is_server(dst),
        // Between servers, within one, and between a server and Drive: through the app.
        (Location::Server { .. }, Location::Server { .. }) => crate::servers::target(to).is_some(),
        (Location::Server { .. }, Location::Drive { .. }) => drive_folder(to).is_some(),
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Server { .. }) => items_editable(from) && crate::servers::target(to).is_some(),
        _ => false,
    }
}

/// Whether `clip`'s picked-up items can paste into `to`.
pub(crate) fn clip_fits(clip: &Clip, to: &Location) -> bool {
    fits(&clip.from, to)
}

/// Whether Colar can paste the clip into pane `p`.
pub fn can_paste(s: &State, p: usize) -> bool {
    let to = &s.panes[p].loc;
    s.clip
        .as_ref()
        .is_some_and(|c| clip_fits(c, to) && s.clip_extra.iter().all(|(from, _)| fits(from, to)))
}

/// The arrows between the panes: copies pane `from`'s selection into the folder pane `to`
/// shows, as Copiar there and Colar here would, without touching what Copiar picked up.
pub fn copy_across(s: &mut State, from: usize, to: usize) {
    let dest = s.panes[to].loc.clone();
    copy_into(s, from, dest);
}

/// [`copy_across`] into the folder `dest`: the one a pane shows, or one of a pane's tree.
pub fn copy_into(s: &mut State, from: usize, dest: Location) {
    let groups = selected_groups(s, from);
    if groups.is_empty() {
        s.status = t!("actions.select_what_to_copy_in").into();
        return;
    }
    for (loc, _) in &groups {
        if !items_editable(loc) {
            return match loc {
                Location::Mock(_) => s.status = why_not(loc),
                _ => s.status = t!("actions.cant_copy_from_here").into(),
            };
        }
    }
    transfer_groups_to(s, ClipMode::Copy, groups, dest);
}

/// Whether a drag of Drive or server items from `from` into `to` moves them: only within one
/// place, which moves them by itself (Google Drive folders an account sees both of, one server
/// or cloud account). Between places the app carries the bytes, and they're copied: the
/// originals stay.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn moves_in_place(s: &State, from: &Location, to: &Location) -> bool {
    match (from, to) {
        (Location::Drive { email, .. }, Location::Drive { .. }) => drive_acting(s, from, email, to, true).is_some(),
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) => a.id == b.id,
        _ => false,
    }
}

/// A drag of pane `from`'s selection let go over pane `to` in the same place: moves it there,
/// as Recortar here and Colar there would, without touching what was picked up. Where
/// Recortar can't take the items (Drive's views), they're copied. Drops go through
/// [`move_into`] now; only a test still drags pane to pane this way.
#[cfg(test)]
pub fn move_across(s: &mut State, from: usize, to: usize) {
    let dest = s.panes[to].loc.clone();
    move_into(s, from, dest);
}

/// A drag of pane `from`'s selection let go in the same place, moved into the folder `dest`:
/// the one a pane shows, or one of a pane's tree. As Recortar here and Colar there would,
/// without touching what was picked up; where Recortar can't take the items (Drive's views),
/// they're copied.
#[cfg(test)]
pub fn move_into(s: &mut State, from: usize, dest: Location) {
    let groups = selected_groups(s, from);
    if groups.is_empty() {
        return;
    }
    if groups.iter().any(|(loc, _)| !cuttable(loc)) {
        return copy_into(s, from, dest);
    }
    transfer_groups_to(s, ClipMode::Cut, groups, dest);
}

pub fn paste(s: &mut State, p: usize) {
    let to = s.panes[p].loc.clone();
    paste_into(s, to);
}

/// Whether `s.clip` can be pasted directly into `to`.
pub fn can_paste_to(s: &State, to: &Location) -> bool {
    let Some(clip) = &s.clip else { return false };
    editable(to) && clip_fits(clip, to) && s.clip_extra.iter().all(|(from, _)| fits(from, to))
}

/// Whether a multi-parent `(parent, items)` transfer into `to` can run safely without concurrent
/// destination conflict races (single parent, all-local sources batched together, Drive -> Drive
/// serialized via `Turn::queue`, or Drive -> Local serialized via `Turn::queue`).
pub(crate) fn multi_group_supported(groups: &[(Location, Vec<Entry>)], to: &Location) -> bool {
    groups.len() <= 1
        || groups.iter().all(|(from, _)| matches!(from, Location::Local(_) | Location::Found(_)))
        || (matches!(to, Location::Drive { .. } | Location::Local(_))
            && groups.iter().all(|(from, _)| matches!(from, Location::Drive { .. } | Location::DriveSearch(_))))
}

/// Pastes `s.clip` (plus any extra multi-folder groups in `s.clip_extra`) into `to` (used both by
/// the file list and by right-clicking a folder in the navigation tree).
pub fn paste_into(s: &mut State, to: Location) {
    let Some(clip) = &s.clip else { return };
    let mode = clip.mode;
    let mut groups = vec![(clip.from.clone(), clip.items.clone())];
    groups.extend(s.clip_extra.clone());
    let can_clear = groups.iter().all(|(from, _)| fits(from, &to)) && multi_group_supported(&groups, &to);
    // A cut is used once; a copy can be pasted again.
    if mode == ClipMode::Cut && can_clear {
        s.clip = None;
        s.clip_extra.clear();
    }
    transfer_groups_to(s, mode, groups, to);
}

/// Copies or moves one or more `(parent, items)` groups into `to`.
/// Local multi-parent transfers combine all paths into one batch; Drive multi-parent transfers into
/// Drive or Local serialize through [`Turn::queue`]; other heterogeneous/server multi-parent
/// transfers are refused to prevent concurrent silent overwrites.
pub(crate) fn transfer_groups_to(s: &mut State, mode: ClipMode, groups: Vec<(Location, Vec<Entry>)>, to: Location) {
    if groups.is_empty() {
        return;
    }
    if groups.len() == 1 {
        let (from, items) = groups.into_iter().next().unwrap();
        return transfer_to(s, mode, from, items, to);
    }
    if (matches!(to, Location::Drive { .. }) && drive_folder(&to).is_none())
        || (matches!(to, Location::Server { .. }) && !editable(&to))
    {
        s.status = why_not(&to);
        return;
    }
    for (from, _) in &groups {
        if !fits(from, &to) {
            s.status = match (from, &to) {
                (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => open_drive_folder(),
                _ => t!("actions.cant_paste_here").into(),
            };
            return;
        }
    }
    let mut reload = vec![to.clone()];
    for (from, _) in &groups {
        if !reload.contains(from) {
            reload.push(from.clone());
        }
    }
    if groups.iter().all(|(from, _)| matches!(from, Location::Local(_) | Location::Found(_))) {
        let kept_here = groups.iter().any(|(from, items)| copies_instead(s, mode, from, items, &to));
        let eff_mode = if kept_here { ClipMode::Copy } else { mode };
        let sources: Vec<PathBuf> = groups
            .iter()
            .flat_map(|(from, items)| items.iter().filter_map(|e| from.local_path(e)))
            .collect();
        let op = if eff_mode == ClipMode::Cut { Op::Move } else { Op::Copy };
        match &to {
            Location::Local(dst) => local_transfer(s, op, sources, dst.clone(), reload, None),
            Location::Drive { .. } => upload(s, sources, &to, eff_mode == ClipMode::Cut, reload),
            Location::Server { .. } => crate::servers::upload(s, sources, &to, eff_mode == ClipMode::Cut, reload),
            _ => {}
        }
        if kept_here {
            s.status = t!("encrypted.copying_not_moving_it_holds").into();
        }
        return;
    }
    if matches!(to, Location::Drive { .. })
        && groups.iter().all(|(from, _)| matches!(from, Location::Drive { .. } | Location::DriveSearch(_)))
    {
        let mut batches: Vec<(Location, String, Vec<Entry>)> = Vec::new();
        for (from, items) in groups {
            for (src, group) in group_by_account(&from, items) {
                batches.push((from.clone(), src, group));
            }
        }
        let turns = Turn::queue(batches.len());
        for ((from, src, group), turn) in batches.into_iter().zip(turns) {
            match drive_acting(s, &from, &src, &to, mode == ClipMode::Cut) {
                Some(who) => drive_within(s, mode, &from, group, &to, &who, reload.clone(), turn),
                None => crate::relay::drive_to_drive(s, &src, &from, group, &to, mode == ClipMode::Cut, reload.clone(), turn),
            }
        }
        return;
    }
    if let Location::Local(dst) = &to
        && groups.iter().all(|(from, _)| matches!(from, Location::Drive { .. } | Location::DriveSearch(_)))
    {
        let mut batches: Vec<(Location, String, Vec<Entry>)> = Vec::new();
        for (from, items) in groups {
            for (email, group) in group_by_account(&from, items) {
                batches.push((from.clone(), email, group));
            }
        }
        let then = if mode == ClipMode::Cut { Then::Trash } else { Then::Nothing };
        let turns = Turn::queue(batches.len());
        for ((from, email, group), turn) in batches.into_iter().zip(turns) {
            download_batch(s, &from, email, group, dst.clone(), then, reload.clone(), Some(turn));
        }
        return;
    }
    s.status = t!("actions.multi_folder_not_supported").into();
}

/// Whether moving `items` of `from` into `to` copies them instead: an encrypted folder kept in
/// what goes to another place is copied there, the original left: its entry and password name
/// this place, which moved away it couldn't be opened in.
pub(crate) fn copies_instead(s: &State, mode: ClipMode, from: &Location, items: &[Entry], to: &Location) -> bool {
    let same_place = matches!((from, to), (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id);
    mode == ClipMode::Cut && !same_place && crate::encrypted::holds_kept(s, from, items)
}

/// Copies or moves `items` of `from` into `to`, or says why it can't.
pub(crate) fn transfer_to(s: &mut State, mut mode: ClipMode, from: Location, items: Vec<Entry>, to: Location) {
    if (matches!(to, Location::Drive { .. }) && drive_folder(&to).is_none()) || (matches!(to, Location::Server { .. }) && !editable(&to)) {
        s.status = why_not(&to);
        return;
    }
    if !fits(&from, &to) {
        s.status = match (&from, &to) {
            (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => open_drive_folder(),
            _ => t!("actions.cant_paste_here").into(),
        };
        return;
    }
    let kept_here = copies_instead(s, mode, &from, &items, &to);
    if kept_here {
        mode = ClipMode::Copy;
    }
    let reload = vec![to.clone(), from.clone()];
    let op = if mode == ClipMode::Cut { Op::Move } else { Op::Copy };
    let before = s.transfers.len();
    let mut found_entries: Option<Vec<(End, String)>> = (mode == ClipMode::Cut && matches!(from, Location::Found(_)))
        .then(|| items.iter().filter_map(|e| from.local_path(e).map(|p| (End::local(&p), e.id.clone()))).collect());
    match (&from, &to) {
        (Location::Local(_) | Location::Found(_), Location::Local(dst)) => {
            let sources = items.iter().filter_map(|e| from.local_path(e)).collect();
            local_transfer(s, op, sources, dst.clone(), reload, None);
        }
        (Location::Local(_) | Location::Found(_), Location::Drive { .. }) => {
            let sources = items.iter().filter_map(|e| from.local_path(e)).collect();
            upload(s, sources, &to, mode == ClipMode::Cut, reload);
        }
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Local(dst)) => {
            let then = if mode == ClipMode::Cut { Then::Trash } else { Then::Nothing };
            download(s, &from, items, dst.clone(), then, reload);
        }
        (Location::Local(_) | Location::Found(_), Location::Server { .. }) => {
            let sources = items.iter().filter_map(|e| from.local_path(e)).collect();
            crate::servers::upload(s, sources, &to, mode == ClipMode::Cut, reload);
        }
        // Recortar takes the items off the server once they arrived.
        (Location::Server { .. }, Location::Local(dst)) => {
            let then = if mode == ClipMode::Cut { Then::Trash } else { Then::Nothing };
            crate::servers::download(s, &from, items, dst.clone(), then, reload);
        }
        // Recortar within one server is a rename; anything else copies through the app.
        (Location::Server { server: a, .. }, Location::Server { server: b, .. }) if a.id == b.id && mode == ClipMode::Cut => {
            crate::servers::move_within(s, &from, items, &to, reload)
        }
        (Location::Server { .. }, Location::Server { .. }) => crate::relay::between_servers(s, &from, items, &to, mode == ClipMode::Cut, reload),
        (Location::Server { .. }, Location::Drive { .. }) => crate::relay::server_to_drive(s, &from, items, &to, mode == ClipMode::Cut, reload),
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Server { .. }) => crate::relay::drive_to_server(s, &from, items, &to, mode == ClipMode::Cut, reload),
        // Each account's items: on Google's side by an account that sees both folders, else
        // carried across by the app. One account after another, so each sees the names the
        // ones before took.
        (Location::Drive { .. } | Location::DriveSearch(_), Location::Drive { .. }) => {
            let groups = group_by_account(&from, items);
            let turns = Turn::queue(groups.len());
            for ((src, group), turn) in groups.into_iter().zip(turns) {
                match drive_acting(s, &from, &src, &to, mode == ClipMode::Cut) {
                    Some(who) => drive_within(s, mode, &from, group, &to, &who, reload.clone(), turn),
                    None => crate::relay::drive_to_drive(s, &src, &from, group, &to, mode == ClipMode::Cut, reload.clone(), turn),
                }
            }
        }
        _ => {}
    }
    if let Some(ref mut entries) = found_entries
        && s.transfers.len() > before
    {
        let mut matched_ids = Vec::new();
        let mut matched_rows = Vec::new();
        for t in &s.transfers[before..] {
            if let Some(pos) = entries.iter().position(|(end, _)| *end == t.from) {
                let (_, id) = entries.swap_remove(pos);
                matched_ids.push(id);
                matched_rows.push(t.progress.clone());
            }
        }
        crate::transfers::track_moving(&mut s.moving, &mut s.moving_version, &from, matched_ids, &matched_rows, None);
    }
    if kept_here {
        s.status = t!("encrypted.copying_not_moving_it_holds").into();
    }
}

/// One of several jobs that write into one folder, each of which reads what's there first:
/// run one after another, each sees the names the ones before it took, and asks about them
/// rather than taking them too.
pub(crate) struct Turn {
    /// Which jobs are over, by their place in the queue.
    over: Arc<(std::sync::Mutex<Vec<bool>>, std::sync::Condvar)>,
    mine: usize,
}

impl Turn {
    /// The turns of `n` jobs, in order.
    pub(crate) fn queue(n: usize) -> Vec<Turn> {
        let over = Arc::new((std::sync::Mutex::new(vec![false; n]), std::sync::Condvar::new()));
        (0..n).map(|mine| Turn { over: over.clone(), mine }).collect()
    }

    /// Whether this job is the first in its turn group (needs no prior job to finish).
    pub(crate) fn is_first(&self) -> bool {
        self.mine == 0
    }

    /// Waits until every job before this one is over (it ran, failed, or never started),
    /// returning `false` if `stop` becomes `true` while waiting.
    pub(crate) fn wait_unless(&self, stop: impl Fn() -> bool) -> bool {
        let (over, changed) = &*self.over;
        let mut done = over.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !done[..self.mine].iter().all(|&d| d) {
            if stop() {
                return false;
            }
            done = changed
                .wait_timeout(done, std::time::Duration::from_millis(100))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        true
    }
}

/// The job is over however it ended, dropped without running included: the next may go.
impl Drop for Turn {
    fn drop(&mut self) {
        let (over, changed) = &*self.over;
        over.lock().unwrap_or_else(std::sync::PoisonError::into_inner)[self.mine] = true;
        changed.notify_all();
    }
}

/// The Google account that can copy (or with `moving`, move) the items of account `src` that
/// `from` lists into the Drive folder `to` shows, on Google's side: the account of both, or one
/// whose role in the other's shared drive allows it, as the shared drives it lists say. A copy
/// needs to read where the items are (any role) and to add where they go (a contributor's or
/// more); a move, to add and to take items out on both sides (a content manager's or a
/// manager's). `None` when no account can: the app carries the files across (see
/// [`crate::relay::drive_to_drive`]), and a drag copies them.
pub(crate) fn drive_acting(s: &State, from: &Location, src: &str, to: &Location, moving: bool) -> Option<String> {
    let (dst, _) = drive_folder(to)?;
    if src == dst {
        return Some(dst);
    }
    let shared = |loc: &Location| match loc {
        Location::Drive { space: Space::Shared { id, .. }, .. } => Some(id.clone()),
        _ => None,
    };
    let (in_from, in_to) = (shared(from), shared(to));
    let role = |email: &str, id: &str| s.shared_drive_roles.get(email).and_then(|drives| drives.get(id));
    let moves = |email: &str, id: &str| role(email, id).is_some_and(|r| r.can_add_children && r.can_trash_children);
    // Each side is the account's own (its My Drive, or what it lists), or a shared drive its
    // role there allows it in.
    let can = |email: &str| {
        let out = match &in_from {
            Some(id) if moving => moves(email, id),
            Some(id) => role(email, id).is_some(),
            None => email == src,
        };
        let into = match &in_to {
            Some(id) if moving => moves(email, id),
            Some(id) => role(email, id).is_some_and(|r| r.can_add_children),
            None => email == dst,
        };
        out && into
    };
    [src, dst.as_str()].into_iter().find(|email| can(email)).map(str::to_string)
}

/// Copies or moves `items` of `from` into the Drive folder `to` shows, on Google's side, as
/// account `who`, which sees both, once the jobs before it in `turn` are over.
#[allow(clippy::too_many_arguments)]
pub(super) fn drive_within(s: &mut State, mode: ClipMode, from: &Location, items: Vec<Entry>, to: &Location, who: &str, reload: Vec<Location>, turn: Turn) {
    let op = if mode == ClipMode::Cut { Op::Move } else { Op::Copy };
    let (from, to) = (from.clone(), to.clone());
    // Copied out of a view (Com estrela...) or search, the items have no one folder they come from.
    let src = drive_folder(&from).map(|(_, id)| id).unwrap_or_default();
    let Some((_, dst)) = drive_folder(&to) else { return };
    let email = who.to_string();
    let ends = items.iter().map(|e| (End::drive_item(&from, e), End::drive(&to, None)));
    let batch = crate::transfers::queue(&mut s.transfers, s.waker.clone(), op, ends);
    // Drive copies on its side: a file's bar fills when it's done; a folder's size isn't
    // known.
    for (p, e) in batch.rows().iter().zip(&items) {
        if let (false, Some(size)) = (e.is_dir, e.size) {
            p.size(size);
        }
    }
    let may_have_more = items.len() > 1 || items.iter().any(|e| e.is_dir);
    let resolver = (src != dst).then(|| make_resolver(s, op, may_have_more, &batch));
    let src_place = End::drive(&from, None).text;
    let dst_place = End::drive(&to, None).text;
    let who = email.clone();
    // As Google answers each call, the panes showing the two folders take what it did at once
    // (see `crate::placed`), rather than when the whole job is over and both are read again.
    let tell = teller(s);
    // A move leaves a folder; from a view or a search, nothing listed there changes.
    let left_from = drive_folder(&from).is_some().then(|| from.clone());
    let into = to.clone();
    let place = move |left: Option<(Location, String)>, arrived: Option<DriveFile>| {
        tell(Msg::Placed(Box::new(Placed { left, arrived: arrived.map(|f| (into.clone(), crate::entry_of(f))) })));
    };
    // The folders the panes keep up with as Google answers; search results the items left are
    // searched again at the end, where they may or may not still match.
    let folders: Vec<Location> = std::iter::once(to.clone()).chain(left_from.clone()).collect();
    let settle = teller(s);
    let finish_guard = (mode == ClipMode::Cut).then(|| {
        let (batch_done, guard) = crate::transfers::FinishGuard::pair();
        crate::transfers::track_moving(&mut s.moving, &mut s.moving_version, &from, items.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    let early_ticket = turn.is_first().then(|| s.transfer_lanes.drive.register());
    let lane = s.transfer_lanes.drive.clone();
    undo::drive_job(s, &email, reload, move |n| transfer_words(op, n), move |d, rec| {
        let _finish_guard = finish_guard;
        // Held until the job is over, which lets the next one go.
        let turn = turn;
        if !turn.wait_unless(|| batch.all_stopped()) {
            return batch.summary();
        }
        let ticket = early_ticket.unwrap_or_else(|| lane.register());
        let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
            return batch.summary();
        };
        // Whether the panes took every change as it happened: a folder merged into another, or
        // an item that failed partway, leaves them to be read again at the end.
        let all_told = std::sync::atomic::AtomicBool::new(true);
        let arrived = |f: DriveFile| place(None, Some(f));
        let replaced = |id: &str| place(Some((folders[0].clone(), id.to_string())), None);
        let mut left_done: Vec<(Location, String)> = Vec::new();
        let mut existing: std::collections::HashMap<String, DriveFile> = std::collections::HashMap::new();
        let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
        if src != dst {
            d.list(&dst, None, |page, _| {
                for f in page {
                    taken.insert(f.name.clone());
                    existing.entry(f.name.clone()).or_insert(f);
                }
                true
            })?;
        }
        let mut each = |i: usize, p: &ops::Progress| -> Result<(), String> {
            let e = &items[i];
            // Shortcuts are copied as shortcuts, not followed into their target.
            let file = DriveFile { is_dir: e.is_dir && e.target.is_none(), target: None, ..drive_file(e) };
            let copy = |name: &str| {
                let made = d.copy(&file, &dst, name)?;
                rec.add([Step::DriveTrash { email: who.clone(), id: made.id.clone(), name: made.name.clone(), empty: false }]);
                arrived(made);
                Ok(())
            };
            // Picked up from a view or a search (Com estrela, Recentes, the results of
            // one account or of all): the item's folder isn't known here, so Drive says
            // where it is now, and a cut moves it from there.
            let src = if mode == ClipMode::Cut && src.is_empty() {
                let Some(from) = d.status(&e.id)?.parents.into_iter().next() else {
                    return Err(t!("actions.this_item_isnt_in_a")
                    .into());
                };
                from
            } else {
                src.clone()
            };
            // The folder a move takes it out of: the one the pane shows, or else the one Drive
            // said it's in, which a pane may show (`crate::placed` finds panes by their folder).
            let left = left_from.clone().or_else(|| {
                let email = item_account(&from, e).unwrap_or(&who).to_string();
                (mode == ClipMode::Cut).then(|| Location::Drive { email, space: Space::MyDrive, path: vec![(src.clone(), String::new())] })
            });
            if src == dst {
                return match mode {
                    ClipMode::Copy => copy(&tr!("actions.copy_of_name", name = e.name)),
                    ClipMode::Cut => Ok(()),
                };
            }
            let Some(ex) = existing.get(&e.name).cloned() else {
                taken.insert(e.name.clone());
                return match mode {
                    ClipMode::Copy => copy(&e.name),
                    ClipMode::Cut => {
                        let there = d.move_to(&e.id, &src, &dst)?;
                        rec.add([Step::DriveMove { email: who.clone(), id: e.id.clone(), name: e.name.clone(), from: dst.clone(), to: src.clone() }]);
                        arrived(there);
                        if let Some(l) = left.clone() {
                            left_done.push((l, e.id.clone()));
                        }
                        Ok(())
                    }
                };
            };
            if file.is_dir && ex.is_dir {
                // Flush already-moved items before blocking on a folder merge so they aren't left
                // actionable by ID in the source pane during the pause.
                if !left_done.is_empty() {
                    settle(Msg::LeftMany(std::mem::take(&mut left_done)));
                }
                // What a merge changes is inside the folders: the panes read them at the end.
                all_told.store(false, Ordering::Relaxed);
                let res = resolver.as_ref().expect("resolver when src != dst");
                let mut kept = false;
                merge_drive_into(d, &who, &file.id, &ex.id, mode == ClipMode::Cut, &src_place, &dst_place, res, rec, &|| p.cancelled(), &mut kept)?;
                if mode == ClipMode::Cut && !kept {
                    d.trash(&file.id)?;
                    rec.add([Step::DriveRestore { email: who.clone(), id: file.id.clone(), name: file.name.clone(), empty: false }]);
                }
                return Ok(());
            }
            let res = resolver.as_ref().expect("resolver when src != dst");
            let free = conflict::numbered_name(&e.name, file.is_dir, |n| taken.contains(n));
            let src_ref = (!file.is_dir).then(|| crate::compare::CompareRef::Drive {
                email: who.clone(),
                file: drive_file(e),
            });
            let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
                email: who.clone(),
                file: ex.clone(),
            });
            // Flush already-moved items before blocking on a conflict dialog so they aren't left
            // actionable by ID in the source pane while the user decides.
            if !left_done.is_empty() {
                settle(Msg::LeftMany(std::mem::take(&mut left_done)));
            }
            let decision = res.resolve_with_refs(
                conflict::FileInfo::entry(e, src_place.clone()),
                conflict::FileInfo::drive(&ex, dst_place.clone()),
                src_ref,
                dst_ref,
                free.clone(),
                || p.cancelled(),
            );
            match decision {
                conflict::Decision::Cancel => Err(ops::CANCELLED.into()),
                conflict::Decision::Skip => {
                    p.skip();
                    Ok(())
                }
                conflict::Decision::Replace if !file.is_dir && !ex.is_dir => {
                    match mode {
                        ClipMode::Copy => {
                            copy(&e.name)?;
                        }
                        ClipMode::Cut => {
                            let there = d.move_to(&e.id, &src, &dst)?;
                            rec.add([Step::DriveMove { email: who.clone(), id: e.id.clone(), name: e.name.clone(), from: dst.clone(), to: src.clone() }]);
                            arrived(there);
                            if let Some(l) = left.clone() {
                                left_done.push((l, e.id.clone()));
                            }
                        }
                    }
                    d.trash(&ex.id)?;
                    replaced(&ex.id);
                    rec.add([Step::DriveRestore { email: who.clone(), id: ex.id, name: ex.name, empty: false }]);
                    Ok(())
                }
                conflict::Decision::KeepBoth | conflict::Decision::Replace => {
                    let free = conflict::numbered_name(&e.name, file.is_dir, |n| taken.contains(n));
                    taken.insert(free.clone());
                    match mode {
                        ClipMode::Copy => copy(&free),
                        ClipMode::Cut => {
                            d.move_to(&e.id, &src, &dst)?;
                            let there = d.rename(&e.id, &free)?;
                            rec.add([Step::DriveMove { email: who.clone(), id: e.id.clone(), name: free, from: dst.clone(), to: src.clone() }]);
                            arrived(there);
                            if let Some(l) = left.clone() {
                                left_done.push((l, e.id.clone()));
                            }
                            Ok(())
                        }
                    }
                }
            }
        };
        let done = batch.run(|i, p| {
            let result = each(i, p);
            if result.is_err() {
                all_told.store(false, Ordering::Relaxed);
            }
            result
        });
        if !left_done.is_empty() {
            settle(Msg::LeftMany(left_done));
        }
        if all_told.load(Ordering::Relaxed) {
            settle(Msg::Settled(folders));
        }
        drop(_finish_guard);
        done
    });
}

/// One item a Drive job moved, copied, replaced or renamed, as Google answered (see
/// `crate::placed`).
pub(crate) struct Placed {
    /// The folder it left, and its id: moved out, or replaced by one that arrived.
    pub left: Option<(Location, String)>,
    /// The folder it arrived in, and the item as Google now has it there: a renamed item
    /// arrives where it already was, and takes the place of its old row.
    pub arrived: Option<(Location, Entry)>,
}

/// Sends `msg` to the window from a job's thread, and wakes it to take it at once.
pub(crate) fn teller(s: &State) -> impl Fn(Msg) + Send + 'static {
    let (out, wake) = (s.outbox.clone(), s.waker.clone());
    move |msg| {
        let _ = out.send(msg);
        if let Some(w) = &wake {
            w();
        }
    }
}

/// The [`Msg::Placed`] for Drive item `item`, listed in `loc`, which Google just renamed as
/// `file` says: its row shows the new name at once, rather than when the whole job is over
/// and the folder is read again. It keeps where a search found it, which Google's answer
/// doesn't tell.
pub(crate) fn renamed_on_drive(loc: &Location, item: &Entry, file: DriveFile) -> Msg {
    let entry = Entry { drive_origin: item.drive_origin.clone(), ..crate::entry_of(file) };
    Msg::Placed(Box::new(Placed { left: None, arrived: Some((loc.clone(), entry)) }))
}

/// What a Drive rename job in `loc` sends once every item is renamed: a folder, whose panes
/// took each new name as Google answered, isn't read again at the end ([`Msg::Settled`]).
/// Search results and the views (Recentes, Com estrela) are, as a new name may change what
/// they list.
pub(crate) fn rename_settled(loc: &Location) -> Option<Msg> {
    drive_folder(loc).is_some().then(|| Msg::Settled(vec![loc.clone()]))
}

/// Copies or moves `sources` into the folder `dst` on a background thread, a row each in the
/// transfer queue: first every size is added up, then each item goes, chunk by chunk.
pub fn local_transfer(
    s: &mut State,
    op: Op,
    sources: Vec<PathBuf>,
    dst: PathBuf,
    reload: Vec<Location>,
    resolver: Option<Resolver>,
) {
    let to = End::local(&dst);
    let batch = crate::transfers::queue(&mut s.transfers, s.waker.clone(), op, sources.iter().map(|p| (End::local(p), to.clone())));
    let resolver = resolver.unwrap_or_else(|| {
        let may_have_more = sources.len() > 1 || sources.iter().any(|p| p.is_dir());
        make_resolver(s, op, may_have_more, &batch)
    });
    // Copies where there's no Recycle Bin (a shared folder, WSL, a USB stick) aren't kept for Desfazer,
    // which would have to delete them for good.
    let recyclable = undo::has_recycle_bin(&dst);
    let max_threads = s.local_transfers_cap;
    let finish_guard = (op == Op::Move).then(|| {
        let (batch_done, guard) = crate::transfers::FinishGuard::pair();
        crate::transfers::track_local_moving(&mut s.moving, &mut s.moving_version, &sources, batch.rows(), Some(batch_done));
        guard
    });
    let suspend = (op == Op::Move).then(|| s.local_watch.suspend_subtrees(sources.clone()));
    let ticket = s.transfer_lanes.local.register();
    undo::local_job(s, reload, move |n| transfer_words(op, n), move |rec| {
        let _finish_guard = finish_guard;
        let _sub_guard = suspend.map(|(guard, waiter)| {
            waiter.wait();
            guard
        });
        let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) else {
            return batch.summary();
        };
        let move_item = op == Op::Move;
        let n = ops::copy_threads_capped(move_item, &sources, &dst, max_threads);
        // What Desfazer keeps of a row that went.
        let record = |outcome: ops::TransferOutcome| match outcome {
            ops::TransferOutcome::Copied { made, replaced: false } if recyclable => {
                rec.add([Step::Recycle { path: made }]);
            }
            ops::TransferOutcome::Moved { from, to, replaced: false } if to != from => {
                rec.add([Step::Move { from: to, to: from }]);
            }
            _ => {}
        };
        let each = |i: usize, p: &ops::Progress| -> Result<(), String> { ops::transfer_local_capped(&sources[i], &dst, move_item, p, Some(&resolver), max_threads).map(record) };
        if n <= 1 {
            for (p, path) in batch.rows().iter().zip(&sources) {
                p.size(ops::measure(path, &|| p.cancelled()));
            }
            return batch.run(each);
        }
        // Files and folders whose name is free share one pool of `n` copies; names that may
        // clash go after, one at a time, in selection order. `transfer_fresh` sizes each pooled
        // row while gathering its files (one walk instead of two).
        let (together, in_turn) = ops::split_rows(&sources, &dst);
        let rows: Vec<(&std::path::Path, &ops::Progress)> = together.iter().map(|&i| (sources[i].as_path(), &*batch.rows()[i])).collect();
        let pooled = rows.len() > 1;
        ops::transfer_fresh(&rows, &dst, move_item, n, &|k, result| {
            let p = &batch.rows()[together[k]];
            let result = result.map(record);
            if p.stage() != ops::Stage::Skipped {
                if pooled {
                    p.end_pooled(result);
                } else {
                    p.end(result);
                }
            }
        });
        if pooled && let Some(&first) = together.first() {
            batch.rows()[first].wake_now();
        }
        // Multiple existing-folder merges share one pool of `n` copies too, preserving cross-folder
        // interleaving instead of running one merged folder after another.
        let (merges, rest) = ops::split_merge_rows(&sources, &in_turn, &dst);
        if merges.len() > 1 {
            let merge_rows: Vec<(&std::path::Path, &ops::Progress)> = merges.iter().map(|&i| (sources[i].as_path(), &*batch.rows()[i])).collect();
            ops::transfer_merged(&merge_rows, &dst, move_item, Some(&resolver), n, &|k, result| {
                let p = &batch.rows()[merges[k]];
                let result = result.map(record);
                if p.stage() != ops::Stage::Skipped {
                    p.end_pooled(result);
                }
            });
            if let Some(&first) = merges.first() {
                batch.rows()[first].wake_now();
            }
            for &i in &rest {
                let p = &batch.rows()[i];
                p.size(ops::measure(&sources[i], &|| p.cancelled()));
            }
            batch.run_rows(&rest, each);
        } else {
            for &i in &in_turn {
                let p = &batch.rows()[i];
                p.size(ops::measure(&sources[i], &|| p.cancelled()));
            }
            batch.run_rows(&in_turn, each);
        }
        batch.summary()
    });
}

/// Desfazer's words for a copy or a move of `n` items.
pub(super) fn transfer_words(op: Op, n: usize) -> String {
    match op {
        Op::Move => tr!("actions.move_items", items = count(n)),
        _ => tr!("actions.copy_items", items = count(n)),
    }
}

/// Builds a batch-scoped conflict [`Resolver`] that prompts via [`Msg::Conflict`] and cancels
/// every row in `batch` if the user cancels the dialog.
pub fn make_resolver(s: &State, op: Op, may_have_more: bool, batch: &crate::transfers::Batch) -> Resolver {
    let out = s.outbox.clone();
    let wake = s.waker.clone();
    let rows: Vec<Arc<ops::Progress>> = batch.rows().to_vec();
    Resolver::new(
        op,
        may_have_more,
        Arc::new(move |prompt| {
            let _ = out.send(Msg::Conflict(Box::new(prompt)));
            if let Some(w) = &wake {
                w();
            }
        }),
        Some(Arc::new(move || {
            for r in &rows {
                r.cancel();
            }
        })),
    )
}

/// Shows a conflict prompt immediately if no dialog is open, else queues it.
pub fn enqueue_conflict(s: &mut State, prompt: Prompt) {
    if prompt.is_stale() {
        return;
    }
    if s.dialog.is_none() {
        s.dialog = Some(Dialog::Conflict(Box::new(prompt)));
    } else {
        s.conflict_waiting.push_back(prompt);
    }
}

/// Toggles "Aplicar a todos os conflitos" on the open conflict dialog.
pub fn toggle_conflict_all(s: &mut State) {
    if let Some(Dialog::Conflict(prompt)) = &mut s.dialog {
        prompt.apply_all = !prompt.apply_all;
    }
}

/// Delivers the user's choice (or `None` to cancel the batch) to the waiting worker thread.
pub fn answer_conflict(s: &mut State, choice: Option<Choice>) {
    let Some(Dialog::Conflict(mut prompt)) = s.dialog.take() else { return };
    if let Some(tx) = prompt.reply.take() {
        let reply = match choice {
            Some(c) => Reply::Choose { choice: c, apply_all: prompt.apply_all },
            None => Reply::Cancel,
        };
        let _ = tx.send(reply);
    }
    next_conflict(s);
    next_plugin_move(s);
    next_plugin_transfer(s);
}

/// Opens the next queued conflict prompt once no dialog is open (skipping stale ones).
pub fn next_conflict(s: &mut State) {
    while s.dialog.is_none() {
        let Some(prompt) = s.conflict_waiting.pop_front() else { break };
        if !prompt.is_stale() {
            s.dialog = Some(Dialog::Conflict(Box::new(prompt)));
        }
    }
}

/// Shows a plugin move confirmation prompt immediately if no dialog is open, else queues it.
pub fn enqueue_plugin_move(s: &mut State, prompt: crate::plugins::MovePrompt) {
    if prompt.is_stale() {
        return;
    }
    if s.dialog.is_none() {
        s.dialog = Some(Dialog::PluginMove(Box::new(prompt)));
    } else {
        s.plugin_move_waiting.push_back(prompt);
    }
}

/// Starts the queued plugin move with `KeepBoth`, resolves its JS Promise, and advances any waiting dialog.
pub fn confirm_plugin_move(s: &mut State) {
    let Some(Dialog::PluginMove(mut prompt)) = s.dialog.take() else { return };
    if prompt.is_stale() {
        advance_prompts(s);
        return;
    }
    let raw_sources = std::mem::take(&mut prompt.sources);
    let dst = prompt.dst.clone();
    let reload = std::mem::take(&mut prompt.reload);
    if !raw_sources.is_empty() {
        match s.plugins.revalidate_move(&raw_sources, &dst) {
            Ok(sources) => {
                let n = sources.len();
                if !sources.is_empty() {
                    local_transfer(s, Op::Move, sources, dst, reload, Some(Resolver::fixed(Choice::KeepBoth)));
                }
                prompt.settle_queued(n);
            }
            Err(err) => {
                crate::fail(s, err);
                prompt.settle_cancelled();
            }
        }
    } else {
        prompt.settle_queued(0);
    }
    advance_prompts(s);
}

/// Cancels the open plugin move dialog, settles its JS Promise with `{ cancelled: true }`, and
/// advances any waiting dialog.
pub fn cancel_plugin_move(s: &mut State) {
    let Some(Dialog::PluginMove(mut prompt)) = s.dialog.take() else { return };
    prompt.settle_cancelled();
    advance_prompts(s);
}

/// Opens the next queued plugin move prompt once no dialog is open (skipping stale ones).
pub fn next_plugin_move(s: &mut State) {
    while s.dialog.is_none() {
        let Some(prompt) = s.plugin_move_waiting.pop_front() else { break };
        if !prompt.is_stale() {
            s.dialog = Some(Dialog::PluginMove(Box::new(prompt)));
        }
    }
}

/// Resolves every host-issued Drive destination token in `prompt` and opens
/// `Dialog::PluginTransfer` immediately if no dialog is open, else queues it.
pub fn enqueue_plugin_transfer(s: &mut State, mut prompt: crate::plugins::TransferPrompt) {
    if prompt.is_stale() {
        return;
    }
    if !s.plugins.is_plugin_enabled(&prompt.plugin_id) {
        prompt.settle_err("plugin is disabled");
        return;
    }
    if !s.plugins.plugin_allows_write_remote(&prompt.plugin_id) {
        prompt.settle_err("permission required: writeRemote");
        return;
    }
    if prompt.groups.is_empty() {
        prompt.settle_err("invalid or unknown destination");
        return;
    }
    for group in &mut prompt.groups {
        let Some(dest) = s
            .plugins
            .resolve_drive_destination(&prompt.plugin_id, &group.destination_token)
        else {
            prompt.settle_err("invalid or unknown destination");
            return;
        };
        if !dest.reachable(s) {
            prompt.settle_err("Google Drive account is not connected");
            return;
        }
        group.destination_label = dest.display_label();
        group.resolved_dest = Some(dest);
    }
    if s.dialog.is_none() {
        s.dialog = Some(Dialog::PluginTransfer(Box::new(prompt)));
    } else {
        s.plugin_transfer_waiting.push_back(prompt);
    }
}

/// Starts the confirmed plugin Google Drive upload/move (single or multi-folder batch),
/// resolves its JS Promise with `{ queued: n }`, and advances any waiting dialog.
pub fn confirm_plugin_transfer(s: &mut State) {
    let Some(Dialog::PluginTransfer(mut prompt)) = s.dialog.take() else { return };
    if prompt.is_stale() {
        advance_prompts(s);
        return;
    }
    if !s.plugins.is_plugin_enabled(&prompt.plugin_id) {
        prompt.settle_err("plugin is disabled");
        advance_prompts(s);
        return;
    }
    if !s.plugins.plugin_allows_write_remote(&prompt.plugin_id) {
        prompt.settle_err("permission required: writeRemote");
        advance_prompts(s);
        return;
    }

    // Validate every destination and connected account before queueing any group (all-or-nothing).
    let mut ready_groups = Vec::with_capacity(prompt.groups.len());
    for mut group in std::mem::take(&mut prompt.groups) {
        let Some(dest_sync) = group.resolved_dest.take() else {
            prompt.settle_err("invalid or unknown destination");
            advance_prompts(s);
            return;
        };
        let Some(dest_loc) = crate::plugins::drive_sync_to_location(&dest_sync) else {
            prompt.settle_err("invalid or unknown destination");
            advance_prompts(s);
            return;
        };
        let Some((email, parent)) = drive_folder(&dest_loc) else {
            prompt.settle_err("invalid or unknown destination");
            advance_prompts(s);
            return;
        };
        if !s.accounts.iter().any(|a| a.email == email) {
            prompt.settle_err("Google Drive account is not connected");
            advance_prompts(s);
            return;
        }
        ready_groups.push((email, parent, dest_loc, group.subfolders, group.items));
    }

    let remove = prompt.remove_local;
    let base_reload = std::mem::take(&mut prompt.reload);
    let roots = s.plugins.roots_for_plugin(&prompt.plugin_id);
    let at_once = s.settings.uploads.into();
    s.upload_slots.set_limit(at_once);
    let mut total_queued = 0usize;
    let mut under_way_total = 0usize;

    for (email, parent, dest_loc, subfolders, items) in ready_groups {
        let mut reload = base_reload.clone();
        if !reload.contains(&dest_loc) {
            reload.push(dest_loc.clone());
        }
        let shared_drive = drive_shared_id(&dest_loc);
        let mut dest_end = End::drive(&dest_loc, None);
        if !subfolders.is_empty() {
            let suffix = subfolders.join(crate::model::SHOWN_SEP);
            let account_tag = format!(" [{email}]");
            let base_text = dest_end
                .text
                .strip_suffix(&account_tag)
                .unwrap_or(&dest_end.text);
            let joined = if base_text.is_empty() {
                suffix
            } else {
                format!("{base_text}{}{suffix}", crate::model::SHOWN_SEP)
            };
            dest_end.text = format!("{joined}{account_tag}");
        }
        let raw_paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        let (allowed_paths, under_way) =
            crate::transfers::not_under_way(&s.transfers, raw_paths, &dest_end);
        under_way_total += under_way;
        let allowed_set: std::collections::HashSet<PathBuf> =
            allowed_paths.into_iter().collect();
        let allowed_items: Vec<crate::plugins::TransferItem> = items
            .into_iter()
            .filter(|i| allowed_set.contains(&i.path))
            .collect();
        let queued = allowed_items.len();
        if queued == 0 {
            continue;
        }
        total_queued += queued;
        let op = if remove { Op::Move } else { Op::Upload };
        let batch = crate::transfers::queue(
            &mut s.transfers,
            s.waker.clone(),
            op,
            allowed_items.iter().map(|i| (End::local(&i.path), dest_end.clone())),
        );
        let ticket = s.upload_slots.register();
        let may_have_more = allowed_items.len() > 1 || allowed_items.iter().any(|i| i.is_dir);
        let resolver = make_resolver(s, op, may_have_more, &batch);
        let dst_place = dest_end.text.clone();
        let email_job = email.clone();
        let roots_job = roots.clone();
        drive_job(s, &email, reload, move |d| {
            let live_items = match crate::plugins::revalidate_items(&allowed_items, &roots_job) {
                Ok(v) if v.len() == batch.rows().len() => v,
                Ok(_) => {
                    let err = "transfer item count changed during validation".to_string();
                    for row in batch.rows() {
                        row.end(Err(err.clone()));
                    }
                    return Err(err);
                }
                Err(err) => {
                    for row in batch.rows() {
                        row.end(Err(err.clone()));
                    }
                    return Err(err);
                }
            };
            let named_sources: Vec<(PathBuf, Option<String>)> = live_items
                .into_iter()
                .map(|i| (i.path, i.rename_to))
                .collect();
            let all_cancelled = || batch.rows().iter().all(|r| r.cancelled());
            let target_parent = match crate::plugins::ensure_drive_subfolders(
                d,
                &email_job,
                &parent,
                shared_drive.as_deref(),
                &subfolders,
                &all_cancelled,
            ) {
                Ok(id) => id,
                Err(err) => {
                    for row in batch.rows() {
                        row.end(Err(err.clone()));
                    }
                    return Err(err);
                }
            };
            crate::uploads::run_with_conflict_named(
                d,
                &email_job,
                &batch,
                &named_sources,
                &target_parent,
                &dst_place,
                None,
                remove,
                at_once,
                &ticket,
                Some(&resolver),
                true,
            )
        });
    }
    if under_way_total > 0 {
        s.status = tn!("transfers.already_under_way", under_way_total);
    }
    prompt.settle_queued(total_queued);
    advance_prompts(s);
}

/// Cancels the open plugin Drive transfer dialog, settles its JS Promise with
/// `{ cancelled: true }`, and advances any waiting dialog.
pub fn cancel_plugin_transfer(s: &mut State) {
    let Some(Dialog::PluginTransfer(mut prompt)) = s.dialog.take() else { return };
    prompt.settle_cancelled();
    advance_prompts(s);
}

/// Opens the next queued plugin Drive transfer prompt once no dialog is open (skipping stale ones).
pub fn next_plugin_transfer(s: &mut State) {
    while s.dialog.is_none() {
        let Some(mut prompt) = s.plugin_transfer_waiting.pop_front() else { break };
        if prompt.is_stale() {
            continue;
        }
        if !s.plugins.is_plugin_enabled(&prompt.plugin_id) {
            prompt.settle_err("plugin is disabled");
            continue;
        }
        if !s.plugins.plugin_allows_write_remote(&prompt.plugin_id) {
            prompt.settle_err("permission required: writeRemote");
            continue;
        }
        if prompt.groups.is_empty()
            || !prompt
                .groups
                .iter()
                .all(|g| g.resolved_dest.as_ref().is_some_and(|d| d.reachable(s)))
        {
            prompt.settle_err("Google Drive account is not connected");
            continue;
        }
        s.dialog = Some(Dialog::PluginTransfer(Box::new(prompt)));
    }
}

fn advance_prompts(s: &mut State) {
    next_conflict(s);
    next_plugin_move(s);
    next_plugin_transfer(s);
}

/// What a pane showing Drive folder `to` lists, for an upload into it to check names against
/// without asking Google. `None` (the job lists the folder) while another send into it is
/// under way: the pane is read again only when that send ends, so it lacks the files it
/// already put there, and they would go up twice.
pub(super) fn known_listing(s: &State, to: &Location, dest: &End) -> Option<Vec<crate::uploads::Existing>> {
    if s.transfers.iter().any(|t| t.to == *dest && !t.progress.over()) {
        return None;
    }
    s.panes
        .iter()
        .find(|p| p.loc == *to && !p.loading && p.error.is_none())
        .map(|p| p.entries.iter().map(crate::uploads::Existing::of_entry).collect())
}

/// Uploads `sources` (files and folders on the computer) into the Drive folder `to` shows, a
/// row each in the queue. With `remove` (Recortar), each original goes to the Recycle Bin once
/// all of it arrived.
pub fn upload(s: &mut State, sources: Vec<PathBuf>, to: &Location, remove: bool, reload: Vec<Location>) {
    let Some((email, parent)) = drive_folder(to) else {
        s.status = open_drive_folder();
        return;
    };
    let dest = End::drive(to, None);
    let initial_existing = known_listing(s, to, &dest);
    let (sources, under_way) = crate::transfers::not_under_way(&s.transfers, sources, &dest);
    if under_way > 0 {
        s.status = tn!("transfers.already_under_way", under_way);
    }
    if sources.is_empty() {
        return;
    }
    let op = if remove { Op::Move } else { Op::Upload };
    let batch = crate::transfers::queue(&mut s.transfers, s.waker.clone(), op, sources.iter().map(|p| (End::local(p), dest.clone())));
    let at_once = s.settings.uploads.into();
    s.upload_slots.set_limit(at_once);
    let ticket = s.upload_slots.register();
    let may_have_more = sources.len() > 1 || sources.iter().any(|p| p.is_dir());
    let resolver = make_resolver(s, op, may_have_more, &batch);
    let dst_place = dest.text;
    let finish_guard = remove.then(|| {
        let (batch_done, guard) = crate::transfers::FinishGuard::pair();
        crate::transfers::track_local_moving(&mut s.moving, &mut s.moving_version, &sources, batch.rows(), Some(batch_done));
        guard
    });
    let suspend = remove.then(|| s.local_watch.suspend_subtrees(sources.clone()));
    drive_job(s, &email.clone(), reload, move |d| {
        let _finish_guard = finish_guard;
        let _sub_guard = suspend.map(|(guard, waiter)| {
            waiter.wait();
            guard
        });
        crate::uploads::run_with_conflict(d, &email, &batch, &sources, &parent, &dst_place, initial_existing, remove, at_once, &ticket, Some(&resolver))
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn merge_drive_into(
    d: &Drive,
    who: &str,
    src_folder: &str,
    dst_folder: &str,
    move_item: bool,
    src_place: &str,
    dst_place: &str,
    resolver: &Resolver,
    rec: &undo::Rec,
    cancelled: &dyn Fn() -> bool,
    kept: &mut bool,
) -> Result<(), String> {
    let mut src_kids = Vec::new();
    d.list(src_folder, None, |page, _| {
        src_kids.extend(page);
        true
    })?;
    let mut existing: std::collections::HashMap<String, DriveFile> = std::collections::HashMap::new();
    let mut taken: std::collections::HashSet<String> = std::collections::HashSet::new();
    d.list(dst_folder, None, |page, _| {
        for f in page {
            taken.insert(f.name.clone());
            existing.entry(f.name.clone()).or_insert(f);
        }
        true
    })?;
    for child in src_kids {
        if cancelled() {
            return Err(ops::CANCELLED.into());
        }
        let Some(ex) = existing.get(&child.name).cloned() else {
            taken.insert(child.name.clone());
            if move_item {
                d.move_to(&child.id, src_folder, dst_folder)?;
                rec.add([Step::DriveMove {
                    email: who.to_string(),
                    id: child.id,
                    name: child.name,
                    from: dst_folder.to_string(),
                    to: src_folder.to_string(),
                }]);
            } else {
                let made = d.copy(&child, dst_folder, &child.name)?;
                rec.add([Step::DriveTrash { email: who.to_string(), id: made.id, name: made.name, empty: false }]);
            }
            continue;
        };
        if child.is_dir && child.target.is_none() && ex.is_dir && ex.target.is_none() {
            let child_src = if src_place.is_empty() { shown(&child.name) } else { format!("{src_place}{}{}", crate::model::SHOWN_SEP, shown(&child.name)) };
            let child_dst = if dst_place.is_empty() { shown(&ex.name) } else { format!("{dst_place}{}{}", crate::model::SHOWN_SEP, shown(&ex.name)) };
            let mut sub_kept = false;
            merge_drive_into(d, who, &child.id, &ex.id, move_item, &child_src, &child_dst, resolver, rec, cancelled, &mut sub_kept)?;
            if sub_kept {
                *kept = true;
            } else if move_item {
                d.trash(&child.id)?;
                rec.add([Step::DriveRestore { email: who.to_string(), id: child.id, name: child.name, empty: false }]);
            }
            continue;
        }
        let free = conflict::numbered_name(&child.name, child.is_dir, |n| taken.contains(n));
        let src_ref = (!child.is_dir).then(|| crate::compare::CompareRef::Drive {
            email: who.to_string(),
            file: child.clone(),
        });
        let dst_ref = (!ex.is_dir).then(|| crate::compare::CompareRef::Drive {
            email: who.to_string(),
            file: ex.clone(),
        });
        let decision = resolver.resolve_with_refs(
            conflict::FileInfo::drive(&child, src_place.to_string()),
            conflict::FileInfo::drive(&ex, dst_place.to_string()),
            src_ref,
            dst_ref,
            free,
            cancelled,
        );
        match decision {
            conflict::Decision::Cancel => return Err(ops::CANCELLED.into()),
            conflict::Decision::Skip => {
                *kept = true;
            }
            conflict::Decision::Replace if !child.is_dir && !ex.is_dir => {
                if move_item {
                    d.move_to(&child.id, src_folder, dst_folder)?;
                    rec.add([Step::DriveMove {
                        email: who.to_string(),
                        id: child.id,
                        name: child.name,
                        from: dst_folder.to_string(),
                        to: src_folder.to_string(),
                    }]);
                } else {
                    let made = d.copy(&child, dst_folder, &child.name)?;
                    rec.add([Step::DriveTrash { email: who.to_string(), id: made.id, name: made.name, empty: false }]);
                }
                d.trash(&ex.id)?;
                rec.add([Step::DriveRestore { email: who.to_string(), id: ex.id, name: ex.name, empty: false }]);
            }
            conflict::Decision::KeepBoth | conflict::Decision::Replace => {
                let free = conflict::numbered_name(&child.name, child.is_dir, |n| taken.contains(n));
                taken.insert(free.clone());
                if move_item {
                    d.move_to(&child.id, src_folder, dst_folder)?;
                    d.rename(&child.id, &free)?;
                    rec.add([Step::DriveMove {
                        email: who.to_string(),
                        id: child.id,
                        name: free,
                        from: dst_folder.to_string(),
                        to: src_folder.to_string(),
                    }]);
                } else {
                    let made = d.copy(&child, dst_folder, &free)?;
                    rec.add([Step::DriveTrash { email: who.to_string(), id: made.id, name: made.name, empty: false }]);
                }
            }
        }
    }
    Ok(())
}

/// A listed Drive item as the Drive client takes it.
pub fn drive_file(e: &Entry) -> DriveFile {
    DriveFile {
        id: e.id.clone(),
        name: e.name.clone(),
        is_dir: e.is_dir,
        size: e.size,
        modified: e.modified,
        mime: e.mime.clone().unwrap_or_default(),
        target: e.target.clone(),
        md5: e.md5.clone(),
        starred: e.starred,
        drive_id: e.drive_origin.as_deref().and_then(|o| o.shared_drive.as_ref().map(|(id, _)| id.clone())),
        owned_by_me: e.drive_origin.as_deref().map(|o| o.owned_by_me),
    }
}

/// What happens once a download row's files all arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Nothing,
    /// Recortar and Colar: the original goes to the Drive trash, from where it can be restored.
    Trash,
    /// Abrir: the file opens with its program.
    Open,
}

/// Downloads `items` of the Drive location `from` into the folder `dst` on the computer, a row
/// each in the queue; then `then`.
pub fn download(s: &mut State, from: &Location, items: Vec<Entry>, dst: PathBuf, then: Then, reload: Vec<Location>) {
    let groups = group_by_account(from, items);
    if groups.is_empty() {
        s.status = t!("actions.cant_download_from_here").into();
        return;
    }
    // Items of several accounts (a search of all of them): one turn after another so colliding
    // names into the same folder prompt instead of racing.
    let turns = (groups.len() > 1).then(|| Turn::queue(groups.len()));
    let mut turns = turns.into_iter().flatten();
    for (email, group) in groups {
        download_batch(s, from, email, group, dst.clone(), then, reload.clone(), turns.next());
    }
}

#[allow(clippy::too_many_arguments)]
fn download_batch(
    s: &mut State,
    from: &Location,
    email: String,
    group: Vec<Entry>,
    dst: PathBuf,
    then: Then,
    reload: Vec<Location>,
    turn: Option<Turn>,
) {
    let to = End::local(&dst);
    let (at_once, segmented) = (s.settings.downloads.into(), s.settings.segmented_downloads);
    s.download_slots.set_limit(at_once);
    // Desfazer sends what arrived to the Recycle Bin (not where there's none), and after
    // Recortar takes the originals out of the Drive trash. Abrir isn't kept.
    let recyclable = undo::has_recycle_bin(&dst);
    let op = if then == Then::Trash { Op::Move } else { Op::Copy };
    let src_root = End::drive(from, None).text;
    let early_ticket = turn.as_ref().is_none_or(Turn::is_first).then(|| s.download_slots.register());
    let download_slots = s.download_slots.clone();
    let batch = crate::transfers::queue(&mut s.transfers, s.waker.clone(), op, group.iter().map(|e| (End::drive_item(from, e), to.clone())));
    let files: Vec<DriveFile> = group.iter().map(drive_file).collect();
    let may_have_more = group.len() > 1 || group.iter().any(|e| e.is_dir);
    let resolver = (then != Then::Open).then(|| make_resolver(s, Op::Download, may_have_more, &batch));
    let who = email.clone();
    let finish_guard = (then == Then::Trash).then(|| {
        let (batch_done, guard) = crate::transfers::FinishGuard::pair();
        crate::transfers::track_moving(&mut s.moving, &mut s.moving_version, from, group.iter().map(|e| e.id.clone()), batch.rows(), Some(batch_done));
        guard
    });
    undo::drive_job(s, &email, reload, move |n| transfer_words(op, n), move |d, rec| {
        let _finish_guard = finish_guard;
        let _turn = turn;
        if let Some(t) = &_turn
            && !t.wait_unless(|| batch.all_stopped())
        {
            return batch.summary();
        }
        let ticket = early_ticket.unwrap_or_else(|| download_slots.register());
        let finish = |i: usize, path: &std::path::Path, created: bool, kept: bool| {
            let f = &files[i];
            let arrived = (created && recyclable).then(|| Step::Recycle { path: path.to_path_buf() });
            match then {
                Then::Nothing => {
                    if let Some(step) = arrived {
                        rec.add([step]);
                    }
                    Ok(())
                }
                Then::Trash => {
                    if !kept {
                        d.trash(&f.id)?;
                        rec.add(arrived.into_iter().chain([Step::DriveRestore { email: who.clone(), id: f.id.clone(), name: f.name.clone(), empty: false }]));
                    } else if let Some(step) = arrived {
                        rec.add([step]);
                    }
                    Ok(())
                }
                Then::Open => crate::opened::arrived(path, f.size, f.modified),
            }
        };
        crate::downloads::run(d, &who, &batch, &files, &dst, &src_root, at_once, segmented, &ticket, resolver.as_ref(), &finish)
    });
}

/// Pause a single row manually (also upgrades an offline pause so reconnecting won't resume it).
pub fn pause_transfer(s: &mut State, row: &ops::Progress) {
    row.pause_manual();
    crate::power::sync_keep_awake(s);
}

/// Resume a single paused row (manual or offline).
pub fn resume_transfer(s: &mut State, row: &ops::Progress) {
    row.resume_manual();
    crate::power::sync_keep_awake(s);
}

/// Pause all unfinished, uncancelled rows manually.
pub fn pause_all_transfers(s: &mut State) {
    for t in &s.transfers {
        t.progress.pause_manual();
    }
    crate::power::sync_keep_awake(s);
}

/// Resume all unfinished, uncancelled, paused rows.
pub fn resume_all_transfers(s: &mut State) {
    for t in &s.transfers {
        t.progress.resume_manual();
    }
    crate::power::sync_keep_awake(s);
}

/// Cancelar on a row of the queue.
pub fn cancel_transfer(row: &ops::Progress) {
    row.cancel();
}

/// Cancelar todas: every row not over yet, plus any open/queued conflict prompts.
pub fn cancel_all_transfers(s: &mut State) {
    for t in &s.transfers {
        t.progress.cancel();
    }
    if matches!(&s.dialog, Some(Dialog::Conflict(_)))
        && let Some(Dialog::Conflict(p)) = s.dialog.take()
    {
        p.send_cancel();
    }
    while let Some(p) = s.conflict_waiting.pop_front() {
        p.send_cancel();
    }
    crate::power::sync_keep_awake(s);
}

/// Takes a row off the list, once it's over.
pub fn remove_transfer(s: &mut State, row: &Arc<ops::Progress>) {
    s.transfers.retain(|t| !(Arc::ptr_eq(&t.progress, row) && t.progress.over()));
}

/// Takes every row that's over off the list.
pub fn clear_transfers(s: &mut State) {
    s.transfers.retain(|t| !t.progress.over());
}
