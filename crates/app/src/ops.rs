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

/// Where one transfer stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Waiting,
    Running,
    Done,
    Cancelled,
    Failed,
    Skipped,
}

/// Shared 100 ms wake gate for a batch of [`Progress`] rows so many concurrent rows redraw the
/// window at most ten times a second instead of waking once per row start/end.
pub struct WakeGate {
    made: Instant,
    woke: AtomicU64,
}

impl Default for WakeGate {
    fn default() -> WakeGate {
        WakeGate { made: Instant::now(), woke: AtomicU64::new(0) }
    }
}

/// How far one item's copy, move, upload or download has got, shared by the thread doing it
/// and the window showing it.
pub struct Progress {
    /// Bytes through so far, and in all once known (`sized`).
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub sized: AtomicBool,
    /// Items (files and folders) done, and found so far: a folder's grow as it's walked.
    pub items_done: AtomicU64,
    pub items: AtomicU64,
    stage: AtomicU8,
    /// Why it failed.
    error: Mutex<String>,
    /// Nanoseconds after `made` when it started running (`0` until [`Progress::begin`]), lock-free
    /// for [`transfers::refresh`].
    began_ns: AtomicU64,
    /// Set by Cancelar: the copy stops within a chunk.
    cancel: AtomicBool,
    made: Instant,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Milliseconds after `made` of the last wake: the window redraws at most ten times a
    /// second, not once per 64 KB chunk.
    woke: AtomicU64,
    /// Optional batch-wide wake throttle shared by every row in one transfer batch.
    batch_woke: Option<Arc<WakeGate>>,
}

impl Progress {
    pub fn new(wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Progress {
        Progress::with_gate(wake, None)
    }

    pub fn with_gate(wake: Option<Arc<dyn Fn() + Send + Sync>>, batch_woke: Option<Arc<WakeGate>>) -> Progress {
        Progress {
            bytes: AtomicU64::new(0),
            total: AtomicU64::new(0),
            sized: AtomicBool::new(false),
            items_done: AtomicU64::new(0),
            items: AtomicU64::new(0),
            stage: AtomicU8::new(Stage::Waiting as u8),
            error: Mutex::new(String::new()),
            began_ns: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            made: Instant::now(),
            wake,
            woke: AtomicU64::new(0),
            batch_woke,
        }
    }

    pub fn has_wake(&self) -> bool {
        self.wake.is_some()
    }

    fn tick(&self, now: bool) {
        let Some(wake) = &self.wake else { return };
        let (origin, woke) = match &self.batch_woke {
            Some(gate) => (gate.made, &gate.woke),
            None => (self.made, &self.woke),
        };
        let at = origin.elapsed().as_millis() as u64;
        let last = woke.load(Ordering::Relaxed);
        if (now || at >= last + 100) && woke.compare_exchange(last, at, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            wake();
        }
    }

    /// Throttled wake for pooled `begin`/`end`: fires immediately on the very first transition
    /// (`last == 0`) and then at most once every 100 ms across the batch.
    fn tick_pooled(&self) {
        let Some(wake) = &self.wake else { return };
        let (origin, woke) = match &self.batch_woke {
            Some(gate) => (gate.made, &gate.woke),
            None => (self.made, &self.woke),
        };
        let at = origin.elapsed().as_millis() as u64;
        let last = woke.load(Ordering::Relaxed);
        let next = at.max(1);
        if (last == 0 || at >= last + 100) && woke.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            wake();
        }
    }

    /// Wakes the window immediately regardless of the 100 ms throttle (e.g. once a pooled batch
    /// finishes so the final row states always paint).
    pub fn wake_now(&self) {
        self.tick(true);
    }

    pub fn stage(&self) -> Stage {
        match self.stage.load(Ordering::Relaxed) {
            0 => Stage::Waiting,
            1 => Stage::Running,
            2 => Stage::Done,
            3 => Stage::Cancelled,
            5 => Stage::Skipped,
            _ => Stage::Failed,
        }
    }

    /// Whether it has ended, however.
    pub fn over(&self) -> bool {
        !matches!(self.stage(), Stage::Waiting | Stage::Running)
    }

    pub fn error(&self) -> String {
        self.error.lock().map(|e| e.clone()).unwrap_or_default()
    }

    /// Why it failed, without what was being done to which item: the queue's row already
    /// names it. `Enviar "foto.jpg": HTTP 403: …` reads `HTTP 403: …`.
    pub fn reason(&self) -> String {
        reason(&self.error()).to_string()
    }

    /// Marks this row skipped due to a destination conflict (leaves `bytes` untouched).
    pub fn skip(&self) {
        self.stage.store(Stage::Skipped as u8, Ordering::Relaxed);
        self.tick(true);
    }

    /// Asks it to stop: one still waiting is cancelled at once and won't start; one running
    /// stops within a chunk. It wakes at once, on this thread: a wake that cancels must check
    /// `cancelled()` first, or it recurses.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.stage.compare_exchange(Stage::Waiting as u8, Stage::Cancelled as u8, Ordering::Relaxed, Ordering::Relaxed);
        self.tick(true);
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// Its size, once worked out.
    pub fn size(&self, bytes: u64) {
        self.total.store(bytes, Ordering::Relaxed);
        self.sized.store(true, Ordering::Relaxed);
        self.tick(false);
    }

    /// Takes `bytes` off its size: part of it left out (an upload's skipped files).
    pub fn unsize(&self, bytes: u64) {
        let _ = self.total.try_update(Ordering::Relaxed, Ordering::Relaxed, |t| Some(t.saturating_sub(bytes)));
        self.tick(false);
    }

    /// Starts it running, unless it was cancelled while waiting.
    pub fn begin(&self) -> bool {
        self.begin_inner(true)
    }

    /// Like [`Progress::begin`], sharing the batch's 100 ms wake throttle so bulk pools don't
    /// trigger thousands of full UI rebuilds.
    pub fn begin_pooled(&self) -> bool {
        self.begin_inner(false)
    }

    fn begin_inner(&self, immediate_wake: bool) -> bool {
        if self.stage.compare_exchange(Stage::Waiting as u8, Stage::Running as u8, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return false;
        }
        let ns = (self.made.elapsed().as_nanos() as u64).max(1);
        self.began_ns.store(ns, Ordering::Release);
        if immediate_wake {
            self.tick(true);
        } else {
            self.tick_pooled();
        }
        true
    }

    /// Seconds since it started running.
    pub fn running_for(&self) -> Option<f64> {
        let start = self.began_ns.load(Ordering::Acquire);
        if start == 0 {
            return None;
        }
        let now = self.made.elapsed().as_nanos() as u64;
        Some(now.saturating_sub(start) as f64 / 1e9)
    }

    /// How it ended: done (its bar full), cancelled, or failed with why.
    pub fn end(&self, result: Result<(), String>) {
        self.end_inner(result, true);
    }

    /// Like [`Progress::end`], sharing the batch's 100 ms wake throttle; callers wake once when
    /// the whole pool finishes.
    pub fn end_pooled(&self, result: Result<(), String>) {
        self.end_inner(result, false);
    }

    fn end_inner(&self, result: Result<(), String>, immediate_wake: bool) {
        let stage = match result {
            Ok(()) => {
                self.bytes.store(self.total.load(Ordering::Relaxed), Ordering::Relaxed);
                Stage::Done
            }
            Err(e) if e == CANCELLED || self.cancelled() => Stage::Cancelled,
            Err(e) => {
                if let Ok(mut m) = self.error.lock() {
                    *m = e;
                }
                Stage::Failed
            }
        };
        self.stage.store(stage as u8, Ordering::Relaxed);
        if immediate_wake {
            self.tick(true);
        } else {
            self.tick_pooled();
        }
    }

    /// Takes back bytes reported for data that has to go again (an upload resumed from
    /// further back).
    pub fn sub_bytes(&self, n: u64) {
        let _ = self.bytes.try_update(Ordering::Relaxed, Ordering::Relaxed, |b| Some(b.saturating_sub(n)));
        self.tick(false);
    }

    /// More items found to do.
    pub fn add_items(&self, n: u64) {
        self.items.fetch_add(n, Ordering::Relaxed);
        self.tick(false);
    }

    pub fn item_done(&self) {
        self.items_done.fetch_add(1, Ordering::Relaxed);
        self.tick(false);
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
        self.tick(false);
    }

    /// A transfer that had reached `*reached` bytes says it's at `now`: what's new is added,
    /// and a count that goes back (a part sent again) adds nothing until it passes `*reached`
    /// again, so the bar neither wraps around nor counts the part twice.
    pub fn reached(&self, reached: &mut u64, now: u64) {
        self.add_bytes(now.saturating_sub(*reached));
        *reached = (*reached).max(now);
    }
}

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

/// Opens a file or folder with the program Windows associates with it.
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
        std::process::Command::new("xdg-open").arg(path).spawn().map(|_| ()).map_err(|e| e.to_string())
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

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandSpec {
    pub program: String,
    pub args: Vec<std::ffi::OsString>,
    pub current_dir: Option<PathBuf>,
    pub new_console: bool,
}

impl CommandSpec {
    fn spawn(&self) -> std::io::Result<std::process::Child> {
        let mut cmd = std::process::Command::new(&self.program);
        cmd.args(&self.args);
        if let Some(dir) = &self.current_dir {
            cmd.current_dir(dir);
        }
        #[cfg(windows)]
        if self.new_console {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            cmd.creation_flags(CREATE_NEW_CONSOLE);
        }
        cmd.spawn()
    }
}

#[cfg(any(windows, test))]
#[allow(dead_code)]
pub(crate) fn windows_terminal_commands(dir: &Path) -> Vec<CommandSpec> {
    let mut cmds = vec![
        CommandSpec {
            program: "wt.exe".into(),
            args: vec!["-d".into(), dir.as_os_str().to_os_string()],
            current_dir: None,
            new_console: false,
        },
        CommandSpec {
            program: "pwsh.exe".into(),
            args: Vec::new(),
            current_dir: Some(dir.to_path_buf()),
            new_console: true,
        },
        CommandSpec {
            program: "powershell.exe".into(),
            args: Vec::new(),
            current_dir: Some(dir.to_path_buf()),
            new_console: true,
        },
    ];
    // `cmd.exe` rejects UNC working directories (`\\server\share`, `\\wsl.localhost\...`).
    if crate::network::unc(dir).is_none() {
        cmds.push(CommandSpec {
            program: "cmd.exe".into(),
            args: Vec::new(),
            current_dir: Some(dir.to_path_buf()),
            new_console: true,
        });
    }
    cmds
}

#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
pub(crate) fn macos_terminal_commands(dir: &Path) -> Vec<CommandSpec> {
    vec![CommandSpec {
        program: "open".into(),
        args: vec!["-a".into(), "Terminal".into(), dir.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    }]
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
#[allow(dead_code)]
pub(crate) fn linux_terminal_commands(dir: &Path, env_terminal: Option<&str>) -> Vec<CommandSpec> {
    let mut programs: Vec<String> = Vec::new();
    if let Some(term) = env_terminal.map(str::trim).filter(|s| !s.is_empty()) {
        programs.push(term.to_string());
    }
    for fallback in ["x-terminal-emulator", "gnome-terminal", "konsole", "alacritty", "kitty", "xterm"] {
        if !programs.iter().any(|p| p == fallback) {
            programs.push(fallback.to_string());
        }
    }
    programs
        .into_iter()
        .map(|program| CommandSpec {
            program,
            args: Vec::new(),
            current_dir: Some(dir.to_path_buf()),
            new_console: false,
        })
        .collect()
}

/// Opens an interactive OS terminal whose working directory is `dir` (non-blocking).
#[allow(dead_code)]
pub fn open_in_terminal(dir: &Path) -> Result<(), String> {
    if crate::network::is_server(dir) {
        return Err(t!("actions.these_are_the_computers_shared").into());
    }
    if !dir.is_dir() {
        return Err(tr!("address.couldnt_find_path", path = dir.display()));
    }
    let specs = {
        #[cfg(windows)]
        {
            windows_terminal_commands(dir)
        }
        #[cfg(target_os = "macos")]
        {
            macos_terminal_commands(dir)
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let env_term = std::env::var("TERMINAL").ok();
            linux_terminal_commands(dir, env_term.as_deref())
        }
    };
    let mut last_err = None;
    for spec in specs {
        match spec.spawn() {
            Ok(_) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    Err(tr!(
        "common.couldnt_open_local_error",
        local = dir.display(),
        error = last_err.map_or_else(|| "no terminal found".to_string(), |e| e.to_string())
    ))
}

#[cfg(any(windows, test))]
#[allow(dead_code)]
pub(crate) fn windows_reveal_command(path: &Path) -> CommandSpec {
    // Pass `/select,<path>` without literal quotes so CreateProcess handles spaces cleanly;
    // drive/share roots with no parent open directly.
    let arg = if path.parent().is_none() {
        path.as_os_str().to_os_string()
    } else {
        let mut s = std::ffi::OsString::from("/select,");
        s.push(path.as_os_str());
        s
    };
    CommandSpec {
        program: "explorer.exe".into(),
        args: vec![arg],
        current_dir: None,
        new_console: false,
    }
}

#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
pub(crate) fn macos_reveal_command(path: &Path) -> CommandSpec {
    CommandSpec {
        program: "open".into(),
        args: vec!["-R".into(), path.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::from("file://");
    for b in raw.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(*b as char),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
#[allow(dead_code)]
pub(crate) fn linux_reveal_commands(path: &Path) -> (CommandSpec, CommandSpec) {
    let dbus = CommandSpec {
        program: "dbus-send".into(),
        args: vec![
            "--session".into(),
            "--print-reply".into(),
            "--dest=org.freedesktop.FileManager1".into(),
            "/org/freedesktop/FileManager1".into(),
            "org.freedesktop.FileManager1.ShowItems".into(),
            format!("array:string:{}", file_uri(path)).into(),
            "string:".into(),
        ],
        current_dir: None,
        new_console: false,
    };
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(path);
    let xdg = CommandSpec {
        program: "xdg-open".into(),
        args: vec![parent.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    };
    (dbus, xdg)
}

/// Reveals `path` inside the system's native file manager (Explorer, Finder, or Linux FileManager1 / xdg-open).
#[allow(dead_code)]
pub fn reveal_in_os(path: &Path) -> Result<(), String> {
    if crate::network::is_server(path) {
        return Err(t!("actions.these_are_the_computers_shared").into());
    }
    #[cfg(windows)]
    {
        windows_reveal_command(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| tr!("common.couldnt_open_local_error", local = path.display(), error = e))
    }
    #[cfg(target_os = "macos")]
    {
        macos_reveal_command(path)
            .spawn()
            .map(|_| ())
            .map_err(|e| tr!("common.couldnt_open_local_error", local = path.display(), error = e))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let (dbus, xdg) = linux_reveal_commands(path);
        let mut cmd = std::process::Command::new(&dbus.program);
        cmd.args(&dbus.args);
        if cmd.output().is_ok_and(|out| out.status.success()) {
            return Ok(());
        }
        xdg.spawn()
            .map(|_| ())
            .map_err(|e| tr!("common.couldnt_open_local_error", local = path.display(), error = e))
    }
}

/// Opens `dir` itself in the system's native file manager (used for empty-space context menu).
#[allow(dead_code)]
pub fn open_folder_in_os(dir: &Path) -> Result<(), String> {
    if crate::network::is_server(dir) {
        return Err(t!("actions.these_are_the_computers_shared").into());
    }
    #[cfg(windows)]
    let spec = CommandSpec {
        program: "explorer.exe".into(),
        args: vec![dir.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    };
    #[cfg(target_os = "macos")]
    let spec = CommandSpec {
        program: "open".into(),
        args: vec![dir.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let spec = CommandSpec {
        program: "xdg-open".into(),
        args: vec![dir.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    };
    spec.spawn()
        .map(|_| ())
        .map_err(|e| tr!("common.couldnt_open_local_error", local = dir.display(), error = e))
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

/// Copies a file or a whole folder into `dir`, under a free name there.
#[cfg(test)]
pub fn copy_into(src: &Path, dir: &Path, prog: &Progress) -> Result<PathBuf, String> {
    copy_into_capped(src, dir, prog, None)
}

fn copy_into_capped(src: &Path, dir: &Path, prog: &Progress, max_threads: Option<usize>) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or(t!("ops.item_has_no_name"))?.to_string_lossy().into_owned();
    if src.is_dir() && path_within(dir, src) {
        return Err(tr!("common.cant_copy_the_folder_name", name));
    }
    let to = unique_in(dir, &name);
    copy_tree_capped(src, &to, prog, max_threads)
        .map(|_| to.clone())
        .map_err(|e| failed(e, &to, src.is_dir(), &tr!("ops.couldnt_copy_name", name)))
}

/// The message for a copy that stopped. A cancelled one takes away the folder it made
/// (`remove_dir`), so what's left in the destination is only whole items while a cancelled file
/// copy never deletes an unrelated folder that appeared at `to`; a file takes its own half away
/// (see [`copy_file_to`]).
fn failed(e: std::io::Error, to: &Path, remove_dir: bool, what: &str) -> String {
    if e.kind() != std::io::ErrorKind::Interrupted {
        return format!("{what}: {e}");
    }
    if remove_dir && to.is_dir() {
        let _ = std::fs::remove_dir_all(to);
    }
    CANCELLED.into()
}

/// Copies `src`, a file or a whole folder, to `to`. A folder's files go several at once where
/// both disks take it (see [`copy_threads`]), capped by `max_threads`, else one after the other.
fn copy_tree_capped(src: &Path, to: &Path, prog: &Progress, max_threads: Option<usize>) -> std::io::Result<()> {
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if src.is_dir() {
        let n = copy_threads_for_folders(false, &[src], to.parent().unwrap_or(to), max_threads);
        if n > 1 {
            return copy_tree_at_once(src, to, prog, n);
        }
    }
    copy_tree_in_turn(src, to, prog)
}

/// [`copy_tree_capped`] one file after the other.
fn copy_tree_in_turn(src: &Path, to: &Path, prog: &Progress) -> std::io::Result<()> {
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if src.is_dir() {
        std::fs::create_dir(to)?;
        for item in std::fs::read_dir(src)? {
            let item = item?;
            copy_tree_in_turn(&item.path(), &to.join(item.file_name()), prog)?;
        }
        Ok(())
    } else {
        copy_file(src, to, prog)
    }
}

/// One file queued for parallel copying, with its cached regular-file size (when known from
/// `DirEntry` / `symlink_metadata`; `None` for symlinks so `copy_file_to_inner` checks the target
/// size before deciding whether to skip `.openexplorer-part`). `overwrite` is `true` for approved
/// replacements in a parallel merge (always copied through a `.openexplorer-part` file).
struct FileTask {
    src: PathBuf,
    to: PathBuf,
    known_size: Option<u64>,
    overwrite: bool,
}

/// Makes the folders of `src`, copied to `to`, and lists its files, with where each goes, in
/// `files` (`src` itself when it's a file), summing their bytes into `total_bytes`. Uses
/// `DirEntry::file_type()` and `DirEntry::metadata()` directly (zero extra syscalls per child on
/// Windows) while preserving symlink semantics (`is_dir` follows symlinks; symlink files carry
/// `known_size: None`). Sets `made_dir` once the top-level directory `to` is created, so a caller
/// knows whether it owns `to` on cancellation. When `threads > 1`, subdirectories are walked and
/// created in parallel.
fn gather(
    src: &Path,
    to: &Path,
    prog: &Progress,
    files: &mut Vec<FileTask>,
    total_bytes: &mut u64,
    made_dir: &mut bool,
    threads: usize,
) -> std::io::Result<()> {
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let meta = std::fs::symlink_metadata(src)?;
    let is_symlink = meta.file_type().is_symlink();
    let is_dir = if is_symlink { src.is_dir() } else { meta.is_dir() };
    if !is_dir {
        let (known_size, bytes) = if is_symlink {
            (None, std::fs::metadata(src).map_or(0, |m| m.len()))
        } else {
            let len = meta.len();
            (Some(len), len)
        };
        *total_bytes = total_bytes.saturating_add(bytes);
        files.push(FileTask { src: src.to_path_buf(), to: to.to_path_buf(), known_size, overwrite: false });
        return Ok(());
    }
    std::fs::create_dir(to)?;
    *made_dir = true;
    // Collect direct children of the root first; fan out across threads only when there are
    // multiple subdirectories to walk.
    let mut subdirs: Vec<(PathBuf, PathBuf)> = Vec::new();
    for item in std::fs::read_dir(src)? {
        if prog.cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        let item = item?;
        let ft = item.file_type()?;
        let child_src = item.path();
        let child_to = to.join(item.file_name());
        let child_symlink = ft.is_symlink();
        let child_is_dir = if child_symlink { child_src.is_dir() } else { ft.is_dir() };
        if child_is_dir {
            std::fs::create_dir(&child_to)?;
            subdirs.push((child_src, child_to));
        } else {
            let (known_size, bytes) = if child_symlink {
                (None, std::fs::metadata(&child_src).map_or(0, |m| m.len()))
            } else {
                let len = item.metadata().map(|m| m.len()).ok();
                (len, len.unwrap_or(0))
            };
            *total_bytes = total_bytes.saturating_add(bytes);
            files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
        }
    }
    if subdirs.is_empty() {
        return Ok(());
    }
    let workers = threads.min(subdirs.len());
    if workers <= 1 {
        while let Some((dir_src, dir_to)) = subdirs.pop() {
            if prog.cancelled() {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            for item in std::fs::read_dir(&dir_src)? {
                if prog.cancelled() {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let item = item?;
                let ft = item.file_type()?;
                let child_src = item.path();
                let child_to = dir_to.join(item.file_name());
                let child_symlink = ft.is_symlink();
                let child_is_dir = if child_symlink { child_src.is_dir() } else { ft.is_dir() };
                if child_is_dir {
                    std::fs::create_dir(&child_to)?;
                    subdirs.push((child_src, child_to));
                } else {
                    let (known_size, bytes) = if child_symlink {
                        (None, std::fs::metadata(&child_src).map_or(0, |m| m.len()))
                    } else {
                        let len = item.metadata().map(|m| m.len()).ok();
                        (len, len.unwrap_or(0))
                    };
                    *total_bytes = total_bytes.saturating_add(bytes);
                    files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
                }
            }
        }
        return Ok(());
    }
    // Parallel directory walk + creation for wide or deep trees.
    use std::sync::Condvar;
    let queue = Mutex::new((subdirs, 0usize));
    let wake = Condvar::new();
    let stop = AtomicBool::new(false);
    let first_err: Mutex<Option<std::io::Error>> = Mutex::new(None);
    let parts: Mutex<Vec<(Vec<FileTask>, u64)>> = Mutex::new(Vec::with_capacity(workers));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local_files = Vec::new();
                let mut local_bytes = 0u64;
                loop {
                    let job = {
                        let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if stop.load(Ordering::Acquire) || prog.cancelled() {
                                g.0.clear();
                                wake.notify_all();
                                break None;
                            }
                            if let Some(dir) = g.0.pop() {
                                g.1 += 1;
                                break Some(dir);
                            }
                            if g.1 == 0 {
                                wake.notify_all();
                                break None;
                            }
                            g = wake.wait(g).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let Some((dir_src, dir_to)) = job else { break };
                    let mut new_dirs = Vec::new();
                    let step = (|| -> std::io::Result<()> {
                        for item in std::fs::read_dir(&dir_src)? {
                            if stop.load(Ordering::Acquire) || prog.cancelled() {
                                return Err(std::io::ErrorKind::Interrupted.into());
                            }
                            let item = item?;
                            let ft = item.file_type()?;
                            let child_src = item.path();
                            let child_to = dir_to.join(item.file_name());
                            let child_symlink = ft.is_symlink();
                            let child_is_dir = if child_symlink { child_src.is_dir() } else { ft.is_dir() };
                            if child_is_dir {
                                std::fs::create_dir(&child_to)?;
                                new_dirs.push((child_src, child_to));
                            } else {
                                let (known_size, bytes) = if child_symlink {
                                    (None, std::fs::metadata(&child_src).map_or(0, |m| m.len()))
                                } else {
                                    let len = item.metadata().map(|m| m.len()).ok();
                                    (len, len.unwrap_or(0))
                                };
                                local_bytes = local_bytes.saturating_add(bytes);
                                local_files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
                            }
                        }
                        Ok(())
                    })();
                    let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
                    g.1 -= 1;
                    match step {
                        Ok(()) => {
                            if !new_dirs.is_empty() {
                                g.0.extend(new_dirs);
                                wake.notify_all();
                            } else if g.0.is_empty() && g.1 == 0 {
                                wake.notify_all();
                            }
                        }
                        Err(e) => {
                            if e.kind() != std::io::ErrorKind::Interrupted || !stop.load(Ordering::Acquire) {
                                let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if err.is_none() {
                                    *err = Some(e);
                                }
                            }
                            stop.store(true, Ordering::Release);
                            g.0.clear();
                            wake.notify_all();
                        }
                    }
                }
                if !local_files.is_empty() || local_bytes > 0 {
                    parts.lock().unwrap_or_else(|e| e.into_inner()).push((local_files, local_bytes));
                }
            });
        }
    });
    if prog.cancelled() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    if let Some(e) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(e);
    }
    for (part_files, part_bytes) in parts.into_inner().unwrap_or_else(|e| e.into_inner()) {
        files.extend(part_files);
        *total_bytes = total_bytes.saturating_add(part_bytes);
    }
    Ok(())
}

/// [`copy_tree_capped`] with `n` files going at once. The folders are made first, here (see
/// [`gather`]), and any error reading or making one stops it before a file goes. Then the files
/// go as [`copy_files`] copies them; the first error aborts the row's other in-flight files. A
/// Cancelar wins over any error, so the caller takes the half-made folder away.
pub(crate) fn copy_tree_at_once(src: &Path, to: &Path, prog: &Progress, n: usize) -> std::io::Result<()> {
    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let mut made_dir = false;
    gather(src, to, prog, &mut files, &mut total_bytes, &mut made_dir, n)?;
    if files.is_empty() {
        return Ok(());
    }
    let result = Mutex::new(Err(std::io::ErrorKind::Interrupted.into()));
    copy_files(&[(prog, files)], n, &|_| {}, &|_, res| *result.lock().unwrap_or_else(|e| e.into_inner()) = res);
    result.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Builds the copy schedule for `rows`: within each destination folder, files are ordered largest
/// first (LPT) so big files start immediately and small files backfill the tail; across folders,
/// smooth proportional interleaving keeps every folder draining at its share of total files so
/// skewed trees (e.g. one 5,000-file folder beside fifty 100-file folders) finish together instead
/// of stranding all threads on one directory lock at the end.
fn schedule_files<'a>(rows: &'a [(&'a Progress, Vec<FileTask>)]) -> Vec<(usize, &'a FileTask)> {
    use std::cmp::Reverse;
    use std::collections::{BinaryHeap, HashMap};
    let mut folders: Vec<Vec<(usize, &'a FileTask)>> = Vec::new();
    let mut at: HashMap<&'a Path, usize> = HashMap::new();
    let mut total_files = 0usize;
    for (r, (_, files)) in rows.iter().enumerate() {
        total_files += files.len();
        for task in files {
            let i = *at.entry(task.to.parent().unwrap_or(Path::new(""))).or_insert_with(|| {
                folders.push(Vec::new());
                folders.len() - 1
            });
            folders[i].push((r, task));
        }
    }
    for bucket in &mut folders {
        // Largest first (LPT): big files start at t=0, small files backfill the tail.
        bucket.sort_by_key(|a| Reverse(a.1.known_size.unwrap_or(0)));
    }
    if folders.len() <= 1 {
        return folders.pop().unwrap_or_default();
    }
    let dir_count = folders.len() as u128;
    let total = total_files as u128;
    let mut strides: Vec<u128> = Vec::with_capacity(folders.len());
    let mut next_idx: Vec<usize> = vec![0; folders.len()];
    // Min-heap of `(virtual_pos, folder_index)`: O(N log D) with active-queue compaction.
    let mut heap: BinaryHeap<Reverse<(u128, usize)>> = BinaryHeap::with_capacity(folders.len());
    for (i, bucket) in folders.iter().enumerate() {
        let len = bucket.len() as u128;
        let stride = (total << 32) / len;
        strides.push(stride);
        // Stagger initial phases evenly across `[0, stride)` while keeping every folder's first
        // item within the first `2 * i` slots (fast fail-fast on single-file folders).
        let phase = ((i as u128).saturating_mul(stride) / dir_count).min((i as u128 * 2) << 32);
        heap.push(Reverse((phase, i)));
    }
    let mut order = Vec::with_capacity(total_files);
    while let Some(Reverse((pos, i))) = heap.pop() {
        let k = next_idx[i];
        order.push(folders[i][k]);
        next_idx[i] = k + 1;
        if next_idx[i] < folders[i].len() {
            heap.push(Reverse((pos.saturating_add(strides[i]), i)));
        }
    }
    order
}

/// Copies each row's files (where each comes from and goes to, through [`copy_file_to_inner`]) on
/// `n` threads using [`schedule_files`]: largest-first within each destination folder and smoothly
/// interleaved across destination folders proportionally to their file counts. `start(r)` comes
/// when row `r`'s first file is taken, and `end(r, result)` once its last is over, on that thread.
/// A row's first error aborts its other in-flight files and passes over the rest without overwriting
/// that error or marking the row cancelled; a Cancelar of its progress wins over any error, so the
/// caller takes the half-made folder away. Every row has at least one file.
fn copy_files(
    rows: &[(&Progress, Vec<FileTask>)],
    n: usize,
    start: &(dyn Fn(usize) + Sync),
    end: &(dyn Fn(usize, std::io::Result<()>) + Sync),
) {
    use std::sync::atomic::AtomicUsize;
    struct Row {
        started: AtomicBool,
        left: AtomicUsize,
        copied: AtomicUsize,
        stop: AtomicBool,
        first: Mutex<Option<std::io::Error>>,
    }
    let order = schedule_files(rows);
    let state: Vec<Row> = rows
        .iter()
        .map(|(_, files)| Row {
            started: AtomicBool::new(false),
            left: AtomicUsize::new(files.len()),
            copied: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            first: Mutex::new(None),
        })
        .collect();
    let next = AtomicUsize::new(0);
    // Every file is taken, a stopped row's passed over, so each row's count reaches its end.
    let work = || {
        while let Some(&(r, task)) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
            let (prog, row) = (rows[r].0, &state[r]);
            if !row.started.swap(true, Ordering::AcqRel) {
                start(r);
            }
            if !row.stop.load(Ordering::Acquire) && !prog.cancelled() {
                match copy_file_to_inner(&task.src, &task.to, task.overwrite, task.known_size, prog, Some(&row.stop)) {
                    Ok(()) => {
                        row.copied.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(e) => {
                        // A sibling aborted because `row.stop` was already set (or the user
                        // cancelled) must not overwrite the original failure in `row.first`.
                        let sibling_abort = e.kind() == std::io::ErrorKind::Interrupted && (row.stop.load(Ordering::Acquire) || prog.cancelled());
                        if !sibling_abort {
                            let mut first = row.first.lock().unwrap_or_else(|e| e.into_inner());
                            if first.is_none() {
                                *first = Some(e);
                            }
                        }
                        row.stop.store(true, Ordering::Release);
                    }
                }
            }
            if row.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                // Error-free rows skip the mutex lock completely.
                let first = if row.stop.load(Ordering::Acquire) {
                    row.first.lock().unwrap_or_else(|e| e.into_inner()).take()
                } else {
                    None
                };
                let result = match first {
                    // Every file arrived: whole, even if Cancelar came as the last one ended.
                    None if row.copied.load(Ordering::Relaxed) == rows[r].1.len() => Ok(()),
                    _ if prog.cancelled() => Err(std::io::ErrorKind::Interrupted.into()),
                    Some(e) => Err(e),
                    // Never whole with a file missing.
                    None => Err(std::io::ErrorKind::Interrupted.into()),
                };
                end(r, result);
            }
        }
    };
    let threads = n.min(order.len());
    if threads <= 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(work);
            }
        });
    }
}

/// Copies or moves each of `rows` (a source and its row's progress) into `dst`, where its name is
/// free, `n` files at once across all of them: what [`transfer_local`] does when nothing has the
/// name, for the rows [`split_rows`] puts together. Each row's folders are made and sized in one
/// parallel pass (avoiding a separate pre-sizing walk), then [`copy_files`] copies every row's
/// files, and a row begins when its first file is taken. A move copies, then deletes the source;
/// no rename is tried, as [`copy_threads`] gives a move several at once only when no source is on
/// `dst`'s volume. `done(i, outcome)` once per row, from whichever thread finished it.
pub fn transfer_fresh(rows: &[(&Path, &Progress)], dst: &Path, move_item: bool, n: usize, done: &(dyn Fn(usize, Result<TransferOutcome, String>) + Sync)) {
    let what = |name: &str| if move_item { tr!("ops.couldnt_move_name", name) } else { tr!("ops.couldnt_copy_name", name) };
    // How row `i` ends, its files copied or not. `made_dir` is true only when `gather` created
    // `dst.join(name)` itself, so a cancelled file copy never deletes an unrelated folder there.
    let finish = |i: usize, made_dir: bool, res: std::io::Result<()>| {
        let src = rows[i].0;
        let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let to = dst.join(&name);
        let outcome = match res {
            Err(e) => Err(failed(e, &to, made_dir, &what(&name))),
            Ok(()) if !move_item => Ok(TransferOutcome::Copied { made: to, replaced: false }),
            Ok(()) => {
                let removed = if made_dir { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
                removed
                    .map(|_| TransferOutcome::Moved { from: src.to_path_buf(), to, replaced: false })
                    .map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))
            }
        };
        done(i, outcome);
    };
    let pooled = rows.len() > 1;
    let gather_one = |i: usize, inner_threads: usize| -> Option<(usize, &Progress, Vec<FileTask>, bool)> {
        let (src, prog) = rows[i];
        let Some(name) = src.file_name() else {
            done(i, Err(t!("ops.item_has_no_name").into()));
            return None;
        };
        if prog.cancelled() {
            done(i, Err(CANCELLED.into()));
            return None;
        }
        let to = dst.join(name);
        let mut files = Vec::new();
        let mut total_bytes = 0u64;
        let mut made_dir = false;
        if let Err(e) = gather(src, &to, prog, &mut files, &mut total_bytes, &mut made_dir, inner_threads) {
            done(i, Err(failed(e, &to, made_dir, &what(&name.to_string_lossy()))));
            return None;
        }
        prog.size(total_bytes);
        if files.is_empty() {
            let began = (if pooled { prog.begin_pooled() } else { prog.begin() }) && !prog.cancelled();
            finish(i, made_dir, if began { Ok(()) } else { Err(std::io::ErrorKind::Interrupted.into()) });
            return None;
        }
        Some((i, prog, files, made_dir))
    };
    type GatheredRow<'a> = (usize, &'a Progress, Vec<FileTask>, bool);
    let mut gathered: Vec<GatheredRow<'_>> = if rows.len() <= 1 || n <= 1 {
        (0..rows.len()).filter_map(|i| gather_one(i, n)).collect()
    } else {
        use std::sync::atomic::AtomicUsize;
        let next = AtomicUsize::new(0);
        let workers = n.min(rows.len());
        let collected: Mutex<Vec<GatheredRow<'_>>> = Mutex::new(Vec::with_capacity(rows.len()));
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= rows.len() {
                            break;
                        }
                        if let Some(item) = gather_one(i, 1) {
                            local.push(item);
                        }
                    }
                    if !local.is_empty() {
                        collected.lock().unwrap_or_else(|e| e.into_inner()).extend(local);
                    }
                });
            }
        });
        let mut v = collected.into_inner().unwrap_or_else(|e| e.into_inner());
        v.sort_by_key(|(i, _, _, _)| *i);
        v
    };
    let (mut pool, mut of_pool) = (Vec::with_capacity(gathered.len()), Vec::with_capacity(gathered.len()));
    for (i, prog, files, made_dir) in gathered.drain(..) {
        pool.push((prog, files));
        of_pool.push((i, made_dir));
    }
    copy_files(
        &pool,
        n,
        &|r| {
            if pooled {
                pool[r].0.begin_pooled();
            } else {
                pool[r].0.begin();
            }
        },
        &|r, res| {
            let (i, made_dir) = of_pool[r];
            finish(i, made_dir, res);
        },
    );
    if pooled && let Some((_, prog)) = rows.iter().find(|(_, p)| p.has_wake()) {
        prog.wake_now();
    }
}

/// How many files a local copy or move of `sources` into `dst` copies at once: as many as the
/// slowest disk involved takes. 1, one after the other, wherever that isn't known to be more: a
/// network folder, a removable or unknown disk, a disk that spins, or an unsupported bus. A move
/// whose item stays on `dst`'s volume is a rename, and renames into one folder from several
/// threads only wait on each other.
#[cfg(test)]
pub fn copy_threads(move_item: bool, sources: &[PathBuf], dst: &Path) -> usize {
    copy_threads_capped(move_item, sources, dst, None)
}

/// [`copy_threads`], optionally capped by `cap` (from CLI `--transfers`).
pub(crate) fn copy_threads_capped(move_item: bool, sources: &[PathBuf], dst: &Path, cap: Option<usize>) -> usize {
    // Each folder the items are in is asked once, not each item: a selection of 2,000 files
    // took 0.23 ms each to ask, twice the time of the copy of its 2,000 files. An item that
    // is itself where another disk is mounted, or a link to one, counts as its folder's disk.
    let mut seen = std::collections::HashSet::new();
    let folders: Vec<&Path> = sources.iter().map(|s| s.parent().unwrap_or(s)).filter(|f| seen.insert(*f)).collect();
    copy_threads_for_folders(move_item, &folders, dst, cap)
}

/// Like [`copy_threads_capped`], probing `folders` directly (e.g. a single folder in
/// [`copy_tree_capped`], or an empty CLI source directory) rather than their parents.
pub(crate) fn copy_threads_for_folders(move_item: bool, folders: &[&Path], dst: &Path, cap: Option<usize>) -> usize {
    let auto = {
        #[cfg(windows)]
        {
            use crate::model::{DriveKind, drive_kind};
            // Asked first, from Windows' own records, so a network share is never asked anything.
            let local = |p: &Path| !crate::network::is_remote(p) && drive_kind(p) == DriveKind::Fixed;
            if !local(dst) || !folders.iter().all(|f| local(f)) {
                return 1;
            }
            let Some(into) = volume_path(dst) else { return 1 };
            let mut roots = vec![into.clone()];
            for &src in folders {
                let Some(root) = volume_path(src) else { return 1 };
                if move_item && root == into {
                    return 1;
                }
                if !roots.contains(&root) {
                    roots.push(root);
                }
            }
            roots.iter().map(|root| volume_threads(root)).min().unwrap_or(1)
        }
        #[cfg(target_os = "linux")]
        {
            linux_copy_threads(move_item, folders, dst)
        }
        #[cfg(target_os = "macos")]
        {
            macos_copy_threads(move_item, folders, dst)
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = (move_item, folders, dst);
            1
        }
    };
    cap.map_or(auto, |c| auto.min(c.max(1)))
}

/// Nearest existing ancestor of `path` (falling back to `.` for relative single-component paths),
/// together with its metadata, so volume detection works even before a destination folder exists.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn existing_ancestor(path: &Path) -> Option<(&Path, std::fs::Metadata)> {
    let mut at = if path.as_os_str().is_empty() { Path::new(".") } else { path };
    loop {
        if let Ok(meta) = std::fs::metadata(at) {
            return Some((at, meta));
        }
        let parent = at.parent()?;
        if parent.as_os_str().is_empty() {
            let dot = Path::new(".");
            return std::fs::metadata(dot).ok().map(|meta| (dot, meta));
        }
        at = parent;
    }
}

#[cfg(target_os = "linux")]
fn linux_copy_threads(move_item: bool, folders: &[&Path], dst: &Path) -> usize {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::sync::LazyLock;

    static KNOWN: LazyLock<Mutex<HashMap<u64, usize>>> = LazyLock::new(Default::default);

    fn probe(path: &Path) -> Option<(u64, usize)> {
        let (at, meta) = existing_ancestor(path)?;
        let dev = meta.dev();
        if let Some(&n) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&dev) {
            return Some((dev, n));
        }
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let cpath = CString::new(at.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path and valid `statfs` output buffer.
        if unsafe { libc::statfs(cpath.as_ptr(), &mut st) } != 0 {
            return Some((dev, 1));
        }
        let fs_type = st.f_type as u64;
        // Network and FUSE/9p filesystems stay single-threaded.
        const TMPFS_MAGIC: u64 = 0x0102_1994;
        const RAMFS_MAGIC: u64 = 0x8584_58f6;
        const NFS_MAGIC: u64 = 0x6969;
        const SMB_MAGIC: u64 = 0x517b;
        const CIFS_MAGIC: u64 = 0xff53_4d42;
        const SMB2_MAGIC: u64 = 0xfe53_4d42;
        const FUSE_MAGIC: u64 = 0x6573_5546;
        const V9FS_MAGIC: u64 = 0x0102_1997;
        let n = if matches!(fs_type, TMPFS_MAGIC | RAMFS_MAGIC) {
            cores.clamp(4, 16)
        } else if matches!(fs_type, NFS_MAGIC | SMB_MAGIC | CIFS_MAGIC | SMB2_MAGIC | FUSE_MAGIC | V9FS_MAGIC) {
            1
        } else {
            let major = libc::major(dev);
            let minor = libc::minor(dev);
            linux_block_threads(major, minor, cores)
        };
        KNOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(dev, n);
        Some((dev, n))
    }

    fn linux_block_threads(major: u32, minor: u32, cores: usize) -> usize {
        let sys = PathBuf::from(format!("/sys/dev/block/{major}:{minor}"));
        let Ok(real) = std::fs::canonicalize(&sys) else { return 1 };
        // Partitions (e.g. `nvme0n1p1`, `sda1`) inherit `queue/rotational` from their parent block device.
        let dev_dir = if real.join("queue/rotational").exists() {
            real
        } else if let Some(parent) = real.parent()
            && parent.join("queue/rotational").exists()
        {
            parent.to_path_buf()
        } else {
            return 1;
        };
        if std::fs::read_to_string(dev_dir.join("removable")).ok().is_some_and(|s| s.trim() == "1") {
            return 1;
        }
        let Ok(rot) = std::fs::read_to_string(dev_dir.join("queue/rotational")) else { return 1 };
        if rot.trim() != "0" {
            return 1;
        }
        let name = dev_dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("nvme") {
            cores.clamp(4, 16)
        } else {
            cores.clamp(4, 8)
        }
    }

    let Some((dst_dev, mut best)) = probe(dst) else { return 1 };
    for &src in folders {
        let Some((src_dev, n)) = probe(src) else { return 1 };
        if move_item && src_dev == dst_dev {
            return 1;
        }
        best = best.min(n);
    }
    best
}

#[cfg(target_os = "macos")]
fn macos_copy_threads(move_item: bool, folders: &[&Path], dst: &Path) -> usize {
    use std::collections::HashMap;
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::sync::LazyLock;

    static KNOWN: LazyLock<Mutex<HashMap<u64, usize>>> = LazyLock::new(Default::default);

    fn probe(path: &Path) -> Option<(u64, usize)> {
        let (at, meta) = existing_ancestor(path)?;
        let dev = meta.dev();
        if let Some(&n) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&dev) {
            return Some((dev, n));
        }
        let cpath = CString::new(at.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        // SAFETY: NUL-terminated path and valid `statfs` output buffer.
        if unsafe { libc::statfs(cpath.as_ptr(), &mut st) } != 0 {
            return Some((dev, 1));
        }
        let local = (st.f_flags & libc::MNT_LOCAL as u32) != 0;
        // SAFETY: `f_fstypename` is a NUL-terminated C string from `statfs`.
        let fs = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }.to_str().unwrap_or("");
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let n = if local && fs == "apfs" { cores.clamp(4, 8) } else { 1 };
        KNOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(dev, n);
        Some((dev, n))
    }

    let Some((dst_dev, mut best)) = probe(dst) else { return 1 };
    for &src in folders {
        let Some((src_dev, n)) = probe(src) else { return 1 };
        if move_item && src_dev == dst_dev {
            return 1;
        }
        best = best.min(n);
    }
    best
}

/// The root of the volume `p` is on, lowercased: `c:\`, or the folder another disk is mounted
/// on (`c:\discos\fotos\`). Uses [`wide_path`] so paths past 260 characters still resolve.
#[cfg(windows)]
pub fn volume_path(p: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let wide = wide_path(p);
    let mut out = [0u16; 1024];
    // SAFETY: `wide` ends in a NUL and `out` holds the length passed.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    let len = out.iter().position(|&c| c == 0)?;
    if ok == 0 {
        return None;
    }
    let raw = String::from_utf16_lossy(&out[..len]).to_lowercase();
    // Normalize `\\?\c:\` back to `c:\` (and `\\?\unc\server\share\` to `\\server\share\`) so
    // long and short paths on the same volume compare equal and work with
    // `GetVolumeNameForVolumeMountPointW`. Keep `\\?\volume{...}` as-is.
    let norm = if let Some(rest) = raw.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\")
        && !rest.starts_with("volume{")
    {
        rest.to_string()
    } else {
        raw
    };
    Some(norm)
}

/// How many files at once the volume whose root is `root` takes, asked of its disk once per run
/// of the app: whether it spins (a seek penalty) and the bus it's on. Whatever Windows won't say
/// counts as the safe answer, 1.
#[cfg(windows)]
fn volume_threads(root: &str) -> usize {
    use std::collections::HashMap;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::sync::LazyLock;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE, GetVolumeNameForVolumeMountPointW};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY,
        StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
    };
    /// Each volume's answer, by its `\\?\Volume{GUID}\` name.
    static KNOWN: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);

    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let mut name = [0u16; 64];
    // SAFETY: `wide` ends in a NUL and `name` holds the length passed (a volume's name is 49
    // characters and its NUL).
    if unsafe { GetVolumeNameForVolumeMountPointW(wide.as_ptr(), name.as_mut_ptr(), name.len() as u32) } == 0 {
        return 1;
    }
    let volume = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
    if let Some(&n) = KNOWN.lock().unwrap_or_else(|e| e.into_inner()).get(&volume) {
        return n;
    }
    // Opened to ask, not to read: no access asked for, so it needs no rights. Without the
    // trailing `\` the name is the volume itself, not its root folder.
    let device = std::fs::OpenOptions::new().access_mode(0).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(volume.trim_end_matches('\\'));
    let (seek_penalty, bus) = match &device {
        Ok(device) => {
            // The property `id`'s answer, as the bytes Windows wrote.
            let ask = |id: STORAGE_PROPERTY_ID| -> Option<Vec<u8>> {
                let query = STORAGE_PROPERTY_QUERY { PropertyId: id, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
                let mut out = vec![0u8; 1024];
                let mut got = 0u32;
                // SAFETY: an open handle, a query and an output buffer of the sizes passed, no
                // overlapped I/O: the call ends before it returns.
                let ok = unsafe {
                    DeviceIoControl(
                        device.as_raw_handle(),
                        IOCTL_STORAGE_QUERY_PROPERTY,
                        (&raw const query).cast(),
                        size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                        out.as_mut_ptr().cast(),
                        out.len() as u32,
                        &mut got,
                        std::ptr::null_mut(),
                    )
                };
                out.truncate(got as usize);
                (ok != 0).then_some(out)
            };
            let seek = ask(StorageDeviceSeekPenaltyProperty).and_then(|b| b.get(std::mem::offset_of!(DEVICE_SEEK_PENALTY_DESCRIPTOR, IncursSeekPenalty)).map(|&v| v != 0));
            let at = std::mem::offset_of!(STORAGE_DEVICE_DESCRIPTOR, BusType);
            let bus = ask(StorageDeviceProperty).and_then(|b| Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?)));
            (seek, bus)
        }
        Err(_) => (None, None),
    };
    drop(device);
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let n = threads_for(seek_penalty, bus, cores);
    KNOWN.lock().unwrap_or_else(|e| e.into_inner()).insert(volume, n);
    n
}

/// How many files at once a disk takes: 1 where it spins or that isn't known, a few per core on
/// an SSD, more on NVMe than on SATA/virtual SSDs, and 1 on any other bus (USB, RAID, Storage
/// Spaces, SCSI), where many at once was measured as slower or RAID drivers may misreport seek
/// penalty on spinning disks. The numbers follow RustyFiles' `threads_for_kind` (MIT,
/// gelenmedya/rustyfiles), measured there; no code of it is copied. The buses are Windows'
/// `STORAGE_BUS_TYPE`: 17 NVMe, 11 SATA, 3 ATA, 14 Virtual, 15 FileBackedVirtual.
#[cfg_attr(not(windows), allow(dead_code))]
fn threads_for(seek_penalty: Option<bool>, bus: Option<u32>, cores: usize) -> usize {
    if seek_penalty != Some(false) {
        return 1;
    }
    match bus {
        Some(17) => cores.clamp(4, 16),
        Some(11 | 3 | 14 | 15) => cores.clamp(4, 8),
        _ => 1,
    }
}

/// Reads existing entry names (normalized via [`path_key`]) in `dir` in one pass when
/// `probe_count >= 16` and `dir` has at most `probe_count * 4` entries. Returns `None` otherwise
/// so callers fall back to per-item `path_occupied`, avoiding scanning a huge destination folder
/// for a small copy. Includes dangling symlinks because `read_dir` lists directory entries directly.
pub(crate) fn dest_names_bounded(dir: &Path, probe_count: usize) -> Option<HashSet<String>> {
    if probe_count < 16 {
        return None;
    }
    let limit = probe_count.saturating_mul(4);
    let mut names = HashSet::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        if names.len() >= limit {
            return None;
        }
        names.insert(path_key(Path::new(&entry.file_name())));
    }
    Some(names)
}

/// The rows of a local copy or move of `sources` into `dst` that can share one pool of copies
/// ([`transfer_fresh`]), and those that go after, one at a time, both in selection order. A row,
/// file or folder, joins the pool only when it isn't already in `dst`, its name is free there, no
/// other row has its name, no other row is an ancestor or descendant of it (e.g. search results),
/// and, a folder, it doesn't hold `dst`: a clash asks one question at a time, and
/// [`transfer_local`] refuses a folder into itself.
pub fn split_rows(sources: &[PathBuf], dst: &Path) -> (Vec<usize>, Vec<usize>) {
    let names: Vec<Option<String>> = sources.iter().map(|p| p.file_name().map(|n| path_key(Path::new(n)))).collect();
    let mut count: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for name in names.iter().flatten() {
        *count.entry(name).or_default() += 1;
    }
    // Two items in the same parent can never be strict ancestor/descendant of one another
    // (identical paths already fail `count[n] == 1`), so the 99% single-folder selection pays O(N)
    // pointer/slice comparisons with zero extra allocations.
    let mut nested = vec![false; sources.len()];
    let same_parent_all = sources.first().is_none_or(|first| sources.iter().all(|s| s.parent() == first.parent()));
    if !same_parent_all {
        let comps: Vec<Vec<String>> = sources
            .iter()
            .map(|p| p.components().map(|c| path_key(c.as_os_str().as_ref())).collect())
            .collect();
        let mut by_path: std::collections::HashMap<&[String], Vec<usize>> = std::collections::HashMap::with_capacity(sources.len());
        for (i, c) in comps.iter().enumerate() {
            // A folder that holds `dst` will be refused in `transfer_local` without touching its
            // children, so it cannot race with descendants selected alongside it.
            if !(path_within(dst, &sources[i]) && sources[i].is_dir()) {
                by_path.entry(c.as_slice()).or_default().push(i);
            }
        }
        for (i, c) in comps.iter().enumerate() {
            for k in 1..c.len() {
                if let Some(ancestors) = by_path.get(&c[..k]) {
                    nested[i] = true;
                    for &a in ancestors {
                        nested[a] = true;
                    }
                }
            }
        }
    }
    let occupied = dest_names_bounded(dst, sources.len());
    (0..sources.len()).partition(|&i| {
        let src = &sources[i];
        let Some(key) = names[i].as_deref() else { return false };
        !nested[i]
            && count[key] == 1
            && !(path_within(dst, src) && src.is_dir())
            && !src.parent().is_some_and(|p| same_path(p, dst))
            && match &occupied {
                Some(set) => !set.contains(key),
                None => src.file_name().is_some_and(|n| !crate::conflict::path_occupied(&dst.join(n))),
            }
    })
}

/// One file to a name that isn't taken (see [`copy_file_to`]).
fn copy_file(src: &Path, to: &Path, prog: &Progress) -> std::io::Result<()> {
    copy_file_to(src, to, false, prog)
}

/// Size from which a new file is copied through a part file. Below it the copy is over in a
/// moment, and the rename would cost as much as the copy itself: half a millisecond a file
/// with Windows' real-time scan on, which made 3,000 small files take 4.3 s instead of 2.7 s.
pub const PART_FROM: u64 = 16 << 20;

/// Copies a single file `src` to `to`. A big file's bytes go to a part file beside `to`, which
/// takes `to`'s name only once whole: a copy cut short, even by the app or the command line
/// closing mid-way, leaves a `.openexplorer-part` file, never a short file under the real name
/// that a later copy would skip as already there. With `overwrite` any file goes through one, so
/// a cancelled copy never destroys the previous file; without it a file that took the name
/// meanwhile is kept and the copy fails. A Cancelar takes a file's half away in either case.
pub fn copy_file_to(src: &Path, to: &Path, overwrite: bool, prog: &Progress) -> std::io::Result<()> {
    copy_file_to_inner(src, to, overwrite, None, prog, None)
}

fn copy_file_to_inner(src: &Path, to: &Path, overwrite: bool, known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>) -> std::io::Result<()> {
    let small = match known_size {
        Some(len) => len < PART_FROM,
        None => std::fs::metadata(src).is_ok_and(|m| m.len() < PART_FROM),
    };
    if !overwrite && small {
        return copy_bytes(src, to, known_size, prog, stop);
    }
    let part = part_path(to);
    let res = copy_bytes(src, &part, known_size, prog, stop).and_then(|()| if overwrite { std::fs::rename(&part, to) } else { take_free_name(&part, to) });
    if res.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    res
}

/// Gives `part` the name `to` only while no file has it, in one step: on Windows `MoveFileExW`
/// without `MOVEFILE_REPLACE_EXISTING` fails atomically if `to` already exists (one rename, works
/// on FAT/exFAT/SMB too); elsewhere a hard link fails on a taken name, with a check+rename fallback
/// on filesystems without hard links.
#[cfg(windows)]
fn take_free_name(part: &Path, to: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS};
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (from, into) = (wide_path(part), wide_path(to));
    // SAFETY: NUL-terminated UTF-16 paths; flags=0 fails atomically when `to` already exists.
    if unsafe { MoveFileExW(from.as_ptr(), into.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if matches!(err.raw_os_error(), Some(c) if c == ERROR_ALREADY_EXISTS as i32 || c == ERROR_FILE_EXISTS as i32) {
        return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, err));
    }
    Err(err)
}

#[cfg(not(windows))]
fn take_free_name(part: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(part, to) {
        Ok(()) => {
            let _ = std::fs::remove_file(part);
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
        Err(_) if std::fs::symlink_metadata(to).is_ok() => Err(std::io::ErrorKind::AlreadyExists.into()),
        Err(_) => std::fs::rename(part, to),
    }
}

/// One file, through Windows' `CopyFile2` (as Explorer does: attributes, dates, ReFS/Dev Drive
/// block cloning, and SMB server-side copy come along), skipping the FFI progress callback for
/// known small files (< 1 MiB) and batching progress updates to >=1 MiB on larger files while
/// checking Cancelar / `stop` on every callback.
#[cfg(windows)]
fn copy_bytes(src: &Path, to: &Path, known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        COPY_FILE_FAIL_IF_EXISTS, COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_CALLBACK_STREAM_FINISHED, COPYFILE2_EXTENDED_PARAMETERS, COPYFILE2_MESSAGE,
        COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL, COPYFILE2_PROGRESS_CONTINUE, CopyFile2,
    };
    const REPORT_STEP: u64 = 1 << 20;
    struct Sent<'a> {
        prog: &'a Progress,
        stop: Option<&'a AtomicBool>,
        reported: u64,
        seen: u64,
    }
    /// Called by `CopyFile2` on chunk/stream events, on this thread.
    unsafe extern "system" fn chunk(msg: *const COPYFILE2_MESSAGE, data: *const core::ffi::c_void) -> COPYFILE2_MESSAGE_ACTION {
        // SAFETY: `msg` is valid for the callback duration and `data` is the `Sent` below.
        let (msg, sent) = unsafe { (&*msg, &mut *(data as *mut Sent)) };
        match msg.Type {
            COPYFILE2_CALLBACK_CHUNK_FINISHED => {
                // SAFETY: `Type == COPYFILE2_CALLBACK_CHUNK_FINISHED` selects `ChunkFinished`.
                let done = unsafe { msg.Info.ChunkFinished.uliTotalBytesTransferred };
                sent.seen = sent.seen.max(done);
                if done >= sent.reported.saturating_add(REPORT_STEP) {
                    sent.prog.add_bytes(done - sent.reported);
                    sent.reported = done;
                }
            }
            COPYFILE2_CALLBACK_STREAM_FINISHED => {
                // SAFETY: `Type == COPYFILE2_CALLBACK_STREAM_FINISHED` selects `StreamFinished`.
                let done = unsafe { msg.Info.StreamFinished.uliTotalBytesTransferred };
                sent.seen = sent.seen.max(done);
                if done > sent.reported {
                    sent.prog.add_bytes(done - sent.reported);
                    sent.reported = done;
                }
            }
            _ => {}
        }
        if sent.prog.cancelled() || sent.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            COPYFILE2_PROGRESS_CANCEL
        } else {
            COPYFILE2_PROGRESS_CONTINUE
        }
    }
    let aborted = || prog.cancelled() || stop.is_some_and(|s| s.load(Ordering::Relaxed));
    if aborted() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    let (from, into) = (wide_path(src), wide_path(to));
    // Known small regular files (< 1 MiB) finish in microseconds; skipping `pProgressRoutine`
    // avoids 3-4 Win32 FFI callbacks per file while still checking `aborted()` before each file.
    if let Some(len) = known_size.filter(|&s| s < REPORT_STEP) {
        let params = COPYFILE2_EXTENDED_PARAMETERS {
            dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
            dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
            pfCancel: std::ptr::null_mut(),
            pProgressRoutine: None,
            pvCallbackContext: std::ptr::null_mut(),
        };
        // SAFETY: NUL-terminated UTF-16 paths and a valid parameters struct.
        let hr = unsafe { CopyFile2(from.as_ptr(), into.as_ptr(), &params) };
        if hr >= 0 {
            prog.add_bytes(len);
            return Ok(());
        } else if aborted() {
            return Err(std::io::ErrorKind::Interrupted.into());
        } else {
            let code = if (hr as u32 & 0xFFFF_0000) == 0x8007_0000 { (hr & 0xFFFF) as i32 } else { hr };
            return Err(std::io::Error::from_raw_os_error(code));
        }
    }
    let mut sent = Sent { prog, stop, reported: 0, seen: 0 };
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: COPY_FILE_FAIL_IF_EXISTS,
        pfCancel: std::ptr::null_mut(),
        pProgressRoutine: Some(chunk),
        pvCallbackContext: (&raw mut sent).cast(),
    };
    // SAFETY: NUL-terminated UTF-16 paths and a valid parameters struct whose context outlives the call.
    let hr = unsafe { CopyFile2(from.as_ptr(), into.as_ptr(), &params) };
    if hr >= 0 {
        if sent.seen > sent.reported {
            prog.add_bytes(sent.seen - sent.reported);
        }
        Ok(())
    } else if aborted() {
        Err(std::io::ErrorKind::Interrupted.into())
    } else {
        // Convert Win32 HRESULT (`0x8007xxxx`) back to a Win32 error code so `ErrorKind` matches.
        let code = if (hr as u32 & 0xFFFF_0000) == 0x8007_0000 { (hr & 0xFFFF) as i32 } else { hr };
        Err(std::io::Error::from_raw_os_error(code))
    }
}

/// `p`, NUL-ended, as Windows' own calls take it. A path near 260 characters goes whole behind
/// `\\?\`, as Rust's file calls pass it: a part file's longer name can be what crosses the limit.
#[cfg(windows)]
fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |p: &Path| p.as_os_str().encode_wide().collect::<Vec<u16>>();
    let mut w = wide(p);
    if (w.len() >= 248 || p.is_relative())
        && let Ok(full) = std::path::absolute(p)
        && full.as_os_str().len() >= 248
    {
        let full = wide(&full);
        let slash = u16::from(b'\\');
        w = match full.as_slice() {
            // Already `\\?\…` or `\\.\…`.
            [a, b, c, ..] if *a == slash && *b == slash && (*c == u16::from(b'?') || *c == u16::from(b'.')) => full,
            // `\\server\share\…` becomes `\\?\UNC\server\share\…`.
            [a, b, rest @ ..] if *a == slash && *b == slash => r"\\?\UNC\".encode_utf16().chain(rest.iter().copied()).collect(),
            _ => r"\\?\".encode_utf16().chain(full).collect(),
        };
    }
    w.push(0);
    w
}

/// One file, through macOS' own copy (as Finder does: a clone on the same APFS volume, extended
/// attributes and dates come along), reporting each chunk and stopping, with the partial file
/// removed, on Cancelar or `stop`. A name taken meanwhile fails, as on Windows.
#[cfg(target_os = "macos")]
fn copy_bytes(src: &Path, to: &Path, _known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>) -> std::io::Result<()> {
    use libc::{c_char, c_int, c_void, copyfile_state_t};
    use std::os::unix::ffi::OsStrExt;
    struct Sent<'a> {
        prog: &'a Progress,
        stop: Option<&'a AtomicBool>,
        bytes: u64,
    }
    /// Called by copyfile between chunks, on this thread.
    extern "C" fn chunk(what: c_int, stage: c_int, state: copyfile_state_t, _: *const c_char, _: *const c_char, data: *mut c_void) -> c_int {
        // SAFETY: `data` is the `Sent` below, alive for the whole call.
        let sent = unsafe { &mut *(data as *mut Sent) };
        let mut done: libc::off_t = 0;
        // SAFETY: the state copyfile is running, read into an off_t as COPIED is.
        if what == libc::COPYFILE_COPY_DATA
            && stage == libc::COPYFILE_PROGRESS
            && unsafe { libc::copyfile_state_get(state, libc::COPYFILE_STATE_COPIED as u32, (&raw mut done).cast()) } == 0
            && done.max(0) as u64 > sent.bytes
        {
            sent.prog.add_bytes(done as u64 - sent.bytes);
            sent.bytes = done as u64;
        }
        if sent.prog.cancelled() || sent.stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            libc::COPYFILE_QUIT
        } else {
            libc::COPYFILE_CONTINUE
        }
    }
    let aborted = || prog.cancelled() || stop.is_some_and(|s| s.load(Ordering::Relaxed));
    // A clone is done in one step and calls `chunk` never: a Cancelar already given stops it here.
    if aborted() {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    // A link is copied as what it points to, as before; the clone would copy the link itself.
    // Skip `canonicalize` on regular files to avoid an extra path walk per file, and reuse the
    // single metadata read for both `len` and `modified`.
    let sym = std::fs::symlink_metadata(src)?;
    let (real, meta) = if sym.file_type().is_symlink() {
        let resolved = std::fs::canonicalize(src)?;
        let m = std::fs::metadata(&resolved)?;
        (std::borrow::Cow::Owned(resolved), m)
    } else {
        (std::borrow::Cow::Borrowed(src), sym)
    };
    let len = meta.len();
    let mtime = meta.modified().ok();
    let from = std::ffi::CString::new(real.as_os_str().as_bytes())?;
    let into = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    let mut sent = Sent { prog, stop, bytes: 0 };
    // SAFETY: a fresh state, given the callback and its data, freed below.
    let state = unsafe { libc::copyfile_state_alloc() };
    let cb: extern "C" fn(c_int, c_int, copyfile_state_t, *const c_char, *const c_char, *mut c_void) -> c_int = chunk;
    // SAFETY: NUL-terminated paths, and a callback whose data outlives the call.
    let (ok, err) = unsafe {
        libc::copyfile_state_set(state, libc::COPYFILE_STATE_STATUS_CB as u32, cb as *const c_void);
        libc::copyfile_state_set(state, libc::COPYFILE_STATE_STATUS_CTX as u32, (&raw mut sent).cast());
        let ok = libc::copyfile(from.as_ptr(), into.as_ptr(), state, libc::COPYFILE_CLONE);
        let err = std::io::Error::last_os_error();
        libc::copyfile_state_free(state);
        (ok, err)
    };
    if ok == 0 {
        // A clone reports no chunks.
        prog.add_bytes(len.saturating_sub(sent.bytes));
        keep_date(to, mtime);
        return Ok(());
    }
    // The name taken by another file: that one stays.
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        return Err(err);
    }
    let _ = std::fs::remove_file(to);
    Err(if aborted() { std::io::ErrorKind::Interrupted.into() } else { err })
}

/// One file, in chunks the kernel copies itself where it can (a clone on Btrfs or XFS), reporting
/// each and stopping, with the partial file removed, on Cancelar or `stop`. A name taken
/// meanwhile fails, as on Windows. Its permissions and date come along: the copy would otherwise
/// be dated now and read as newer than what it was copied from.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_bytes(src: &Path, to: &Path, _known_size: Option<u64>, prog: &Progress, stop: Option<&AtomicBool>) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::fs::PermissionsExt;
    let from = std::fs::File::open(src)?;
    let meta = from.metadata()?;
    let into = std::fs::File::options().write(true).create_new(true).mode(meta.permissions().mode()).open(to)?;
    let res = copy_chunks(&from, &into, meta.len(), prog, stop);
    if res.is_ok() {
        let _ = into.set_permissions(meta.permissions());
        if let Ok(at) = meta.modified() {
            let _ = into.set_modified(at);
        }
        return Ok(());
    }
    drop(into);
    let _ = std::fs::remove_file(to);
    res
}

/// The bytes of `from` onto the end of `into`, a chunk at a time, Cancelar and `stop` checked
/// between them.
#[cfg(all(unix, not(target_os = "macos")))]
fn copy_chunks(from: &std::fs::File, into: &std::fs::File, len: u64, prog: &Progress, stop_flag: Option<&AtomicBool>) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let stop = || {
        if prog.cancelled() || stop_flag.is_some_and(|s| s.load(Ordering::Relaxed)) {
            Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    // The kernel copies by itself where it can: within one file system (a clone on Btrfs or
    // XFS), else from its cache to another one, as the system's own copy does.
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let (src, dst) = (from.as_raw_fd(), into.as_raw_fd());
        // On Btrfs/XFS/OCFS2, `FICLONE` clones the entire file in one syscall instead of 8 MiB
        // `copy_file_range` loops. Unsupported filesystems return EXDEV/EOPNOTSUPP/EINVAL and fall
        // straight through to `copy_file_range`.
        if len > 0 {
            stop()?;
            // `_IOW(0x94, 9, int)` from `linux/fs.h`.
            const FICLONE: libc::c_ulong = 0x4004_9409;
            // SAFETY: two open regular file descriptors; `FICLONE` takes `src` fd as value.
            if unsafe { libc::ioctl(dst, FICLONE as _, src) } == 0 {
                prog.add_bytes(len);
                return Ok(());
            }
        }
        let mut sent = 0u64;
        for within in [true, false] {
            loop {
                stop()?;
                // SAFETY: two open files; no offsets given, so each one's own position moves.
                let n = unsafe {
                    if within {
                        libc::copy_file_range(src, std::ptr::null_mut(), dst, std::ptr::null_mut(), 8 << 20, 0)
                    } else {
                        libc::sendfile(dst, src, std::ptr::null_mut(), 8 << 20)
                    }
                };
                if n > 0 {
                    prog.add_bytes(n as u64);
                    sent += n as u64;
                    continue;
                }
                if n == 0 && sent > 0 {
                    return Ok(());
                }
                // Nothing copied yet: an empty file, or a place this way can't serve (another
                // kind of disk, a network folder), which the next way, or reading and writing,
                // serves.
                if n == 0 {
                    break;
                }
                let e = std::io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EINTR) => {}
                    Some(libc::ENOSYS | libc::EXDEV | libc::EOPNOTSUPP | libc::EINVAL | libc::EPERM | libc::EBADF) if sent == 0 => break,
                    _ => return Err(e),
                }
            }
        }
    }
    let mut buf = vec![0u8; len.clamp(1, 1 << 20) as usize];
    let (mut from, mut into) = (from, into);
    loop {
        stop()?;
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        into.write_all(&buf[..n])?;
        prog.add_bytes(n as u64);
    }
}

/// Gives the file at `path` the modification time `at`, when there is one. A place that keeps
/// no dates (some network folders) leaves the file as it is. Elsewhere than on Windows a date
/// is set through a file opened only to read, which a read-only copy allows its owner.
#[cfg_attr(windows, allow(dead_code))]
pub fn keep_date(path: &Path, at: Option<std::time::SystemTime>) {
    if let Some(at) = at
        && let Ok(file) = std::fs::File::options().read(!cfg!(windows)).write(cfg!(windows)).open(path)
    {
        let _ = file.set_modified(at);
    }
}

/// Result of a conflict-aware local transfer.
#[derive(Debug, PartialEq, Eq)]
pub enum TransferOutcome {
    Skipped,
    Copied { made: PathBuf, replaced: bool },
    Moved { from: PathBuf, to: PathBuf, replaced: bool },
    Merged,
}

/// Copies or moves `src` into `dst`, resolving destination collisions with `resolver`.
/// Same-folder copies auto-rename without prompting; folders meeting folders merge.
#[cfg(test)]
pub fn transfer_local(src: &Path, dst: &Path, move_item: bool, prog: &Progress, resolver: Option<&crate::conflict::Resolver>) -> Result<TransferOutcome, String> {
    transfer_local_capped(src, dst, move_item, prog, resolver, None)
}

/// [`transfer_local`], optionally capping folder copy threads with `max_threads`.
pub(crate) fn transfer_local_capped(
    src: &Path,
    dst: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    max_threads: Option<usize>,
) -> Result<TransferOutcome, String> {
    use crate::conflict::{self, Decision, FileInfo};
    let name = src.file_name().ok_or(t!("ops.item_has_no_name"))?.to_string_lossy().into_owned();
    if !move_item && src.parent().is_some_and(|p| same_path(p, dst)) {
        return copy_into_capped(src, dst, prog, max_threads).map(|made| TransferOutcome::Copied { made, replaced: false });
    }
    if move_item && src.parent().is_some_and(|p| same_path(p, dst)) {
        return Ok(TransferOutcome::Moved { from: src.to_path_buf(), to: src.to_path_buf(), replaced: false });
    }
    if src.is_dir() && path_within(dst, src) {
        return Err(if move_item {
            tr!("common.cant_move_the_folder_name", name)
        } else {
            tr!("common.cant_copy_the_folder_name", name)
        });
    }
    let to = dst.join(&name);
    if !crate::conflict::path_occupied(&to) {
        return if move_item {
            move_into_capped(src, dst, prog, max_threads).map(|to| TransferOutcome::Moved { from: src.to_path_buf(), to, replaced: false })
        } else {
            copy_tree_capped(src, &to, prog, max_threads)
                .map(|_| TransferOutcome::Copied { made: to.clone(), replaced: false })
                .map_err(|e| failed(e, &to, src.is_dir(), &tr!("ops.couldnt_copy_name", name)))
        };
    }
    if src.is_dir() && to.is_dir() {
        let mut kept = false;
        merge_local_dir(src, &to, move_item, prog, resolver, max_threads, &mut kept)?;
        if move_item && !kept {
            let _ = std::fs::remove_dir(src);
        }
        return Ok(TransferOutcome::Merged);
    }
    let Some(res) = resolver else {
        return if move_item {
            move_into_capped(src, dst, prog, max_threads).map(|to| TransferOutcome::Moved { from: src.to_path_buf(), to, replaced: false })
        } else {
            copy_into_capped(src, dst, prog, max_threads).map(|made| TransferOutcome::Copied { made, replaced: false })
        };
    };
    let src_info = FileInfo::local(src).unwrap_or_else(|| FileInfo {
        name: name.clone(),
        place: src.parent().map(|p| p.display().to_string()).unwrap_or_default(),
        is_dir: src.is_dir(),
        size: None,
        modified: None,
        kind: conflict::kind_of(&name, src.is_dir(), None),
    });
    let dst_info = FileInfo::local(&to).unwrap_or_else(|| FileInfo {
        name: name.clone(),
        place: dst.display().to_string(),
        is_dir: to.is_dir(),
        size: None,
        modified: None,
        kind: conflict::kind_of(&name, to.is_dir(), None),
    });
    let free = conflict::numbered_local(dst, &name, src.is_dir(), &|_| false);
    let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| name.clone());
    let src_ref = (!src.is_dir()).then(|| crate::compare::CompareRef::Local(src.to_path_buf()));
    let dst_ref = (!to.is_dir()).then(|| crate::compare::CompareRef::Local(to.clone()));
    match res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed, || prog.cancelled()) {
        Decision::Cancel => Err(CANCELLED.into()),
        Decision::Skip => {
            prog.skip();
            Ok(TransferOutcome::Skipped)
        }
        Decision::Replace if !src.is_dir() && !to.is_dir() => transfer_local_file(src, &to, &name, move_item, true, prog).map(|(target, replaced)| {
            if move_item {
                TransferOutcome::Moved { from: src.to_path_buf(), to: target, replaced }
            } else {
                TransferOutcome::Copied { made: target, replaced }
            }
        }),
        Decision::KeepBoth | Decision::Replace => {
            if move_item {
                if std::fs::rename(src, &free).is_ok() {
                    return Ok(TransferOutcome::Moved { from: src.to_path_buf(), to: free, replaced: false });
                }
                copy_tree_capped(src, &free, prog, max_threads).map_err(|e| failed(e, &free, src.is_dir(), &tr!("ops.couldnt_move_name", name)))?;
                let removed = if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
                removed
                    .map(|_| TransferOutcome::Moved { from: src.to_path_buf(), to: free, replaced: false })
                    .map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))
            } else {
                copy_tree_capped(src, &free, prog, max_threads)
                    .map(|_| TransferOutcome::Copied { made: free.clone(), replaced: false })
                    .map_err(|e| failed(e, &free, src.is_dir(), &tr!("ops.couldnt_copy_name", name)))
            }
        }
    }
}

fn transfer_local_file(src: &Path, to: &Path, name: &str, move_item: bool, overwrite: bool, prog: &Progress) -> Result<(PathBuf, bool), String> {
    if move_item {
        if std::fs::rename(src, to).is_ok() {
            return Ok((to.to_path_buf(), overwrite));
        }
        copy_file_to(src, to, overwrite, prog).map_err(|e| {
            if e.kind() == std::io::ErrorKind::Interrupted {
                CANCELLED.into()
            } else {
                tr!("ops.couldnt_move_name_error", name, error = e)
            }
        })?;
        std::fs::remove_file(src).map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))?;
        Ok((to.to_path_buf(), overwrite))
    } else {
        copy_file_to(src, to, overwrite, prog).map_err(|e| {
            if e.kind() == std::io::ErrorKind::Interrupted {
                CANCELLED.into()
            } else {
                tr!("ops.couldnt_copy_name_error", name, error = e)
            }
        })?;
        Ok((to.to_path_buf(), overwrite))
    }
}

fn merge_local_dir(
    src: &Path,
    to: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    max_threads: Option<usize>,
    kept: &mut bool,
) -> Result<(), String> {
    let n = copy_threads_for_folders(move_item, &[src], to, max_threads);
    if n > 1 {
        return merge_local_dir_parallel(src, to, move_item, prog, resolver, n, kept);
    }
    merge_local_dir_in_turn(src, to, move_item, prog, resolver, max_threads, kept)
}

/// Splits `in_turn` (rows not eligible for [`transfer_fresh`]) into existing-folder merges that
/// can share one parallel [`transfer_merged`] pool, and all remaining rows that must still run
/// one at a time in selection order. A row joins `merges` only when its name is unique across all
/// `sources`, it isn't nested with another row in `sources`, it isn't already in `dst` or holding
/// `dst`, and both `src` and `dst.join(name)` are directories.
pub(crate) fn split_merge_rows(sources: &[PathBuf], in_turn: &[usize], dst: &Path) -> (Vec<usize>, Vec<usize>) {
    if in_turn.len() <= 1 {
        return (Vec::new(), in_turn.to_vec());
    }
    let names: Vec<Option<String>> = sources.iter().map(|p| p.file_name().map(|n| path_key(Path::new(n)))).collect();
    let mut count: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for name in names.iter().flatten() {
        *count.entry(name).or_default() += 1;
    }
    let same_parent_all = sources.first().is_none_or(|first| sources.iter().all(|s| s.parent() == first.parent()));
    if !same_parent_all {
        // Multi-parent selections (search results) keep existing-folder merges sequential so
        // nested ancestor/descendant rows stay strictly ordered.
        return (Vec::new(), in_turn.to_vec());
    }
    in_turn.iter().copied().partition(|&i| {
        let src = &sources[i];
        let Some(key) = names[i].as_deref() else { return false };
        let Some(name) = src.file_name() else { return false };
        count[key] == 1
            && !src.parent().is_some_and(|p| same_path(p, dst))
            && src.is_dir()
            && !path_within(dst, src)
            && dst.join(name).is_dir()
    })
}

/// Shared plan for merging one existing folder `src` into `to` in parallel.
struct MergeConflict {
    src_dir: PathBuf,
    child_src: PathBuf,
    child_name: String,
    to_dir: PathBuf,
    child_to: PathBuf,
    child_is_dir: bool,
    known_size: Option<u64>,
}

#[derive(Default)]
struct MergePlan {
    files: Vec<FileTask>,
    fresh_dirs: Vec<(PathBuf, PathBuf)>,
    move_files: Vec<PathBuf>,
    merged_dirs: Vec<PathBuf>,
    conflicts: Vec<MergeConflict>,
    total_bytes: u64,
}

fn collect_merge(src_dir: &Path, to_dir: &Path, prog: &Progress, plan: &mut MergePlan) -> Result<(), String> {
    let mut raw = Vec::new();
    let entries = std::fs::read_dir(src_dir).map_err(|e| tr!("ops.couldnt_read_src_error", src = src_dir.display(), error = e))?;
    for entry in entries {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let entry = entry.map_err(|e| tr!("ops.couldnt_read_src_error", src = src_dir.display(), error = e))?;
        raw.push(entry);
    }
    let occupied = dest_names_bounded(to_dir, raw.len());
    for entry in raw {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let child_src = entry.path();
        let os_name = entry.file_name();
        let child_name = os_name.to_string_lossy().into_owned();
        let child_to = to_dir.join(&os_name);
        let ft = entry.file_type().ok();
        let is_symlink = ft.as_ref().is_some_and(|t| t.is_symlink());
        let child_is_dir = match ft {
            Some(t) if !is_symlink => t.is_dir(),
            _ => child_src.is_dir(),
        };
        let is_taken = match &occupied {
            Some(set) => set.contains(&path_key(Path::new(&os_name))),
            None => crate::conflict::path_occupied(&child_to),
        };
        if !is_taken {
            if child_is_dir {
                plan.fresh_dirs.push((child_src, child_to));
            } else {
                let known_size = if is_symlink { None } else { entry.metadata().map(|m| m.len()).ok() };
                plan.total_bytes = plan.total_bytes.saturating_add(known_size.unwrap_or(0));
                plan.move_files.push(child_src.clone());
                plan.files.push(FileTask { src: child_src, to: child_to, known_size, overwrite: false });
            }
            continue;
        }
        if child_is_dir && child_to.is_dir() {
            collect_merge(&child_src, &child_to, prog, plan)?;
            plan.merged_dirs.push(child_src);
            continue;
        }
        let known_size = if child_is_dir || is_symlink { None } else { entry.metadata().map(|m| m.len()).ok() };
        plan.total_bytes = plan.total_bytes.saturating_add(known_size.unwrap_or(0));
        plan.conflicts.push(MergeConflict {
            src_dir: src_dir.to_path_buf(),
            child_src,
            child_name,
            to_dir: to_dir.to_path_buf(),
            child_to,
            child_is_dir,
            known_size,
        });
    }
    Ok(())
}

fn resolve_merge_conflicts(
    plan: &mut MergePlan,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    kept: &mut bool,
    unsize_on_skip: bool,
) -> Result<(), String> {
    use crate::conflict::{self, Choice, Decision, FileInfo};
    let conflicts = std::mem::take(&mut plan.conflicts);
    let mut deferred_keep_both: Vec<(MergeConflict, PathBuf)> = Vec::new();
    let mut reserved: HashSet<String> = HashSet::new();
    for item in conflicts {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let Some(res) = resolver else {
            let free = unique_where(&item.to_dir, &item.child_name, &|p| reserved.contains(&path_key(p)));
            reserved.insert(path_key(&free));
            if item.child_is_dir {
                plan.fresh_dirs.push((item.child_src, free));
            } else {
                plan.move_files.push(item.child_src.clone());
                plan.files.push(FileTask { src: item.child_src, to: free, known_size: item.known_size, overwrite: false });
            }
            continue;
        };
        // Fast path when a batch-wide policy is already active: avoid per-item `FileInfo::local`
        // and `numbered_local` metadata probes on thousands of skipped/replaced files.
        match res.policy() {
            Some(Choice::Skip) => {
                *kept = true;
                let skip_bytes = item.known_size.unwrap_or_else(|| if unsize_on_skip { measure(&item.child_src, &|| prog.cancelled()) } else { 0 });
                plan.total_bytes = plan.total_bytes.saturating_sub(item.known_size.unwrap_or(0));
                if unsize_on_skip {
                    prog.unsize(skip_bytes);
                }
                continue;
            }
            Some(Choice::Replace) if !item.child_is_dir && !item.child_to.is_dir() => {
                plan.move_files.push(item.child_src.clone());
                plan.files.push(FileTask { src: item.child_src, to: item.child_to, known_size: item.known_size, overwrite: true });
                continue;
            }
            _ => {}
        }
        let src_info = FileInfo::local(&item.child_src).unwrap_or_else(|| FileInfo {
            name: item.child_name.clone(),
            place: item.src_dir.display().to_string(),
            is_dir: item.child_is_dir,
            size: item.known_size,
            modified: None,
            kind: conflict::kind_of(&item.child_name, item.child_is_dir, None),
        });
        let dst_info = FileInfo::local(&item.child_to).unwrap_or_else(|| FileInfo {
            name: item.child_name.clone(),
            place: item.to_dir.display().to_string(),
            is_dir: item.child_to.is_dir(),
            size: None,
            modified: None,
            kind: conflict::kind_of(&item.child_name, item.child_to.is_dir(), None),
        });
        let free = conflict::numbered_local(&item.to_dir, &item.child_name, item.child_is_dir, &|p| reserved.contains(&path_key(p)));
        let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| item.child_name.clone());
        let src_ref = (!item.child_is_dir).then(|| crate::compare::CompareRef::Local(item.child_src.clone()));
        let dst_ref = (!item.child_to.is_dir()).then(|| crate::compare::CompareRef::Local(item.child_to.clone()));
        match res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed, || prog.cancelled()) {
            Decision::Cancel => return Err(CANCELLED.into()),
            Decision::Skip => {
                *kept = true;
                let skip_bytes = item.known_size.unwrap_or_else(|| if unsize_on_skip { measure(&item.child_src, &|| prog.cancelled()) } else { 0 });
                plan.total_bytes = plan.total_bytes.saturating_sub(item.known_size.unwrap_or(0));
                if unsize_on_skip {
                    prog.unsize(skip_bytes);
                }
            }
            Decision::Replace if !item.child_is_dir && !item.child_to.is_dir() => {
                plan.move_files.push(item.child_src.clone());
                plan.files.push(FileTask { src: item.child_src, to: item.child_to, known_size: item.known_size, overwrite: true });
            }
            Decision::KeepBoth | Decision::Replace => {
                reserved.insert(path_key(&free));
                deferred_keep_both.push((item, free));
            }
        }
    }
    for (item, free) in deferred_keep_both {
        if item.child_is_dir {
            plan.fresh_dirs.push((item.child_src, free));
        } else {
            plan.move_files.push(item.child_src.clone());
            plan.files.push(FileTask { src: item.child_src, to: free, known_size: item.known_size, overwrite: false });
        }
    }
    Ok(())
}

/// Merges multiple existing-folder rows into `dst` using one shared `n`-thread [`copy_files`] pool
/// (analogous to [`transfer_fresh`], preserving cross-folder NTFS interleaving across all merged
/// folders instead of serializing one folder after another).
pub(crate) fn transfer_merged(
    rows: &[(&Path, &Progress)],
    dst: &Path,
    move_item: bool,
    resolver: Option<&crate::conflict::Resolver>,
    n: usize,
    done: &(dyn Fn(usize, Result<TransferOutcome, String>) + Sync),
) {
    let pooled = rows.len() > 1;
    struct Prepared<'a> {
        row_idx: usize,
        src: &'a Path,
        prog: &'a Progress,
        plan: MergePlan,
        kept: bool,
        created_dirs: Vec<PathBuf>,
    }
    let cleanup_created = |dirs: &[PathBuf]| {
        for dir in dirs {
            if dir.is_dir() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    };
    // Phase 1: walk each folder's existing merge structure in parallel.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = n.min(rows.len()).max(1);
    let collected: Mutex<Vec<(usize, Result<MergePlan, String>)>> = Mutex::new(Vec::with_capacity(rows.len()));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= rows.len() {
                        break;
                    }
                    let (src, prog) = rows[i];
                    let res = if prog.cancelled() {
                        Err(CANCELLED.into())
                    } else if let Some(name) = src.file_name() {
                        let to = dst.join(name);
                        let mut plan = MergePlan::default();
                        collect_merge(src, &to, prog, &mut plan).map(|()| plan)
                    } else {
                        Err(t!("ops.item_has_no_name").into())
                    };
                    local.push((i, res));
                }
                if !local.is_empty() {
                    collected.lock().unwrap_or_else(|e| e.into_inner()).extend(local);
                }
            });
        }
    });
    let mut walked = collected.into_inner().unwrap_or_else(|e| e.into_inner());
    walked.sort_by_key(|(i, _)| *i);

    // Phase 2: resolve conflicts sequentially in selection order before creating/writing files.
    let mut prepared: Vec<Prepared<'_>> = Vec::with_capacity(walked.len());
    for (i, res) in walked {
        let (src, prog) = rows[i];
        let mut plan = match res {
            Ok(p) => p,
            Err(e) => {
                done(i, Err(e));
                continue;
            }
        };
        let mut kept = false;
        if let Err(e) = resolve_merge_conflicts(&mut plan, prog, resolver, &mut kept, false) {
            done(i, Err(e));
            continue;
        }
        prepared.push(Prepared { row_idx: i, src, prog, plan, kept, created_dirs: Vec::new() });
    }

    // Phase 3: gather any fresh subdirectories across rows (creating their folder skeletons and
    // adding their sizes), then set each row's total size once.
    let mut pool: Vec<(&Progress, Vec<FileTask>)> = Vec::with_capacity(prepared.len());
    let mut meta_pool: Vec<Prepared<'_>> = Vec::with_capacity(prepared.len());
    for mut item in prepared {
        let mut failed_gather: Option<String> = None;
        let fresh_dirs = item.plan.fresh_dirs.clone();
        for (s, d) in &fresh_dirs {
            let mut bytes = 0u64;
            let mut made = false;
            let res = gather(s, d, item.prog, &mut item.plan.files, &mut bytes, &mut made, 1);
            if made {
                item.created_dirs.push(d.clone());
            }
            item.plan.total_bytes = item.plan.total_bytes.saturating_add(bytes);
            if let Err(e) = res {
                if e.kind() == std::io::ErrorKind::Interrupted || item.prog.cancelled() {
                    cleanup_created(&item.created_dirs);
                    failed_gather = Some(CANCELLED.into());
                } else {
                    let child_name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let what = if move_item {
                        tr!("ops.couldnt_move_child_name", child_name)
                    } else {
                        tr!("ops.couldnt_copy_child_name", child_name)
                    };
                    failed_gather = Some(format!("{what}: {e}"));
                }
                break;
            }
        }
        if let Some(err) = failed_gather {
            done(item.row_idx, Err(err));
            continue;
        }
        item.prog.size(item.plan.total_bytes);
        if item.plan.files.is_empty() {
            let began = (if pooled { item.prog.begin_pooled() } else { item.prog.begin() }) && !item.prog.cancelled();
            if !began {
                cleanup_created(&item.created_dirs);
                done(item.row_idx, Err(CANCELLED.into()));
                continue;
            }
            if move_item {
                let mut err = None;
                for (s, _) in &item.plan.fresh_dirs {
                    if let Err(e) = std::fs::remove_dir_all(s) {
                        let child_name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        err = Some(tr!("ops.child_name_was_copied_but", child_name, error = e));
                        break;
                    }
                }
                if let Some(e) = err {
                    done(item.row_idx, Err(e));
                    continue;
                }
                for dir in &item.plan.merged_dirs {
                    let _ = std::fs::remove_dir(dir);
                }
                if !item.kept {
                    let _ = std::fs::remove_dir(item.src);
                }
            }
            done(item.row_idx, Ok(TransferOutcome::Merged));
            continue;
        }
        let files = std::mem::take(&mut item.plan.files);
        pool.push((item.prog, files));
        meta_pool.push(item);
    }

    // Phase 4: copy every merged folder's files in one shared interleaved pool.
    copy_files(
        &pool,
        n,
        &|r| {
            if pooled {
                pool[r].0.begin_pooled();
            } else {
                pool[r].0.begin();
            }
        },
        &|r, res| {
            let item = &meta_pool[r];
            let outcome = match res {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted || item.prog.cancelled() => {
                    cleanup_created(&item.created_dirs);
                    Err(CANCELLED.into())
                }
                Err(e) => {
                    let name = item.src.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let what = if move_item { tr!("ops.couldnt_move_name", name) } else { tr!("ops.couldnt_copy_name", name) };
                    Err(format!("{what}: {e}"))
                }
                Ok(()) => {
                    let mut move_err = None;
                    if move_item {
                        for f in &item.plan.move_files {
                            if let Err(e) = std::fs::remove_file(f) {
                                let child_name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                move_err = Some(tr!("ops.child_name_was_copied_but", child_name, error = e));
                                break;
                            }
                        }
                        if move_err.is_none() {
                            for (s, _) in &item.plan.fresh_dirs {
                                if let Err(e) = std::fs::remove_dir_all(s) {
                                    let child_name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                    move_err = Some(tr!("ops.child_name_was_copied_but", child_name, error = e));
                                    break;
                                }
                            }
                        }
                        if move_err.is_none() {
                            for dir in &item.plan.merged_dirs {
                                let _ = std::fs::remove_dir(dir);
                            }
                            if !item.kept {
                                let _ = std::fs::remove_dir(item.src);
                            }
                        }
                    }
                    match move_err {
                        Some(e) => Err(e),
                        None => Ok(TransferOutcome::Merged),
                    }
                }
            };
            done(item.row_idx, outcome);
        },
    );
    if pooled && let Some((_, prog)) = rows.iter().find(|(_, p)| p.has_wake()) {
        prog.wake_now();
    }
}

/// Merges `src` into existing folder `to` using `n` threads in one shared [`copy_files`] pool:
/// collects fresh files, fresh subdirectories, and conflicting items across the merge tree (using
/// bounded `read_dir` checks on each destination directory), resolves conflicts sequentially in
/// deterministic order (so interactive dialogs still arrive one by one and Cancel aborts before
/// writing), then copies all fresh files, fresh subtrees, and approved file replacements together.
/// On `move_item`, sources are removed only after the parallel copy succeeds whole.
fn merge_local_dir_parallel(
    src: &Path,
    to: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    n: usize,
    kept: &mut bool,
) -> Result<(), String> {
    let mut plan = MergePlan::default();
    collect_merge(src, to, prog, &mut plan)?;
    resolve_merge_conflicts(&mut plan, prog, resolver, kept, true)?;

    // Gather fresh subdirectories (creating their folder skeletons) in parallel when multiple exist.
    let mut created_dirs: Vec<PathBuf> = Vec::with_capacity(plan.fresh_dirs.len());
    let cleanup_created = |dirs: &[PathBuf]| {
        for dir in dirs {
            if dir.is_dir() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    };
    if !plan.fresh_dirs.is_empty() {
        let mut gather_err: Option<(String, std::io::Error)> = None;
        if plan.fresh_dirs.len() == 1 {
            let (ref s, ref d) = plan.fresh_dirs[0];
            let mut bytes = 0u64;
            let mut made = false;
            let res = gather(s, d, prog, &mut plan.files, &mut bytes, &mut made, n);
            if made {
                created_dirs.push(d.clone());
            }
            if let Err(e) = res {
                let name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                gather_err = Some((name, e));
            }
        } else {
            use std::sync::atomic::AtomicUsize;
            let next = AtomicUsize::new(0);
            let workers = n.min(plan.fresh_dirs.len());
            let stop = AtomicBool::new(false);
            let collected_files: Mutex<Vec<FileTask>> = Mutex::new(Vec::new());
            let collected_dirs: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
            let first_err: Mutex<Option<(String, std::io::Error)>> = Mutex::new(None);
            std::thread::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(|| {
                        let mut local_files = Vec::new();
                        let mut local_dirs = Vec::new();
                        loop {
                            if stop.load(Ordering::Acquire) || prog.cancelled() {
                                break;
                            }
                            let idx = next.fetch_add(1, Ordering::Relaxed);
                            let Some((s, d)) = plan.fresh_dirs.get(idx) else { break };
                            let mut bytes = 0u64;
                            let mut made = false;
                            let res = gather(s, d, prog, &mut local_files, &mut bytes, &mut made, 1);
                            if made {
                                local_dirs.push(d.clone());
                            }
                            if let Err(e) = res {
                                let mut g = first_err.lock().unwrap_or_else(|e| e.into_inner());
                                if g.is_none() {
                                    let name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                                    *g = Some((name, e));
                                }
                                stop.store(true, Ordering::Release);
                                break;
                            }
                        }
                        if !local_files.is_empty() {
                            collected_files.lock().unwrap_or_else(|e| e.into_inner()).extend(local_files);
                        }
                        if !local_dirs.is_empty() {
                            collected_dirs.lock().unwrap_or_else(|e| e.into_inner()).extend(local_dirs);
                        }
                    });
                }
            });
            plan.files.extend(collected_files.into_inner().unwrap_or_else(|e| e.into_inner()));
            created_dirs.extend(collected_dirs.into_inner().unwrap_or_else(|e| e.into_inner()));
            gather_err = first_err.into_inner().unwrap_or_else(|e| e.into_inner());
        }
        if prog.cancelled() {
            cleanup_created(&created_dirs);
            return Err(CANCELLED.into());
        }
        if let Some((name, e)) = gather_err {
            if e.kind() == std::io::ErrorKind::Interrupted {
                cleanup_created(&created_dirs);
                return Err(CANCELLED.into());
            }
            let what = if move_item {
                tr!("ops.couldnt_move_child_name", child_name = name)
            } else {
                tr!("ops.couldnt_copy_child_name", child_name = name)
            };
            return Err(format!("{what}: {e}"));
        }
    }

    // Copy every fresh file, fresh subtree file, and approved overwrite in one shared pool.
    if !plan.files.is_empty() {
        let result = Mutex::new(Err(std::io::ErrorKind::Interrupted.into()));
        copy_files(&[(prog, plan.files)], n, &|_| {}, &|_, res| {
            *result.lock().unwrap_or_else(|e| e.into_inner()) = res;
        });
        let res = result.into_inner().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = res {
            if e.kind() == std::io::ErrorKind::Interrupted || prog.cancelled() {
                cleanup_created(&created_dirs);
                return Err(CANCELLED.into());
            }
            let name = src.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let what = if move_item { tr!("ops.couldnt_move_name", name) } else { tr!("ops.couldnt_copy_name", name) };
            return Err(format!("{what}: {e}"));
        }
    }

    // Move cleanup: every file in the pool arrived whole, so delete moved source files, moved
    // fresh subtrees, and now-empty merged subdirectories (bottom-up; dirs holding skipped items
    // fail `remove_dir` and stay intact).
    if move_item {
        for f in &plan.move_files {
            if let Err(e) = std::fs::remove_file(f) {
                let child_name = f.file_name().unwrap_or_default().to_string_lossy().into_owned();
                return Err(tr!("ops.child_name_was_copied_but", child_name, error = e));
            }
        }
        for (s, _) in &plan.fresh_dirs {
            if let Err(e) = std::fs::remove_dir_all(s) {
                let child_name = s.file_name().unwrap_or_default().to_string_lossy().into_owned();
                return Err(tr!("ops.child_name_was_copied_but", child_name, error = e));
            }
        }
        for dir in &plan.merged_dirs {
            let _ = std::fs::remove_dir(dir);
        }
    }
    Ok(())
}

fn merge_local_dir_in_turn(
    src: &Path,
    to: &Path,
    move_item: bool,
    prog: &Progress,
    resolver: Option<&crate::conflict::Resolver>,
    max_threads: Option<usize>,
    kept: &mut bool,
) -> Result<(), String> {
    use crate::conflict::{self, Decision, FileInfo};
    let entries = std::fs::read_dir(src).map_err(|e| tr!("ops.couldnt_read_src_error", src = src.display(), error = e))?;
    for entry in entries {
        if prog.cancelled() {
            return Err(CANCELLED.into());
        }
        let entry = entry.map_err(|e| tr!("ops.couldnt_read_src_error", src = src.display(), error = e))?;
        let child_src = entry.path();
        let child_name = entry.file_name().to_string_lossy().into_owned();
        let child_to = to.join(&child_name);
        if !crate::conflict::path_occupied(&child_to) {
            if move_item {
                if std::fs::rename(&child_src, &child_to).is_err() {
                    copy_tree_capped(&child_src, &child_to, prog, max_threads).map_err(|e| failed(e, &child_to, child_src.is_dir(), &tr!("ops.couldnt_move_child_name", child_name)))?;
                    let removed = if child_src.is_dir() { std::fs::remove_dir_all(&child_src) } else { std::fs::remove_file(&child_src) };
                    removed.map_err(|e| tr!("ops.child_name_was_copied_but", child_name, error = e))?;
                }
            } else {
                copy_tree_capped(&child_src, &child_to, prog, max_threads).map_err(|e| failed(e, &child_to, child_src.is_dir(), &tr!("ops.couldnt_copy_child_name", child_name)))?;
            }
            continue;
        }
        if child_src.is_dir() && child_to.is_dir() {
            let mut sub_kept = false;
            merge_local_dir_in_turn(&child_src, &child_to, move_item, prog, resolver, max_threads, &mut sub_kept)?;
            if sub_kept {
                *kept = true;
            } else if move_item {
                let _ = std::fs::remove_dir(&child_src);
            }
            continue;
        }
        let Some(res) = resolver else {
            let free = unique_in(to, &child_name);
            if move_item {
                if std::fs::rename(&child_src, &free).is_err() {
                    copy_tree_capped(&child_src, &free, prog, max_threads).map_err(|e| failed(e, &free, child_src.is_dir(), &tr!("ops.couldnt_move_child_name", child_name)))?;
                    let removed = if child_src.is_dir() { std::fs::remove_dir_all(&child_src) } else { std::fs::remove_file(&child_src) };
                    removed.map_err(|e| tr!("ops.child_name_was_copied_but", child_name, error = e))?;
                }
            } else {
                copy_tree_capped(&child_src, &free, prog, max_threads).map_err(|e| failed(e, &free, child_src.is_dir(), &tr!("ops.couldnt_copy_child_name", child_name)))?;
            }
            continue;
        };
        let src_info = FileInfo::local(&child_src).unwrap_or_else(|| FileInfo {
            name: child_name.clone(),
            place: src.display().to_string(),
            is_dir: child_src.is_dir(),
            size: None,
            modified: None,
            kind: conflict::kind_of(&child_name, child_src.is_dir(), None),
        });
        let dst_info = FileInfo::local(&child_to).unwrap_or_else(|| FileInfo {
            name: child_name.clone(),
            place: to.display().to_string(),
            is_dir: child_to.is_dir(),
            size: None,
            modified: None,
            kind: conflict::kind_of(&child_name, child_to.is_dir(), None),
        });
        let free = conflict::numbered_local(to, &child_name, child_src.is_dir(), &|_| false);
        let renamed = free.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| child_name.clone());
        let src_ref = (!child_src.is_dir()).then(|| crate::compare::CompareRef::Local(child_src.clone()));
        let dst_ref = (!child_to.is_dir()).then(|| crate::compare::CompareRef::Local(child_to.clone()));
        match res.resolve_with_refs(src_info, dst_info, src_ref, dst_ref, renamed, || prog.cancelled()) {
            Decision::Cancel => return Err(CANCELLED.into()),
            Decision::Skip => {
                *kept = true;
                prog.unsize(measure(&child_src, &|| prog.cancelled()));
            }
            Decision::Replace if !child_src.is_dir() && !child_to.is_dir() => {
                transfer_local_file(&child_src, &child_to, &child_name, move_item, true, prog)?;
            }
            Decision::KeepBoth | Decision::Replace => {
                if move_item {
                    if std::fs::rename(&child_src, &free).is_err() {
                        copy_tree_capped(&child_src, &free, prog, max_threads).map_err(|e| failed(e, &free, child_src.is_dir(), &tr!("ops.couldnt_move_child_name", child_name)))?;
                        let removed = if child_src.is_dir() { std::fs::remove_dir_all(&child_src) } else { std::fs::remove_file(&child_src) };
                        removed.map_err(|e| tr!("ops.child_name_was_copied_but", child_name, error = e))?;
                    }
                } else {
                    copy_tree_capped(&child_src, &free, prog, max_threads).map_err(|e| failed(e, &free, child_src.is_dir(), &tr!("ops.couldnt_copy_child_name", child_name)))?;
                }
            }
        }
    }
    Ok(())
}

/// The bytes `path` holds, everything inside it included.
pub fn measure(path: &Path, stop: &dyn Fn() -> bool) -> u64 {
    totals(&[path.to_path_buf()], stop).bytes
}

/// Moves a file or folder into `dir`, keeping its name; a rename when both are on one disk,
/// a copy then delete across disks.
pub fn move_into(src: &Path, dir: &Path, prog: &Progress) -> Result<PathBuf, String> {
    move_into_capped(src, dir, prog, None)
}

fn move_into_capped(src: &Path, dir: &Path, prog: &Progress, max_threads: Option<usize>) -> Result<PathBuf, String> {
    let name = src.file_name().ok_or(t!("ops.item_has_no_name"))?.to_string_lossy().into_owned();
    if src.parent().is_some_and(|p| same_path(p, dir)) {
        return Ok(src.to_path_buf());
    }
    if src.is_dir() && path_within(dir, src) {
        return Err(tr!("common.cant_move_the_folder_name", name));
    }
    let to = dir.join(&name);
    if crate::conflict::path_occupied(&to) {
        return Err(tr!("ops.name_already_exists_in_the", name));
    }
    if std::fs::rename(src, &to).is_ok() {
        return Ok(to);
    }
    copy_tree_capped(src, &to, prog, max_threads).map_err(|e| failed(e, &to, src.is_dir(), &tr!("ops.couldnt_move_name", name)))?;
    let removed = if src.is_dir() { std::fs::remove_dir_all(src) } else { std::fs::remove_file(src) };
    removed.map(|_| to).map_err(|e| tr!("ops.name_was_copied_but_the", name, error = e))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_drops_what_was_being_done() {
        assert_eq!(
            reason("Enviar \"WhatsApp Image 2026-11-18 at 11.49.49.jpeg\": HTTP 403: The user's Drive storage quota has been exceeded."),
            "HTTP 403: The user's Drive storage quota has been exceeded."
        );
        assert_eq!(reason("Não consegui criar a pasta \"C:\\x\": Acesso negado. (os error 5)"), "Acesso negado. (os error 5)");
        assert_eq!(reason("Copiar \"a\": Enviar \"b\": HTTP 500"), "HTTP 500");
        assert_eq!(reason("HTTP 404: File not found"), "HTTP 404: File not found");
        assert_eq!(reason("Enviar \"a\"b\": HTTP 500"), "Enviar \"a\"b\": HTTP 500");
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("openexplorer-ops-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn totals_count_what_is_inside_folders_and_md5_matches() {
        let d = scratch("totals");
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/um.txt"), "12345").unwrap();
        std::fs::write(d.join("a/b/dois.txt"), "abc").unwrap();
        let t = totals(&[d.join("a")], &|| false);
        assert_eq!(t, Totals { bytes: 8, files: 2, dirs: 1 });
        std::fs::write(d.join("solto.txt"), "xy").unwrap();
        assert_eq!(totals(&[d.join("a"), d.join("solto.txt")], &|| false), Totals { bytes: 10, files: 3, dirs: 2 });
        // The MD5 of "abc".
        assert_eq!(md5_file(&d.join("a/b/dois.txt"), &|| false).unwrap(), "900150983cd24fb0d6963f7d28e17f72");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn drive_names_become_names_windows_takes() {
        assert_eq!(windows_name("Reunião: pauta?.docx"), "Reunião_ pauta_.docx");
        assert_eq!(windows_name(r"a/b\c"), "a／b_c");
        assert_eq!(windows_name("fim. . "), "fim");
        assert_eq!(windows_name("con.txt"), "con_.txt");
        assert_eq!(windows_name("COM1"), "COM1_");
        assert_eq!(windows_name("Console.txt"), "Console.txt");
        assert_eq!(windows_name("..."), "_");
        let d = scratch("unique");
        std::fs::write(d.join("a.txt"), "").unwrap();
        let taken = d.join("a - Cópia.txt");
        assert_eq!(unique_where(&d, "a.txt", &|p| p == taken), d.join("a - Cópia (2).txt"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn names_windows_refuses_are_caught() {
        assert!(invalid_name("Relatório 2026.pdf").is_none());
        assert!(invalid_name("   ").is_some());
        assert!(invalid_name("a:b").is_some());
        assert!(invalid_name("..").is_some());
    }

    #[test]
    fn copies_get_a_free_name_and_folders_copy_whole() {
        let d = scratch("copy");
        std::fs::write(d.join("nota.txt"), "x").unwrap();
        let prog = Progress::new(None);
        assert_eq!(copy_into(&d.join("nota.txt"), &d, &prog).unwrap(), d.join("nota - Cópia.txt"));
        assert_eq!(copy_into(&d.join("nota.txt"), &d, &prog).unwrap(), d.join("nota - Cópia (2).txt"));
        assert_eq!(prog.bytes.load(Ordering::Relaxed), 2);
        std::fs::create_dir_all(d.join("pasta/sub")).unwrap();
        std::fs::write(d.join("pasta/sub/a.txt"), "y").unwrap();
        let out = scratch("copy-out");
        assert_eq!(measure(&d.join("pasta"), &|| false), 1);
        assert_eq!(measure(&d.join("nota.txt"), &|| false), 1);
        let copied = copy_into(&d.join("pasta"), &out, &prog).unwrap();
        assert_eq!(std::fs::read_to_string(copied.join("sub/a.txt")).unwrap(), "y");
        assert!(copy_into(&d.join("pasta"), &d.join("pasta/sub"), &prog).is_err());
        // Cancelar stops it, and the half-copied item doesn't stay behind.
        prog.cancel();
        assert_eq!(copy_into(&d.join("pasta"), &out, &prog).unwrap_err(), CANCELLED);
        assert!(!out.join("pasta - Cópia").exists());
        let _ = std::fs::remove_dir_all(d);
        let _ = std::fs::remove_dir_all(out);
    }

    /// Cancelar stops a big file's copy mid-way and takes its half away. Not on macOS: on one
    /// APFS volume the copy is a clone, over at once, with no chunk to stop between.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn cancel_stops_a_big_copy_mid_file() {
        let d = scratch("cancel-mid");
        let size = 2 * PART_FROM;
        std::fs::write(d.join("big.bin"), vec![7u8; size as usize]).unwrap();
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        // Cancelar is pressed when the first bytes are reported.
        let me: Arc<std::sync::OnceLock<Arc<Progress>>> = Arc::default();
        let seen = me.clone();
        let prog = Arc::new(Progress::new(Some(Arc::new(move || {
            // Cancelar wakes too: only the first wake with bytes presses it.
            if let Some(p) = seen.get().filter(|p| !p.cancelled() && p.bytes.load(Ordering::Relaxed) > 0) {
                p.cancel();
            }
        }))));
        let _ = me.set(prog.clone());
        // A wake comes at most every tenth of a second from when the progress was made.
        std::thread::sleep(std::time::Duration::from_millis(150));
        let err = copy_file(&d.join("big.bin"), &out.join("big.bin"), &prog).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(prog.bytes.load(Ordering::Relaxed) < size, "stopped before the end");
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "nothing left behind");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A big file being copied keeps a part name until it's whole: the app or the command line
    /// closed mid-way leaves no short file under the real name, which a later copy would skip
    /// as already there. The copy keeps the original's date everywhere, a read-only one's too.
    #[test]
    fn a_copy_takes_its_name_only_when_whole_and_keeps_the_date() {
        use std::time::{Duration, SystemTime};
        let d = scratch("whole");
        let bytes = (0..PART_FROM as u32 + 1).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
        std::fs::write(d.join("big.bin"), &bytes).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_934_245);
        std::fs::File::options().write(true).open(d.join("big.bin")).unwrap().set_modified(old).unwrap();
        let mut read_only = std::fs::metadata(d.join("big.bin")).unwrap().permissions();
        read_only.set_readonly(true);
        std::fs::set_permissions(d.join("big.bin"), read_only).unwrap();
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();

        // What the destination folder holds each time the copy reports bytes.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (look, log) = (out.clone(), seen.clone());
        let wake = move || {
            let names = std::fs::read_dir(&look).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
            log.lock().unwrap().push(names);
        };
        let prog = Progress::new(Some(Arc::new(wake)));
        // A wake comes at most every tenth of a second from when the progress was made.
        std::thread::sleep(Duration::from_millis(150));
        copy_file(&d.join("big.bin"), &out.join("big.bin"), &prog).unwrap();

        let seen = seen.lock().unwrap().clone();
        assert!(!seen.is_empty(), "the copy reported its bytes");
        for names in &seen {
            assert!(names.len() == 1 && names[0].starts_with("big.bin.") && names[0].ends_with(".openexplorer-part"), "mid-copy: {names:?}");
        }
        assert_eq!(std::fs::read(out.join("big.bin")).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "no part file left");
        assert_eq!(std::fs::metadata(out.join("big.bin")).unwrap().modified().unwrap(), old);

        // A file that took the name meanwhile stays, and so does no part file.
        assert_eq!(copy_file(&d.join("big.bin"), &out.join("big.bin"), &Progress::new(None)).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(d);
    }

    /// A big file with a name near the disks' 255-character limit still copies: its part file's
    /// name is cut short. And a part file never takes a name another file took meanwhile.
    #[test]
    fn a_big_copy_with_a_long_name_goes_and_never_replaces() {
        let d = scratch("longname");
        let name = format!("{}.bin", "a".repeat(240));
        std::fs::write(d.join("src.bin"), vec![7u8; PART_FROM as usize]).unwrap();
        let out = d.join("out");
        std::fs::create_dir(&out).unwrap();
        copy_file(&d.join("src.bin"), &out.join(&name), &Progress::new(None)).unwrap();
        assert_eq!(std::fs::metadata(out.join(&name)).unwrap().len(), PART_FROM);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "no part file left");

        let part = d.join("x.part");
        std::fs::write(&part, "new").unwrap();
        std::fs::write(d.join("x"), "theirs").unwrap();
        assert_eq!(take_free_name(&part, &d.join("x")).unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(d.join("x")).unwrap(), "theirs");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A file whose name fits Windows' 260 characters copies even when its part file's longer
    /// name doesn't (a replacement always goes through one), and so does one past the limit.
    #[cfg(windows)]
    #[test]
    fn a_copy_near_the_path_limit_still_goes() {
        let d = scratch("long");
        std::fs::write(d.join("a.txt"), "x").unwrap();
        for total in [250, 300] {
            let mut dir = d.join(format!("{total}"));
            while dir.as_os_str().len() < total - 12 {
                dir.push("pasta-longa");
            }
            std::fs::create_dir_all(&dir).unwrap();
            let to = dir.join("a.txt");
            copy_file_to(&d.join("a.txt"), &to, true, &Progress::new(None)).unwrap_or_else(|e| panic!("{} characters: {e}", to.as_os_str().len()));
            assert_eq!(std::fs::read_to_string(&to).unwrap(), "x");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn renames_and_moves_keep_names_and_refuse_clashes() {
        let d = scratch("move");
        std::fs::write(d.join("a.txt"), "1").unwrap();
        std::fs::write(d.join("b.txt"), "2").unwrap();
        assert!(rename(&d.join("a.txt"), "b.txt").is_err());
        let a = rename(&d.join("a.txt"), "A.txt").unwrap();
        std::fs::create_dir(d.join("dest")).unwrap();
        let moved = move_into(&a, &d.join("dest"), &Progress::new(None)).unwrap();
        assert_eq!(std::fs::read_to_string(moved).unwrap(), "1");
        assert!(new_folder(&d, "dest").is_err());
        assert!(new_folder(&d, "Nova pasta").unwrap().is_dir());
        let _ = std::fs::remove_dir_all(d);
    }

    /// Several at once only on a disk that doesn't spin and whose bus is known to take it.
    #[test]
    fn files_at_once_follow_the_disk() {
        for bus in [None, Some(17), Some(11), Some(7)] {
            assert_eq!(threads_for(Some(true), bus, 16), 1, "a disk that spins, bus {bus:?}");
            assert_eq!(threads_for(None, bus, 16), 1, "not known whether it spins, bus {bus:?}");
        }
        for (cores, n) in [(2, 4), (8, 8), (16, 16), (32, 16)] {
            assert_eq!(threads_for(Some(false), Some(17), cores), n, "NVMe, {cores} cores");
        }
        for bus in [11, 3, 14, 15] {
            for (cores, n) in [(2, 4), (16, 8)] {
                assert_eq!(threads_for(Some(false), Some(bus), cores), n, "bus {bus}, {cores} cores");
            }
        }
        for bus in [Some(7), Some(8), Some(16), None] {
            assert_eq!(threads_for(Some(false), bus, 16), 1, "bus {bus:?}");
        }
    }

    /// What this machine's temporary folder answers, for the report: `--nocapture` prints it.
    #[test]
    fn files_at_once_on_this_machine() {
        let d = std::env::temp_dir();
        let probe = d.join("probe");
        let n = copy_threads(false, std::slice::from_ref(&probe), &d);
        println!("copy_threads for {}: {n}", d.display());
        assert!((1..=16).contains(&n));
        // A move within one volume always stays single-threaded (renames).
        assert_eq!(copy_threads(true, std::slice::from_ref(&probe), &d), 1);
    }

    /// Probing a destination path that does not exist yet (single-level, nested, or relative)
    /// resolves through its nearest existing ancestor instead of falling back to 1 thread.
    #[test]
    fn copy_threads_resolves_nonexistent_destination_via_ancestor() {
        let d = scratch("nonexistent-dst");
        let probe = d.join("probe");
        let base = copy_threads_capped(false, std::slice::from_ref(&probe), &d, None);
        let new_one = d.join("new-dir");
        let new_nested = d.join("new-dir/deep/sub");
        assert!(!new_one.exists());
        assert_eq!(copy_threads_capped(false, std::slice::from_ref(&probe), &new_one, None), base);
        assert_eq!(copy_threads_capped(false, std::slice::from_ref(&probe), &new_nested, None), base);
        assert_eq!(copy_threads_capped(true, std::slice::from_ref(&probe), &new_nested, None), 1, "same-volume move stays 1");
        // Relative single-component destination resolves via `.`.
        let rel_src = PathBuf::from("oe-nonexistent-src-probe");
        let rel_dst = Path::new("oe-nonexistent-dst-probe");
        assert_eq!(
            copy_threads_capped(false, std::slice::from_ref(&rel_src), rel_dst, None),
            copy_threads_capped(false, &[PathBuf::from("./probe")], Path::new("."), None),
        );
        let _ = std::fs::remove_dir_all(d);
    }

    /// A tree of every kind (nested and empty folders, an empty file, many small ones, one
    /// through a part file) copies whole with four files at once.
    #[test]
    fn a_folder_copies_whole_with_several_files_at_once() {
        use std::time::{Duration, SystemTime};
        let d = scratch("at-once");
        let src = d.join("src");
        std::fs::create_dir_all(src.join("a/b/c")).unwrap();
        std::fs::create_dir_all(src.join("vazia")).unwrap();
        std::fs::write(src.join("a/vazio.txt"), "").unwrap();
        for i in 0..200 {
            let dir = ["", "a", "a/b", "a/b/c"][i % 4];
            std::fs::write(src.join(dir).join(format!("f{i}.txt")), format!("arquivo {i} ").repeat(i + 1)).unwrap();
        }
        let big = (0..PART_FROM as u32 + 1).map(|i| (i % 253) as u8).collect::<Vec<u8>>();
        std::fs::write(src.join("a/b/grande.bin"), &big).unwrap();
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_934_245);
        std::fs::File::options().write(true).open(src.join("a/b/grande.bin")).unwrap().set_modified(old).unwrap();

        let to = d.join("copia");
        let prog = Progress::new(None);
        copy_tree_at_once(&src, &to, &prog, 4).unwrap();

        // Every file and folder there, the same bytes, and nothing else.
        fn all(root: &Path, at: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            for item in std::fs::read_dir(at).unwrap() {
                let path = item.unwrap().path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if path.is_dir() {
                    out.push((rel, None));
                    all(root, &path, out);
                } else {
                    out.push((rel, Some(std::fs::read(&path).unwrap())));
                }
            }
        }
        let (mut want, mut got) = (Vec::new(), Vec::new());
        all(&src, &src, &mut want);
        all(&to, &to, &mut got);
        want.sort();
        got.sort();
        assert_eq!(want.len(), 200 + 2 + 4, "200 small files, the empty and the big one, four folders");
        assert!(got.iter().all(|(p, _)| !p.to_string_lossy().ends_with(".openexplorer-part")), "no part file left");
        assert!(got == want, "the copy holds what the original does");
        assert!(to.join("vazia").is_dir());
        assert_eq!(std::fs::metadata(to.join("a/b/grande.bin")).unwrap().modified().unwrap(), old);
        assert_eq!(prog.bytes.load(Ordering::Relaxed), measure(&src, &|| false));
        let _ = std::fs::remove_dir_all(d);
    }

    /// A file that can't be copied fails the copy, the others stopped, and the error is the
    /// file's, not a Cancelar. Windows: the file is held open by another, sharing nothing.
    /// Elsewhere: a socket, which no one can open as a file.
    #[test]
    fn a_file_that_cant_be_copied_fails_a_copy_at_once() {
        // A short name: a socket's path must fit 104 bytes on macOS.
        let d = scratch("sock");
        let src = d.join("s");
        // The stuck file alone in its folder, the others in one below: taken from each folder
        // in turn, it goes first or second, whatever order the disk lists names in.
        std::fs::create_dir_all(src.join("a")).unwrap();
        for i in 0..200 {
            std::fs::write(src.join("a").join(format!("f{i:03}.txt")), "x").unwrap();
        }
        let stuck = src.join("f.txt");
        std::fs::write(&stuck, "x").unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
        };
        #[cfg(unix)]
        let held = {
            std::fs::remove_file(&stuck).unwrap();
            std::os::unix::net::UnixListener::bind(&stuck).unwrap()
        };
        let err = copy_tree_at_once(&src, &d.join("t"), &Progress::new(None), 4).unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::Interrupted, "{err}");
        // The others end the file they hold and take no more.
        let arrived = std::fs::read_dir(d.join("t").join("a")).unwrap().count();
        assert!(arrived < 100, "{arrived} of 200 files copied after the error");
        drop(held);
        let _ = std::fs::remove_dir_all(d);
    }

    /// Cancelar stops a copy going several files at once, and the half-made folder goes. Not on
    /// macOS: there a copy on one APFS volume is a clone, over at once, with no bytes reported.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn cancel_stops_a_copy_at_once() {
        let d = scratch("at-once-cancel");
        let src = d.join("s");
        std::fs::create_dir(&src).unwrap();
        for i in 0..400 {
            std::fs::write(src.join(format!("f{i:03}.txt")), vec![b'x'; 64 << 10]).unwrap();
        }
        // Cancelar is pressed when the first bytes are reported.
        let me: Arc<std::sync::OnceLock<Arc<Progress>>> = Arc::default();
        let seen = me.clone();
        let prog = Arc::new(Progress::new(Some(Arc::new(move || {
            if let Some(p) = seen.get().filter(|p| !p.cancelled() && p.bytes.load(Ordering::Relaxed) > 0) {
                p.cancel();
            }
        }))));
        let _ = me.set(prog.clone());
        // A wake comes at most every tenth of a second from when the progress was made.
        std::thread::sleep(std::time::Duration::from_millis(150));
        let to = d.join("t");
        let err = copy_tree_at_once(&src, &to, &prog, 4).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(prog.bytes.load(Ordering::Relaxed) < 400 * (64 << 10), "stopped before the end");
        assert_eq!(failed(err, &to, true, "x"), CANCELLED);
        assert!(!to.exists(), "the half-made folder goes");
        let _ = std::fs::remove_dir_all(d);
    }

    /// Rows whose name is free go together, folders too; names taken in the destination or by
    /// another row, items already there and a folder holding the destination go after, in
    /// selection order.
    #[test]
    fn rows_that_can_go_at_once_are_picked_apart() {
        let d = scratch("split");
        let (a, b, dst) = (d.join("a"), d.join("b"), d.join("dst"));
        for dir in [&a, &b, &dst] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::create_dir(a.join("pasta")).unwrap();
        for f in ["um.txt", "dois.txt", "tres.txt", "ja.txt", "mesmo.txt", "Caso.txt"] {
            std::fs::write(a.join(f), "x").unwrap();
        }
        std::fs::write(b.join("mesmo.txt"), "y").unwrap();
        std::fs::write(b.join("caso.txt"), "y").unwrap();
        std::fs::write(dst.join("ja.txt"), "z").unwrap();
        std::fs::write(dst.join("aqui.txt"), "z").unwrap();
        let sources = vec![
            a.join("um.txt"),     // 0: goes at once
            a.join("pasta"),      // 1: a folder, goes at once
            a.join("ja.txt"),     // 2: taken in dst
            a.join("mesmo.txt"),  // 3: same name as 5
            a.join("dois.txt"),   // 4: goes at once
            b.join("mesmo.txt"),  // 5: same name as 3
            dst.join("aqui.txt"), // 6: already in dst
            a.join("Caso.txt"),   // 7: same name as 8 where case doesn't count
            b.join("caso.txt"),   // 8
            a.join("tres.txt"),   // 9: goes at once
            d.clone(),            // 10: holds dst
        ];
        let (together, in_turn) = split_rows(&sources, &dst);
        assert_eq!(together, if IGNORES_CASE { vec![0, 1, 4, 9] } else { vec![0, 1, 4, 7, 8, 9] });
        assert_eq!(in_turn, if IGNORES_CASE { vec![2, 3, 5, 6, 7, 8, 10] } else { vec![2, 3, 5, 6, 10] });
        let _ = std::fs::remove_dir_all(d);
    }

    /// Dangling symlinks in the destination, nested ancestor/descendant selections (e.g. search
    /// results), and case-differing ancestor paths all stay out of the shared pool; sibling
    /// prefixes (`a` vs `ab`) still join it.
    #[test]
    fn split_rows_guards_dangling_links_nested_sources_and_case_ancestors() {
        let d = scratch("split-safety");
        let (a, ab, dst) = (d.join("a"), d.join("ab"), d.join("dst"));
        std::fs::create_dir_all(a.join("sub")).unwrap();
        std::fs::create_dir_all(&ab).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(a.join("sub/inside.txt"), "1").unwrap();
        std::fs::write(ab.join("sibling.txt"), "2").unwrap();
        std::fs::write(a.join("dangling.txt"), "3").unwrap();
        // Create a dangling symlink (or NTFS junction on Windows without symlink privileges).
        let broken = dst.join("dangling.txt");
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(d.join("missing"), &broken).is_err() {
            let target = d.join("dangling-target");
            std::fs::create_dir_all(&target).unwrap();
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&broken)
                .arg(&target)
                .output()
                .expect("mklink /J");
            assert!(status.status.success(), "mklink /J failed: {:?}", status);
            std::fs::remove_dir(&target).unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(d.join("missing"), &broken).unwrap();
        assert!(std::fs::symlink_metadata(&broken).is_ok() && !broken.exists(), "link must be dangling");

        // 0: folder `a`, 1: descendant `a/sub/inside.txt` -> both nested -> in_turn.
        // 2: `ab/sibling.txt` (prefix `a` is NOT an ancestor of `ab`) -> together.
        // 3: `a/dangling.txt` -> occupied by dangling link in dst -> in_turn.
        let sources = vec![a.clone(), a.join("sub/inside.txt"), ab.join("sibling.txt"), a.join("dangling.txt")];
        let (together, in_turn) = split_rows(&sources, &dst);
        assert_eq!(together, [2]);
        assert_eq!(in_turn, [0, 1, 3]);

        // Case-differing ancestor check: `Dir` into `dir/sub` must stay out of `together` and be
        // refused by `transfer_local` where letter case is ignored.
        let upper = d.join("CaseDir");
        let lower_sub = d.join("casedir").join("sub");
        std::fs::create_dir_all(upper.join("sub")).unwrap();
        if IGNORES_CASE {
            let (t2, it2) = split_rows(std::slice::from_ref(&upper), &lower_sub);
            assert!(t2.is_empty(), "case-differing ancestor must not enter together: {t2:?}");
            assert_eq!(it2, [0]);
            let err = transfer_local(&upper, &lower_sub, false, &Progress::new(None), None).unwrap_err();
            assert!(err.contains("CaseDir"), "expected folder-into-itself refusal: {err}");
        }
        // Prefix boundary: `a` is NOT an ancestor of `ab`.
        assert!(!path_within(&ab, &a));
        assert!(path_within(&a.join("sub/inside.txt"), &a));
        let _ = std::fs::remove_dir_all(d);
    }

    /// Cancelling a loose-file row never deletes an unrelated directory that appeared at `to`.
    #[test]
    fn cancelled_file_copy_never_deletes_unrelated_directory_at_target() {
        let d = scratch("cancel-toctou");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("note.txt")).unwrap();
        std::fs::write(dst.join("note.txt").join("keep.txt"), "important").unwrap();
        let file = src.join("note.txt");
        std::fs::write(&file, "new").unwrap();

        let prog = Progress::new(None);
        prog.cancel();
        let res = fresh(&[file], &[&prog], &dst, false);
        assert_eq!(res[0], Err(CANCELLED.into()));
        assert_eq!(std::fs::read_to_string(dst.join("note.txt").join("keep.txt")).unwrap(), "important", "unrelated dir must stay");

        // Also check `failed(..., remove_dir = false, ...)` directly.
        let msg = failed(std::io::ErrorKind::Interrupted.into(), &dst.join("note.txt"), false, "x");
        assert_eq!(msg, CANCELLED);
        assert!(dst.join("note.txt").join("keep.txt").is_file(), "remove_dir=false must not delete target dir");
        let _ = std::fs::remove_dir_all(d);
    }

    /// When one file in a folder fails, sibling in-flight copies abort cleanly without
    /// overwriting the original error with `Interrupted`, without marking the row cancelled,
    /// and without leaving `.openexplorer-part` files behind.
    #[test]
    fn sibling_error_aborts_in_flight_copy_and_preserves_original_error() {
        let d = scratch("siberr");
        let src = d.join("s");
        std::fs::create_dir_all(src.join("big")).unwrap();
        // A large file (>= PART_FROM, goes through a part file) in `big/` plus an unreadable
        // sibling at the top level so both run together across destination folders.
        std::fs::write(src.join("big").join("huge.bin"), vec![5u8; (PART_FROM + 4096) as usize]).unwrap();
        let stuck = src.join("stuck.txt");
        std::fs::write(&stuck, "x").unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
        };
        #[cfg(unix)]
        let held = {
            std::fs::remove_file(&stuck).unwrap();
            std::os::unix::net::UnixListener::bind(&stuck).unwrap()
        };
        let prog = Progress::new(None);
        let to = d.join("t");
        let err = copy_tree_at_once(&src, &to, &prog, 4).unwrap_err();
        assert_ne!(err.kind(), std::io::ErrorKind::Interrupted, "must keep original error, not Interrupted: {err}");
        assert!(!prog.cancelled(), "sibling failure must not mark progress cancelled");
        let parts: Vec<_> = std::fs::read_dir(to.join("big"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".openexplorer-part"))
            .collect();
        assert!(parts.is_empty(), "aborted big file must leave no part file behind: {parts:?}");
        drop(held);
        let _ = std::fs::remove_dir_all(d);
    }

    /// Cancelling a pooled Move mid-copy keeps its source whole and removes its half-made
    /// destination folder, while sibling rows still move whole.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn mid_copy_cancel_of_pooled_move_keeps_source_and_cleans_dest() {
        let d = scratch("move-mid-cancel");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("cancel_me")).unwrap();
        std::fs::create_dir_all(src.join("keep_going")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        for i in 0..300 {
            std::fs::write(src.join("cancel_me").join(format!("c{i:03}.bin")), vec![b'a'; 64 << 10]).unwrap();
        }
        for i in 0..10 {
            std::fs::write(src.join("keep_going").join(format!("k{i:02}.txt")), format!("keep {i}")).unwrap();
        }
        let p_cancel = Arc::new(Progress::new(None));
        let p_ok = Progress::new(None);
        // Cancel row 0 as soon as it reports bytes, without depending on the 100 ms wake throttle.
        let done_watching = Arc::new(AtomicBool::new(false));
        let watch_p = p_cancel.clone();
        let watch_done = done_watching.clone();
        let watcher = std::thread::spawn(move || {
            while !watch_done.load(Ordering::Relaxed) {
                if watch_p.bytes.load(Ordering::Relaxed) > 0 {
                    watch_p.cancel();
                    break;
                }
                std::thread::yield_now();
            }
        });

        let sources = vec![src.join("cancel_me"), src.join("keep_going")];
        let got = fresh(&sources, &[&*p_cancel, &p_ok], &dst, true);
        done_watching.store(true, Ordering::Relaxed);
        watcher.join().unwrap();
        assert!(p_cancel.cancelled(), "row 0 cancelled after copying bytes");
        assert!(p_cancel.bytes.load(Ordering::Relaxed) > 0, "bytes were copied before cancel");
        assert_eq!(got[0], Err(CANCELLED.into()));
        assert!(!dst.join("cancel_me").exists(), "half-copied destination folder must be removed");
        assert_eq!(std::fs::read_dir(src.join("cancel_me")).unwrap().count(), 300, "cancelled move source must stay whole");
        assert_eq!(
            got[1],
            Ok(TransferOutcome::Moved { from: src.join("keep_going"), to: dst.join("keep_going"), replaced: false })
        );
        assert!(!src.join("keep_going").exists(), "sibling row moved cleanly");
        assert_eq!(std::fs::read_dir(dst.join("keep_going")).unwrap().count(), 10);
        let _ = std::fs::remove_dir_all(d);
    }

    /// When `gather` fails partway through creating a folder tree during a pooled Move, the row
    /// fails and its source stays completely intact.
    #[test]
    fn gather_failure_mid_tree_on_move_keeps_source_intact() {
        let d = scratch("gather-fail");
        let (src, dst) = (d.join("src"), d.join("dst"));
        let folder = src.join("tree");
        std::fs::create_dir_all(folder.join("sub")).unwrap();
        std::fs::write(folder.join("sub/a.txt"), "keep").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        // Pre-create `dst/tree` so `gather`'s `create_dir` fails with AlreadyExists.
        std::fs::create_dir(dst.join("tree")).unwrap();

        let p = Progress::new(None);
        let got = fresh(std::slice::from_ref(&folder), &[&p], &dst, true);
        let err = got[0].as_ref().unwrap_err();
        assert_ne!(err, CANCELLED, "gather error must not report cancelled: {err}");
        assert!(err.starts_with(&tr!("ops.couldnt_move_name", name = "tree")), "{err}");
        assert_eq!(std::fs::read_to_string(folder.join("sub/a.txt")).unwrap(), "keep", "source must stay intact");
        assert!(dst.join("tree").is_dir(), "pre-existing destination folder must stay intact");
        let _ = std::fs::remove_dir_all(d);
    }

    /// Windows `volume_path` resolves deep paths past 260 characters to the same normalized
    /// volume root as short paths, and `copy_threads_for_folders` honours `cap`.
    #[cfg(windows)]
    #[test]
    fn volume_path_handles_long_paths_and_cap_limits_threads() {
        let d = scratch("longvol");
        let mut deep = d.clone();
        while deep.as_os_str().len() < 280 {
            deep.push("pasta-bem-longa");
        }
        std::fs::create_dir_all(&deep).unwrap();
        let short_vol = volume_path(&d).expect("short volume_path");
        let deep_vol = volume_path(&deep).expect("deep volume_path past 260 chars");
        assert_eq!(deep_vol, short_vol, "long path must match short path's normalized volume");
        assert!(!deep_vol.starts_with(r"\\?\"), "normalized volume must strip \\\\?\\: {deep_vol}");

        assert_eq!(copy_threads_for_folders(false, &[d.as_path()], &d, Some(1)), 1);
        let auto = copy_threads_for_folders(false, &[d.as_path()], &d, None);
        assert_eq!(copy_threads_for_folders(false, &[d.as_path()], &d, Some(2)), auto.min(2));
        let _ = std::fs::remove_dir_all(d);
    }

    /// A selection made in `src` for [`transfer_fresh`]: a folder of 30 files, one of 30 nested
    /// three deep, an empty one, and 20 loose files.
    fn selection(src: &Path) -> Vec<PathBuf> {
        std::fs::create_dir_all(src.join("plana")).unwrap();
        std::fs::create_dir_all(src.join("funda/a/b")).unwrap();
        std::fs::create_dir_all(src.join("vazia")).unwrap();
        for i in 0..30 {
            std::fs::write(src.join("plana").join(format!("p{i}.txt")), format!("plana {i} ").repeat(i + 1)).unwrap();
            let dir = ["funda", "funda/a", "funda/a/b"][i % 3];
            std::fs::write(src.join(dir).join(format!("f{i}.txt")), format!("funda {i} ").repeat(i + 1)).unwrap();
        }
        let mut rows = vec![src.join("plana"), src.join("funda"), src.join("vazia")];
        for i in 0..20 {
            let file = src.join(format!("solto{i:02}.txt"));
            std::fs::write(&file, format!("solto {i} ").repeat(i * 7 + 1)).unwrap();
            rows.push(file);
        }
        rows
    }

    /// Every file and folder at `root`, by its path inside it, with a file's bytes; a file alone
    /// when `root` is one.
    fn tree_of(root: &Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<(PathBuf, Option<Vec<u8>>)>) {
            for item in std::fs::read_dir(at).unwrap() {
                let path = item.unwrap().path();
                let rel = path.strip_prefix(root).unwrap().to_path_buf();
                if path.is_dir() {
                    out.push((rel, None));
                    walk(root, &path, out);
                } else {
                    out.push((rel, Some(std::fs::read(&path).unwrap())));
                }
            }
        }
        let mut out = Vec::new();
        if root.is_dir() {
            walk(root, root, &mut out);
        } else {
            out.push((PathBuf::new(), Some(std::fs::read(root).unwrap())));
        }
        out.sort();
        out
    }

    /// [`transfer_fresh`] of `sources` into `dst`, four files at once: each row's outcome, in
    /// row order, checked to come once per row.
    fn fresh(sources: &[PathBuf], progs: &[&Progress], dst: &Path, move_item: bool) -> Vec<Result<TransferOutcome, String>> {
        let rows: Vec<(&Path, &Progress)> = sources.iter().map(PathBuf::as_path).zip(progs.iter().copied()).collect();
        let got: Mutex<Vec<(usize, Result<TransferOutcome, String>)>> = Mutex::default();
        transfer_fresh(&rows, dst, move_item, 4, &|i, r| got.lock().unwrap().push((i, r)));
        let mut got = got.into_inner().unwrap();
        got.sort_by_key(|(i, _)| *i);
        assert_eq!(got.iter().map(|(i, _)| *i).collect::<Vec<_>>(), (0..sources.len()).collect::<Vec<_>>(), "each row ends once");
        got.into_iter().map(|(_, r)| r).collect()
    }

    /// Folders (nested, empty) and loose files copy whole together, four files at once: each row
    /// begun, its bytes counted, and nothing else in the destination.
    #[test]
    fn a_selection_copies_whole_in_one_pool() {
        let d = scratch("fresh-copy");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&dst).unwrap();
        let sources = selection(&src);
        let progs: Vec<Progress> = sources.iter().map(|_| Progress::new(None)).collect();
        let got = fresh(&sources, &progs.iter().collect::<Vec<_>>(), &dst, false);
        for (i, src) in sources.iter().enumerate() {
            let made = dst.join(src.file_name().unwrap());
            assert_eq!(got[i], Ok(TransferOutcome::Copied { made: made.clone(), replaced: false }), "row {i}");
            assert!(tree_of(&made) == tree_of(src), "row {i} arrived whole");
            assert_eq!(progs[i].stage(), Stage::Running, "row {i} begun");
            assert_eq!(progs[i].bytes.load(Ordering::Relaxed), measure(src, &|| false), "row {i}'s bytes");
        }
        assert_eq!(std::fs::read_dir(&dst).unwrap().count(), sources.len(), "nothing else, no part file");
        let _ = std::fs::remove_dir_all(d);
    }

    /// The same selection moved: each row arrives whole and its source goes.
    #[test]
    fn a_selection_moves_whole_in_one_pool() {
        let d = scratch("fresh-move");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&dst).unwrap();
        let sources = selection(&src);
        let want: Vec<_> = sources.iter().map(|s| tree_of(s)).collect();
        let progs: Vec<Progress> = sources.iter().map(|_| Progress::new(None)).collect();
        let got = fresh(&sources, &progs.iter().collect::<Vec<_>>(), &dst, true);
        for (i, src) in sources.iter().enumerate() {
            let to = dst.join(src.file_name().unwrap());
            assert_eq!(got[i], Ok(TransferOutcome::Moved { from: src.clone(), to: to.clone(), replaced: false }), "row {i}");
            assert!(tree_of(&to) == want[i], "row {i} arrived whole");
        }
        assert_eq!(std::fs::read_dir(&src).unwrap().count(), 0, "every source gone");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A move where one folder holds a file that can't be copied (see
    /// `a_file_that_cant_be_copied_fails_a_copy_at_once`): that row fails with the file's error
    /// and its source stays whole; every other row moves.
    #[test]
    fn a_move_in_one_pool_keeps_the_source_of_a_row_that_failed() {
        // A short name: a socket's path must fit 104 bytes on macOS.
        let d = scratch("fsock");
        let (src, dst) = (d.join("s"), d.join("t"));
        std::fs::create_dir_all(&dst).unwrap();
        let mut sources = selection(&src);
        let stuck_dir = src.join("p");
        std::fs::create_dir(&stuck_dir).unwrap();
        for i in 0..10 {
            std::fs::write(stuck_dir.join(format!("g{i}.txt")), format!("g {i}")).unwrap();
        }
        let stuck = stuck_dir.join("f.txt");
        std::fs::write(&stuck, "x").unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
        };
        #[cfg(unix)]
        let held = {
            std::fs::remove_file(&stuck).unwrap();
            std::os::unix::net::UnixListener::bind(&stuck).unwrap()
        };
        sources.push(stuck_dir.clone());
        let want: Vec<_> = sources[..sources.len() - 1].iter().map(|s| tree_of(s)).collect();
        let progs: Vec<Progress> = sources.iter().map(|_| Progress::new(None)).collect();
        let got = fresh(&sources, &progs.iter().collect::<Vec<_>>(), &dst, true);
        let last = sources.len() - 1;
        let err = got[last].as_ref().unwrap_err();
        assert_ne!(err, CANCELLED);
        assert!(err.starts_with(&tr!("ops.couldnt_move_name", name = "p")), "{err}");
        assert!(std::fs::symlink_metadata(&stuck).is_ok(), "the stuck file stays");
        for i in 0..10 {
            assert_eq!(std::fs::read_to_string(stuck_dir.join(format!("g{i}.txt"))).unwrap(), format!("g {i}"), "its source stays whole");
        }
        for (i, src) in sources[..last].iter().enumerate() {
            let to = dst.join(src.file_name().unwrap());
            assert_eq!(got[i], Ok(TransferOutcome::Moved { from: src.clone(), to: to.clone(), replaced: false }), "row {i}");
            assert!(tree_of(&to) == want[i], "row {i} arrived whole");
        }
        drop(held);
        let _ = std::fs::remove_dir_all(d);
    }

    /// A row cancelled before the call never makes its folder; one cancelled in the pool, as it
    /// begins (its folders made, no file yet), ends cancelled with its folder gone. The others
    /// copy whole.
    #[test]
    fn cancelled_rows_in_one_pool_leave_nothing() {
        let d = scratch("fresh-cancel");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&dst).unwrap();
        let sources = selection(&src);
        // Row 0 cancels itself when it begins: a wake comes at once on `begin`.
        let me: Arc<std::sync::OnceLock<Arc<Progress>>> = Arc::default();
        let seen = me.clone();
        let quits = Arc::new(Progress::new(Some(Arc::new(move || {
            if let Some(p) = seen.get().filter(|p| !p.cancelled()) {
                p.cancel();
            }
        }))));
        let _ = me.set(quits.clone());
        let rest: Vec<Progress> = sources[1..].iter().map(|_| Progress::new(None)).collect();
        rest[0].cancel();
        let progs: Vec<&Progress> = std::iter::once(&*quits).chain(&rest).collect();
        let got = fresh(&sources, &progs, &dst, false);
        assert!(quits.cancelled(), "row 0 began and cancelled itself");
        for i in [0, 1] {
            assert_eq!(got[i], Err(CANCELLED.into()), "row {i}");
            assert!(!dst.join(sources[i].file_name().unwrap()).exists(), "row {i}'s folder isn't there");
        }
        for (i, src) in sources.iter().enumerate().skip(2) {
            let made = dst.join(src.file_name().unwrap());
            assert_eq!(got[i], Ok(TransferOutcome::Copied { made: made.clone(), replaced: false }), "row {i}");
            assert!(tree_of(&made) == tree_of(src), "row {i} arrived whole");
        }
        let _ = std::fs::remove_dir_all(d);
    }

    /// A pooled copy of many rows sharing a [`WakeGate`] throttles UI wakes across the batch
    /// instead of waking once per row start and end, and lock-free `running_for` reports elapsed
    /// time once begun.
    #[test]
    fn pooled_copy_throttles_wakes_and_tracks_running_for_lock_free() {
        use std::sync::atomic::AtomicUsize;
        let d = scratch("pool-wakes");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let mut sources = Vec::new();
        for i in 0..100 {
            let f = src.join(format!("w{i:03}.txt"));
            std::fs::write(&f, format!("wake {i}")).unwrap();
            sources.push(f);
        }
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_c = wakes.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wakes_c.fetch_add(1, Ordering::Relaxed);
        });
        let gate = Arc::new(WakeGate::default());
        let progs: Vec<Progress> = (0..sources.len()).map(|_| Progress::with_gate(Some(wake.clone()), Some(gate.clone()))).collect();
        assert!(progs[0].running_for().is_none(), "not started yet");
        let rows: Vec<(&Path, &Progress)> = sources.iter().map(PathBuf::as_path).zip(progs.iter()).collect();
        transfer_fresh(&rows, &dst, false, 4, &|i, res| {
            progs[i].end_pooled(res.map(|_| ()));
        });
        progs[0].wake_now();
        assert!(progs.iter().all(|p| p.stage() == Stage::Done));
        assert!(progs[0].running_for().is_some_and(|s| s >= 0.0));
        let n_wakes = wakes.load(Ordering::Relaxed);
        assert!((2..40).contains(&n_wakes), "100 pooled rows must not fire 200 unthrottled wakes, got {n_wakes}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn schedule_orders_largest_first_and_interleaves_uneven_folders() {
        let prog = Progress::new(None);
        // Single folder (mixed sizes): largest files must start first (LPT).
        let mixed: Vec<FileTask> = [4096u64, 64 << 20, 512, 16 << 20, 1 << 20]
            .into_iter()
            .enumerate()
            .map(|(i, sz)| FileTask { src: PathBuf::from(format!("s/{i}")), to: PathBuf::from(format!("d/{i}")), known_size: Some(sz), overwrite: false })
            .collect();
        let rows = [(&prog, mixed)];
        let order = schedule_files(&rows);
        let sizes: Vec<u64> = order.iter().map(|(_, t)| t.known_size.unwrap()).collect();
        assert_eq!(sizes, vec![64 << 20, 16 << 20, 1 << 20, 4096, 512], "LPT descending order");

        // Uneven folders: 1 folder of 500 files + 50 folders of 10 files (1,000 total).
        let mut uneven_rows: Vec<(&Progress, Vec<FileTask>)> = Vec::new();
        let big: Vec<FileTask> = (0..500)
            .map(|i| FileTask { src: PathBuf::from(format!("s/d000/f{i}")), to: PathBuf::from(format!("d/d000/f{i}")), known_size: Some(4096), overwrite: false })
            .collect();
        uneven_rows.push((&prog, big));
        for d in 1..=50 {
            let small: Vec<FileTask> = (0..10)
                .map(|i| FileTask { src: PathBuf::from(format!("s/d{d:03}/f{i}")), to: PathBuf::from(format!("d/d{d:03}/f{i}")), known_size: Some(4096), overwrite: false })
                .collect();
            uneven_rows.push((&prog, small));
        }
        let order = schedule_files(&uneven_rows);
        assert_eq!(order.len(), 1000);
        // No long burst of consecutive files in `d000` (must alternate smoothly, never stranding
        // 490 files of `d000` at the tail).
        let (mut run, mut max_run) = (0usize, 0usize);
        for &(r, _) in &order {
            if r == 0 {
                run += 1;
                max_run = max_run.max(run);
            } else {
                run = 0;
            }
        }
        assert!(max_run <= 2, "d000 must stay interleaved throughout, got max consecutive run {max_run}");
        // Both halves finish together: last 20 items still mix `d000` and small folders.
        let tail_big = order[980..].iter().filter(|&&(r, _)| r == 0).count();
        assert!((8..=12).contains(&tail_big), "tail should remain balanced, got {tail_big}/20 from d000");
    }

    #[test]
    fn dest_names_bounded_gates_small_and_large_destinations() {
        let d = scratch("bounded-names");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();

        // Fewer than 16 probes never scans `dst`.
        assert!(dest_names_bounded(&dst, 15).is_none());
        // >= 16 probes on an empty destination succeeds in one pass.
        assert_eq!(dest_names_bounded(&dst, 16).unwrap().len(), 0);

        // Destination exceeding `probe_count * 4` entries bails out to per-item `path_occupied`.
        for i in 0..70 {
            std::fs::write(dst.join(format!("e{i:03}.txt")), "x").unwrap();
        }
        assert!(dest_names_bounded(&dst, 16).is_none(), "70 entries > 16*4 must bail out");
        // Yet `split_rows` still classifies clashes accurately after bailout.
        let mut sources = Vec::new();
        for i in 0..20 {
            let p = src.join(format!("s{i:02}.txt"));
            std::fs::write(&p, "y").unwrap();
            sources.push(p);
        }
        let clash = src.join("e005.txt");
        std::fs::write(&clash, "y").unwrap();
        sources.push(clash);
        let (together, in_turn) = split_rows(&sources, &dst);
        assert_eq!(together.len(), 20);
        assert_eq!(in_turn, vec![20]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn gather_sets_known_size_for_regular_files_and_none_for_symlinks() {
        let d = scratch("gather-size");
        let (src, to) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("reg.bin"), vec![1u8; 1234]).unwrap();
        let target = d.join("target.bin");
        std::fs::write(&target, vec![2u8; 5678]).unwrap();
        let link = src.join("link.bin");
        let linked = {
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(&target, &link).is_ok()
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&target, &link).is_ok()
            }
        };
        let mut files = Vec::new();
        let mut total = 0u64;
        let mut made_dir = false;
        gather(&src, &to, &Progress::new(None), &mut files, &mut total, &mut made_dir, 2).unwrap();
        assert!(made_dir);
        let reg = files.iter().find(|f| f.src.ends_with("reg.bin")).unwrap();
        assert_eq!(reg.known_size, Some(1234));
        if linked {
            let sym = files.iter().find(|f| f.src.ends_with("link.bin")).unwrap();
            assert_eq!(sym.known_size, None, "symlinks must keep known_size=None so PART_FROM checks the target");
            assert_eq!(total, 1234 + 5678);
        } else {
            assert_eq!(total, 1234);
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn parallel_gather_handles_nested_trees_and_cancel() {
        let d = scratch("par-gather");
        let src = d.join("src");
        for a in 0..8 {
            for b in 0..4 {
                let dir = src.join(format!("a{a}/b{b}"));
                std::fs::create_dir_all(&dir).unwrap();
                for f in 0..5 {
                    std::fs::write(dir.join(format!("f{f}.txt")), vec![b'x'; 100]).unwrap();
                }
            }
        }
        let to = d.join("dst");
        let mut files = Vec::new();
        let mut total = 0u64;
        let mut made_dir = false;
        gather(&src, &to, &Progress::new(None), &mut files, &mut total, &mut made_dir, 4).unwrap();
        assert!(made_dir);
        assert_eq!(files.len(), 8 * 4 * 5);
        assert_eq!(total, (8 * 4 * 5 * 100) as u64);
        assert!(to.join("a7/b3").is_dir());

        // Pre-cancelled progress aborts immediately without creating `to2`.
        let prog = Progress::new(None);
        prog.cancel();
        let to2 = d.join("dst2");
        let mut files2 = Vec::new();
        let mut total2 = 0u64;
        let mut made2 = false;
        let err = gather(&src, &to2, &prog, &mut files2, &mut total2, &mut made2, 4).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        assert!(!made2);
        assert!(!to2.exists());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn parallel_merge_copies_fresh_and_resolves_conflicts_replace_skip_keep_both() {
        use crate::conflict::{Choice, Resolver};
        let d = scratch("par-merge-copy");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("existing_sub")).unwrap();
        std::fs::create_dir_all(src.join("fresh_sub/deep")).unwrap();
        std::fs::create_dir_all(dst.join("existing_sub")).unwrap();

        // 40 fresh files at root + existing_sub + fresh_sub, plus 10 conflicting files.
        for i in 0..20 {
            std::fs::write(src.join(format!("new_{i:02}.txt")), format!("new {i}")).unwrap();
            std::fs::write(src.join(format!("existing_sub/sub_{i:02}.txt")), format!("sub {i}")).unwrap();
            std::fs::write(src.join(format!("fresh_sub/deep/f_{i:02}.txt")), format!("deep {i}")).unwrap();
        }
        for i in 0..10 {
            std::fs::write(src.join(format!("clash_{i:02}.txt")), format!("src {i}")).unwrap();
            std::fs::write(dst.join(format!("clash_{i:02}.txt")), format!("dst {i}")).unwrap();
        }
        std::fs::write(dst.join("untouched.txt"), "keep").unwrap();

        // Replace: overwrites clashes via part files while copying all fresh files & subdirs.
        let mut kept = false;
        merge_local_dir_parallel(&src, &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Replace)), 4, &mut kept).unwrap();
        assert!(!kept);
        assert_eq!(std::fs::read_to_string(dst.join("untouched.txt")).unwrap(), "keep");
        for i in 0..20 {
            assert_eq!(std::fs::read_to_string(dst.join(format!("new_{i:02}.txt"))).unwrap(), format!("new {i}"));
            assert_eq!(std::fs::read_to_string(dst.join(format!("existing_sub/sub_{i:02}.txt"))).unwrap(), format!("sub {i}"));
            assert_eq!(std::fs::read_to_string(dst.join(format!("fresh_sub/deep/f_{i:02}.txt"))).unwrap(), format!("deep {i}"));
        }
        for i in 0..10 {
            assert_eq!(std::fs::read_to_string(dst.join(format!("clash_{i:02}.txt"))).unwrap(), format!("src {i}"));
        }

        // Skip: keeps existing destination content and marks `kept = true`.
        let dst_skip = d.join("dst-skip");
        std::fs::create_dir_all(dst_skip.join("existing_sub")).unwrap();
        std::fs::write(dst_skip.join("clash_00.txt"), "old-skip").unwrap();
        let mut kept_skip = false;
        merge_local_dir_parallel(&src, &dst_skip, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip)), 4, &mut kept_skip).unwrap();
        assert!(kept_skip);
        assert_eq!(std::fs::read_to_string(dst_skip.join("clash_00.txt")).unwrap(), "old-skip");
        assert_eq!(std::fs::read_to_string(dst_skip.join("new_00.txt")).unwrap(), "new 0");

        // KeepBoth: numbers clashes without overwriting existing files.
        let dst_kb = d.join("dst-kb");
        std::fs::create_dir_all(dst_kb.join("existing_sub")).unwrap();
        std::fs::write(dst_kb.join("clash_00.txt"), "old-kb").unwrap();
        let mut kept_kb = false;
        merge_local_dir_parallel(&src, &dst_kb, false, &Progress::new(None), Some(&Resolver::fixed(Choice::KeepBoth)), 4, &mut kept_kb).unwrap();
        assert!(!kept_kb);
        assert_eq!(std::fs::read_to_string(dst_kb.join("clash_00.txt")).unwrap(), "old-kb");
        assert_eq!(std::fs::read_to_string(dst_kb.join("clash_00 (2).txt")).unwrap(), "src 0");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn parallel_merge_move_keeps_source_on_skip_and_error_and_cleans_empty_dirs() {
        use crate::conflict::{Choice, Resolver};
        let d = scratch("par-merge-move");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::create_dir_all(src.join("fresh")).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        std::fs::write(src.join("sub/go.txt"), "go").unwrap();
        std::fs::write(src.join("sub/skip.txt"), "src-skip").unwrap();
        std::fs::write(dst.join("sub/skip.txt"), "dst-skip").unwrap();
        std::fs::write(src.join("fresh/a.txt"), "a").unwrap();

        let mut kept = false;
        merge_local_dir_parallel(&src, &dst, true, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip)), 4, &mut kept).unwrap();
        assert!(kept);
        assert_eq!(std::fs::read_to_string(dst.join("sub/go.txt")).unwrap(), "go");
        assert_eq!(std::fs::read_to_string(dst.join("fresh/a.txt")).unwrap(), "a");
        assert!(!src.join("sub/go.txt").exists(), "moved fresh file removed from source");
        assert!(!src.join("fresh").exists(), "moved fresh subdir removed from source");
        assert!(src.join("sub/skip.txt").exists(), "skipped file kept at source");

        // Error during parallel copy must keep ALL source files intact on Move.
        let (src2, dst2) = (d.join("s2"), d.join("t2"));
        std::fs::create_dir_all(&src2).unwrap();
        std::fs::create_dir_all(&dst2).unwrap();
        std::fs::write(src2.join("ok.txt"), "ok").unwrap();
        let stuck = src2.join("stuck.txt");
        std::fs::write(&stuck, "x").unwrap();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(0).open(&stuck).unwrap()
        };
        #[cfg(unix)]
        let held = {
            std::fs::remove_file(&stuck).unwrap();
            std::os::unix::net::UnixListener::bind(&stuck).unwrap()
        };
        let mut kept2 = false;
        let err = merge_local_dir_parallel(&src2, &dst2, true, &Progress::new(None), Some(&Resolver::fixed(Choice::Replace)), 4, &mut kept2).unwrap_err();
        assert_ne!(err, CANCELLED);
        assert!(src2.join("ok.txt").exists(), "failed parallel merge move must not delete sibling sources");
        drop(held);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn parallel_merge_cancel_cleans_fresh_dirs_and_keeps_existing_destination() {
        use crate::conflict::{Choice, Resolver};
        let d = scratch("par-merge-cancel");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(src.join("new_dir")).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("existing.txt"), "keep-me").unwrap();
        std::fs::write(src.join("existing.txt"), "overwrite-me").unwrap();
        for i in 0..20 {
            std::fs::write(src.join(format!("new_dir/f{i:02}.txt")), vec![b'z'; 4096]).unwrap();
        }
        let prog = Progress::new(None);
        prog.cancel();
        let mut kept = false;
        let err = merge_local_dir_parallel(&src, &dst, true, &prog, Some(&Resolver::fixed(Choice::Replace)), 4, &mut kept).unwrap_err();
        assert_eq!(err, CANCELLED);
        assert_eq!(std::fs::read_to_string(dst.join("existing.txt")).unwrap(), "keep-me");
        assert!(!dst.join("new_dir").exists(), "cancelled merge must not leave fresh subdirs behind");
        assert!(src.join("new_dir/f00.txt").exists(), "cancelled merge move keeps source intact");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn pooled_multi_folder_merge_shares_pool_and_honours_policy() {
        use crate::conflict::{Choice, Resolver};
        let d = scratch("pooled-merge");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let mut sources = Vec::new();
        for dir_i in 0..10 {
            let name = format!("d{dir_i:02}");
            let s = src.join(&name);
            let t = dst.join(&name);
            std::fs::create_dir_all(&s).unwrap();
            std::fs::create_dir_all(&t).unwrap();
            for f in 0..10 {
                std::fs::write(s.join(format!("f{f:02}.txt")), format!("src-{dir_i}-{f}")).unwrap();
            }
            std::fs::write(t.join("f00.txt"), format!("old-{dir_i}")).unwrap();
            sources.push(s);
        }
        // Also include one loose conflicting file that must stay in `rest`.
        std::fs::write(src.join("file.txt"), "src-file").unwrap();
        std::fs::write(dst.join("file.txt"), "dst-file").unwrap();
        sources.push(src.join("file.txt"));

        let (together, in_turn) = split_rows(&sources, &dst);
        assert!(together.is_empty());
        let (merges, rest) = split_merge_rows(&sources, &in_turn, &dst);
        assert_eq!(merges, (0..10).collect::<Vec<_>>());
        assert_eq!(rest, vec![10]);

        let progs: Vec<Progress> = merges.iter().map(|_| Progress::new(None)).collect();
        let rows: Vec<(&Path, &Progress)> = merges.iter().zip(&progs).map(|(&i, p)| (sources[i].as_path(), p)).collect();
        let outcomes: Mutex<Vec<(usize, Result<TransferOutcome, String>)>> = Mutex::default();
        transfer_merged(&rows, &dst, false, Some(&Resolver::fixed(Choice::Skip)), 4, &|k, r| {
            outcomes.lock().unwrap().push((k, r));
        });
        let outcomes = outcomes.into_inner().unwrap();
        assert_eq!(outcomes.len(), 10);
        assert!(outcomes.iter().all(|(_, r)| matches!(r, Ok(TransferOutcome::Merged))));
        for dir_i in 0..10 {
            let t = dst.join(format!("d{dir_i:02}"));
            assert_eq!(std::fs::read_to_string(t.join("f00.txt")).unwrap(), format!("old-{dir_i}"), "skipped file kept");
            for f in 1..10 {
                assert_eq!(std::fs::read_to_string(t.join(format!("f{f:02}.txt"))).unwrap(), format!("src-{dir_i}-{f}"));
            }
        }
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn transfer_local_honours_replace_skip_keep_both_and_newer() {
        use crate::conflict::{Choice, Resolver};
        use std::time::{Duration, SystemTime};

        let root = scratch("conflict");
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join("pasta")).unwrap();
        std::fs::create_dir_all(dst.join("pasta")).unwrap();

        let older = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let newer = older + Duration::from_secs(60);
        let set_time = |p: &Path, t: SystemTime| {
            let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_modified(t).unwrap();
        };

        // Replace overwrites destination content.
        std::fs::write(src.join("r.txt"), "novo").unwrap();
        std::fs::write(dst.join("r.txt"), "velho").unwrap();
        let out = transfer_local(&src.join("r.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Replace))).unwrap();
        assert_eq!(out, TransferOutcome::Copied { made: dst.join("r.txt"), replaced: true });
        assert_eq!(std::fs::read_to_string(dst.join("r.txt")).unwrap(), "novo");

        // Skip keeps destination intact and marks Progress as Skipped.
        std::fs::write(src.join("s.txt"), "novo").unwrap();
        std::fs::write(dst.join("s.txt"), "velho").unwrap();
        let prog = Progress::new(None);
        let out = transfer_local(&src.join("s.txt"), &dst, true, &prog, Some(&Resolver::fixed(Choice::Skip))).unwrap();
        assert_eq!(out, TransferOutcome::Skipped);
        assert_eq!(prog.stage(), Stage::Skipped);
        assert_eq!(std::fs::read_to_string(dst.join("s.txt")).unwrap(), "velho");
        assert!(src.join("s.txt").exists(), "skipped move must keep source");

        // KeepBoth creates numbered copy without touching existing destination.
        std::fs::write(src.join("k.txt"), "novo").unwrap();
        std::fs::write(dst.join("k.txt"), "velho").unwrap();
        let out = transfer_local(&src.join("k.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::KeepBoth))).unwrap();
        assert_eq!(out, TransferOutcome::Copied { made: dst.join("k (2).txt"), replaced: false });
        assert_eq!(std::fs::read_to_string(dst.join("k.txt")).unwrap(), "velho");
        assert_eq!(std::fs::read_to_string(dst.join("k (2).txt")).unwrap(), "novo");

        // ReplaceNewer replaces only when source is newer.
        std::fs::write(src.join("n1.txt"), "mais-novo").unwrap();
        std::fs::write(dst.join("n1.txt"), "antigo").unwrap();
        set_time(&src.join("n1.txt"), newer);
        set_time(&dst.join("n1.txt"), older);
        let out = transfer_local(&src.join("n1.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::ReplaceNewer))).unwrap();
        assert_eq!(out, TransferOutcome::Copied { made: dst.join("n1.txt"), replaced: true });
        assert_eq!(std::fs::read_to_string(dst.join("n1.txt")).unwrap(), "mais-novo");

        std::fs::write(src.join("n2.txt"), "antigo-src").unwrap();
        std::fs::write(dst.join("n2.txt"), "mais-novo-dst").unwrap();
        set_time(&src.join("n2.txt"), older);
        set_time(&dst.join("n2.txt"), newer);
        let out = transfer_local(&src.join("n2.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::ReplaceNewer))).unwrap();
        assert_eq!(out, TransferOutcome::Skipped);
        assert_eq!(std::fs::read_to_string(dst.join("n2.txt")).unwrap(), "mais-novo-dst");

        // Folder merge keeps existing untouched files and resolves inner collisions.
        std::fs::write(dst.join("pasta/fica.txt"), "intacto").unwrap();
        std::fs::write(dst.join("pasta/colide.txt"), "destino").unwrap();
        std::fs::write(src.join("pasta/colide.txt"), "origem").unwrap();
        std::fs::write(src.join("pasta/novo.txt"), "novo").unwrap();
        let out = transfer_local(&src.join("pasta"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip))).unwrap();
        assert_eq!(out, TransferOutcome::Merged);
        assert_eq!(std::fs::read_to_string(dst.join("pasta/fica.txt")).unwrap(), "intacto");
        assert_eq!(std::fs::read_to_string(dst.join("pasta/colide.txt")).unwrap(), "destino");
        assert_eq!(std::fs::read_to_string(dst.join("pasta/novo.txt")).unwrap(), "novo");

        // Same-folder copy auto-renames without prompting.
        let out = transfer_local(&dst.join("r.txt"), &dst, false, &Progress::new(None), Some(&Resolver::fixed(Choice::Skip))).unwrap();
        assert_eq!(out, TransferOutcome::Copied { made: dst.join("r - Cópia.txt"), replaced: false });

        let _ = std::fs::remove_dir_all(root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trash_context_uses_ns_file_manager_on_macos() {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        assert!(matches!(trash_context().delete_method(), DeleteMethod::NsFileManager));
    }

    #[test]
    fn new_file_creates_atomically_and_rejects_reserved_or_existing() {
        let d = scratch("new-file");
        let created = new_file(&d, "notas.txt").unwrap();
        assert_eq!(created, d.join("notas.txt"));
        assert_eq!(std::fs::metadata(&created).unwrap().len(), 0);
        // Dotfiles like `.gitignore` are valid file names.
        assert!(new_file(&d, ".gitignore").unwrap().is_file());
        // Existing file is never overwritten or truncated.
        std::fs::write(&created, "keep-me").unwrap();
        assert!(new_file(&d, "notas.txt").is_err());
        assert_eq!(std::fs::read_to_string(&created).unwrap(), "keep-me");
        // Invalid characters, trailing dots/spaces, and Windows reserved device names are refused.
        for bad in ["", "   ", ".", "..", "a/b", r"a\b", "a:b", "foo.", "foo ", "CON", "con.txt", "LPT1", "com9.log", "NUL"] {
            assert!(new_file(&d, bad).is_err(), "expected {bad:?} to be rejected");
        }
        assert!(new_file(&d, "Console.txt").is_ok());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn terminal_command_builders_skip_cmd_on_unc_and_respect_platforms() {
        let local = Path::new(if cfg!(windows) { r"C:\Users\Ana" } else { "/tmp/ana" });
        let win_local = windows_terminal_commands(local);
        assert_eq!(win_local[0].program, "wt.exe");
        assert_eq!(win_local[0].args, vec![std::ffi::OsString::from("-d"), local.as_os_str().to_os_string()]);
        assert!(win_local.iter().any(|c| c.program == "cmd.exe"));
        assert!(win_local.iter().all(|c| c.program == "wt.exe" || c.current_dir.as_deref() == Some(local)));

        // `std::path::Path` only parses `\\server\share\...` UNC prefixes on Windows.
        if cfg!(windows) {
            let unc = Path::new(r"\\wsl.localhost\Ubuntu\home");
            let win_unc = windows_terminal_commands(unc);
            assert_eq!(win_unc[0].program, "wt.exe");
            assert!(win_unc.iter().any(|c| c.program == "pwsh.exe"));
            assert!(!win_unc.iter().any(|c| c.program == "cmd.exe"), "cmd.exe must be skipped on UNC paths");
        }

        let mac = macos_terminal_commands(local);
        assert_eq!(mac.len(), 1);
        assert_eq!(mac[0].program, "open");
        assert_eq!(mac[0].args, vec![std::ffi::OsString::from("-a"), std::ffi::OsString::from("Terminal"), local.as_os_str().to_os_string()]);

        let linux = linux_terminal_commands(local, Some("wezterm"));
        assert_eq!(linux[0].program, "wezterm");
        assert_eq!(linux[0].current_dir.as_deref(), Some(local));
        assert!(linux.iter().any(|c| c.program == "x-terminal-emulator"));
        assert!(linux.iter().any(|c| c.program == "xterm"));
    }

    #[test]
    fn reveal_command_builders_format_platform_args_without_quotes() {
        let item = Path::new(if cfg!(windows) { r"C:\My Docs\report final.pdf" } else { "/tmp/My Docs/report final.pdf" });
        let win = windows_reveal_command(item);
        assert_eq!(win.program, "explorer.exe");
        assert_eq!(win.args.len(), 1);
        let win_arg = win.args[0].to_string_lossy();
        assert!(win_arg.starts_with("/select,"));
        assert!(!win_arg.contains('"'), "must not embed literal quotes in /select arg: {win_arg}");
        assert!(win_arg.ends_with("report final.pdf"));

        let root = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
        let win_root = windows_reveal_command(root);
        assert_eq!(win_root.args, vec![root.as_os_str().to_os_string()]);

        let mac = macos_reveal_command(item);
        assert_eq!(mac.program, "open");
        assert_eq!(mac.args, vec![std::ffi::OsString::from("-R"), item.as_os_str().to_os_string()]);

        let (dbus, xdg) = linux_reveal_commands(Path::new("/tmp/My Docs/report final.pdf"));
        assert_eq!(dbus.program, "dbus-send");
        assert!(dbus.args.iter().any(|a| a == "org.freedesktop.FileManager1.ShowItems"));
        assert!(dbus.args.iter().any(|a| a == "array:string:file:///tmp/My%20Docs/report%20final.pdf"));
        assert_eq!(xdg.program, "xdg-open");
        assert_eq!(xdg.args, vec![std::ffi::OsString::from("/tmp/My Docs")]);
    }
}
