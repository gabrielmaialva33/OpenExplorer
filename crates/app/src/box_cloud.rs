//! Box accounts in the panes. Each account shows under Contas beside the other cloud accounts,
//! opens at `All Files` (with `Trash` beside it), and transfers through `servers.rs` /
//! `openexplorer_remote::box_cloud`. Box-specific features live here: OAuth 2.0 browser sign-in
//! with custom credentials + `(i)` setup tip, Trash with restore / permanent delete / empty /
//! undo, shared links, storage quota in the status bar, and background `/2.0/events` polling.

use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_box::{self as box_api, Account, Area, Changes, ClientConfig, Quota, StoredAccount};
use openexplorer_i18n::{t, tr};
use openexplorer_remote::Server;
use rune::{Cursor, El, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::actions::{Dialog, selected_single_group};
use crate::model::{Entry, Location};
use crate::servers::{Form, folder, path_of};
use crate::ui::{acct_connected, acct_group, acct_line, acct_ready, opt_card, opt_divider};
use crate::undo::{self, Step};
use crate::{Msg, State, background, catch_panic};

const CONSOLE_URL: &str = "https://app.box.com/developers/console";

/// The accounts' list, beside the app's other settings.
pub fn store() -> box_api::Store {
    box_api::Store::at(openexplorer_gdrive::config_dir().join("box-accounts.json"))
}

/// Where Box listing caches are kept, sealed.
pub fn cache_dir() -> std::path::PathBuf {
    openexplorer_gdrive::local_dir().join("box")
}

/// The Box account a location is in, and the path below its top.
pub fn at(loc: &Location) -> Option<(&Server, &[String])> {
    match loc {
        Location::Server { server, path, .. } if server.is_box() => Some((server, path)),
        _ => None,
    }
}

/// `All Files`, where a new account opens.
pub fn files(server: &Server) -> Location {
    folder(server, vec![Area::Files.label().to_string()])
}

fn is_bin(path: &[String]) -> bool {
    path.first().and_then(|p| Area::of(p)) == Some(Area::Trash)
}

pub fn in_bin(loc: &Location) -> bool {
    at(loc).is_some_and(|(_, path)| is_bin(path))
}

pub fn bin_top(loc: &Location) -> bool {
    matches!(loc, Location::Server { server, path, find: None } if server.is_box() && path.len() == 1 && is_bin(path))
}

pub fn bin_node(server: &Server, path: &[String]) -> bool {
    server.is_box() && path.len() == 1 && is_bin(path)
}

pub fn why_not(loc: &Location) -> Option<String> {
    let (_, path) = at(loc)?;
    if path.is_empty() {
        return Some(t!("box.top_only_areas").into());
    }
    in_bin(loc).then(|| t!("box.trash_no_new_items").into())
}

pub fn items_fixed(loc: &Location) -> bool {
    at(loc).is_some_and(|(_, path)| path.is_empty())
}

pub fn forget_shown(s: &State, p: usize) {
    if let Some((server, path)) = at(&s.panes[p].loc)
        && let Some(a) = box_api::cached(&server.user)
    {
        a.forget(&server.path(path));
    }
}

pub fn bin_columns(loc: &Location) -> Option<(&'static str, &'static str)> {
    bin_top(loc).then(|| (t!("onedrive.date_deleted"), t!("onedrive.original_location")))
}

pub fn origin_of(loc: &Location, e: &Entry) -> Option<String> {
    let (server, _) = at(loc)?;
    if !bin_top(loc) {
        return None;
    }
    let a = box_api::cached(&server.user)?;
    a.trash_origin_by_id(&e.id)
}

/// Converts a Box Trash item into a pane/CLI `Entry` carrying the real Box item ID.
pub fn trash_entry(ti: box_api::TrashItem) -> Entry {
    Entry {
        id: ti.id,
        name: ti.shown_name,
        is_dir: ti.dir,
        size: (!ti.dir).then_some(ti.size),
        modified: ti
            .trashed_at
            .filter(|t| *t > 0)
            .map(|t| std::time::UNIX_EPOCH + std::time::Duration::from_secs(t as u64)),
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    }
}

/// Loads Box Trash directly so each `Entry` carries its real Box item ID (preventing
/// positional twin labels from shifting onto another item if Trash refreshes before an action).
/// Returns `false` for non-Trash locations so `servers.rs` handles them as usual.
pub fn load(s: &mut State, p: usize, request: u64) -> bool {
    let Location::Server { server, .. } = s.panes[p].loc.clone() else { return false };
    if !bin_top(&s.panes[p].loc) {
        return false;
    }
    let show_hidden = s.settings.show_hidden;
    let pane = &mut s.panes[p];
    pane.loading = true;
    pane.error = None;
    pane.free = None;
    background(s, move |emit| {
        let result = catch_panic(t!("common.list"), || {
            let trashed = box_api::reach(&server.user)?.list_trash()?;
            Ok(trashed
                .into_iter()
                .filter(|ti| show_hidden || !ti.shown_name.starts_with('.'))
                .map(trash_entry)
                .collect())
        });
        emit(Msg::Listed { pane: p, request, part: crate::Part::WHOLE, result, at: None });
    });
    true
}

fn panes_on(s: &State, id: &str) -> Vec<Location> {
    s.panes
        .iter()
        .map(|p| p.loc.clone())
        .filter(|l| matches!(l, Location::Server { server, .. } if server.id == id))
        .collect()
}

fn task<T: Send + 'static>(
    s: &State,
    server: &Server,
    doing: &'static str,
    work: impl FnOnce(&Account) -> Result<T, String> + Send + 'static,
    done: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
) {
    let email = server.user.clone();
    background(s, move |emit| {
        let result = catch_panic(doing, || box_api::reach(&email).and_then(|a| work(&a)));
        emit(done(result));
    });
}

/// Messages sent back from Box background tasks.
pub enum Answer {
    Connected { attempt: u64, result: Result<StoredAccount, String> },
    Quota { id: String, result: Result<Quota, String> },
    Changes { id: String, poll_id: u64, result: Result<Changes, String> },
    Link { server: Box<Server>, path: String, item: Entry, result: Result<Option<String>, String> },
    Linked { name: String, result: Result<Option<String>, String> },
}

pub fn arrived(s: &mut State, a: Answer, tx: &mut Tx, now: f64) {
    match a {
        Answer::Connected { attempt, result } => {
            if s.servers.box_login != Some(attempt) {
                return;
            }
            s.servers.box_login = None;
            s.notify_account();
            connected(s, result);
        }
        Answer::Quota { id, result } => match result {
            Ok(q) => {
                if s.servers.list.iter().any(|sv| sv.id == id) {
                    s.servers.box_quotas.insert(id, Some(q));
                    s.tree.version += 1;
                }
            }
            Err(e) => openexplorer_gdrive::log(&format!("cota do Box {id}: {e}")),
        },
        Answer::Changes { id, poll_id, result } => changes_arrived(s, id, poll_id, result, now),
        Answer::Link { server, path, item, result } => match result {
            Ok(Some(link)) => {
                crate::actions::copy_and_say(s, tx, link, tr!("box.link_copied", name = item.name));
            }
            Ok(None) => s.dialog = Some(Dialog::BoxLink(Box::new(MakeLink { server: *server, path, item }))),
            Err(e) => crate::fail(s, e),
        },
        Answer::Linked { name, result } => match result {
            Ok(Some(link)) => {
                crate::actions::copy_and_say(s, tx, link, tr!("box.link_made_and_copied", name));
            }
            Ok(None) => s.status = tr!("common.link_removed_name_no_longer", name),
            Err(e) => crate::fail(s, e),
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Account sign-in & removal

static LOGIN: AtomicU64 = AtomicU64::new(0);

pub fn summary() -> (&'static str, &'static str) {
    (t!("box.summary"), "OAuth 2.0")
}

pub fn intro() -> &'static str {
    t!("box.intro")
}

pub fn prepare(f: &mut Form) {
    f.host = TextEdit::new("api.box.com");
    f.client_id = TextEdit::new("");
    f.client_secret = TextEdit::new("").secure();
    f.custom_oauth = ClientConfig::load().is_err();
    f.client_id.focused = f.custom_oauth;
}

fn config_of(f: &mut Form) -> Option<ClientConfig> {
    let id = f.client_id.text.trim().trim_start_matches('\u{feff}').to_string();
    let secret = f.client_secret.text.trim().trim_start_matches('\u{feff}').to_string();
    if f.custom_oauth || !id.is_empty() || !secret.is_empty() {
        let port = ClientConfig::load().map(|c| c.port).unwrap_or(box_api::DEFAULT_PORT);
        let parsed = if id.starts_with('{') {
            ClientConfig::parse(&id)
        } else if secret.starts_with('{') {
            ClientConfig::parse(&secret)
        } else if id.is_empty() || secret.is_empty() {
            Err(t!("box.client_id_and_secret_required").into())
        } else {
            ClientConfig::parse(&serde_json::json!({ "client_id": id, "client_secret": secret, "port": port }).to_string())
        };
        let cfg = match parsed {
            Ok(c) => c,
            Err(e) => {
                f.error = Some(e);
                return None;
            }
        };
        if let Err(e) = cfg.save() {
            f.error = Some(e);
            return None;
        }
        return Some(cfg);
    }
    match ClientConfig::load() {
        Ok(c) => Some(c),
        Err(e) => {
            f.custom_oauth = true;
            f.client_id.focused = true;
            f.error = Some(e);
            None
        }
    }
}

pub fn submit(s: &mut State, tx: &mut Tx) {
    let Some(f) = &mut s.account_form else { return };
    f.error = None;
    let Some(cfg) = config_of(f) else { return };
    let had_prev = s.servers.box_login.is_some();
    let port_busy = tr!("box.login_port_in_use", port = cfg.port);
    let attempt = LOGIN.fetch_add(1, Ordering::SeqCst) + 1;
    let mut begun = box_api::oauth::begin(&cfg);
    if had_prev {
        for _ in 0..10 {
            if !matches!(&begun, Err(e) if e == &port_busy) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            begun = box_api::oauth::begin(&cfg);
        }
    }
    let pending = match begun {
        Ok(p) => p,
        Err(e) => {
            if had_prev {
                s.servers.box_login = None;
                s.notify_account();
            }
            if let Some(f) = &mut s.account_form {
                f.error = Some(e);
            }
            return;
        }
    };
    if let Err(e) = tx.open_url(&pending.url) {
        if had_prev {
            s.servers.box_login = None;
            s.notify_account();
        }
        if let Some(f) = &mut s.account_form {
            f.error = Some(tr!("common.couldnt_open_the_browser_error", error = format!("{:?}", e)));
        }
        return;
    }
    s.servers.box_login = Some(attempt);
    s.close_account_form();
    s.status = t!("box.sign_in_in_browser").into();
    s.notify_main();
    background(s, move |emit| {
        let result = catch_panic(t!("box.connect_task"), || {
            let tokens = pending.finish_until(&cfg, &box_api::api::Hosts::default().api, &|| LOGIN.load(Ordering::SeqCst) != attempt)?;
            let a = box_api::connect(&cfg, &tokens)?;
            Ok(StoredAccount { email: a.email.clone(), name: a.name.clone(), user_id: a.user_id.clone(), client_id: cfg.client_id.clone() })
        });
        emit(Msg::Box(Answer::Connected { attempt, result }));
    });
}

fn connected(s: &mut State, result: Result<StoredAccount, String>) {
    let account = match result {
        Ok(a) => a,
        Err(e) => {
            openexplorer_gdrive::log(&format!("falha ao conectar Box: {e}"));
            return crate::fail(s, e);
        }
    };
    let email = account.email.clone();
    if let Err(e) = s.servers.box_store.add(account.clone()) {
        return crate::fail(s, e);
    }
    match s.servers.box_accounts.iter_mut().find(|a| a.email.eq_ignore_ascii_case(&email)) {
        Some(a) => *a = account,
        None => s.servers.box_accounts.push(account),
    }
    openexplorer_gdrive::log(&format!("conta Box conectada: {email}"));
    let server = Server::box_cloud(&email);
    if !s.servers.list.iter().any(|sv| sv.id == server.id) {
        s.servers.list.push(server.clone());
    }
    s.servers.pool.forget(&server.id);
    s.servers.box_quotas.remove(&server.id);
    s.tree.server_changed(&server.id);
    s.tree.server_opened(&server.id);
    s.status = tr!("box.account_connected", email);
    let p = s.active;
    crate::navigate(s, p, files(&server));
}

pub fn remove(s: &mut State, server: &Server) -> bool {
    if let Err(e) = s.servers.box_store.remove(&server.user) {
        crate::fail(s, e);
        return false;
    }
    s.servers.box_accounts.retain(|a| !a.email.eq_ignore_ascii_case(&server.user));
    box_api::disconnect(&server.user);
    s.servers.box_quotas.remove(&server.id);
    s.servers.box_watch.remove(&server.id);
    true
}

pub fn account_step(s: &State, k: &Kit, f: &Form, banner: El, close: fn(&mut State, &mut Tx), layer: &mut Vec<El>) -> (El, El) {
    fn id_edit(s: &mut State) -> &mut TextEdit {
        match &mut s.account_form {
            Some(f) => &mut f.client_id,
            None => &mut s.name_edit,
        }
    }
    fn secret_edit(s: &mut State) -> &mut TextEdit {
        match &mut s.account_form {
            Some(f) => &mut f.client_secret,
            None => &mut s.name_edit,
        }
    }
    let mut inner = col().key("box-content").w_full().gap(16.0).child(banner);
    let connected: Vec<&str> = s.servers.list.iter().filter(|sv| sv.is_box()).map(|sv| sv.user.as_str()).collect();
    if !connected.is_empty() {
        inner = inner.child(acct_connected(k, "connected-box", &connected));
    }
    if f.custom_oauth {
        let port = ClientConfig::load().map(|c| c.port).unwrap_or(box_api::DEFAULT_PORT);
        let id_input = rune_kit::TextInput::new(&f.client_id)
            .width(None)
            .label(t!("box.client_id"))
            .placeholder(t!("box.client_id_placeholder"))
            .on_edit(id_edit)
            .on_submit(submit);
        let secret_eye = crate::ui::eye_toggle(k, "box-secret-eye", f.reveal_secret, |s| {
            if let Some(f) = &mut s.account_form {
                f.reveal_secret = !f.reveal_secret;
            }
        });
        let secret_input = rune_kit::TextInput::new(&f.client_secret)
            .width(None)
            .label("Client Secret")
            .placeholder(t!("box.client_secret_placeholder"))
            .revealed(f.reveal_secret)
            .trailing(secret_eye)
            .on_edit(secret_edit)
            .on_submit(submit);
        let how = crate::tips::Body::new(t!("box.make_app_title"))
            .wide()
            .step(t!("box.tip_step_create"))
            .step(t!("box.tip_step_redirect"))
            .codes([format!("http://localhost:{port}")])
            .step(t!("box.tip_step_copy"))
            .link(t!("box.open_dev_console"), CONSOLE_URL);
        let tip = crate::tips::tip(k, f.tip.as_ref(), crate::ui::account_tip, "box-app", how, layer);
        let card = opt_card(k, "box-app")
            .child(acct_line(k, "box-client-id", t!("box.client_id"), id_input.build(k)))
            .child(opt_divider(k))
            .child(acct_line(k, "box-client-secret", "Client Secret", secret_input.build(k)));
        inner = inner.child(acct_group(k, t!("box.oauth_group"), Some(tip), card));
    } else {
        let change = Button::new(t!("box.change_credentials"))
            .variant(ButtonVariant::Neutral)
            .on_press(|s: &mut State| {
                if let Some(f) = &mut s.account_form {
                    f.custom_oauth = true;
                    f.client_id.focused = true;
                }
            })
            .build(k)
            .cursor(Cursor::Pointer);
        inner = inner.child(acct_ready(k, "box-ready", t!("box.app_set_up"), t!("dropbox.ready_to_connect"), change));
    }
    if let Some(e) = &f.error {
        inner = inner.child(text(e.clone()).key("error").font(k.ty.text_small).color(k.c.danger.fg).wrap().w_full().min_w(0.0));
    }
    let actions = row()
        .key("actions")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(el().grow(1.0))
        .child(Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer))
        .child(Button::new(t!("common.connect_in_browser")).variant(ButtonVariant::Submit).on_press(submit).build(k).cursor(Cursor::Pointer).default_button());
    (inner, actions)
}

// ---------------------------------------------------------------------------------------------
// Trash, restore, permanent delete & undo

pub fn delete_note() -> &'static str {
    t!("box.delete_note")
}

pub fn purge_note(loc: &Location) -> Option<&'static str> {
    in_bin(loc).then(|| t!("box.purge_note"))
}

pub fn trash(s: &mut State, loc: &Location, items: Vec<Entry>) {
    let Some((server, _)) = at(loc) else { return };
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let paths: Vec<String> = items.iter().filter_map(|e| path_of(loc, e)).collect();
    undo::local_job(s, reload, |n| tr!("box.move_to_trash", items = crate::actions::count(n)), move |rec| {
        let a = box_api::reach(&server.user)?;
        let mut done = 0usize;
        let mut failed = Vec::new();
        for p in &paths {
            match a.trash(p) {
                Ok((id, is_dir, name)) => {
                    done += 1;
                    rec.add([Step::BoxRestore { server: server.clone(), id, is_dir, name }]);
                }
                Err(e) => failed.push(e),
            }
        }
        if failed.is_empty() {
            Ok(tr!("box.moved_to_trash", items = crate::actions::count(done)))
        } else {
            Err(failed.join("\n"))
        }
    });
}

pub fn restore(s: &mut State, p: usize) {
    let Ok(Some((loc, items))) = selected_single_group(s, p) else { return };
    let (Some((server, _)), false) = (at(&loc), items.is_empty()) else { return };
    if !in_bin(&loc) {
        return;
    }
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let targets: Vec<(String, bool)> = items.iter().map(|e| (e.id.clone(), e.is_dir)).collect();
    let n = targets.len();
    task(
        s,
        &server,
        t!("box.restore_task"),
        move |a| match a.bin_restore_ids(&targets) {
            (done, None) => Ok(tr!("common.restored_items", items = crate::actions::count(done.len()))),
            (done, Some(e)) if done.is_empty() => Err(e),
            (done, Some(e)) => Err(tr!("onedrive.error_already_restored_done", error = e, done = done.len())),
        },
        move |result| Msg::Done { reload, result },
    );
    s.status = tr!("common.restoring_items", items = crate::actions::count(n));
}

pub fn purge(s: &mut State, loc: &Location, items: Vec<Entry>) {
    let Some((server, _)) = at(loc) else { return };
    if !in_bin(loc) {
        return;
    }
    let server = server.clone();
    let reload = panes_on(s, &server.id);
    let targets: Vec<(String, bool)> = items.iter().map(|e| (e.id.clone(), e.is_dir)).collect();
    task(
        s,
        &server,
        t!("box.purge_task"),
        move |a| match a.bin_purge_ids(&targets) {
            (done, None) => Ok(tr!("common.deleted_forever_items", items = crate::actions::count(done.len()))),
            (done, Some(e)) if done.is_empty() => Err(e),
            (done, Some(e)) => Err(tr!("onedrive.error_already_deleted_forever_done", error = e, done = done.len())),
        },
        move |result| Msg::Done { reload, result },
    );
}

pub fn empty_bin(s: &mut State, id: &str) {
    let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() else { return };
    let reload = panes_on(s, &server.id);
    task(
        s,
        &server,
        t!("box.empty_trash_task"),
        |a| a.bin_empty().map(|n| tr!("box.trash_emptied", items = crate::actions::count(n))),
        move |result| Msg::Done { reload, result },
    );
    s.status = t!("box.emptying_trash").into();
}

pub fn trash_id(server: &Server, id: &str, is_dir: bool) -> Result<(), String> {
    box_api::reach(&server.user)?.trash_id(id, is_dir)
}

pub fn restore_id(server: &Server, id: &str, is_dir: bool) -> Result<(), String> {
    box_api::reach(&server.user)?.restore_id(id, is_dir)
}

// ---------------------------------------------------------------------------------------------
// Shared links

pub struct MakeLink {
    pub server: Server,
    pub path: String,
    pub item: Entry,
}

fn one_item(s: &mut State, p: usize) -> Option<(Server, String, Entry)> {
    let (loc, item) = match selected_single_group(s, p) {
        Ok(Some((loc, mut items))) if items.len() == 1 => (loc, items.pop().unwrap()),
        Ok(None) => return None,
        _ => {
            s.status = t!("common.select_just_one_item").into();
            return None;
        }
    };
    let (server, _) = at(&loc)?;
    let path = path_of(&loc, &item)?;
    Some((server.clone(), path, item))
}

pub fn copy_link(s: &mut State, p: usize, _: &mut Tx) {
    let Some((server, path, item)) = one_item(s, p) else { return };
    s.status = tr!("common.getting_the_link_for_name", name = item.name);
    let (sv, at_path, it) = (server.clone(), path.clone(), item.clone());
    task(
        s,
        &server,
        t!("common.copy_the_link"),
        move |a| a.link_of(&path),
        move |result| Msg::Box(Answer::Link { server: Box::new(sv), path: at_path, item: it, result }),
    );
}

pub fn make_link(s: &mut State) {
    let Some(Dialog::BoxLink(m)) = s.dialog.take() else { return };
    let MakeLink { server, path, item } = *m;
    s.status = tr!("common.making_the_link_for_name", name = item.name);
    let name = item.name.clone();
    task(
        s,
        &server,
        t!("common.make_the_link"),
        move |a| a.create_link(&path).map(Some),
        move |result| Msg::Box(Answer::Linked { name, result }),
    );
}

pub fn remove_link(s: &mut State, p: usize, _: &mut Tx) {
    let Some((server, path, item)) = one_item(s, p) else { return };
    let name = item.name.clone();
    task(
        s,
        &server,
        t!("common.remove_the_link"),
        move |a| a.remove_link(&path).map(|_| None),
        move |result| Msg::Box(Answer::Linked { name, result }),
    );
}

pub fn link_dialog(k: &Kit, m: &MakeLink, layer: &mut Vec<El>) {
    let note = tr!("box.no_link_yet", name = m.item.name);
    let close = |s: &mut State| s.dialog = None;
    let cancel = Button::new(t!("common.cancel")).variant(ButtonVariant::Neutral).on_press(close).build(k).cursor(Cursor::Pointer);
    let make = Button::new(t!("common.make_link_and_copy")).variant(ButtonVariant::Submit).on_press(make_link).build(k).cursor(Cursor::Pointer).default_button();
    crate::ui::small_dialog(k, "box-link", t!("box.make_link_title"), &note, &crate::icons::M_LINK, k.c.text_accent, Vec::new(), el(), vec![cancel, make], 420.0, close, layer);
}

// ---------------------------------------------------------------------------------------------
// Storage quota

pub fn ask_quota(s: &mut State, server: &Server) {
    match s.servers.box_quotas.get(&server.id) {
        Some(None) => return,
        Some(Some(_)) => {}
        None => {
            s.servers.box_quotas.insert(server.id.clone(), None);
        }
    }
    let id = server.id.clone();
    task(s, server, t!("common.read_the_storage_quota"), |a| a.quota(), move |result| Msg::Box(Answer::Quota { id, result }));
}

pub fn quota_bar(s: &State, loc: &Location) -> Option<(String, Option<f64>, String)> {
    let (server, _) = at(loc)?;
    let q = s.servers.box_quotas.get(&server.id).copied().flatten()?;
    match q.total {
        Some(total) if total > 0 => {
            let label = tr!("common.free_free_of_total", free = crate::model::format_size(total.saturating_sub(q.used)), total = crate::ui::whole_size(total));
            let help = tr!("common.used_size_of_whole_size", size = crate::model::format_size(q.used), whole_size = crate::ui::whole_size(total));
            Some((label, Some(q.used as f64 / total as f64), help))
        }
        _ => {
            let help = tr!("ui.used_size", size = crate::model::format_size(q.used));
            Some((help.clone(), None, help))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Background events polling

pub const EVERY: f64 = 20.0;
const RETRY: f64 = 60.0;

#[derive(Default)]
pub struct Watch {
    next: f64,
    busy: bool,
    poll_id: u64,
}

static POLL_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn tick(s: &mut State, now: f64) {
    if s.servers.box_watch.is_empty() && !s.panes.iter().any(|p| at(&p.loc).is_some()) {
        return;
    }
    let mut shown: Vec<Server> = s.panes.iter().filter_map(|p| at(&p.loc).map(|(sv, _)| sv.clone())).collect();
    shown.dedup_by(|a, b| a.id == b.id);
    s.servers.box_watch.retain(|id, _| shown.iter().any(|sv| sv.id == *id));
    for server in shown {
        if box_api::cached(&server.user).is_none() {
            continue;
        }
        let w = s.servers.box_watch.entry(server.id.clone()).or_insert(Watch { next: now + EVERY, busy: false, poll_id: 0 });
        if w.busy || now < w.next {
            continue;
        }
        let poll_id = POLL_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        w.busy = true;
        w.poll_id = poll_id;
        let id = server.id.clone();
        task(s, &server, t!("box.poll_events_task"), |a| a.poll(), move |result| Msg::Box(Answer::Changes { id, poll_id, result }));
    }
}

pub fn catch_up(s: &mut State, at: f64) {
    for w in s.servers.box_watch.values_mut().filter(|w| !w.busy) {
        w.next = at;
    }
}

pub fn next_ask(s: &State) -> Option<f64> {
    s.servers.box_watch.values().filter(|w| !w.busy).map(|w| w.next).reduce(f64::min)
}

fn changes_arrived(s: &mut State, id: String, poll_id: u64, result: Result<Changes, String>, now: f64) {
    let Some(w) = s.servers.box_watch.get_mut(&id) else { return };
    if w.poll_id != poll_id {
        return;
    }
    w.busy = false;
    let changes = match result {
        Ok(c) => {
            w.next = now + EVERY;
            c
        }
        Err(e) => {
            w.next = now + RETRY;
            openexplorer_gdrive::log(&format!("mudanças do Box {id}: {e}"));
            return;
        }
    };
    if changes.is_empty() {
        return;
    }
    let Some(server) = s.servers.list.iter().find(|sv| sv.id == id).cloned() else { return };
    let Some(account) = box_api::cached(&server.user) else { return };
    let stale = |path: &[String]| account.changes_touch(&changes, &server.path(path));
    for p in 0..crate::layout::MAX_PANES {
        let reload = matches!(&s.panes[p].loc, Location::Server { server: sv, path, find: None } if sv.id == id && stale(path));
        if reload && !s.panes[p].loading {
            crate::load(s, p);
        }
    }
    crate::tree::server_folders_changed(s, &id, &stale);
    ask_quota(s, &server);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at_path(path: &[&str]) -> Location {
        folder(&Server::box_cloud("ana@box.com"), path.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn box_areas_and_trash_guards() {
        assert!(why_not(&at_path(&[])).is_some() && items_fixed(&at_path(&[])));
        assert!(why_not(&at_path(&["All Files"])).is_none() && !items_fixed(&at_path(&["All Files"])));
        assert!(bin_top(&at_path(&["Trash"])) && bin_top(&at_path(&["Lixeira"])));
        assert!(why_not(&at_path(&["Trash"])).is_some());
        assert!(bin_columns(&at_path(&["Trash"])).is_some() && bin_columns(&at_path(&["All Files"])).is_none());
        let sv = Server::box_cloud("ana@box.com");
        assert!(bin_node(&sv, &["Lixeira".into()]) && !bin_node(&sv, &["All Files".into()]));
    }

    #[test]
    fn box_address_and_quota_formatting() {
        let sv = Server::box_cloud("ana@box.com");
        let parsed = crate::servers::parse_address("box://Ana@Box.com/All%20Files/Docs").unwrap();
        assert_eq!(parsed.protocol, openexplorer_remote::Protocol::Box);
        assert_eq!(parsed.user, "ana@box.com");
        assert_eq!(parsed.path, "/All Files/Docs");
        let loc = crate::servers::reach(std::slice::from_ref(&sv), &parsed).unwrap();
        assert_eq!(loc, at_path(&["All Files", "Docs"]));
        assert_eq!(Form::of_address(&parsed).provider, crate::servers::Provider::Box);

        let mut s = crate::init();
        s.servers.box_quotas.insert(sv.id.clone(), Some(Quota { total: Some(10_737_418_240), used: 2_147_483_648, max_upload_size: 0 }));
        let (label, frac, _) = quota_bar(&s, &files(&sv)).unwrap();
        assert!(label.contains("10 GB") && frac.is_some());
    }
}
