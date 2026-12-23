//! Pesquisar: in a folder, a Drive account, every account, the computer or a server.

use super::*;

/// Pesquisar: the words in pane `p`'s search field, where the pane is: a folder with what's
/// under it, a whole shared drive, My Drive; from Drive's views, everything; or the explicit
/// scope chosen in `s.search_scope[p]`. Emptied over Drive's results, the field takes the pane
/// out of them (see [`leave_drive_results`]); in a folder opened from them, back to them (see
/// [`back_to_drive_results`]).
pub fn search(s: &mut State, p: usize) {
    let words = s.search[p].text.clone();
    s.history.add_search(&words);
    // A search ran: ↑ starts again from its words, even when they were the newest already
    // (brought back with ↑ itself) and the list didn't change.
    s.history.search[p].reset();
    if s.panes[p].loc.is_local() || s.panes[p].loc == Location::Computer {
        return search_computer(s, p);
    }
    if let Location::Server { .. } = s.panes[p].loc {
        return search_server(s, p);
    }
    let text = words.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        if s.panes[p].loc.is_drive_search() {
            leave_drive_results(s, p);
        } else if s.panes[p].loc.in_drive_search() {
            back_to_drive_results(s, p);
        }
        return;
    }
    let to = match (&s.panes[p].loc, s.search_scope[p]) {
        (Location::Drive { .. } | Location::DriveSearch(_), DriveSearchScope::AllAccounts) if s.accounts.len() >= 2 => {
            Some(Location::DriveSearch(Box::new(DriveSearch { text })))
        }
        (Location::Drive { email, .. }, DriveSearchScope::Account) => Some(Location::Drive {
            email: email.clone(),
            space: Space::Search(Box::new(crate::model::Search {
                text,
                within: openexplorer_gdrive::search::Within::Everything,
                place: all_of_drive(),
            })),
            path: Vec::new(),
        }),
        (Location::DriveSearch(_), _) => Some(Location::DriveSearch(Box::new(DriveSearch { text }))),
        (loc, _) => search_from(loc, &text),
    };
    if let Some(to) = to {
        crate::navigate(s, p, to);
    }
}

/// The × in pane `p`'s search field: empties it and leaves the results it led to, as Enter on
/// an emptied field does.
pub fn clear_search(s: &mut State, p: usize) {
    s.search[p] = TextEdit::new("");
    s.history.search[p].reset();
    search(s, p);
}

/// Out of Drive's results in pane `p`, back to where the searching started: the last place in
/// Voltar that isn't results, past every search and scope change made from there, which go to
/// Avançar as Voltar would put them. With no such place (a tab that opened on the results), the
/// shared drive searched or the account's My Drive; from a search of every account, the first
/// account's (Este Computador with none left). The results left stay in Avançar.
pub(super) fn leave_drive_results(s: &mut State, p: usize) {
    use openexplorer_gdrive::search::Within;
    let pane = &mut s.panes[p];
    // The results passed on the way; with no other place behind them, all of Voltar.
    let passed = match pane.back.iter().rposition(|l| !l.is_drive_search()) {
        Some(i) => pane.back.split_off(i + 1),
        None => std::mem::take(&mut pane.back),
    };
    pane.forward.push(pane.loc.clone());
    pane.forward.extend(passed.into_iter().rev());
    let to = pane.back.pop().unwrap_or_else(|| match &pane.loc {
        Location::Drive { email, space: Space::Search(q), .. } => match &q.within {
            Within::SharedDrive(id) => Location::drive(email.clone(), Space::Shared { id: id.clone(), name: crate::model::typed(&q.place) }),
            _ => Location::drive(email.clone(), Space::MyDrive),
        },
        _ => s.accounts.first().map_or(Location::Computer, |a| Location::drive(a.email.clone(), Space::MyDrive)),
    });
    crate::switch(s, p, to);
}

/// From a folder opened among Drive's results in pane `p` (however deep), a step out of the
/// search, as Explorer goes: back to the results, their words in the field again. The folders
/// passed on the way go to Avançar, as Voltar would put them. With the results not behind it (a
/// tab that opened on the folder), the results of the search the folder came from.
pub(super) fn back_to_drive_results(s: &mut State, p: usize) {
    let pane = &mut s.panes[p];
    let behind = match pane.back.iter().rposition(Location::is_drive_search) {
        Some(i) => {
            let passed = pane.back.split_off(i + 1);
            pane.forward.push(pane.loc.clone());
            pane.forward.extend(passed.into_iter().rev());
            pane.back.pop()
        }
        None => None,
    };
    let to = match (behind, &pane.loc) {
        (Some(results), _) => results,
        (None, Location::Drive { email, space, .. }) => {
            pane.forward.push(pane.loc.clone());
            Location::drive(email.clone(), space.clone())
        }
        (None, _) => return,
    };
    let words = match &to {
        Location::Drive { space: Space::Search(q), .. } => Some(q.text.clone()),
        Location::DriveSearch(q) => Some(q.text.clone()),
        _ => None,
    };
    crate::switch(s, p, to);
    if let Some(words) = words {
        s.search[p] = TextEdit::new(words);
    }
}

/// Searches the computer for the words in pane `p`'s field, under the folder the pane shows (or
/// where its results looked). From results, the new ones take their place rather than adding a
/// step to Voltar, so typing a word letter by letter goes back in one step. Emptied, the field
/// takes the pane back to the folder searched.
pub fn search_computer(s: &mut State, p: usize) {
    let text = s.search[p].text.clone();
    s.searched[p] = text.clone();
    let loc = s.panes[p].loc.clone();
    let within = match &loc {
        Location::Local(dir) => Some(dir.clone()),
        Location::Found(f) => f.within.clone(),
        // From Este Computador, the whole computer.
        Location::Computer => None,
        _ => return,
    };
    if text.trim().is_empty() {
        if matches!(loc, Location::Found(_)) {
            // Back to where the search started from: Voltar's last step (a folder, Este
            // Computador), or the folder searched, or Este Computador for the whole computer.
            match (s.panes[p].back.last(), within) {
                (Some(Location::Local(_) | Location::Computer), _) => crate::go_back(s, p),
                (_, Some(dir)) => crate::switch(s, p, Location::Local(dir)),
                (_, None) => crate::switch(s, p, Location::Computer),
            }
        }
        return;
    }
    let to = Location::Found(Box::new(crate::finder::found(&text, within)));
    if matches!(loc, Location::Found(_)) {
        crate::switch(s, p, to);
    } else {
        crate::navigate(s, p, to);
    }
}

/// Searches the server folder pane `p` shows (or where its results looked) for the words in
/// its field, reading the folders below it; as on the computer, typing replaces the results in
/// place and an emptied field goes back to the folder.
pub fn search_server(s: &mut State, p: usize) {
    let text = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    s.searched[p] = s.search[p].text.clone();
    let Location::Server { server, path, find } = s.panes[p].loc.clone() else { return };
    let results = find.is_some();
    if text.is_empty() {
        if results {
            match s.panes[p].back.last() {
                Some(Location::Server { find: None, .. }) => crate::go_back(s, p),
                _ => crate::switch(s, p, crate::servers::folder(&server, path)),
            }
        }
        return;
    }
    let to = Location::Server { server, path, find: Some(text) };
    if results {
        crate::switch(s, p, to);
    } else {
        crate::navigate(s, p, to);
    }
}

/// Installs the search service, Windows asking for an administrator's permission, and searches
/// again in the panes waiting on it.
pub fn install_finder(s: &mut State) {
    if s.installing_finder {
        return;
    }
    s.installing_finder = true;
    s.status = if cfg!(windows) { t!("actions.installing_the_search_service_windows") } else { t!("ui.installing") }.into();
    let reload: Vec<Location> = s.panes.iter().map(|p| p.loc.clone()).filter(|l| matches!(l, Location::Found(_))).collect();
    crate::background(s, move |emit| emit(crate::Msg::Installed { reload, result: crate::finder::install() }));
}

/// Where searching `text` from `loc` leads: its results, scoped as [`search`] says.
pub(super) fn search_from(loc: &Location, text: &str) -> Option<Location> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Location::Drive { email, .. } = loc else { return None };
    if text.is_empty() {
        return None;
    }
    let (within, place) = search_scope(loc)?;
    Some(Location::Drive { email: email.clone(), space: Space::Search(Box::new(crate::model::Search { text, within, place })), path: Vec::new() })
}

/// Where a search from `loc` looks, and that place in words; `None` off Drive.
pub(crate) fn search_scope(loc: &Location) -> Option<(openexplorer_gdrive::search::Within, String)> {
    use openexplorer_gdrive::search::Within;
    let Location::Drive { space, path, .. } = loc else { return None };
    Some(match (space, path.last()) {
        (Space::Search(q), None) => (q.within.clone(), q.place.clone()),
        // A trashed folder's contents aren't searchable on their own.
        (Space::Trash, _) => (Within::Everything, all_of_drive()),
        (Space::Shared { id, .. }, Some((f, name))) => (Within::Folder { id: f.clone(), shared_drive: Some(id.clone()) }, shown(name)),
        (Space::Shared { id, name }, None) => (Within::SharedDrive(id.clone()), shown(name)),
        (_, Some((f, name))) => (Within::Folder { id: f.clone(), shared_drive: None }, shown(name)),
        (Space::MyDrive, None) => (Within::MyDrive, t!("common.my_drive").into()),
        _ => (Within::Everything, all_of_drive()),
    })
}

/// A search of the whole account, as its place reads: "“praia” em todo o Drive".
pub(crate) fn all_of_drive() -> String {
    t!("actions.all_of_drive").into()
}

/// Pesquisar em todo o Drive (or the whole computer): the same words, everywhere.
pub fn search_everywhere(s: &mut State, p: usize) {
    if let Location::Found(f) = &s.panes[p].loc {
        let to = Location::Found(Box::new(crate::finder::found(&f.text, None)));
        return crate::switch(s, p, to);
    }
    let Location::Drive { email, space: Space::Search(q), .. } = s.panes[p].loc.clone() else { return };
    s.search_scope[p] = DriveSearchScope::Account;
    let q = crate::model::Search { within: openexplorer_gdrive::search::Within::Everything, place: all_of_drive(), ..*q };
    crate::navigate(s, p, Location::Drive { email, space: Space::Search(Box::new(q)), path: Vec::new() });
}

/// Searches the current query across every connected Google Drive account.
pub fn search_all_accounts(s: &mut State, p: usize) {
    if s.accounts.len() < 2 {
        return;
    }
    let typed = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if !typed.is_empty() {
        typed
    } else if let Location::Drive { space: Space::Search(q), path, .. } = &s.panes[p].loc
        && path.is_empty()
    {
        q.text.clone()
    } else {
        return;
    };
    s.search_scope[p] = DriveSearchScope::AllAccounts;
    crate::navigate(s, p, Location::DriveSearch(Box::new(DriveSearch { text })));
}

/// Picks a Drive search scope in pane `p`'s dropdown; re-runs active search or focuses input.
pub fn set_search_scope(s: &mut State, p: usize, scope: DriveSearchScope, tx: &mut Tx) {
    s.search_scope_menu = None;
    let scope = if scope == DriveSearchScope::AllAccounts && s.accounts.len() < 2 {
        DriveSearchScope::Account
    } else {
        scope
    };
    s.search_scope[p] = scope;
    let typed = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    let active_query = match &s.panes[p].loc {
        Location::Drive { space: Space::Search(q), path, .. } if path.is_empty() => Some(q.text.clone()),
        Location::DriveSearch(q) => Some(q.text.clone()),
        _ => None,
    };
    if let Some(q_text) = active_query {
        let text = if !typed.is_empty() { typed } else { q_text };
        if !text.is_empty() {
            if s.search[p].text.trim().is_empty() {
                s.search[p] = TextEdit::new(text.clone());
            }
            if matches!(s.panes[p].loc, Location::Drive { .. }) {
                search(s, p);
                return;
            }
        }
    } else if !typed.is_empty() {
        search(s, p);
        return;
    }
    tx.focus(crate::ui::search_key(p), false);
}

/// Narrows a multi-account search directly to `email`'s entire Google Drive account.
pub fn search_in_account(s: &mut State, p: usize, email: String, tx: &mut Tx) {
    s.search_scope_menu = None;
    s.search_scope[p] = DriveSearchScope::Account;
    let typed = s.search[p].text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = if !typed.is_empty() {
        typed
    } else if let Location::DriveSearch(q) = &s.panes[p].loc {
        q.text.clone()
    } else if let Location::Drive { space: Space::Search(q), path, .. } = &s.panes[p].loc
        && path.is_empty()
    {
        q.text.clone()
    } else {
        String::new()
    };
    if text.is_empty() {
        tx.focus(crate::ui::search_key(p), false);
        return;
    }
    crate::navigate(
        s,
        p,
        Location::Drive {
            email,
            space: Space::Search(Box::new(crate::model::Search {
                text,
                within: openexplorer_gdrive::search::Within::Everything,
                place: all_of_drive(),
            })),
            path: Vec::new(),
        },
    );
}
