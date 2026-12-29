//! Abrir on a file of a server or of Google Drive: the copy it makes on this computer, and the
//! question it asks when that copy was edited since.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use openexplorer_gdrive::Drive;
use openexplorer_i18n::{t, tr};
use openexplorer_remote::{Conn, Item};
use serde::{Deserialize, Serialize};

use crate::actions::{self, Dialog, Then};
use crate::model::{Entry, Location};
use crate::ops::{self, Progress};
use crate::transfers::{self, End, Op};
use crate::{Msg, State, conflict, servers};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stamp {
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
}

impl Stamp {
    fn of_file(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(Stamp { size: Some(m.len()), modified: m.modified().ok() })
    }

    fn of_item(i: &Item) -> Stamp {
        Stamp { size: i.size, modified: i.modified }
    }

    /// Whether both are the same version of the original. Its date can come rounded to the second.
    fn same_version(&self, other: &Stamp) -> bool {
        self.size == other.size && !conflict::is_newer(self.modified, other.modified) && !conflict::is_newer(other.modified, self.modified)
    }
}

/// The copy and its original as they were when the copy was made or sent back.
#[derive(Serialize, Deserialize)]
struct Note {
    name: String,
    copy: Stamp,
    original: Stamp,
}

#[derive(Debug, PartialEq)]
enum Found {
    /// The same as the original now.
    Current,
    /// None, or an older one nobody edited.
    Outdated,
    Edited { original_changed: bool },
}

fn name_of(copy: &Path) -> String {
    copy.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// Where the note on a copy is: beside its folder, so no file's name can be the note's.
fn note_of(copy: &Path) -> PathBuf {
    copy.parent().unwrap_or(copy).with_extension("opened")
}

fn keep_note(copy: &Path, here: Stamp, original: Stamp) {
    let note = Note { name: name_of(copy), copy: here, original };
    if let Ok(text) = serde_json::to_string(&note) {
        let _ = std::fs::write(note_of(copy), text);
    }
}

fn find(copy: &Path, original: &Stamp) -> Found {
    let Some(here) = Stamp::of_file(copy) else { return Found::Outdated };
    if original.modified.is_some() && here == *original {
        return Found::Current;
    }
    let note = std::fs::read(note_of(copy)).ok().and_then(|b| serde_json::from_slice::<Note>(&b).ok()).filter(|n| n.name == name_of(copy));
    match note {
        Some(n) if n.copy == here => Found::Outdated,
        Some(n) => Found::Edited { original_changed: !n.original.same_version(original) },
        // A copy an earlier version of the app made: it had the original's date.
        None if conflict::is_newer(here.modified, original.modified) => Found::Edited { original_changed: false },
        None => Found::Outdated,
    }
}

/// The copy of `item` was edited: open it, send it back, or download the original again?
pub struct Edited {
    pub loc: Location,
    pub item: Entry,
    pub copy: PathBuf,
    pub here: Stamp,
    /// The original changed too since the copy was made.
    pub original_changed: bool,
}

/// Opens the copy of `item` kept in `dir`, a folder of its own, downloading it first (a row of
/// the queue) unless it is there and current.
pub fn open(s: &mut State, loc: &Location, item: &Entry, dir: PathBuf) {
    let copy = dir.join(ops::windows_name(&item.name));
    match find(&copy, &Stamp { size: item.size, modified: item.modified }) {
        Found::Current => open_copy(s, &copy),
        Found::Outdated => fetch(s, loc, item, &copy),
        Found::Edited { original_changed } => {
            let here = Stamp::of_file(&copy).unwrap_or(Stamp { size: None, modified: None });
            s.dialog = Some(Dialog::Edited(Box::new(Edited { loc: loc.clone(), item: item.clone(), copy, here, original_changed })));
        }
    }
}

fn open_copy(s: &mut State, copy: &Path) {
    if let Err(e) = ops::open(copy) {
        crate::fail(s, e);
    }
}

fn fetch(s: &mut State, loc: &Location, item: &Entry, copy: &Path) {
    let Some(dir) = copy.parent() else { return };
    if let Err(e) = std::fs::create_dir_all(dir) {
        crate::fail(s, tr!("common.couldnt_create_the_temporary_folder", error = e));
        return;
    }
    // The copy there goes, so the new one takes its name.
    let _ = std::fs::remove_file(copy);
    let (items, dir) = (vec![item.clone()], dir.to_path_buf());
    match loc {
        Location::Server { .. } => servers::download(s, loc, items, dir, Then::Open, Vec::new()),
        _ => actions::download(s, loc, items, dir, Then::Open, Vec::new()),
    }
}

/// The copy arrived, from an original of that size and date: opens it.
pub fn arrived(copy: &Path, size: Option<u64>, modified: Option<SystemTime>) -> Result<(), String> {
    if let Some(here) = Stamp::of_file(copy) {
        keep_note(copy, here, Stamp { size, modified });
    }
    ops::open(copy)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Open,
    Upload,
    Download,
}

pub fn answer(s: &mut State, choice: Choice) {
    let Some(Dialog::Edited(e)) = s.dialog.take() else { return };
    match choice {
        Choice::Open => open_copy(s, &e.copy),
        Choice::Upload => upload(s, *e),
        Choice::Download => fetch(s, &e.loc, &e.item, &e.copy),
    }
}

/// The original's folder, as the dialog and the queue name it.
pub fn folder_text(loc: &Location, item: &Entry) -> String {
    match (loc, &item.drive_origin) {
        (Location::Server { server, .. }, _) => {
            let mut segs = servers::segs_of(loc, item);
            segs.pop();
            servers::end(&servers::folder(server, segs), None).text
        }
        (_, Some(origin)) => origin.label.clone(),
        _ => End::drive(loc, None).text,
    }
}

/// Sends the edited copy over its original, a row of the queue. The copy stays, so nothing is
/// lost if it fails.
fn upload(s: &mut State, e: Edited) {
    let Edited { loc, item, copy, .. } = e;
    let to = End { text: folder_text(&loc, &item), disk: None };
    let reload = vec![loc.clone()];
    s.upload_slots.set_limit(s.settings.uploads.into());
    if let (Location::Server { server, .. }, Some(path)) = (&loc, servers::path_of(&loc, &item)) {
        let batch = transfers::queue(&mut s.transfers, s.waker.clone(), Op::Upload, [(End::local(&copy), to)]);
        let ticket = s.upload_slots.register();
        let (pool, server) = (s.servers.pool.clone(), (**server).clone());
        let seen = Stamp { size: item.size, modified: item.modified };
        crate::background(s, move |emit| {
            let result = crate::catch_panic(t!("common.work_on_the_server"), || {
                if let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) {
                    let sent = servers::with(&pool, &server, |c| {
                        batch.run_rows(&[0], |_, p| send_back(c, &path, &copy, &seen, p));
                        Ok(())
                    });
                    if let Err(e) = sent {
                        batch.abandon(&e);
                    }
                }
                batch.summary()
            });
            emit(Msg::Done { reload, result });
        });
        return;
    }
    let Some(email) = actions::item_account(&loc, &item).map(str::to_string) else { return };
    let batch = transfers::queue(&mut s.transfers, s.waker.clone(), Op::Upload, [(End::local(&copy), to)]);
    let ticket = s.upload_slots.register();
    let id = item.target.clone().unwrap_or(item.id);
    crate::pane::drive_task(
        s,
        &email,
        t!("common.work_in_drive"),
        move |d| {
            if let Some(_slot) = ticket.acquire_unless(|| batch.all_stopped()) {
                batch.run_rows(&[0], |_, p| send_version(d, &id, &copy, p));
            }
            batch.summary()
        },
        move |result| Msg::Done { reload, result },
    );
}

/// The copy as it is before it's sent: an edit saved meanwhile still counts as one.
fn measured(copy: &Path, p: &Progress) -> Result<Stamp, String> {
    let m = std::fs::metadata(copy).map_err(|e| tr!("common.couldnt_read_local_error", local = copy.display(), error = e))?;
    p.size(m.len());
    Ok(Stamp { size: Some(m.len()), modified: m.modified().ok() })
}

/// Sends `copy` as a new version of Drive's file `id`; Drive keeps the earlier ones.
fn send_version(d: &Drive, id: &str, copy: &Path, p: &Progress) -> Result<(), String> {
    let here = measured(copy, p)?;
    let mut last = 0;
    let made = d.upload_version(id, copy, &mut |n| {
        p.reached(&mut last, n);
        !p.cancelled()
    })?;
    keep_note(copy, here, Stamp { size: made.size, modified: made.modified });
    Ok(())
}

/// Sends `copy` to `path` on the server, unless the file there is no longer the one `seen` when
/// the user chose to replace it.
fn send_back(c: &mut dyn Conn, path: &str, copy: &Path, seen: &Stamp, p: &Progress) -> Result<(), String> {
    let here = measured(copy, p)?;
    if c.stat_now(path)?.is_some_and(|now| !Stamp::of_item(&now).same_version(seen)) {
        return Err(t!("opened.the_original_changed_meanwhile").into());
    }
    let mut last = 0;
    c.upload_file(path, copy, &mut |n| {
        p.reached(&mut last, n);
        !p.cancelled()
    })
    .map_err(servers::cancelled)?;
    let original = c.stat(path).ok().flatten().map_or_else(|| here.clone(), |i| Stamp::of_item(&i));
    keep_note(copy, here, original);
    Ok(())
}

#[cfg(test)]
mod tests;
