//! File operations on the local disk: open, rename, new folder, delete to the Recycle Bin,
//! copy and move. They block, so the app runs them off the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use openexplorer_i18n::{t, tr};

/// The error a copy, move or upload gives when Cancelar stopped it.
pub const CANCELLED: &str = openexplorer_gdrive::CANCELLED;


mod copy;
mod merge;
mod progress;
mod shell;
#[cfg(test)]
mod tests;

pub use copy::*;
pub use merge::*;
pub use progress::*;
pub use shell::*;

/// Characters Windows doesn't allow in a file name.
const FORBIDDEN: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

/// Why `name` can't be a file or folder name, or `None` if it can.
pub fn invalid_name(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() {
        return Some(t!("common.the_name_cant_be_empty").into());
    }
    if name == "." || name == ".." {
        return Some(t!("ops.that_name_isnt_allowed").into());
    }
    if let Some(c) = name.chars().find(|c| FORBIDDEN.contains(c) || c.is_control()) {
        return Some(tr!("ops.the_name_cant_contain_the", character = format!("{:?}", c)));
    }
    None
}

/// Opens a file, a folder or a web address with the program the system associates with it. Off
/// Windows the system's opener is another program: when it starts and then fails, the reason goes
/// to [`on_open_failed`].
pub fn open(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let (verb, file) = (wide("open".as_ref()), wide(path.as_os_str()));
        // SAFETY: NUL-terminated strings that outlive the call; the window and directory may be
        // null. ShellExecuteW returns a value above 32 on success. 1 is SW_SHOWNORMAL.
        let code = unsafe {
            windows_sys::Win32::UI::Shell::ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1)
        } as isize;
        if code > 32 { Ok(()) } else { Err(tr!("ops.windows_couldnt_open_path_code", path = path.display(), code)) }
    }
    #[cfg(not(windows))]
    {
        let child = std::process::Command::new(OPENER).arg(path).spawn().map_err(|e| format!("{OPENER}: {e}"))?;
        // The notice has one line: an item goes by its name, a web address (not absolute) whole.
        let name = path.file_name().filter(|_| path.is_absolute()).unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        watch_opener(child, move || {
            if let Some(tell) = &*OPEN_FAILED.lock().unwrap_or_else(|e| e.into_inner()) {
                tell(tr!("ops.the_system_couldnt_open_name", name));
            }
        });
        Ok(())
    }
}

/// `name` in `dir`, or the first of `stem - Cópia`, `stem - Cópia (2)`... that doesn't exist
/// there yet, keeping the extension.
pub fn unique_in(dir: &Path, name: &str) -> PathBuf {
    unique_where(dir, name, &|_| false)
}

/// A temporary path next to `to` for atomic overwrite-safe transfers. A name near the disks'
/// 255-character limit is cut short in it, so the part file can always be made.
pub fn part_path(to: &Path) -> PathBuf {
    static PARTS: AtomicU64 = AtomicU64::new(0);
    let n = PARTS.fetch_add(1, Ordering::Relaxed);
    let suffix = format!(".{}-{n}.openexplorer-part", std::process::id());
    let mut name = to.file_name().unwrap_or_default().to_os_string();
    if name.len() + suffix.len() > 255 {
        // Counted in bytes, which are never fewer than Windows' UTF-16 characters.
        let mut short = String::new();
        for c in name.to_string_lossy().chars() {
            if short.len() + c.len_utf8() + suffix.len() > 255 {
                break;
            }
            short.push(c);
        }
        name = short.into();
    }
    name.push(suffix);
    to.with_file_name(name)
}

/// [`unique_in`], also passing over the paths `taken` says are spoken for (by downloads under
/// way that haven't made their file yet).
pub fn unique_where(dir: &Path, name: &str, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    let free = |p: &PathBuf| !p.exists() && !taken(p);
    let first = dir.join(name);
    if free(&first) {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    (1..)
        .map(|n| if n == 1 { tr!("ops.stem_copy_ext", stem, ext) } else { tr!("ops.stem_copy_number_ext", stem, number = n, ext) })
        .map(|n| dir.join(n))
        .find(free)
        .expect("an unused name exists")
}

/// A name Windows takes for one Google Drive allows: a `/` becomes the `／` the app shows for it
/// (see [`crate::model::NAME_SLASH`]), other characters Windows refuses become `_`, trailing dots
/// and spaces go, and a device name (`CON`, `aux.txt`) gets a `_` after it.
pub fn windows_name(name: &str) -> String {
    let mut out: String = crate::model::shown(name).chars().map(|c| if FORBIDDEN.contains(&c) || c.is_control() { '_' } else { c }).collect();
    out.truncate(out.trim_end_matches(['.', ' ']).len());
    let stem = out.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit() && stem.as_bytes()[3] != b'0');
    if device {
        out.insert(stem.len(), '_');
    }
    if out.is_empty() { "_".into() } else { out }
}

pub fn rename(from: &Path, name: &str) -> Result<PathBuf, String> {
    if let Some(why) = invalid_name(name) {
        return Err(why);
    }
    let to = from.with_file_name(name.trim());
    if to.exists() && !same_file(from, &to) {
        return Err(tr!("ops.theres_already_an_item_named_trim_here", trim = name.trim()));
    }
    std::fs::rename(from, &to).map(|_| to).map_err(|e| tr!("ops.couldnt_rename_error", error = e))
}

/// Renames each `(from, to)` together, through temporary names, so they can swap or chain
/// (`a` → `b` and `b` → `a`, or `a` → `b` and `b` → `c`). Each `to` must be free or the `from` of
/// another pair; nothing is touched until that holds. When a rename fails, every item goes back
/// to its first name, and the error says which (if any) couldn't, under their temporary name.
pub fn rename_together(moves: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    // The names the batch frees, in a set: looking through `moves` for each target took a time
    // that grew with the square of the batch (13 s for 20,000 items).
    let freed: HashSet<String> = moves.iter().map(|(from, _)| path_key(from)).collect();
    for (from, to) in moves {
        let name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if let Some(why) = invalid_name(&name) {
            return Err(why);
        }
        if to.exists() && !freed.contains(&path_key(to)) {
            return Err(tr!("ops.theres_already_an_item_named", name));
        }
        if !from.exists() {
            return Err(tr!("ops.name_is_no_longer_here", name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
        }
    }
    let pid = std::process::id();
    // Phase 1: every item to a free temporary name in its own folder.
    let mut staged: Vec<PathBuf> = Vec::with_capacity(moves.len());
    for (idx, (from, _)) in moves.iter().enumerate() {
        let tmp = (0usize..).map(|n| from.with_file_name(format!(".oe-batch-tmp-{pid}-{idx}-{n}"))).find(|p| !p.exists()).expect("a free name");
        if let Err(e) = std::fs::rename(from, &tmp) {
            let stuck = put_back(moves, &staged, 0);
            return Err(with_stuck(tr!("ops.couldnt_rename_from_error", from = from.display(), error = e), &stuck));
        }
        staged.push(tmp);
    }
    // Phase 2: each to its new name. `std::fs::rename` would replace a file that appeared there
    // meanwhile, so a taken name stops the batch.
    for (k, ((_, to), tmp)) in moves.iter().zip(&staged).enumerate() {
        let result = if to.exists() {
            Err(tr!("ops.theres_already_an_item_named_name_here", name = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))
        } else {
            std::fs::rename(tmp, to).map_err(|e| tr!("ops.couldnt_rename_error", error = e))
        };
        if let Err(e) = result {
            let stuck = put_back(moves, &staged, k);
            return Err(with_stuck(e, &stuck));
        }
    }
    Ok(())
}

/// Undoes [`rename_together`] after a failure: the first `placed` items leave their new names
/// for their temporary ones, then every temporary name goes back to the item's first name. The
/// temporary names that couldn't go back.
fn put_back(moves: &[(PathBuf, PathBuf)], staged: &[PathBuf], placed: usize) -> Vec<PathBuf> {
    for ((_, to), tmp) in moves.iter().zip(staged).take(placed).rev() {
        let _ = std::fs::rename(to, tmp);
    }
    let mut stuck = Vec::new();
    for ((from, _), tmp) in moves.iter().zip(staged).rev() {
        if !tmp.exists() {
            continue;
        }
        if from.exists() || std::fs::rename(tmp, from).is_err() {
            stuck.push(tmp.clone());
        }
    }
    stuck
}

fn with_stuck(err: String, stuck: &[PathBuf]) -> String {
    if stuck.is_empty() {
        return tr!("ops.error_nothing_was_renamed", error = err);
    }
    let names: Vec<String> = stuck.iter().map(|p| p.display().to_string()).collect();
    tr!("ops.error_left_under_a_temporary", error = err, names = names.join(", "))
}

/// Whether the system's disks take `a.txt` and `A.txt` for the same name, as Windows' and
/// macOS's do. Linux keeps them apart: there they are two files.
pub const IGNORES_CASE: bool = cfg!(any(windows, target_os = "macos"));

/// `path` as the system compares paths: two paths with the same key are the same file.
pub fn path_key(path: &Path) -> String {
    let path = path.to_string_lossy();
    if IGNORES_CASE { path.to_lowercase() } else { path.into_owned() }
}

/// Whether `a` and `b` name one item, so renaming `a.txt` to `A.txt` is allowed. On macOS a disk
/// may still tell case apart (a case-sensitive volume): there `A.txt` can be another file, which
/// the rename would replace, so the two must also be one file on disk.
pub fn same_file(a: &Path, b: &Path) -> bool {
    if path_key(a) != path_key(b) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    true
}

pub fn new_folder(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if let Some(why) = invalid_name(name) {
        return Err(why);
    }
    let path = dir.join(name.trim());
    if path.exists() {
        return Err(tr!("ops.theres_already_an_item_named_trim_here", trim = name.trim()));
    }
    std::fs::create_dir(&path).map(|_| path).map_err(|e| tr!("ops.couldnt_create_the_folder_error", error = e))
}

/// Returns a [`trash::TrashContext`] configured for this platform. On macOS, uses
/// `NSFileManager` instead of AppleScript/Finder so trashing is synchronous, never prompts
/// for Finder Automation permission, never leaves `.DS_Store` behind, and never plays
/// repeated Finder sounds per item.
pub(crate) fn trash_context() -> trash::TrashContext {
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut ctx = trash::TrashContext::new();
        ctx.set_delete_method(DeleteMethod::NsFileManager);
        ctx
    }
    #[cfg(not(target_os = "macos"))]
    {
        trash::TrashContext::new()
    }
}

/// Whether `name` is a Windows reserved DOS device name (such as `CON`, `PRN`, `AUX`, `NUL`,
/// `COM1`..`COM9`, `LPT1`..`LPT9`, with or without an extension).
#[allow(dead_code)]
pub fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Why `name` cannot be used for a new file (or extracted archive entry): applies
/// [`invalid_name`] plus rejects trailing dots/spaces and Windows reserved device names.
#[allow(dead_code)]
pub fn invalid_file_name(name: &str) -> Option<String> {
    if let Some(why) = invalid_name(name) {
        return Some(why);
    }
    if name.ends_with(['.', ' ']) || name.trim().ends_with('.') || is_windows_reserved_name(name.trim()) {
        return Some(t!("ops.that_name_isnt_allowed").into());
    }
    None
}

/// Creates an empty 0-byte file inside `dir` atomically (`create_new(true)`), refusing invalid
/// or reserved names and existing files without overwriting.
#[allow(dead_code)]
pub fn new_file(dir: &Path, name: &str) -> Result<PathBuf, String> {
    if let Some(why) = invalid_file_name(name) {
        return Err(why);
    }
    let clean = name.trim();
    let path = dir.join(clean);
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => Ok(path),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(tr!("ops.theres_already_an_item_named_trim_here", trim = clean)),
        Err(e) => Err(tr!("common.couldnt_write_the_file_error", error = e)),
    }
}

/// Sends files and folders to the Recycle Bin, where they can be restored.
pub fn to_recycle_bin(paths: &[PathBuf]) -> Result<(), String> {
    trash_context().delete_all(paths).map_err(|e| tr!("ops.couldnt_move_to_the_recycle", error = e))
}

/// Deletes files and folders for good, where there's no Recycle Bin (a shared folder, WSL).
/// A link to a folder goes, not what it leads to.
pub fn delete_forever(paths: &[PathBuf]) -> Result<(), String> {
    for (i, path) in paths.iter().enumerate() {
        // A link to a folder isn't `is_dir` here; Windows removes it as a folder.
        let gone = std::fs::symlink_metadata(path).and_then(|meta| match meta.is_dir() {
            true => std::fs::remove_dir_all(path),
            false => std::fs::remove_file(path).or_else(|e| if meta.is_symlink() { std::fs::remove_dir(path) } else { Err(e) }),
        });
        // Say how far it got: what went before an error is gone for good.
        gone.map_err(|e| {
            let done = if i == 0 { String::new() } else { tr!("common.already_deleted_for_good_done", done = i) };
            tr!("common.couldnt_delete_path_error_done", path = path.display(), error = e, done)
        })?;
    }
    Ok(())
}

/// Whether `path` is `ancestor` itself or inside it, comparing whole components so `C:\a` does
/// not match `C:\ab` and respecting [`IGNORES_CASE`] on Windows and macOS.
fn path_within(path: &Path, ancestor: &Path) -> bool {
    let mut anc = ancestor.components();
    let Some(first) = anc.next() else { return false };
    let mut sub = path.components();
    let Some(sub_first) = sub.next() else { return false };
    if path_key(first.as_os_str().as_ref()) != path_key(sub_first.as_os_str().as_ref()) {
        return false;
    }
    for a in anc {
        let Some(b) = sub.next() else { return false };
        if path_key(a.as_os_str().as_ref()) != path_key(b.as_os_str().as_ref()) {
            return false;
        }
    }
    true
}

/// Whether `a` and `b` name the same path, ignoring trailing separators and (where [`IGNORES_CASE`])
/// letter case.
fn same_path(a: &Path, b: &Path) -> bool {
    let mut ca = a.components();
    let mut cb = b.components();
    loop {
        match (ca.next(), cb.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if path_key(x.as_os_str().as_ref()) == path_key(y.as_os_str().as_ref()) => {}
            _ => return false,
        }
    }
}

/// The bytes `path` holds, everything inside it included.
pub fn measure(path: &Path, stop: &dyn Fn() -> bool) -> u64 {
    totals(&[path.to_path_buf()], stop).bytes
}

/// What a set of files and folders adds up to: bytes and how many files and folders, counting
/// everything inside the folders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
}

/// Walks `paths` (and every folder inside them) adding up sizes. Folders it can't read are
/// skipped; `stop` is checked between entries, to give up when the dialog closes. Uses
/// `DirEntry::file_type()` and `DirEntry::metadata()` directly (zero extra syscalls on Windows).
pub fn totals(paths: &[PathBuf], stop: &dyn Fn() -> bool) -> Totals {
    let mut t = Totals::default();
    let mut dirs: Vec<PathBuf> = Vec::new();
    let count_roots = paths.len() > 1;
    for p in paths {
        if stop() {
            return t;
        }
        // symlink_metadata: a link to a folder counts as itself, not what it points to, so a
        // link loop can't make this walk forever.
        let Ok(meta) = std::fs::symlink_metadata(p) else { continue };
        // A single item doesn't count itself ("Contém" is what's inside it); among several,
        // each one counts, as in Explorer.
        if meta.is_dir() {
            if count_roots {
                t.dirs += 1;
            }
            dirs.push(p.clone());
        } else {
            if count_roots {
                t.files += 1;
            }
            t.bytes += meta.len();
        }
    }
    while let Some(dir) = dirs.pop() {
        if stop() {
            break;
        }
        let Ok(items) = std::fs::read_dir(&dir) else { continue };
        for item in items.flatten() {
            if stop() {
                return t;
            }
            let Ok(ft) = item.file_type() else { continue };
            // `DirEntry::file_type().is_dir()` is false for symlinks, matching `symlink_metadata`.
            if ft.is_dir() {
                t.dirs += 1;
                dirs.push(item.path());
            } else {
                t.files += 1;
                if let Ok(meta) = item.metadata() {
                    t.bytes += meta.len();
                }
            }
        }
    }
    t
}

/// The MD5 of a file's content, in lowercase hex, read in 1 MB chunks.
pub fn md5_file(path: &Path, stop: &dyn Fn() -> bool) -> Result<String, String> {
    use md5::{Digest, Md5};
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| tr!("common.couldnt_read_the_file_error", error = e))?;
    let mut hash = Md5::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        if stop() {
            return Err("Cancelado.".into());
        }
        let n = f.read(&mut buf).map_err(|e| tr!("common.couldnt_read_the_file_error", error = e))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The Windows attributes set in `meta`: Somente leitura, Oculto, Sistema, Arquivo...
pub fn attributes(meta: &std::fs::Metadata) -> Vec<&'static str> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let a = meta.file_attributes();
        // FILE_ATTRIBUTE_* bits.
        [(0x1, t!("ops.read_only")), (0x2, t!("ops.hidden")), (0x4, t!("common.system")), (0x20, t!("ops.archive")), (0x800, t!("ops.compressed")), (0x4000, t!("ops.encrypted"))]
            .into_iter()
            .filter(|(bit, _)| a & bit != 0)
            .map(|(_, name)| name)
            .collect()
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        Vec::new()
    }
}

/// `error` without its leading `Verb "item": ` contexts, however many are stacked.
fn reason(mut error: &str) -> &str {
    loop {
        let Some((head, tail)) = error.split_once("\": ") else { return error };
        // The context is words then one quoted name: `Enviar "foto.jpg"`.
        if head.matches('"').count() != 1 || head.starts_with('"') || tail.trim().is_empty() {
            return error;
        }
        error = tail;
    }
}
