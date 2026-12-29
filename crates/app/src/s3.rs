//! S3-compatible object storage accounts in the panes.
//!
//! Each connected account appears under Accounts as a server (`servers.rs`) whose root (`/`)
//! lists buckets (or the single configured bucket). Transfers, sync, drag-and-drop and CLI run
//! through `openexplorer_remote::s3::S3`. This module owns the account store, listing cache
//! loading + background polling, flat bucket search, `s3://` address routing, and the Options-
//! styled configuration form.

use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime};

use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Protocol, Server};
use openexplorer_s3::{self as s3, Credentials, Preset, StoredAccount};
use rune::{Cursor, El, TextEdit, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Kit};

use crate::model::{Entry, Location};
use crate::servers::{Address, Form, folder};
use crate::ui::{Dropdown, OptChoice, acct_group, acct_line, acct_lock, acct_note, opt_card, opt_divider, opt_switch_row};
use crate::{Msg, Part, State, background, catch_panic};

/// The accounts' list, beside the app's other settings.
pub fn store() -> s3::Store {
    s3::Store::at(openexplorer_gdrive::config_dir().join("s3-accounts.json"))
}

/// Where sealed listings are kept (`%LOCALAPPDATA%\OpenExplorer\s3`).
pub fn cache_dir() -> std::path::PathBuf {
    openexplorer_gdrive::local_dir().join("s3")
}

/// The S3 account a location is in, and the path below its top (the bucket first).
pub fn at(loc: &Location) -> Option<(&Server, &[String])> {
    match loc {
        Location::Server { server, path, .. } if server.is_s3() => Some((server, path)),
        _ => None,
    }
}

/// The top of an S3 account lists only its buckets: nothing new goes there.
pub fn why_not(loc: &Location) -> Option<String> {
    match at(loc) {
        Some((_, [])) => Some(t!("s3.s3_top_only_lists_buckets").into()),
        _ => None,
    }
}

/// Buckets at `/` cannot be renamed, cut, or deleted from the pane.
pub fn items_fixed(loc: &Location) -> bool {
    matches!(at(loc), Some((_, [])))
}

/// The account's top, where a newly connected account opens.
pub fn top(server: &Server) -> Location {
    folder(server, Vec::new())
}

/// Delete confirmation note (S3 deletes objects permanently unless bucket versioning is enabled).
pub fn delete_note() -> &'static str {
    t!("s3.delete_permanently_note")
}

fn entry(i: s3::Item) -> Entry {
    let modified = i.modified.filter(|t| *t > 0).map(|t| SystemTime::UNIX_EPOCH + Duration::from_millis(t as u64));
    crate::servers::entry(openexplorer_remote::Item { name: i.name, is_dir: i.is_dir, size: i.size, modified, link: false })
}

fn entries(items: Vec<s3::Item>, show_hidden: bool) -> Vec<Entry> {
    items.into_iter().filter(|i| show_hidden || !i.name.starts_with('.')).map(entry).collect()
}

// ---------------------------------------------------------------------------------------------
// Listing & flat bucket search

/// Lists pane `p`'s S3 folder on a background thread. Cached listings appear immediately while
/// S3 is re-read behind them; uncached folders stream page-by-page as `ListObjectsV2` answers.
/// Searches inside a bucket use a flat un-delimited `walk`.
pub fn load(s: &mut State, p: usize, request: u64, fresh: bool) {
    let loc = s.panes[p].loc.clone();
    let Location::Server { server, path, find } = loc else { return };
    if let Some(query) = find {
        if path.is_empty() {
            return crate::servers::load(s, p, request);
        }
        return search(s, p, request, server.path(&path), server.user.clone(), query);
    }
    s.servers.s3_watch.panes[p] = None;
    let show_hidden = s.settings.show_hidden;
    let live = s.live[p].clone();
    let pane = &mut s.panes[p];
    pane.loading = true;
    pane.error = None;
    pane.free = None;

    background(s, move |emit| {
        let listed = |part, result| Msg::Listed { pane: p, request, part, result, at: None };
        let dir = server.path(&path);
        let account = match s3::reach(&server.user) {
            Ok(a) => a,
            Err(e) => return emit(listed(Part::WHOLE, Err(e))),
        };
        let alive = || live.load(Ordering::Relaxed) == request;
        let kept = (!fresh).then(|| account.cached(&dir)).flatten();
        if let Some(cached) = kept {
            emit(listed(Part::Cached, Ok(entries(cached.items.clone(), show_hidden))));
            drop(cached);
            match catch_panic(t!("common.list"), || account.reread_while(&dir, &alive)) {
                Ok(s3::Fresh::Changed(items)) => emit(listed(Part::WHOLE, Ok(entries(items, show_hidden)))),
                Ok(s3::Fresh::Same) => emit(Msg::S3(Answer::Same { pane: p, request })),
                Err(e) if e == openexplorer_s3::CANCELLED => {}
                Err(e) => emit(listed(Part::Page { first: false, more: false }, Err(e))),
            }
            return;
        }
        let mut first = true;
        let res = catch_panic(t!("common.list"), || {
            account.list_pages(&dir, &mut |items, more| {
                emit(listed(Part::Page { first, more }, Ok(entries(items, show_hidden))));
                first = false;
                alive()
            })
        });
        if let Err(e) = res {
            emit(listed(Part::Page { first, more: false }, Err(e)));
        }
    });
}

fn search(s: &mut State, p: usize, request: u64, dir: String, account_id: String, query: String) {
    let show_hidden = s.settings.show_hidden;
    let live = s.live[p].clone();
    let pane = &mut s.panes[p];
    pane.loading = true;
    pane.error = None;
    pane.free = None;
    background(s, move |emit| {
        let alive = || live.load(Ordering::Relaxed) == request;
        let mut first = true;
        let mut page = |batch: Vec<Entry>, more: bool| {
            emit(Msg::Listed { pane: p, request, part: Part::Page { first, more }, result: Ok(batch), at: None });
            first = false;
        };
        let words = crate::finder::words(&query);
        let mut pager = crate::finder::Pager::new(&mut page);
        let mut buf = Vec::new();
        let res = catch_panic(t!("common.search_task"), || {
            let account = s3::reach(&account_id)?;
            account.walk(&dir, &mut |items| {
                if !alive() || pager.full() {
                    return false;
                }
                for (rel, item) in items {
                    if !show_hidden && rel.split('/').any(|seg| seg.starts_with('.')) {
                        continue;
                    }
                    if crate::finder::matches_in(&words, &item.name, &mut buf) {
                        pager.push(Entry { id: rel, ..entry(item) });
                    }
                }
                true
            })
        });
        pager.flush(false);
        if let Err(e) = res {
            emit(Msg::Listed { pane: p, request, part: Part::Page { first, more: false }, result: Err(e), at: None });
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

// ---------------------------------------------------------------------------------------------
// Background polling

const RETRY_SECS: f64 = 120.0;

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
    s.servers.s3_watch.away = !focused;
    if focused {
        tx.wake_after(Duration::ZERO);
    }
}

pub fn screen_lock(s: &mut State, locked: bool, tx: &mut Tx) {
    s.servers.s3_watch.locked = locked;
    if !s.servers.s3_watch.paused() {
        tx.wake_after(Duration::ZERO);
    }
}

pub fn catch_up(s: &mut State, at: f64) {
    for turn in s.servers.s3_watch.panes.iter_mut().flatten().filter(|t| !t.busy) {
        turn.next = if turn.asked { turn.next.max(at) } else { at };
    }
}

fn every() -> f64 {
    s3::watch::EVERY.as_secs_f64()
}

pub fn tick(s: &mut State, now: f64) {
    let visible = s.settings.pane_layout.count();
    for p in 0..crate::layout::MAX_PANES {
        let shows = p < visible && matches!(&s.panes[p].loc, Location::Server { server, find: None, .. } if server.is_s3());
        if !shows {
            s.servers.s3_watch.panes[p] = None;
            continue;
        }
        let (loc, loading) = (&s.panes[p].loc, s.panes[p].loading);
        let w = &mut s.servers.s3_watch;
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
    let w = &s.servers.s3_watch;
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
        let result = match s3::cached(&account_id) {
            Some(a) => catch_panic(t!("s3.see_what_changed_on_s3"), || Ok(a.poll(&dir))),
            None => Ok(s3::Polled::Same),
        };
        emit(Msg::S3(Answer::Polled { pane: p, request, loc: Box::new(loc), result }));
    });
}

fn polled(s: &mut State, pane: usize, request: u64, loc: Location, result: Result<s3::Polled, String>) {
    let now = s.now;
    let wait = match &result {
        Ok(s3::Polled::Same | s3::Polled::Changed(_)) => every(),
        Ok(s3::Polled::Wait(secs)) => (*secs as f64).max(1.0),
        Ok(s3::Polled::Failed(_)) | Err(_) => RETRY_SECS,
    };
    if s.live[pane].load(Ordering::Relaxed) != request {
        return;
    }
    if let Some(t) = &mut s.servers.s3_watch.panes[pane]
        && t.loc == loc
    {
        t.busy = false;
        t.next = now + wait;
        t.asked = matches!(result, Ok(s3::Polled::Wait(_)));
    }
    let Ok(s3::Polled::Changed(items)) = result else { return };
    if s.panes[pane].loc != loc || s.panes[pane].loading {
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
}

// ---------------------------------------------------------------------------------------------
// Background answers

pub enum Answer {
    Connected { attempt: u64, result: Result<StoredAccount, String> },
    Same { pane: usize, request: u64 },
    Polled { pane: usize, request: u64, loc: Box<Location>, result: Result<s3::Polled, String> },
}

pub fn arrived(s: &mut State, a: Answer) {
    match a {
        Answer::Connected { attempt, result } => connected(s, attempt, result),
        Answer::Same { pane, request } => same(s, pane, request),
        Answer::Polled { pane, request, loc, result } => polled(s, pane, request, *loc, result),
    }
}

// ---------------------------------------------------------------------------------------------
// Adding and removing an account

pub fn submit(s: &mut State) {
    let Some(f) = &mut s.account_form else { return };
    if f.checking.is_some() {
        return;
    }
    let preset = f.s3_preset;
    let region = if f.s3_region.text.trim().is_empty() {
        preset.default_region().to_string()
    } else {
        f.s3_region.text.trim().to_string()
    };
    let endpoint = match preset.resolve_endpoint(&f.host.text, &region) {
        Ok(ep) => ep,
        Err(e) => {
            f.error = Some(e);
            f.host.focused = true;
            return;
        }
    };
    let access_key = f.user.text.trim().to_string();
    if access_key.is_empty() {
        f.error = Some(t!("s3.enter_the_access_key").into());
        f.user.focused = true;
        return;
    }
    let secret_key = f.password.text.clone();
    if secret_key.trim().is_empty() {
        f.error = Some(t!("s3.enter_the_secret_key").into());
        f.password.focused = true;
        return;
    }
    let bucket = Some(f.s3_bucket.text.trim().to_string()).filter(|b| !b.is_empty());
    let custom_name = Some(f.name.text.trim().to_string()).filter(|n| !n.is_empty());
    let path_style = f.s3_path_style;
    s.servers.attempts += 1;
    let attempt = s.servers.attempts;
    f.checking = Some(attempt);
    f.error = None;
    f.s3_preset_open = false;

    background(s, move |emit| {
        let creds = Credentials { preset, endpoint, region, access_key, secret_key, bucket, path_style };
        let result = std::panic::catch_unwind(|| s3::connect(creds, custom_name.as_deref()).map(|(stored, _)| stored))
            .unwrap_or_else(|_| Err(t!("s3.internal_error_connecting_to_s3").into()));
        emit(Msg::S3(Answer::Connected { attempt, result }));
    });
}

fn connected(s: &mut State, attempt: u64, result: Result<StoredAccount, String>) {
    let Some(f) = &mut s.account_form else { return };
    if f.checking != Some(attempt) {
        return;
    }
    f.checking = None;
    let stored = match result {
        Ok(a) => a,
        Err(e) => {
            openexplorer_gdrive::log(&format!("falha ao conectar S3: {e}"));
            f.error = Some(e);
            s.notify_account();
            return;
        }
    };
    if let Err(e) = s.servers.s3.add(stored.clone()) {
        f.error = Some(e);
        s.notify_account();
        return;
    }
    openexplorer_gdrive::log(&format!("conta S3 conectada: {}", stored.name));
    s.close_account_form();
    s.servers.s3_accounts.retain(|a| a.id != stored.id);
    s.servers.s3_accounts.push(stored.clone());
    let server = Server::s3(&stored.id, &stored.endpoint, &stored.name).with_s3_preset(stored.preset);
    s.servers.list.retain(|sv| sv.id != server.id);
    s.servers.list.push(server.clone());
    s.servers.pool.forget(&server.id);
    s.tree.server_changed(&server.id);
    s.tree.server_opened(&server.id);
    s.status = tr!("s3.s3_account_connected_name", name = stored.name);
    let p = s.active;
    crate::navigate(s, p, top(&server));
}

pub fn remove(s: &mut State, server: &Server) -> bool {
    if let Err(e) = s.servers.s3.remove(&server.user) {
        crate::fail(s, e);
        return false;
    }
    s.servers.s3_accounts.retain(|a| a.id != server.user);
    s3::disconnect(&server.user);
    true
}

// ---------------------------------------------------------------------------------------------
// Addresses (`s3://<id>/<bucket>/...`)

pub fn address(rest: &str, decode: impl Fn(&str) -> String) -> Option<Address> {
    let (id, path) = rest.split_once('/').unwrap_or((rest, ""));
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let path = format!("/{}", decode(path).trim_start_matches('/'));
    Some(Address { protocol: Protocol::S3, user: id.to_string(), password: None, host: String::new(), port: None, path })
}

pub fn reach_address(servers: &[Server], a: &Address) -> Result<Location, String> {
    let Some(sv) = servers.iter().find(|sv| sv.is_s3() && sv.user == a.user) else {
        return Err(String::new());
    };
    let mut segs = Vec::new();
    for seg in a.path.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if seg == ".." {
            return Err(t!("common.that_name_cant_be_used").into());
        }
        segs.push(seg.to_string());
    }
    Ok(folder(sv, segs))
}

// ---------------------------------------------------------------------------------------------
// Add Account form (Options design language)

pub fn preset_icon(preset: Preset) -> &'static rune::Icon {
    match preset {
        Preset::Aws => &crate::icons::PROVIDER_S3_AWS,
        Preset::Wasabi => &crate::icons::PROVIDER_S3_WASABI,
        Preset::IdriveE2 => &crate::icons::PROVIDER_S3_IDRIVE_E2,
        Preset::CloudflareR2 => &crate::icons::PROVIDER_S3_CLOUDFLARE_R2,
        Preset::AlibabaOss => &crate::icons::PROVIDER_S3_ALIBABA_OSS,
        Preset::FlexibleEngine => &crate::icons::PROVIDER_S3_FLEXIBLE_ENGINE,
        Preset::Custom => &crate::icons::PROVIDER_S3,
    }
}

pub fn summary(preset: Preset) -> (&'static str, &'static str) {
    let badge = match preset {
        Preset::Aws => "AWS S3",
        Preset::Wasabi => "Wasabi",
        Preset::IdriveE2 => "iDrive e2",
        Preset::CloudflareR2 => "R2",
        Preset::AlibabaOss => "OSS",
        Preset::FlexibleEngine => "OBS/S3",
        Preset::Custom => "S3",
    };
    (t!("s3.provider_summary"), badge)
}

pub fn apply_preset(s: &mut State, preset: Preset) {
    if let Some(f) = &mut s.account_form {
        if f.s3_preset != preset {
            f.host = TextEdit::new("");
        }
        f.s3_preset = preset;
        f.s3_preset_open = false;
        f.s3_path_style = preset.default_path_style();
        f.s3_region = TextEdit::new(preset.default_region());
        f.variant_label = Some(preset.label());
        f.error = None;
    }
}

fn form_part(s: &mut State, pick: fn(&mut Form) -> &mut TextEdit) -> &mut TextEdit {
    match &mut s.account_form {
        Some(f) => pick(f),
        None => &mut s.name_edit,
    }
}

fn form_account_card(k: &Kit, f: &Form, eye: El, layer: &mut Vec<El>) -> El {
    let preset = f.s3_preset;
    let choices: Vec<OptChoice> = Preset::ALL
        .into_iter()
        .map(|p| OptChoice::new(format!("s3-preset-{}", p.key()), p.label(), preset == p, move |s, _| apply_preset(s, p)))
        .collect();
    let preset_dd = Dropdown::new(
        "s3-preset",
        t!("s3.preset"),
        f.s3_preset_open,
        choices,
        |s| {
            if let Some(f) = &mut s.account_form {
                f.s3_preset_open = !f.s3_preset_open;
            }
        },
        |s| {
            if let Some(f) = &mut s.account_form {
                f.s3_preset_open = false;
            }
        },
    )
    .width(240.0)
    .build(k, layer);

    let endpoint_label = if preset.endpoint_required() { t!("s3.endpoint") } else { t!("s3.endpoint_optional") };
    let endpoint_input = rune_kit::TextInput::new(&f.host)
        .width(None)
        .label(endpoint_label)
        .placeholder(preset.endpoint_placeholder())
        .on_edit(|s: &mut State| form_part(s, |f| &mut f.host))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let region_input = rune_kit::TextInput::new(&f.s3_region)
        .width(None)
        .label(t!("s3.region"))
        .placeholder(preset.default_region())
        .on_edit(|s: &mut State| form_part(s, |f| &mut f.s3_region))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let access_input = rune_kit::TextInput::new(&f.user)
        .width(None)
        .label(t!("s3.access_key_id"))
        .placeholder("AKIA...")
        .on_edit(|s: &mut State| form_part(s, |f| &mut f.user))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let secret_input = rune_kit::TextInput::new(&f.password)
        .width(None)
        .label(t!("s3.secret_key"))
        .revealed(f.reveal_password)
        .trailing(eye)
        .on_edit(|s: &mut State| form_part(s, |f| &mut f.password))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);

    opt_card(k, "s3-card")
        .child(acct_line(k, "s3-preset-row", t!("s3.preset"), preset_dd))
        .child(opt_divider(k))
        .child(acct_line(k, "s3-endpoint", endpoint_label, endpoint_input))
        .child(opt_divider(k))
        .child(acct_line(k, "s3-region", t!("s3.region"), region_input))
        .child(opt_divider(k))
        .child(acct_line(k, "s3-access-key", t!("s3.access_key_id"), access_input))
        .child(opt_divider(k))
        .child(acct_line(k, "s3-secret-key", t!("s3.secret_key"), secret_input))
}

fn form_options_card(k: &Kit, f: &Form) -> El {
    let bucket_input = rune_kit::TextInput::new(&f.s3_bucket)
        .width(None)
        .label(t!("s3.bucket_optional"))
        .placeholder("my-bucket")
        .on_edit(|s: &mut State| form_part(s, |f| &mut f.s3_bucket))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);
    let name_input = rune_kit::TextInput::new(&f.name)
        .width(None)
        .label(t!("ui.name_in_the_tree"))
        .placeholder(f.s3_preset.label())
        .on_edit(|s: &mut State| form_part(s, |f| &mut f.name))
        .on_submit(|s: &mut State, _: &mut Tx| submit(s))
        .build(k);

    opt_card(k, "s3-options")
        .child(acct_line(k, "s3-bucket", t!("s3.bucket_optional"), bucket_input))
        .child(opt_divider(k))
        .child(acct_line(k, "s3-name", t!("ui.name_in_the_tree"), name_input))
        .child(opt_divider(k))
        .child(opt_switch_row(
            k,
            "s3-path-style",
            t!("s3.path_style_urls"),
            t!("s3.path_style_desc"),
            None,
            f.s3_path_style,
            |s: &mut State| {
                if let Some(f) = &mut s.account_form {
                    f.s3_path_style = !f.s3_path_style;
                }
            },
        ))
}

pub fn form(k: &Kit, f: &Form, banner: El, eye: El, close: fn(&mut State, &mut Tx), layer: &mut Vec<El>) -> (El, El) {
    let card = form_account_card(k, f, eye, layer);
    let options_card = form_options_card(k, f);

    let how = crate::tips::Body::new(t!("s3.how_s3_connects"))
        .wide()
        .step(t!("s3.how_s3_step_1"))
        .codes(["s3:ListAllMyBuckets", "s3:ListBucket", "s3:GetObject", "s3:PutObject", "s3:DeleteObject"])
        .step(t!("s3.how_s3_step_2"))
        .step(t!("s3.how_s3_step_3"));
    let tip = crate::tips::tip(k, f.tip.as_ref(), crate::ui::account_tip, "s3-help", how, layer);

    let mut inner = col()
        .w_full()
        .gap(16.0)
        .child(banner)
        .child(acct_group(k, t!("ui.account"), Some(tip), card))
        .child(acct_group(k, t!("common.options"), None, options_card))
        .child(acct_lock(k, t!("s3.secret_key_stored_note")));

    let checking = f.checking.is_some();
    if checking {
        inner = inner.child(acct_note(k, t!("s3.connecting_to_s3")).key("s3-wait"));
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
        let id = s3::account_id(Preset::Aws, "https://s3.us-east-1.amazonaws.com", "AKIAEXAMPLE", None).unwrap();
        Server::s3(&id, "https://s3.us-east-1.amazonaws.com", "Amazon S3 · AKIAEXAM")
    }

    #[test]
    fn root_blocks_writes_and_locks_buckets_while_inside_allows_them() {
        let sv = sample_server();
        let root = top(&sv);
        let inside = folder(&sv, vec!["photos".into()]);
        assert!(why_not(&root).is_some());
        assert!(items_fixed(&root));
        assert!(why_not(&inside).is_none());
        assert!(!items_fixed(&inside));
    }

    #[test]
    fn addresses_roundtrip_and_reach_matching_account() {
        let sv = sample_server();
        let loc = folder(&sv, vec!["photos".into(), "2026 verão".into()]);
        let shown = crate::servers::address_text(&loc);
        assert!(shown.starts_with("s3://"), "{shown}");
        let parsed = crate::servers::parse_address(&shown).unwrap();
        assert_eq!(parsed.protocol, Protocol::S3);
        assert_eq!(crate::servers::reach(std::slice::from_ref(&sv), &parsed).unwrap(), loc);
        assert_eq!(crate::servers::reach(&[], &parsed), Err(String::new()));
        let trav = Address {
            protocol: Protocol::S3,
            user: sv.user.clone(),
            password: None,
            host: String::new(),
            port: None,
            path: "/bucket-a/../other-bucket/secret".into(),
        };
        assert!(reach_address(std::slice::from_ref(&sv), &trav).is_err());
    }

    #[test]
    fn apply_preset_updates_region_path_style_and_clears_host() {
        let mut s = crate::init();
        s.open_account_form(Form::for_provider(crate::servers::Provider::S3));
        apply_preset(&mut s, Preset::CloudflareR2);
        s.account_form.as_mut().unwrap().host = TextEdit::new("https://0123456789abcdef.r2.cloudflarestorage.com");
        let f = s.account_form.as_ref().unwrap();
        assert_eq!(f.s3_preset, Preset::CloudflareR2);
        assert_eq!(f.s3_region.text, "auto");
        assert!(f.s3_path_style);
        apply_preset(&mut s, Preset::Wasabi);
        let f = s.account_form.as_ref().unwrap();
        assert_eq!(f.s3_preset, Preset::Wasabi);
        assert_eq!(f.s3_region.text, "us-east-1");
        assert!(!f.s3_path_style);
        assert!(f.host.text.is_empty());
    }

    #[test]
    fn preset_icons_are_distinct_and_propagate_to_form_and_servers() {
        use crate::servers::{Provider, ProviderVariant};

        let expected = [
            (ProviderVariant::S3Aws, Preset::Aws, &crate::icons::PROVIDER_S3_AWS),
            (ProviderVariant::S3Wasabi, Preset::Wasabi, &crate::icons::PROVIDER_S3_WASABI),
            (ProviderVariant::S3IdriveE2, Preset::IdriveE2, &crate::icons::PROVIDER_S3_IDRIVE_E2),
            (ProviderVariant::S3CloudflareR2, Preset::CloudflareR2, &crate::icons::PROVIDER_S3_CLOUDFLARE_R2),
            (ProviderVariant::S3AlibabaOss, Preset::AlibabaOss, &crate::icons::PROVIDER_S3_ALIBABA_OSS),
            (ProviderVariant::S3FlexibleEngine, Preset::FlexibleEngine, &crate::icons::PROVIDER_S3_FLEXIBLE_ENGINE),
            (ProviderVariant::S3Custom, Preset::Custom, &crate::icons::PROVIDER_S3),
        ];

        for (i, &(variant, preset, icon)) in expected.iter().enumerate() {
            assert!(std::ptr::eq(variant.icon(), icon), "{variant:?}");
            assert!(std::ptr::eq(preset_icon(preset), icon), "{preset:?}");
            let f = Form::for_variant(variant);
            assert!(std::ptr::eq(f.icon(), icon), "{variant:?}");
            let sv = Server::s3("id", "https://s3.example.com", "Test").with_s3_preset(preset);
            assert!(std::ptr::eq(Provider::server_icon(&sv), icon), "{preset:?}");
            for &(_, _, other) in &expected[i + 1..] {
                assert!(!std::ptr::eq(icon, other), "duplicate icon for {preset:?}");
            }
        }

        // Unbranded S3 server falls back to generic S3 icon.
        let plain = Server::s3("id", "https://s3.example.com", "Plain");
        assert!(std::ptr::eq(Provider::server_icon(&plain), &crate::icons::PROVIDER_S3));

        // Encrypted folder on a branded S3 server inherits its base server's icon.
        let base = Server::s3("id", "https://s3.wasabisys.com", "Wasabi").with_s3_preset(Preset::Wasabi);
        let crypt = Server {
            id: "crypt-1".into(),
            protocol: Protocol::Crypt,
            base_id: base.id.clone(),
            base: Some(Box::new(base)),
            ..Server::mega("")
        };
        assert!(std::ptr::eq(Provider::server_icon(&crypt), &crate::icons::PROVIDER_S3_WASABI));
    }
}
