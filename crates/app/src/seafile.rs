//! Seafile accounts in the panes (REST API v2 / v2.1). Each account shows in the tree under
//! Contas, beside the other cloud accounts and servers, and opens like a server (see
//! `servers.rs`): its top (`/`) lists the account's libraries. Listing, copying to and from
//! anywhere, moving, renaming, new folders, searching and dragging go through the servers' code,
//! with the account as the connection (`openexplorer_remote`'s `seafile.rs`). What only Seafile
//! has lives here: adding an account (server URL, login, optional 2FA code), cached listings with
//! background refresh, unlocking encrypted libraries in memory, deleting into the library trash,
//! storage quota in the status bar, and `seafile://` addresses.

use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Protocol, Server};
use openexplorer_seafile::{self as seafile, Account, ListError, Quota, Refused, StoredAccount};
use rune::{Cursor, El, TextEdit, Tx, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::actions::Dialog;
use crate::model::{Entry, Location};
use crate::servers::{Address, Form, folder, path_of};
use crate::ui::{acct_group, acct_line, acct_lock, acct_note, opt_card, opt_divider};
use crate::{Msg, Part, State, background, catch_panic};

/// The accounts' list, beside the app's other settings.
pub fn store() -> seafile::Store {
    seafile::Store::at(openexplorer_gdrive::config_dir().join("seafile-accounts.json"))
}

/// The servers the connected accounts show as.
pub fn servers(store: &seafile::Store) -> Vec<Server> {
    store.accounts().into_iter().map(|a| Server::seafile(&a.id, &a.url, &a.name)).collect()
}

/// Where the listings are kept, sealed (see `openexplorer_seafile::cache`).
pub fn cache_dir() -> std::path::PathBuf {
    openexplorer_gdrive::local_dir().join("seafile")
}

/// The Seafile account a location is in, and the path below its top (the library first).
pub fn at(loc: &Location) -> Option<(&Server, &[String])> {
    match loc {
        Location::Server { server, path, .. } if server.is_seafile() => Some((server, path)),
        _ => None,
    }
}

/// The top of a Seafile account lists only its libraries: nothing new goes there. `None` elsewhere.
pub fn why_not(loc: &Location) -> Option<String> {
    match at(loc) {
        Some((_, [])) => Some(t!("seafile.the_seafile_accounts_top_only").into()),
        _ => None,
    }
}

/// Whether the items `loc` lists can't be renamed, cut or deleted: the libraries at `/`.
pub fn items_fixed(loc: &Location) -> bool {
    matches!(at(loc), Some((_, [])))
}

/// The account's top, where a new account opens.
pub fn top(server: &Server) -> Location {
    folder(server, Vec::new())
}

/// What the Excluir question says of where deleted Seafile items go.
pub fn delete_note() -> &'static str {
    t!("seafile.the_items_go_to_the_library_trash")
}

/// The panes' places on account `id`, reloaded after a change there.
fn panes_on(s: &State, id: &str) -> Vec<Location> {
    s.panes.iter().map(|p| p.loc.clone()).filter(|l| matches!(l, Location::Server { server, .. } if server.id == id)).collect()
}

fn entry(i: seafile::Item) -> Entry {
    let modified = i.modified.filter(|t| *t > 0).map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs(t as u64));
    crate::servers::entry(openexplorer_remote::Item { name: i.name, is_dir: i.is_dir, size: i.size, modified, link: false })
}

fn entries(items: Vec<seafile::Item>, show_hidden: bool) -> Vec<Entry> {
    items.into_iter().filter(|i| show_hidden || !i.name.starts_with('.')).map(entry).collect()
}

/// Runs `work` with the account on a thread, then `done` with the result.
fn task<T: Send + 'static>(s: &State, server: &Server, doing: &'static str, work: impl FnOnce(&Account) -> Result<T, String> + Send + 'static, done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static) {
    let account_id = server.user.clone();
    background(s, move |emit| {
        let result = catch_panic(doing, || seafile::reach(&account_id).and_then(|a| work(&a)));
        emit(done(result));
    });
}

// ---------------------------------------------------------------------------------------------
// Listing & encrypted-library unlock

/// The Unlock encrypted library dialog state. The password stays in memory only (never persisted).
pub struct Unlock {
    pub pane: usize,
    pub server: Server,
    pub repo_id: String,
    pub repo_name: String,
    pub loc: Location,
    pub password: TextEdit,
    pub reveal: bool,
    pub checking: bool,
    pub error: Option<String>,
}

/// Lists pane `p`'s Seafile folder on a thread. Cached listings show immediately while Seafile
/// is asked behind them; `440`/`441` on an encrypted library opens [`Dialog::SeafileUnlock`].
pub fn load(s: &mut State, p: usize, request: u64, fresh: bool) {
    let loc = s.panes[p].loc.clone();
    let Location::Server { server, path, find } = loc.clone() else { return };
    if find.is_some() {
        return crate::servers::load(s, p, request);
    }
    s.servers.seafile_watch.panes[p] = None;
    let show_hidden = s.settings.show_hidden;
    let pane = &mut s.panes[p];
    pane.loading = true;
    pane.error = None;
    pane.free = None;
    background(s, move |emit| {
        let listed = |part, result| Msg::Listed { pane: p, request, part, result, at: None };
        let dir = server.path(&path);
        let account = match seafile::reach(&server.user) {
            Ok(a) => a,
            Err(e) => return emit(listed(Part::WHOLE, Err(e))),
        };
        let kept = (!fresh).then(|| account.cached(&dir)).flatten();
        let Some(kept) = kept else {
            match catch_panic(t!("common.list"), || Ok(account.list_result(&dir))) {
                Ok(Ok(items)) => emit(listed(Part::WHOLE, Ok(entries(items, show_hidden)))),
                Ok(Err(ListError::Locked { repo_id, repo_name })) => {
                    emit(Msg::Seafile(Answer::Locked { pane: p, request, server: Box::new(*server), repo_id, repo_name, loc: Box::new(loc) }));
                }
                Ok(Err(ListError::Failed(e))) | Err(e) => emit(listed(Part::WHOLE, Err(e))),
            }
            return;
        };
        emit(listed(Part::Cached, Ok(entries(kept.items.clone(), show_hidden))));
        drop(kept);
        match catch_panic(t!("common.list"), || Ok(account.reread(&dir))) {
            Ok(Ok(seafile::Fresh::Changed(items))) => emit(listed(Part::WHOLE, Ok(entries(items, show_hidden)))),
            Ok(Ok(seafile::Fresh::Same)) => emit(Msg::Seafile(Answer::Same { pane: p, request })),
            Ok(Err(ListError::Locked { repo_id, repo_name })) => {
                emit(Msg::Seafile(Answer::Locked { pane: p, request, server: Box::new(*server), repo_id, repo_name, loc: Box::new(loc) }));
            }
            Ok(Err(ListError::Failed(e))) | Err(e) => emit(listed(Part::Page { first: false, more: false }, Err(e))),
        }
    });
}

fn same(s: &mut State, pane: usize, request: u64) {
    if s.live[pane].load(Ordering::Relaxed) != request {
        return;
    }
    let p = &mut s.panes[pane];
    p.loading = false;
    p.prune_selection();
    let mut miller_redo = false;
    if p.is_miller_split() {
        miller_redo = crate::miller::sync_root_listed(p);
    } else if p.shown_mode() == crate::model::ViewMode::Details {
        crate::expand::rebuild_pane(s, pane);
    }
    crate::drop_stale_rename(s, pane);
    crate::adapt(s, pane);
    if miller_redo {
        let loc = s.panes[pane].loc.clone();
        s.panes[pane].miller.evict_cache(&loc);
        crate::load(s, pane);
    }
}

fn locked(s: &mut State, pane: usize, request: u64, server: Server, repo_id: String, repo_name: String, loc: Location) {
    if s.live[pane].load(Ordering::Relaxed) != request || s.panes[pane].loc != loc {
        return;
    }
    let p = &mut s.panes[pane];
    p.loading = false;
    p.error = Some(tr!("seafile.library_is_locked", name = repo_name));
    let mut miller_redo = false;
    if p.is_miller_split() {
        miller_redo = crate::miller::sync_root_listed(p);
    } else if p.shown_mode() == crate::model::ViewMode::Details {
        crate::expand::rebuild_pane(s, pane);
    }
    crate::drop_stale_rename(s, pane);
    if miller_redo {
        let cur = s.panes[pane].loc.clone();
        s.panes[pane].miller.evict_cache(&cur);
        crate::load(s, pane);
    }
    let mut password = TextEdit::new("").secure();
    password.focused = true;
    s.dialog = Some(Dialog::SeafileUnlock(Box::new(Unlock {
        pane,
        server,
        repo_id,
        repo_name,
        loc,
        password,
        reveal: false,
        checking: false,
        error: None,
    })));
}

/// Submits the encrypted-library unlock password on a background thread.
pub fn submit_unlock(s: &mut State) {
    let Some(Dialog::SeafileUnlock(d)) = &mut s.dialog else { return };
    if d.checking {
        return;
    }
    let password = d.password.text.clone();
    if password.is_empty() {
        d.error = Some(t!("seafile.enter_the_library_password").into());
        d.password.focused = true;
        return;
    }
    d.checking = true;
    d.error = None;
    let pane = d.pane;
    let server = d.server.clone();
    let repo_id = d.repo_id.clone();
    let loc = d.loc.clone();
    let account_id = server.user.clone();
    background(s, move |emit| {
        let result = catch_panic(t!("seafile.unlock_the_library"), || {
            seafile::reach(&account_id)?.unlock_library(&repo_id, &password)
        });
        emit(Msg::Seafile(Answer::Unlocked { pane, server: Box::new(server), repo_id, loc: Box::new(loc), result }));
    });
}

fn unlocked(s: &mut State, pane: usize, server: Server, repo_id: String, loc: Location, result: Result<(), String>) {
    let matches_dialog = matches!(&s.dialog, Some(Dialog::SeafileUnlock(d)) if d.server.id == server.id && d.repo_id == repo_id);
    match result {
        Ok(()) => {
            if matches_dialog {
                s.dialog = None;
            }
            s.tree.server_changed(&server.id);
            if s.panes[pane].loc == loc {
                crate::load(s, pane);
            }
        }
        Err(e) => {
            if let Some(Dialog::SeafileUnlock(d)) = &mut s.dialog
                && d.server.id == server.id
                && d.repo_id == repo_id
            {
                d.checking = false;
                d.error = Some(e);
                d.password.focused = true;
            }
        }
    }
}

/// Renders the encrypted-library password prompt with `ui::small_dialog`.
pub fn unlock_dialog(k: &Kit, d: &Unlock, layer: &mut Vec<El>) {
    fn pass_edit(s: &mut State) -> &mut TextEdit {
        match &mut s.dialog {
            Some(Dialog::SeafileUnlock(d)) => &mut d.password,
            _ => &mut s.name_edit,
        }
    }
    let close = |s: &mut State| s.dialog = None;
    let eye = row()
        .key("unlock-eye")
        .role("button")
        .label(if d.reveal { t!("ui.hide_password") } else { t!("ui.show_password") })
        .preserve_focus_on_press(true)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .size(22.0, 22.0)
        .center()
        .radius(k.radius.sm)
        .hover(k.c.hover)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut State| {
            if let Some(Dialog::SeafileUnlock(d)) = &mut s.dialog {
                d.reveal = !d.reveal;
            }
        })
        .child(icon(if d.reveal { k.glyph.eye_off } else { k.glyph.eye }, 15.0).color(k.c.icon_muted));
    let input = rune_kit::TextInput::new(&d.password)
        .width(None)
        .label(t!("seafile.library_password"))
        .placeholder(t!("seafile.library_password"))
        .revealed(d.reveal)
        .trailing(eye)
        .on_edit(pass_edit)
        .on_submit(|s: &mut State, _: &mut Tx| submit_unlock(s))
        .build(k);
    let mut extra = vec![input];
    if let Some(e) = &d.error {
        extra.push(text(e.clone()).key("unlock-error").font(k.ty.text_xsmall).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
    }
    let cancel = Button::new(t!("common.cancel"))
        .variant(ButtonVariant::Neutral)
        .on_press(close)
        .build(k)
        .cursor(Cursor::Pointer)
        .key("cancel");
    let unlock = if d.checking {
        Button::new(t!("seafile.unlocking")).variant(ButtonVariant::Submit).disabled(true).build(k).cursor(Cursor::Pointer).key("confirm")
    } else {
        Button::new(t!("seafile.unlock")).variant(ButtonVariant::Submit).on_press(submit_unlock).build(k).cursor(Cursor::Pointer).default_button().key("confirm")
    };
    let title = tr!("seafile.unlock_library_name", name = d.repo_name);
    let note = t!("seafile.unlock_library_note");
    crate::ui::small_dialog(k, "seafile-unlock", &title, note, k.glyph.lock, k.c.text_accent, extra, rune::el(), vec![cancel, unlock], 400.0, close, layer);
}

/// Headless snapshot scene for the encrypted-library unlock dialog.
pub fn unlock_scene(s: &mut State) {
    let server = Server::seafile("ana@exemplo.com@cloud.seafile.com", "https://cloud.seafile.com", "ana@exemplo.com (cloud.seafile.com)");
    s.servers.list.push(server.clone());
    let loc = folder(&server, vec!["Cofre".into()]);
    s.panes[0].go(loc.clone());
    s.panes[0].error = Some(tr!("seafile.library_is_locked", name = "Cofre"));
    s.panes[1].go(Location::Mock(Vec::new()));
    s.panes[1].load_now(&s.mock, s.settings.show_hidden);
    let mut password = TextEdit::new("").secure();
    password.focused = true;
    s.dialog = Some(Dialog::SeafileUnlock(Box::new(Unlock {
        pane: 0,
        server,
        repo_id: "repo-encrypted".into(),
        repo_name: "Cofre".into(),
        loc,
        password,
        reveal: false,
        checking: false,
        error: None,
    })));
}

// ---------------------------------------------------------------------------------------------
// Deleting

/// Excluir: deletes the items on Seafile (batched when in the same folder). Seafile keeps
/// deleted items in the library's trash and history.
pub fn delete(s: &mut State, loc: &Location, items: Vec<Entry>) {
    let Some((server, _)) = at(loc) else { return };
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let paths: Vec<(String, bool)> = items.iter().filter_map(|e| path_of(loc, e).map(|p| (p, e.is_dir))).collect();
    let n = paths.len();
    task(
        s,
        &server,
        t!("seafile.delete_from_seafile"),
        move |a| {
            match paths.as_slice() {
                [(one, is_dir)] => a.remove(one, *is_dir)?,
                many => {
                    let only: Vec<String> = many.iter().map(|(p, _)| p.clone()).collect();
                    let results = a.delete_many(&only);
                    let failed: Vec<String> = results.into_iter().filter_map(Result::err).collect();
                    if !failed.is_empty() {
                        return Err(failed.join("\n"));
                    }
                }
            }
            Ok(tr!("seafile.moved_to_the_library_trash", items = crate::actions::count(n)))
        },
        move |result| Msg::Done { reload, result },
    );
}

// ---------------------------------------------------------------------------------------------
// Storage quota

/// Asks for account `server`'s storage (unless the first answer is still on its way).
pub fn ask_quota(s: &mut State, server: &Server) {
    match s.servers.seafile_quotas.get(&server.id) {
        Some(None) => return,
        Some(Some(_)) => {}
        None => {
            s.servers.seafile_quotas.insert(server.id.clone(), None);
        }
    }
    let id = server.id.clone();
    task(s, server, t!("common.read_the_storage_quota"), |a| a.quota(), move |result| Msg::Seafile(Answer::Quota { id, result }));
}

/// The storage the status bar shows beside a Seafile location: words, fullness, tooltip.
pub fn quota_bar(s: &State, loc: &Location) -> Option<(String, Option<f64>, String)> {
    let (server, _) = at(loc)?;
    let q = s.servers.seafile_quotas.get(&server.id).copied().flatten()?;
    match q.limit() {
        Some(total) => {
            let free = total.saturating_sub(q.usage);
            let label = tr!("common.free_free_of_total", free = crate::model::format_size(free), total = crate::ui::whole_size(total));
            let help = tr!("common.used_size_of_whole_size", size = crate::model::format_size(q.usage), whole_size = crate::ui::whole_size(total));
            Some((label, Some(q.usage as f64 / total as f64), help))
        }
        None => {
            let label = tr!("ui.used_size", size = crate::model::format_size(q.usage));
            Some((label.clone(), None, label))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Changes made elsewhere (polling)

const RETRY: f64 = 120.0;

#[derive(Default)]
pub struct Watch {
    away: bool,
    pub(crate) locked: bool,
    panes: [Option<Turn>; crate::layout::MAX_PANES],
}

impl Watch {
    fn paused(&self) -> bool {
        self.away || self.locked
    }
}

struct Turn {
    loc: Location,
    next: f64,
    busy: bool,
    asked: bool,
}

pub fn window_focus(s: &mut State, focused: bool, tx: &mut Tx) {
    s.servers.seafile_watch.away = !focused;
    if focused {
        tx.wake_after(Duration::ZERO);
    }
}

pub fn screen_lock(s: &mut State, locked: bool, tx: &mut Tx) {
    s.servers.seafile_watch.locked = locked;
    if !s.servers.seafile_watch.paused() {
        tx.wake_after(Duration::ZERO);
    }
}

pub fn catch_up(s: &mut State, at: f64) {
    for turn in s.servers.seafile_watch.panes.iter_mut().flatten().filter(|t| !t.busy) {
        turn.next = if turn.asked { turn.next.max(at) } else { at };
    }
}

fn every() -> f64 {
    seafile::watch::EVERY.as_secs_f64()
}

pub fn tick(s: &mut State, now: f64) {
    let visible = s.settings.pane_layout.count();
    for p in 0..crate::layout::MAX_PANES {
        let shows = p < visible && matches!(&s.panes[p].loc, Location::Server { server, find: None, .. } if server.is_seafile());
        if !shows {
            s.servers.seafile_watch.panes[p] = None;
            continue;
        }
        let (loc, loading) = (&s.panes[p].loc, s.panes[p].loading);
        let w = &mut s.servers.seafile_watch;
        let turn = match &mut w.panes[p] {
            Some(t) if t.loc == *loc => t,
            slot => slot.insert(Turn { loc: loc.clone(), next: now + every(), busy: false, asked: false }),
        };
        if w.away || w.locked || turn.busy || loading || now < turn.next {
            continue;
        }
        turn.busy = true;
        poll(s, p);
    }
}

pub fn next_ask(s: &State) -> Option<f64> {
    let w = &s.servers.seafile_watch;
    if w.paused() {
        return None;
    }
    w.panes.iter().flatten().filter(|t| !t.busy).map(|t| t.next).reduce(f64::min)
}

fn poll(s: &State, p: usize) {
    let request = s.live[p].load(Ordering::Relaxed);
    let loc = s.panes[p].loc.clone();
    let Location::Server { server, path, .. } = &loc else { return };
    let (account_id, dir) = (server.user.clone(), server.path(path));
    background(s, move |emit| {
        let result = match seafile::cached(&account_id) {
            Some(a) => catch_panic(t!("seafile.see_what_changed_on_seafile"), || Ok(a.poll(&dir))),
            None => Ok(seafile::Polled::Same),
        };
        emit(Msg::Seafile(Answer::Polled { pane: p, request, loc: Box::new(loc), result }));
    });
}

fn polled(s: &mut State, pane: usize, request: u64, loc: Location, result: Result<seafile::Polled, String>) {
    let now = s.now;
    let wait = match &result {
        Ok(seafile::Polled::Same | seafile::Polled::Changed(_)) => every(),
        Ok(seafile::Polled::Wait(secs)) => (*secs as f64).max(1.0),
        Ok(seafile::Polled::Failed(_)) | Err(_) => RETRY,
    };
    match &result {
        Ok(seafile::Polled::Wait(secs)) => openexplorer_gdrive::log(&format!("Seafile: releitura adiada {secs} s")),
        Ok(seafile::Polled::Failed(e)) | Err(e) => openexplorer_gdrive::log(&format!("Seafile: releitura falhou: {e}")),
        _ => {}
    }
    if let Some(t) = &mut s.servers.seafile_watch.panes[pane]
        && t.loc == loc
    {
        t.busy = false;
        t.next = now + wait;
        t.asked = matches!(result, Ok(seafile::Polled::Wait(_)));
    }
    let Ok(seafile::Polled::Changed(items)) = result else { return };
    if s.live[pane].load(Ordering::Relaxed) != request || s.panes[pane].loc != loc || s.panes[pane].loading {
        return;
    }
    let show_hidden = s.settings.show_hidden;
    s.panes[pane].set_entries(Ok(entries(items, show_hidden)));
    if s.panes[pane].is_miller_split() {
        crate::miller::sync_root_listed(&mut s.panes[pane]);
    } else if s.panes[pane].shown_mode() == crate::model::ViewMode::Details {
        crate::expand::rebuild_pane(s, pane);
    }
    crate::drop_stale_rename(s, pane);
    if let Location::Server { server, .. } = &loc {
        ask_quota(s, server);
    }
}

// ---------------------------------------------------------------------------------------------
// Background answers

pub enum Answer {
    Connected { attempt: u64, result: Result<StoredAccount, Refused> },
    Quota { id: String, result: Result<Quota, String> },
    Same { pane: usize, request: u64 },
    Locked { pane: usize, request: u64, server: Box<Server>, repo_id: String, repo_name: String, loc: Box<Location> },
    Unlocked { pane: usize, server: Box<Server>, repo_id: String, loc: Box<Location>, result: Result<(), String> },
    Polled { pane: usize, request: u64, loc: Box<Location>, result: Result<seafile::Polled, String> },
}

pub fn arrived(s: &mut State, a: Answer) {
    match a {
        Answer::Connected { attempt, result } => connected(s, attempt, result),
        Answer::Quota { id, result } => match result {
            Ok(q) => {
                s.servers.seafile_quotas.insert(id, Some(q));
                // Its bar under Contas in the tree.
                s.tree.version += 1;
            }
            Err(e) => openexplorer_gdrive::log(&format!("cota do Seafile {id}: {e}")),
        },
        Answer::Same { pane, request } => same(s, pane, request),
        Answer::Locked { pane, request, server, repo_id, repo_name, loc } => locked(s, pane, request, *server, repo_id, repo_name, *loc),
        Answer::Unlocked { pane, server, repo_id, loc, result } => unlocked(s, pane, *server, repo_id, *loc, result),
        Answer::Polled { pane, request, loc, result } => polled(s, pane, request, *loc, result),
    }
}

// ---------------------------------------------------------------------------------------------
// Adding and removing an account

/// Conectar in the Adicionar conta dialog with Seafile picked: signs in on a thread.
pub fn submit(s: &mut State) {
    let Some(f) = &mut s.account_form else { return };
    if f.checking.is_some() {
        return;
    }
    let url = f.host.text.trim().to_string();
    let username = f.user.text.trim().to_string();
    let password = f.password.text.clone();
    let code = f.code.text.trim().to_string();
    if url.is_empty() {
        f.error = Some(t!("seafile.enter_the_server_address").into());
        f.host.focused = true;
        return;
    }
    if let Err(e) = seafile::normalize_url(&url) {
        f.error = Some(e);
        f.host.focused = true;
        return;
    }
    if username.is_empty() {
        f.error = Some(t!("seafile.enter_the_seafile_username").into());
        f.user.focused = true;
        return;
    }
    if password.is_empty() {
        f.error = Some(t!("seafile.enter_the_seafile_password").into());
        f.password.focused = true;
        return;
    }
    if f.needs_code && code.is_empty() {
        f.error = Some(t!("seafile.enter_the_6_digit_code").into());
        f.code.focused = true;
        return;
    }
    s.servers.attempts += 1;
    let attempt = s.servers.attempts;
    f.checking = Some(attempt);
    f.error = None;
    background(s, move |emit| {
        let code = (!code.is_empty()).then_some(code);
        let result = std::panic::catch_unwind(|| seafile::connect(&url, &username, &password, code.as_deref()).map(|(stored, _)| stored))
            .unwrap_or_else(|_| Err(Refused::Failed(t!("seafile.internal_error_connecting_to_seafile").into())));
        emit(Msg::Seafile(Answer::Connected { attempt, result }));
    });
}

fn connected(s: &mut State, attempt: u64, result: Result<StoredAccount, Refused>) {
    let Some(f) = &mut s.account_form else { return };
    if f.checking != Some(attempt) {
        return;
    }
    f.checking = None;
    let stored = match result {
        Ok(a) => a,
        Err(Refused::NeedsCode) => {
            f.needs_code = true;
            f.code = TextEdit::new("");
            f.code.focused = true;
            f.error = Some(Refused::NeedsCode.text());
            s.notify_account();
            return;
        }
        Err(r) => {
            openexplorer_gdrive::log(&format!("falha ao conectar Seafile: {}", r.text()));
            if r == Refused::WrongCode {
                f.code = TextEdit::new("");
                f.code.focused = true;
            }
            f.error = Some(r.text());
            s.notify_account();
            return;
        }
    };
    if let Err(e) = s.servers.seafile.add(stored.clone()) {
        f.error = Some(e);
        s.notify_account();
        return;
    }
    openexplorer_gdrive::log(&format!("conta Seafile conectada: {}", stored.name));
    s.close_account_form();
    let server = Server::seafile(&stored.id, &stored.url, &stored.name);
    s.servers.list.retain(|sv| sv.id != server.id);
    s.servers.list.push(server.clone());
    s.servers.pool.forget(&server.id);
    s.tree.server_changed(&server.id);
    s.tree.server_opened(&server.id);
    s.status = tr!("seafile.seafile_account_connected_name", name = stored.name);
    let p = s.active;
    crate::navigate(s, p, top(&server));
}

/// Remover conta: removes the stored metadata, API token from the credential store, and cache.
pub fn remove(s: &mut State, server: &Server) -> bool {
    if let Err(e) = s.servers.seafile.remove(&server.user) {
        crate::fail(s, e);
        return false;
    }
    seafile::disconnect(&server.user);
    s.servers.seafile_quotas.remove(&server.id);
    true
}

// ---------------------------------------------------------------------------------------------
// Addresses (`seafile://<id>/<library>/...`)

pub fn address(rest: &str, decode: impl Fn(&str) -> String) -> Option<Address> {
    let (id, path) = rest.split_once('/').unwrap_or((rest, ""));
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let path = format!("/{}", decode(path).trim_start_matches('/'));
    Some(Address { protocol: Protocol::Seafile, user: id.to_string(), password: None, host: String::new(), port: None, path })
}

pub fn reach_address(servers: &[Server], a: &Address) -> Result<Location, String> {
    let Some(sv) = servers.iter().find(|sv| sv.is_seafile() && sv.user.eq_ignore_ascii_case(&a.user)) else {
        return Err(String::new());
    };
    let segs: Vec<String> = a.path.split('/').filter(|s| !s.is_empty()).map(str::to_string).collect();
    Ok(folder(sv, segs))
}

// ---------------------------------------------------------------------------------------------
// The Adicionar conta step

/// The step's banner line and badge.
pub fn summary() -> (&'static str, &'static str) {
    (t!("seafile.self_hosted_or_cloud_rest_api"), "API v2")
}

/// Server URL, username/e-mail, password, dynamic 2FA code input, and Conectar.
pub fn form(k: &Kit, f: &Form, banner: El, eye: El, close: fn(&mut State, &mut Tx), layer: &mut Vec<El>) -> (El, El) {
    fn part(s: &mut State, pick: fn(&mut Form) -> &mut TextEdit) -> &mut TextEdit {
        match &mut s.account_form {
            Some(f) => pick(f),
            None => &mut s.name_edit,
        }
    }
    let url_input = rune_kit::TextInput::new(&f.host)
        .width(None)
        .label(t!("seafile.server_url"))
        .placeholder("https://cloud.seafile.com")
        .on_edit(|s: &mut State| part(s, |f| &mut f.host))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let user_input = rune_kit::TextInput::new(&f.user)
        .width(None)
        .label(t!("seafile.username_or_email"))
        .placeholder(t!("ui.you_example_com"))
        .on_edit(|s: &mut State| part(s, |f| &mut f.user))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let pass_input = rune_kit::TextInput::new(&f.password)
        .width(None)
        .label(t!("common.password"))
        .revealed(f.reveal_password)
        .trailing(eye)
        .on_edit(|s: &mut State| part(s, |f| &mut f.password))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let mut card = opt_card(k, "seafile-card")
        .child(acct_line(k, "seafile-url", t!("seafile.server_url"), url_input))
        .child(opt_divider(k))
        .child(acct_line(k, "seafile-user", t!("seafile.username_or_email"), user_input))
        .child(opt_divider(k))
        .child(acct_line(k, "seafile-password", t!("common.password"), pass_input));
    if f.needs_code {
        let code_input = rune_kit::TextInput::new(&f.code)
            .width(None)
            .label(t!("ui.verification_code"))
            .placeholder("123456")
            .on_edit(|s: &mut State| part(s, |f| &mut f.code))
            .on_submit(|s: &mut State, _: &mut Tx| submit(s))
            .build(k);
        card = card.child(opt_divider(k)).child(acct_line(k, "seafile-code", t!("ui.code_authenticator"), code_input));
    }
    let how = crate::tips::Body::new(t!("seafile.how_seafile_connects"))
        .wide()
        .step(t!("seafile.how_seafile_step_1"))
        .step(t!("seafile.how_seafile_step_2"))
        .step(t!("seafile.how_seafile_step_3"));
    let tip = crate::tips::tip(k, f.tip.as_ref(), crate::ui::account_tip, "seafile-help", how, layer);
    let mut inner = col()
        .w_full()
        .gap(16.0)
        .child(banner)
        .child(acct_group(k, t!("ui.account"), Some(tip), card))
        .child(acct_lock(k, t!("seafile.the_password_isnt_saved_only_the_token")));
    let checking = f.checking.is_some();
    if checking {
        inner = inner.child(acct_note(k, t!("seafile.connecting_to_seafile")).key("seafile-wait"));
    }
    if let Some(e) = &f.error {
        inner = inner.child(text(e.clone()).key("error").font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
    }
    let connect = if checking {
        Button::new(t!("common.connecting")).variant(ButtonVariant::Submit).disabled(true).build(k).cursor(Cursor::Pointer)
    } else {
        Button::new(t!("common.connect")).variant(ButtonVariant::Submit).on_press(submit).build(k).cursor(Cursor::Pointer).default_button()
    };
    let actions = row()
        .key("actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(rune::el().grow(1.0))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer))
        .child(connect);
    (inner, actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_server() -> Server {
        let id = seafile::account_id("https://cloud.seafile.com", "ana@exemplo.com").unwrap();
        Server::seafile(&id, "https://cloud.seafile.com", "ana@exemplo.com (cloud.seafile.com)")
    }

    #[test]
    fn root_blocks_writes_and_locks_libraries_while_inside_allows_them() {
        let sv = sample_server();
        let root = top(&sv);
        let inside = folder(&sv, vec!["My Library".into()]);
        assert!(why_not(&root).is_some());
        assert!(items_fixed(&root));
        assert!(why_not(&inside).is_none());
        assert!(!items_fixed(&inside));
        assert!(why_not(&Location::home()).is_none() && !items_fixed(&Location::home()));
    }

    #[test]
    fn addresses_roundtrip_and_reach_matching_account() {
        let sv = sample_server();
        let loc = folder(&sv, vec!["My Library".into(), "Fotos 2025".into()]);
        let shown = crate::servers::address_text(&loc);
        assert!(shown.starts_with("seafile://"), "{shown}");
        let parsed = crate::servers::parse_address(&shown).unwrap();
        assert_eq!(parsed.protocol, Protocol::Seafile);
        assert_eq!(crate::servers::reach(std::slice::from_ref(&sv), &parsed).unwrap(), loc);
        assert_eq!(crate::servers::reach(&[], &parsed), Err(String::new()));
    }

    #[test]
    fn quota_bar_handles_limited_and_unlimited_accounts() {
        let mut s = crate::init();
        let sv = sample_server();
        let loc = top(&sv);
        s.servers.seafile_quotas.insert(sv.id.clone(), Some(Quota { usage: 5_368_709_120, total: 21_474_836_480 }));
        let (label, frac, help) = quota_bar(&s, &loc).unwrap();
        assert!(frac.is_some_and(|f| (f - 0.25).abs() < 0.01), "{frac:?}");
        assert!(label.contains("15,0 GB") && help.contains("5,0 GB"), "{label} / {help}");

        // Unlimited quota (`total <= 0`): no bar fraction, shows usage.
        s.servers.seafile_quotas.insert(sv.id.clone(), Some(Quota { usage: 1_073_741_824, total: -2 }));
        let (label, frac, _) = quota_bar(&s, &loc).unwrap();
        assert!(frac.is_none());
        assert!(label.contains("1,0 GB"), "{label}");
    }

    #[test]
    fn locked_answer_opens_unlock_dialog_and_drops_stale_requests() {
        let mut s = crate::init();
        let sv = sample_server();
        let loc = folder(&sv, vec!["Cofre".into()]);
        s.panes[0].go(loc.clone());
        s.panes[0].loading = true;
        let current = s.live[0].load(Ordering::Relaxed);

        // Stale request must be ignored.
        locked(&mut s, 0, current + 99, sv.clone(), "repo-1".into(), "Cofre".into(), loc.clone());
        assert!(s.dialog.is_none());
        assert!(s.panes[0].loading);

        // Matching request opens Dialog::SeafileUnlock and stops loading.
        locked(&mut s, 0, current, sv.clone(), "repo-1".into(), "Cofre".into(), loc.clone());
        assert!(!s.panes[0].loading);
        assert!(s.panes[0].error.is_some());
        assert!(matches!(&s.dialog, Some(Dialog::SeafileUnlock(d)) if d.repo_id == "repo-1" && d.repo_name == "Cofre"));
    }
}
