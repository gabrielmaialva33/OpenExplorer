//! Opening items, Mostrar na pasta and the address bar.

use super::*;

/// A result of pane `p`'s search is being opened: the words found it, so ↑ in the search field
/// brings them back, though the search ran as they were typed rather than with Enter.
pub fn remember_search(s: &mut State, p: usize) {
    let results = s.panes[p].loc.finds() || s.panes[p].loc.is_drive_search();
    if results {
        let words = s.search[p].text.clone();
        s.history.add_search(&words);
    }
}

pub fn open(s: &mut State, p: usize, _: &mut Tx) {
    remember_search(s, p);
    let groups = selected_groups(s, p);
    let total: usize = groups.iter().map(|(_, items)| items.len()).sum();
    if total == 0 {
        return;
    }
    if total != 1 {
        s.status = t!("actions.select_just_one_item_to").into();
        return;
    }
    let (parent_loc, mut items) = groups.into_iter().next().unwrap();
    let item = items.remove(0);
    if item.is_dir {
        if parent_loc == s.panes[p].loc {
            return open_entry(s, p, &item.id);
        }
        let target = crate::folder_in(&parent_loc, &item);
        return crate::navigate(s, p, target);
    }
    open_file_in(s, p, &parent_loc, &item);
}

/// "Open with…" (`Act::OpenWith`): validates selected local files and opens the OS application
/// picker, then launches the chosen application via [`crate::open_with::launch_with_app`].
pub fn open_with(s: &mut State, p: usize, tx: &mut Tx) {
    remember_search(s, p);
    let groups = selected_groups(s, p);
    if groups.is_empty() {
        return;
    }
    let mut files = Vec::new();
    for (loc, items) in &groups {
        match crate::open_with::validate_local_files(loc, items) {
            Ok(paths) => files.extend(paths),
            Err(crate::open_with::OpenWithError::EmptySelection) => {}
            Err(_) => {
                s.status = t!("open_with.only_local_files").into();
                return;
            }
        }
    }
    if files.is_empty() {
        return;
    }
    let opts = crate::open_with::app_picker_options_with(t!("open_with.choose_application"));
    tx.open_file(opts, move |s: &mut State, result: rune::FileDialogResult, tx: &mut Tx| {
        match result {
            Ok(Some(app)) => {
                if let Err(err) = crate::open_with::launch_with_app(tx, app, files) {
                    crate::fail(s, err.to_string());
                }
            }
            Ok(None) => {}
            Err(err) => crate::fail(s, err.to_string()),
        }
    });
}

/// Opens a file with the program Windows associates with it. A Drive file is downloaded to a
/// temp folder first, as a row of the queue, and opens when it arrives; a file in one of
/// Google's own formats opens in the browser instead, where editing it changes the original.
pub fn open_file(s: &mut State, p: usize, item: &Entry) {
    let loc = s.panes[p].loc.clone();
    open_file_in(s, p, &loc, item);
}

/// [`open_file`] for a file whose parent folder is `loc` (e.g. inside an expanded subfolder).
pub fn open_file_in(s: &mut State, p: usize, loc: &Location, item: &Entry) {
    match loc {
        Location::Local(_) | Location::Found(_) => {
            if let Some(path) = loc.local_path(item)
                && let Err(e) = ops::open(&path)
            {
                crate::fail(s, e);
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) if item.mime.as_deref().is_some_and(|m| m.starts_with("application/vnd.google-apps.")) => {
            // ShellExecute opens a URL in the default browser.
            if let Err(e) = ops::open(std::path::Path::new(&format!("https://drive.google.com/open?id={}", item.id))) {
                crate::fail(s, tr!("common.couldnt_open_the_browser_error", error = e));
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) => {
            // Each file in its own folder, so two files of the same name don't meet. A copy
            // already there from an earlier Abrir, as big as the file and as new, opens at once.
            let dir = std::env::temp_dir().join("OpenExplorer-abrir").join(ops::windows_name(&item.id));
            let ready = dir.join(ops::windows_name(&item.name));
            let fresh = std::fs::metadata(&ready).ok().is_some_and(|m| Some(m.len()) == item.size && item.modified.is_some() && m.modified().ok() == item.modified);
            if fresh {
                if let Err(e) = ops::open(&ready) {
                    crate::fail(s, e);
                }
                return;
            }
            if let Err(e) = std::fs::create_dir_all(&dir) {
                crate::fail(s, tr!("common.couldnt_create_the_temporary_folder", error = e));
                return;
            }
            // An older copy goes, so the new one takes its name.
            let _ = std::fs::remove_file(&ready);
            download(s, loc, vec![item.clone()], dir, Then::Open, Vec::new());
        }
        Location::Server { .. } => {
            if s.panes[p].loc == *loc {
                crate::servers::open_file(s, p, item);
            } else {
                let prev = std::mem::replace(&mut s.panes[p].loc, loc.clone());
                crate::servers::open_file(s, p, item);
                s.panes[p].loc = prev;
            }
        }
        Location::Computer | Location::Mock(_) => s.status = why_not(loc),
    }
}

/// Whether `loc` lists search results, whose items Mostrar na pasta takes to their folder.
pub fn shows_results(loc: &Location) -> bool {
    matches!(loc, Location::Found(_) | Location::Server { find: Some(_), .. }) || loc.is_drive_search()
}

/// Mostrar na pasta: goes from a search's results to the folder the selected item sits in, and
/// selects it there. A Drive item's folder is looked for first, climbing through its parents.
pub fn show_in_folder(s: &mut State, p: usize, _: &mut Tx) {
    let items = selected(s, p);
    let [item] = items.as_slice() else { return };
    let loc = s.panes[p].loc.clone();
    match &loc {
        Location::Found(_) => {
            let path = PathBuf::from(&item.id);
            let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
                s.status = tr!("actions.name_is_the_root_of", name = item.name);
                return;
            };
            let name = name.to_string_lossy().into_owned();
            arrive(s, p, Reached { loc: Location::Local(dir.to_path_buf()), reveal: Some((name.clone(), name)) });
        }
        Location::Drive { .. } | Location::DriveSearch(_) if shows_results(&loc) => {
            let Some(email) = item_account(&loc, item).map(str::to_string) else { return };
            s.status = tr!("actions.looking_for_the_folder_of", shown = shown(&item.name));
            let (account, item) = (email.clone(), (item.id.clone(), item.name.clone()));
            let find = move |d: &Drive| d.place(&item.0).map(|place| Reached { loc: address::place_location(account, place), reveal: Some(item) });
            reach(s, p, &email, t!("actions.find_the_folder"), find);
        }
        Location::Server { server, .. } => {
            let mut segs = crate::servers::segs_of(&loc, item);
            let name = segs.pop().unwrap_or_default();
            arrive(s, p, Reached { loc: crate::servers::folder(server, segs), reveal: Some((name.clone(), name)) });
        }
        _ => {}
    }
}

/// The account and folder id a folder of a Drive search's results is looked up by before it
/// opens (a shortcut's target, else itself); `None` where folders open at once.
pub(crate) fn found_folder(loc: &Location, e: &Entry) -> Option<(String, String)> {
    if !e.is_dir || !loc.is_drive_search() {
        return None;
    }
    let email = item_account(loc, e)?.to_string();
    Some((email, e.target.clone().unwrap_or_else(|| e.id.clone())))
}

/// Opens folder `e` of a Drive search's results where it really sits, as Explorer does: the
/// tree opens down to it, the folders beside it show there, and Up goes to its real parent.
/// Drive's search doesn't say where an item is, so its parents are looked up first. If that
/// fails, it opens under the search, as before.
pub fn open_found_folder(s: &mut State, p: usize, e: &Entry) {
    let loc = s.panes[p].loc.clone();
    let Some((email, id)) = found_folder(&loc, e) else { return };
    let under_search = crate::folder_in(&loc, e);
    s.status = tr!("actions.opening_shown", shown = shown(&e.name));
    // The pane stays on the results meanwhile: a folder opened since, or still being looked
    // up, gives way to this one, whichever answer comes first.
    s.panes[p].moves += 1;
    let account = email.clone();
    let find = move |d: &Drive| match d.place(&id) {
        Ok(place) => Ok(Reached { loc: address::folder_location(account, &id, place), reveal: None }),
        Err(err) => {
            openexplorer_gdrive::log(&format!("pasta da pesquisa {id}: lugar não achado: {err}"));
            Ok(Reached { loc: under_search, reveal: None })
        }
    };
    reach(s, p, &email, t!("actions.open_the_folder"), find);
}

/// Takes pane `p` to `to` as a step Voltar undoes, selecting what `to` reveals once it's
/// listed.
pub fn arrive(s: &mut State, p: usize, to: Reached) {
    crate::navigate(s, p, to.loc);
    s.panes[p].set_reveal(to.reveal);
}

/// Looks for where pane `p` goes with `email`'s Drive in the background; the pane goes there
/// unless it moved on meanwhile. `doing` names the work in a panic's error.
pub(super) fn reach(s: &State, p: usize, email: &str, doing: &'static str, find: impl FnOnce(&Drive) -> Result<Reached, String> + Send + 'static) {
    let moves = s.panes[p].moves;
    drive_task(s, email, doing, find, move |result| Msg::Reached { pane: p, moves, result });
}

// ---------------------------------------------------------------------------------------------
// Address bar

/// Turns pane `p`'s path bar into a field holding its address, all selected (a click on the
/// bar's empty part, Ctrl+L, Alt+D or F4, as in Explorer).
pub fn edit_address(s: &mut State, p: usize) {
    let text = address::text(&s.panes[p].loc);
    let mut edit = TextEdit::new(text.clone());
    edit.set_selection(0, text.len());
    edit.focused = true;
    s.address[p] = Some(edit);
    s.history.address[p].reset();
    s.active = p;
}

/// Goes where `typed` leads from pane `p`: a folder, or a file's folder with the file selected.
/// Looking it up can take a while (a network drive, Drive), so it runs in the background.
/// `false` when `typed` can't be read at all: the address field, if open, stays to fix it.
pub fn go_to_address(s: &mut State, p: usize, typed: &str) -> bool {
    // A server's address (sftp://…, ftp://…, https://…): one of the servers added, or the
    // dialog to add it, filled in.
    if !address::is_drive_link(typed)
        && let Some(a) = crate::servers::parse_address(typed.trim().trim_matches('"'))
    {
        match crate::servers::reach(&s.servers.list, &a) {
            Ok(loc) => {
                s.history.add_address(typed);
                crate::navigate(s, p, loc);
            }
            Err(e) if e.is_empty() => {
                s.open_account_form(crate::servers::Form::of_address(&a));
                s.status = t!("actions.this_server_hasnt_been_added").into();
            }
            // The field stays, to fix what was typed.
            Err(e) => {
                crate::fail(s, e);
                return false;
            }
        }
        s.address[p] = None;
        return true;
    }
    let accounts: Vec<String> = s.accounts.iter().map(|a| a.email.clone()).collect();
    let target = match address::parse(typed, &s.panes[p].loc, &accounts) {
        Ok(t) => t,
        Err(e) => {
            crate::fail(s, e);
            return false;
        }
    };
    s.address[p] = None;
    // Kept for ↑ once the pane gets there; the simulated drive's places are there at once.
    s.history.asked(p, s.panes[p].moves, typed);
    match target {
        Target::Mock(segs) => {
            s.history.reached(p, s.panes[p].moves, true);
            crate::navigate(s, p, Location::Mock(segs));
        }
        Target::Computer => {
            s.history.reached(p, s.panes[p].moves, true);
            crate::navigate(s, p, Location::Computer);
        }
        Target::Local(path) => {
            let moves = s.panes[p].moves;
            background(s, move |emit| emit(Msg::Reached { pane: p, moves, result: crate::catch_panic(t!("actions.open_the_address"), || address::reach_local(&path)) }));
        }
        Target::Drive { email, way } => {
            // Through folders this session has listed, at once; else Drive looks each step up.
            let known = s.panes.iter().flat_map(|pane| pane.back.iter().chain(&pane.forward).chain([&pane.loc]));
            let tabs = s.tabs.iter().flat_map(|t| t.items.iter().filter_map(|slot| slot.pane.as_ref())).flat_map(|pane| pane.back.iter().chain(&pane.forward).chain([&pane.loc]));
            if let Some(to) = address::reach_cached(&s.cache, known.chain(tabs), &email, &way, s.watch.get(&email)) {
                s.history.reached(p, s.panes[p].moves, true);
                arrive(s, p, to);
                return true;
            }
            let account = email.clone();
            reach(s, p, &email, t!("actions.open_the_address"), move |d| address::reach_drive(d, account, way));
        }
    }
    true
}

/// Copies `text` and says `said` in the status bar. The copy runs off the UI thread; should
/// the system refuse it (another program holding the clipboard), the status says so instead.
pub fn copy_and_say(s: &mut State, tx: &mut Tx, text: impl Into<String>, said: impl Into<String>) {
    let text = text.into();
    #[cfg(test)]
    {
        s.last_copied = Some(text.clone());
    }
    s.status = said.into();
    tx.copy_then(text, |s: &mut State, result: Result<(), rune::CopyError>, _: &mut Tx| match result {
        // Done, or a newer copy took its place and says its own words.
        Ok(()) | Err(rune::CopyError::Superseded) => {}
        Err(e) => {
            openexplorer_gdrive::log(&format!("copiar para a área de transferência: {e:?}"));
            s.status = t!("actions.couldnt_copy_another_program_is")
            .into();
        }
    });
}

/// Copiar endereço: what the bar shows, as text.
pub fn copy_address(s: &mut State, p: usize, tx: &mut Tx) {
    let text = address::text(&s.panes[p].loc);
    copy_and_say(s, tx, text, t!("actions.address_copied"));
}

/// Copiar link do Drive: the drive.google.com link of the place pane `p` shows.
pub fn copy_drive_link(s: &mut State, p: usize, tx: &mut Tx) {
    if let Some(link) = address::drive_link(&s.panes[p].loc) {
        copy_and_say(s, tx, link, t!("actions.drive_link_copied"));
    }
}

/// Colar e ir: goes where the clipboard's text leads.
pub fn paste_and_go(_: &mut State, p: usize, tx: &mut Tx) {
    tx.read_clipboard(move |s: &mut State, content: &rune::ClipboardContent, tx: &mut Tx| {
        // As Enter in the address field: the files take the keys once it's read.
        if go_to_address(s, p, content.text()) {
            tx.focus(crate::pane_key(p), false);
        }
    });
}
