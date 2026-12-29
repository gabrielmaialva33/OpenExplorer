//! External and OS-native archive extraction (local files), built-in pure-Rust `.zst` /
//! `.tar.zst` / `.tzst` extraction via `rune-zstd` and `rune-update::tar_zst`, and OS-native
//! `.zip` creation.
//!
//! Other formats delegate to user-installed tools (HatchZip, 7-Zip, NanaZip, WinRAR, PeaZip,
//! Bandizip), a configured custom executable, or the operating system's built-in `tar` / `unzip`.

#![allow(dead_code)]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use openexplorer_i18n::{t, tr};

use crate::settings::{ArchiveExtractor, Settings};

const COMPOUND_SUFFIXES: &[&str] = &[
    ".tar.gz",
    ".tar.bz2",
    ".tar.xz",
    ".tar.zst",
    ".tar.lz",
    ".tar.lzma",
    ".tar.lz4",
];

const SINGLE_SUFFIXES: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".tgz", ".tbz", ".tbz2", ".txz", ".tzst", ".gz", ".bz2",
    ".xz", ".zst", ".iso", ".cab", ".lzma", ".001", ".z01",
];

static ZSTD_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

// Match standard Zstandard's default 128 MiB window cap (2^27) so `zstd --ultra -21/-22` and
// `zstd --long` files extract cleanly.
const ZSTD_MAX_PLAIN_WINDOW_LOG: u32 = rune_zstd::DEFAULT_MAX_WINDOW_LOG;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ZstdExtractLimits {
    pub(crate) max_entries: usize,
    pub(crate) max_entry_bytes: u64,
    pub(crate) max_total_bytes: u64,
    pub(crate) max_window_log: u32,
}

impl Default for ZstdExtractLimits {
    fn default() -> Self {
        Self {
            max_entries: rune_update::tar_zst::DEFAULT_MAX_ENTRIES,
            max_entry_bytes: rune_update::tar_zst::DEFAULT_MAX_ENTRY_BYTES,
            max_total_bytes: rune_update::tar_zst::DEFAULT_MAX_TOTAL_BYTES,
            max_window_log: ZSTD_MAX_PLAIN_WINDOW_LOG,
        }
    }
}

struct CreatedDirGuard {
    created: bool,
    dir: PathBuf,
}

impl CreatedDirGuard {
    fn disarm(&mut self) {
        self.created = false;
    }
}

impl Drop for CreatedDirGuard {
    fn drop(&mut self) {
        cleanup_empty_dir(self.created, &self.dir);
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Detected external or OS-native archive extractor available on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedExtractor {
    pub kind: ArchiveExtractor,
    pub gui_path: Option<PathBuf>,
    pub cli_path: Option<PathBuf>,
}

/// Prepared external command for archive extraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCommand {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub current_dir: Option<PathBuf>,
    pub is_gui: bool,
    pub is_system: bool,
    /// True when the tool itself creates the target folder (e.g. `hatchzip-gui --extract-to`).
    pub creates_target_dir: bool,
    pub dest_dir: PathBuf,
    pub tool_name: String,
}

impl ToolCommand {
    /// The console 7-Zip or NanaZip, whose `-aos` skips names already taken and still reports success.
    fn is_console_7zip(&self) -> bool {
        !self.is_gui
            && self
                .program
                .file_stem()
                .and_then(|n| n.to_str())
                .is_some_and(|n| ["7z", "7zz", "7za", "NanaZipC"].iter().any(|z| n.eq_ignore_ascii_case(z)))
    }

    pub fn needs_preflight(&self) -> bool {
        self.is_system || self.is_console_7zip()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExtractConfigError {
    NoExtractorFound,
    ToolNotFound(String),
    CustomMissing,
}

impl ExtractConfigError {
    pub fn to_message(&self) -> String {
        match self {
            ExtractConfigError::NoExtractorFound => t!("archive.no_extractor_found").into(),
            ExtractConfigError::ToolNotFound(tool) => {
                tr!("archive.extractor_not_found", tool = tool)
            }
            ExtractConfigError::CustomMissing => t!("archive.custom_extractor_missing").into(),
        }
    }
}

/// Returns `true` when `name` has a recognized archive extension (case-insensitive).
pub fn is_archive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    COMPOUND_SUFFIXES
        .iter()
        .chain(SINGLE_SUFFIXES.iter())
        .any(|suf| lower.len() > suf.len() && lower.ends_with(suf))
}

/// Returns `true` when `name` ends with `.zip` (case-insensitive) and has a non-empty stem.
pub fn is_zip(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.len() > 4 && lower.ends_with(".zip")
}

/// Returns `true` when `name` ends with `.tar.zst` or `.tzst` (case-insensitive) and has a stem.
pub fn is_tar_zst(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.len() > 8 && lower.ends_with(".tar.zst"))
        || (lower.len() > 5 && lower.ends_with(".tzst"))
}

/// Returns `true` when `name` is a single-file `.zst` stream (not `.tar.zst` or `.tzst`).
pub fn is_plain_zst(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.len() > 4
        && lower.ends_with(".zst")
        && !lower.ends_with(".tar.zst")
        && !lower.ends_with(".tzst")
}

/// Returns `true` when `name` can be extracted in pure Rust via `rune-zstd` / `rune-update`.
pub fn is_builtin_zstd(name: &str) -> bool {
    is_tar_zst(name) || is_plain_zst(name)
}

/// Returns `true` when `settings` should route `archive` through the built-in pure-Rust Zstandard
/// extractor instead of spawning an external executable.
pub fn should_use_builtin_zstd(settings: &Settings, archive: &Path) -> bool {
    matches!(
        settings.archive_extractor,
        ArchiveExtractor::Auto | ArchiveExtractor::System
    ) && archive
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_builtin_zstd)
}

/// Folder name stem derived from an archive filename (e.g. `foo.tar.gz` -> `foo`, `game.7z.001` -> `game`).
pub fn folder_stem(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for suf in COMPOUND_SUFFIXES {
        if lower.len() > suf.len() && lower.ends_with(suf) {
            return clean_stem(&name[..name.len() - suf.len()]);
        }
    }
    for suf in SINGLE_SUFFIXES {
        if lower.len() > suf.len() && lower.ends_with(suf) {
            let mut stripped = &name[..name.len() - suf.len()];
            // Handle split archives like `game.7z.001` or `game.zip.001`.
            if matches!(*suf, ".001" | ".z01") {
                let s_lower = stripped.to_ascii_lowercase();
                for inner in [".7z", ".zip", ".rar", ".tar"] {
                    if s_lower.len() > inner.len() && s_lower.ends_with(inner) {
                        stripped = &stripped[..stripped.len() - inner.len()];
                        break;
                    }
                }
            }
            return clean_stem(stripped);
        }
    }
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    clean_stem(stem)
}

fn clean_stem(raw: &str) -> String {
    let trimmed = raw.trim_end_matches(['.', ' ']);
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || SINGLE_SUFFIXES.iter().any(|s| s.eq_ignore_ascii_case(trimmed))
        || COMPOUND_SUFFIXES.iter().any(|s| s.eq_ignore_ascii_case(trimmed))
    {
        "extracted".to_string()
    } else {
        trimmed.to_string()
    }
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
            #[cfg(windows)]
            if !name.contains('.') {
                let exe = dir.join(format!("{name}.exe"));
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}

fn first_existing(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

/// Discovers installed archive extractors on the current OS using filesystem/PATH lookups only.
pub fn detect_extractors() -> Vec<DetectedExtractor> {
    let mut out = Vec::new();
    for kind in [
        ArchiveExtractor::HatchZip,
        ArchiveExtractor::SevenZip,
        ArchiveExtractor::NanaZip,
        ArchiveExtractor::WinRar,
        ArchiveExtractor::PeaZip,
        ArchiveExtractor::Bandizip,
        ArchiveExtractor::System,
    ] {
        if let Some(d) = detect_one(kind) {
            out.push(d);
        }
    }
    out
}

fn detect_one(kind: ArchiveExtractor) -> Option<DetectedExtractor> {
    match kind {
        ArchiveExtractor::HatchZip => {
            #[cfg(windows)]
            {
                let mut gui_cands = Vec::new();
                let mut cli_cands = Vec::new();
                for base in env_dirs(&["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]) {
                    let dir = if base.ends_with("AppData\\Local") || base.to_string_lossy().to_ascii_lowercase().ends_with("local") {
                        base.join("Programs").join("HatchZip")
                    } else {
                        base.join("HatchZip")
                    };
                    gui_cands.push(dir.join("hatchzip-gui.exe"));
                    cli_cands.push(dir.join("hatchzip.exe"));
                    cli_cands.push(dir.join("hz.exe"));
                }
                let gui = first_existing(&gui_cands).or_else(|| find_in_path(&["hatchzip-gui.exe"]));
                let cli = first_existing(&cli_cands).or_else(|| find_in_path(&["hatchzip.exe", "hz.exe"]));
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
            #[cfg(target_os = "macos")]
            {
                let gui = first_existing(&[
                    PathBuf::from("/Applications/HatchZip.app/Contents/MacOS/hatchzip-gui"),
                ])
                .or_else(|| find_in_path(&["hatchzip-gui"]));
                let cli = first_existing(&[
                    PathBuf::from("/Applications/HatchZip.app/Contents/MacOS/hatchzip"),
                ])
                .or_else(|| find_in_path(&["hatchzip", "hz"]));
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let gui = find_in_path(&["hatchzip-gui"]);
                let cli = find_in_path(&["hatchzip", "hz"]);
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
        }
        ArchiveExtractor::SevenZip => {
            #[cfg(windows)]
            {
                let mut gui_cands = Vec::new();
                let mut cli_cands = Vec::new();
                for base in env_dirs(&["ProgramFiles", "ProgramFiles(x86)"]) {
                    let dir = base.join("7-Zip");
                    gui_cands.push(dir.join("7zG.exe"));
                    cli_cands.push(dir.join("7z.exe"));
                }
                let gui = first_existing(&gui_cands).or_else(|| find_in_path(&["7zG.exe"]));
                let cli = first_existing(&cli_cands).or_else(|| find_in_path(&["7z.exe"]));
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
            #[cfg(not(windows))]
            {
                let cli = find_in_path(&["7z", "7zz", "7za"]);
                cli.map(|p| DetectedExtractor {
                    kind,
                    gui_path: None,
                    cli_path: Some(p),
                })
            }
        }
        ArchiveExtractor::NanaZip => {
            #[cfg(windows)]
            {
                let mut gui_cands = Vec::new();
                let mut cli_cands = Vec::new();
                for base in env_dirs(&["LOCALAPPDATA"]) {
                    let apps = base.join("Microsoft").join("WindowsApps");
                    gui_cands.push(apps.join("NanaZipG.exe"));
                    cli_cands.push(apps.join("NanaZipC.exe"));
                }
                let gui = first_existing(&gui_cands).or_else(|| find_in_path(&["NanaZipG.exe"]));
                let cli = first_existing(&cli_cands).or_else(|| find_in_path(&["NanaZipC.exe"]));
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
            #[cfg(not(windows))]
            {
                None
            }
        }
        ArchiveExtractor::WinRar => {
            #[cfg(windows)]
            {
                let mut gui_cands = Vec::new();
                let mut cli_cands = Vec::new();
                for base in env_dirs(&["ProgramFiles", "ProgramFiles(x86)"]) {
                    let dir = base.join("WinRAR");
                    gui_cands.push(dir.join("WinRAR.exe"));
                    cli_cands.push(dir.join("UnRAR.exe"));
                    cli_cands.push(dir.join("Rar.exe"));
                }
                let gui = first_existing(&gui_cands).or_else(|| find_in_path(&["WinRAR.exe"]));
                let cli = first_existing(&cli_cands).or_else(|| find_in_path(&["UnRAR.exe", "Rar.exe"]));
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
            #[cfg(not(windows))]
            {
                let cli = find_in_path(&["unrar", "rar"]);
                cli.map(|p| DetectedExtractor {
                    kind,
                    gui_path: None,
                    cli_path: Some(p),
                })
            }
        }
        ArchiveExtractor::PeaZip => {
            #[cfg(windows)]
            {
                let mut gui_cands = Vec::new();
                for base in env_dirs(&["ProgramFiles", "ProgramFiles(x86)"]) {
                    gui_cands.push(base.join("PeaZip").join("peazip.exe"));
                }
                let gui = first_existing(&gui_cands).or_else(|| find_in_path(&["peazip.exe"]));
                gui.map(|p| DetectedExtractor {
                    kind,
                    gui_path: Some(p),
                    cli_path: None,
                })
            }
            #[cfg(not(windows))]
            {
                find_in_path(&["peazip"]).map(|p| DetectedExtractor {
                    kind,
                    gui_path: Some(p),
                    cli_path: None,
                })
            }
        }
        ArchiveExtractor::Bandizip => {
            #[cfg(windows)]
            {
                let mut gui_cands = Vec::new();
                let mut cli_cands = Vec::new();
                for base in env_dirs(&["ProgramFiles", "ProgramFiles(x86)"]) {
                    let dir = base.join("Bandizip");
                    gui_cands.push(dir.join("Bandizip.exe"));
                    cli_cands.push(dir.join("bz.exe"));
                }
                let gui = first_existing(&gui_cands).or_else(|| find_in_path(&["Bandizip.exe"]));
                let cli = first_existing(&cli_cands).or_else(|| find_in_path(&["bz.exe"]));
                (gui.is_some() || cli.is_some()).then_some(DetectedExtractor {
                    kind,
                    gui_path: gui,
                    cli_path: cli,
                })
            }
            #[cfg(not(windows))]
            {
                None
            }
        }
        ArchiveExtractor::System => {
            #[cfg(windows)]
            {
                let mut cands = Vec::new();
                for root in env_dirs(&["SystemRoot"]) {
                    cands.push(root.join("System32").join("tar.exe"));
                }
                let cli = first_existing(&cands).or_else(|| find_in_path(&["tar.exe"]));
                cli.map(|p| DetectedExtractor {
                    kind,
                    gui_path: None,
                    cli_path: Some(p),
                })
            }
            #[cfg(not(windows))]
            {
                let cli = find_in_path(&["tar", "bsdtar", "unzip"]);
                cli.map(|p| DetectedExtractor {
                    kind,
                    gui_path: None,
                    cli_path: Some(p),
                })
            }
        }
        ArchiveExtractor::Auto | ArchiveExtractor::Custom => None,
    }
}

fn env_dirs(vars: &[&str]) -> Vec<PathBuf> {
    vars.iter()
        .filter_map(|v| std::env::var_os(v).filter(|s| !s.is_empty()).map(PathBuf::from))
        .collect()
}

/// Returns the highest-priority detected extractor kind for `ArchiveExtractor::Auto`.
pub fn auto_detected_kind(detected: &[DetectedExtractor]) -> ArchiveExtractor {
    for kind in [
        ArchiveExtractor::HatchZip,
        ArchiveExtractor::SevenZip,
        ArchiveExtractor::NanaZip,
        ArchiveExtractor::WinRar,
        ArchiveExtractor::PeaZip,
        ArchiveExtractor::Bandizip,
        ArchiveExtractor::System,
    ] {
        if detected.iter().any(|d| d.kind == kind) {
            return kind;
        }
    }
    ArchiveExtractor::System
}

fn auto_kind_for(detected: &[DetectedExtractor], archive: &Path) -> ArchiveExtractor {
    tar_before_7zip(auto_detected_kind(detected), detected, archive)
}

/// 7-Zip and NanaZip unpack only the outer layer of a `.tar.gz`, leaving a `.tar`.
fn tar_before_7zip(kind: ArchiveExtractor, detected: &[DetectedExtractor], archive: &Path) -> ArchiveExtractor {
    let has_tar = if cfg!(windows) {
        detected.iter().any(|d| d.kind == ArchiveExtractor::System && d.cli_path.is_some())
    } else {
        detected.iter().any(|d| d.kind == ArchiveExtractor::System) && find_in_path(&["tar", "bsdtar"]).is_some()
    };
    if matches!(kind, ArchiveExtractor::SevenZip | ArchiveExtractor::NanaZip)
        && has_tar
        && is_tarball(archive)
    {
        return ArchiveExtractor::System;
    }
    kind
}

fn is_tarball(archive: &Path) -> bool {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    COMPOUND_SUFFIXES.iter().chain(&[".tar", ".tgz", ".tbz", ".tbz2", ".txz", ".tzst"]).any(|s| name.ends_with(s))
}

/// Returns a short UI label for what `Auto` resolves to (e.g. `"HatchZip"` or `"System"`).
pub fn auto_detected_label(detected: &[DetectedExtractor]) -> &'static str {
    auto_detected_kind(detected).display_name()
}

/// Checks whether extraction can run right now with `settings` and `detected` tools.
pub fn check_extract_available(
    settings: &Settings,
    detected: &[DetectedExtractor],
) -> Result<(), ExtractConfigError> {
    match settings.archive_extractor {
        ArchiveExtractor::Auto => {
            if detected.is_empty() {
                Err(ExtractConfigError::NoExtractorFound)
            } else {
                Ok(())
            }
        }
        ArchiveExtractor::Custom => {
            resolve_custom_program(&settings.custom_extractor_path)
                .map(|_| ())
                .ok_or(ExtractConfigError::CustomMissing)
        }
        kind => {
            if detected.iter().any(|d| d.kind == kind) {
                Ok(())
            } else {
                Err(ExtractConfigError::ToolNotFound(
                    kind.display_name().to_string(),
                ))
            }
        }
    }
}

fn resolve_custom_program(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.components().count() > 1 || path.is_absolute() {
        path.is_file().then_some(path)
    } else {
        find_in_path(&[trimmed])
    }
}

/// Splits a custom argument template honoring single and double quotes, without invoking a shell.
pub fn split_arg_template(template: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;

    for ch in template.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => {
                cur.push(ch);
                in_token = true;
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_whitespace() => {
                if in_token {
                    args.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            None => {
                cur.push(ch);
                in_token = true;
            }
        }
    }
    if in_token {
        args.push(cur);
    }
    args
}

/// Builds the command for GUI "Extract here" or "Extract to folder".
pub fn build_gui_extract_command(
    settings: &Settings,
    detected: &[DetectedExtractor],
    archive: &Path,
    parent_dir: &Path,
    to_folder: bool,
) -> Result<ToolCommand, ExtractConfigError> {
    let archive_name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    let stem = folder_stem(archive_name);
    let dest_dir = if to_folder {
        crate::ops::unique_in(parent_dir, &stem)
    } else {
        parent_dir.to_path_buf()
    };

    if settings.archive_extractor == ArchiveExtractor::Custom {
        let program = resolve_custom_program(&settings.custom_extractor_path)
            .ok_or(ExtractConfigError::CustomMissing)?;
        let template = if to_folder && !settings.custom_extractor_folder_args.trim().is_empty() {
            settings.custom_extractor_folder_args.as_str()
        } else {
            settings.custom_extractor_here_args.as_str()
        };
        let raw_tokens = split_arg_template(template);
        let has_archive = raw_tokens.iter().any(|tok| tok.contains("{archive}"));
        let has_dest = raw_tokens.iter().any(|tok| tok.contains("{dest}"));
        let archive_str = archive.to_string_lossy();
        let dest_str = dest_dir.to_string_lossy();
        let mut args: Vec<OsString> = raw_tokens
            .into_iter()
            .map(|tok| {
                let replaced = tok
                    .replace("{archive}", &archive_str)
                    .replace("{dest}", &dest_str);
                OsString::from(replaced)
            })
            .collect();
        if !has_archive {
            args.push(archive.as_os_str().to_os_string());
        }
        return Ok(ToolCommand {
            program,
            args,
            current_dir: Some(if has_dest {
                parent_dir.to_path_buf()
            } else {
                dest_dir.clone()
            }),
            is_gui: true,
            is_system: false,
            creates_target_dir: to_folder && !has_dest,
            dest_dir,
            tool_name: t!("settings.extractor_custom").into(),
        });
    }

    let chosen_kind = match settings.archive_extractor {
        ArchiveExtractor::Auto => {
            if detected.is_empty() {
                return Err(ExtractConfigError::NoExtractorFound);
            }
            auto_kind_for(detected, archive)
        }
        other => other,
    };

    let entry = detected
        .iter()
        .find(|d| d.kind == chosen_kind)
        .ok_or_else(|| ExtractConfigError::ToolNotFound(chosen_kind.display_name().to_string()))?;

    build_preset_command(entry, archive, parent_dir, &dest_dir, to_folder, false)
}

fn build_preset_command(
    entry: &DetectedExtractor,
    archive: &Path,
    parent_dir: &Path,
    dest_dir: &Path,
    to_folder: bool,
    force_cli: bool,
) -> Result<ToolCommand, ExtractConfigError> {
    let tool_name = entry.kind.display_name().to_string();
    match entry.kind {
        ArchiveExtractor::HatchZip => {
            if !force_cli && let Some(gui) = &entry.gui_path {
                let flag = if to_folder {
                    "--extract-to"
                } else {
                    "--extract-here"
                };
                return Ok(ToolCommand {
                    program: gui.clone(),
                    args: vec![OsString::from(flag), archive.as_os_str().to_os_string()],
                    current_dir: Some(parent_dir.to_path_buf()),
                    is_gui: true,
                    is_system: false,
                    creates_target_dir: to_folder,
                    dest_dir: parent_dir.to_path_buf(),
                    tool_name,
                });
            }
            let cli = entry
                .cli_path
                .clone()
                .ok_or_else(|| ExtractConfigError::ToolNotFound(tool_name.clone()))?;
            Ok(ToolCommand {
                program: cli,
                args: vec![
                    OsString::from("extract"),
                    archive.as_os_str().to_os_string(),
                    OsString::from("-o"),
                    dest_dir.as_os_str().to_os_string(),
                    OsString::from("--keep-archive"),
                    OsString::from("-q"),
                ],
                current_dir: Some(parent_dir.to_path_buf()),
                is_gui: false,
                is_system: false,
                creates_target_dir: false,
                dest_dir: dest_dir.to_path_buf(),
                tool_name,
            })
        }
        ArchiveExtractor::SevenZip | ArchiveExtractor::NanaZip => {
            let mut out_arg = OsString::from("-o");
            out_arg.push(dest_dir.as_os_str());
            if !force_cli && let Some(gui) = &entry.gui_path {
                return Ok(ToolCommand {
                    program: gui.clone(),
                    args: vec![
                        OsString::from("x"),
                        archive.as_os_str().to_os_string(),
                        out_arg,
                    ],
                    current_dir: Some(parent_dir.to_path_buf()),
                    is_gui: true,
                    is_system: false,
                    creates_target_dir: false,
                    dest_dir: dest_dir.to_path_buf(),
                    tool_name,
                });
            }
            let cli = entry
                .cli_path
                .clone()
                .ok_or_else(|| ExtractConfigError::ToolNotFound(tool_name.clone()))?;
            Ok(ToolCommand {
                program: cli,
                args: vec![
                    OsString::from("x"),
                    archive.as_os_str().to_os_string(),
                    out_arg,
                    OsString::from("-aos"),
                ],
                current_dir: Some(parent_dir.to_path_buf()),
                is_gui: false,
                is_system: false,
                creates_target_dir: false,
                dest_dir: dest_dir.to_path_buf(),
                tool_name,
            })
        }
        ArchiveExtractor::WinRar => {
            if !force_cli && let Some(gui) = &entry.gui_path {
                let mut dest_with_sep = dest_dir.as_os_str().to_os_string();
                let sep = std::path::MAIN_SEPARATOR;
                if !dest_dir.to_string_lossy().ends_with(['\\', '/']) {
                    dest_with_sep.push(sep.to_string());
                }
                return Ok(ToolCommand {
                    program: gui.clone(),
                    args: vec![
                        OsString::from("x"),
                        archive.as_os_str().to_os_string(),
                        dest_with_sep,
                    ],
                    current_dir: Some(parent_dir.to_path_buf()),
                    is_gui: true,
                    is_system: false,
                    creates_target_dir: false,
                    dest_dir: dest_dir.to_path_buf(),
                    tool_name,
                });
            }
            let cli = entry
                .cli_path
                .clone()
                .ok_or_else(|| ExtractConfigError::ToolNotFound(tool_name.clone()))?;
            let mut dest_with_sep = dest_dir.as_os_str().to_os_string();
            if !dest_dir.to_string_lossy().ends_with(['\\', '/']) {
                dest_with_sep.push(std::path::MAIN_SEPARATOR.to_string());
            }
            Ok(ToolCommand {
                program: cli,
                args: vec![
                    OsString::from("x"),
                    OsString::from("-o-"),
                    archive.as_os_str().to_os_string(),
                    dest_with_sep,
                ],
                current_dir: Some(parent_dir.to_path_buf()),
                is_gui: false,
                is_system: false,
                creates_target_dir: false,
                dest_dir: dest_dir.to_path_buf(),
                tool_name,
            })
        }
        ArchiveExtractor::PeaZip => {
            if force_cli {
                return Err(ExtractConfigError::ToolNotFound(tool_name));
            }
            let gui = entry
                .gui_path
                .clone()
                .ok_or_else(|| ExtractConfigError::ToolNotFound(tool_name.clone()))?;
            let flag = if to_folder {
                "-ext2folder"
            } else {
                "-ext2here"
            };
            Ok(ToolCommand {
                program: gui,
                args: vec![OsString::from(flag), archive.as_os_str().to_os_string()],
                current_dir: Some(parent_dir.to_path_buf()),
                is_gui: true,
                is_system: false,
                creates_target_dir: to_folder,
                dest_dir: parent_dir.to_path_buf(),
                tool_name,
            })
        }
        ArchiveExtractor::Bandizip => {
            let mut out_arg = OsString::from("-o:");
            out_arg.push(dest_dir.as_os_str());
            if !force_cli && let Some(gui) = &entry.gui_path {
                return Ok(ToolCommand {
                    program: gui.clone(),
                    args: vec![
                        OsString::from("x"),
                        out_arg,
                        archive.as_os_str().to_os_string(),
                    ],
                    current_dir: Some(parent_dir.to_path_buf()),
                    is_gui: true,
                    is_system: false,
                    creates_target_dir: false,
                    dest_dir: dest_dir.to_path_buf(),
                    tool_name,
                });
            }
            let cli = entry
                .cli_path
                .clone()
                .ok_or_else(|| ExtractConfigError::ToolNotFound(tool_name.clone()))?;
            Ok(ToolCommand {
                program: cli,
                args: vec![
                    OsString::from("x"),
                    OsString::from("-aos"),
                    out_arg,
                    archive.as_os_str().to_os_string(),
                ],
                current_dir: Some(parent_dir.to_path_buf()),
                is_gui: false,
                is_system: false,
                creates_target_dir: false,
                dest_dir: dest_dir.to_path_buf(),
                tool_name,
            })
        }
        ArchiveExtractor::System => build_system_extract_command(entry, archive, parent_dir, dest_dir),
        ArchiveExtractor::Auto | ArchiveExtractor::Custom => {
            Err(ExtractConfigError::ToolNotFound(tool_name))
        }
    }
}

fn build_system_extract_command(
    entry: &DetectedExtractor,
    archive: &Path,
    parent_dir: &Path,
    dest_dir: &Path,
) -> Result<ToolCommand, ExtractConfigError> {
    let tool_name = t!("settings.extractor_system").to_string();
    #[cfg(windows)]
    {
        let tar = entry
            .cli_path
            .clone()
            .ok_or(ExtractConfigError::NoExtractorFound)?;
        Ok(ToolCommand {
            program: tar,
            args: vec![
                OsString::from("-xkf"),
                archive.as_os_str().to_os_string(),
                OsString::from("-C"),
                dest_dir.as_os_str().to_os_string(),
            ],
            current_dir: Some(parent_dir.to_path_buf()),
            is_gui: false,
            is_system: true,
            creates_target_dir: false,
            dest_dir: dest_dir.to_path_buf(),
            tool_name,
        })
    }
    #[cfg(not(windows))]
    {
        let lower = archive
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if lower.ends_with(".zip")
            && let Some(unzip) = find_in_path(&["unzip"])
        {
            return Ok(ToolCommand {
                program: unzip,
                args: vec![
                    OsString::from("-n"),
                    OsString::from("-q"),
                    archive.as_os_str().to_os_string(),
                    OsString::from("-d"),
                    dest_dir.as_os_str().to_os_string(),
                ],
                current_dir: Some(parent_dir.to_path_buf()),
                is_gui: false,
                is_system: true,
                creates_target_dir: false,
                dest_dir: dest_dir.to_path_buf(),
                tool_name,
            });
        }
        let tar = find_in_path(&["tar", "bsdtar"])
            .or_else(|| entry.cli_path.clone())
            .ok_or(ExtractConfigError::NoExtractorFound)?;
        Ok(ToolCommand {
            program: tar,
            args: vec![
                OsString::from("-xkf"),
                archive.as_os_str().to_os_string(),
                OsString::from("-C"),
                dest_dir.as_os_str().to_os_string(),
            ],
            current_dir: Some(parent_dir.to_path_buf()),
            is_gui: false,
            is_system: true,
            creates_target_dir: false,
            dest_dir: dest_dir.to_path_buf(),
            tool_name,
        })
    }
}

/// Applies `CREATE_NO_WINDOW` on Windows for headless console tool calls.
pub(crate) fn apply_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Runs a [`ToolCommand`] synchronously (called on a background worker thread).
pub fn run_tool_command(tc: &ToolCommand) -> Result<(), String> {
    let created_dir = if !tc.creates_target_dir && !tc.dest_dir.exists() {
        std::fs::create_dir_all(&tc.dest_dir).map_err(|e| {
            tr!(
                "common.couldnt_create_dir_error",
                dir = tc.dest_dir.display(),
                error = e
            )
        })?;
        true
    } else {
        false
    };

    let mut cmd = Command::new(&tc.program);
    cmd.args(&tc.args);
    if let Some(cwd) = &tc.current_dir {
        cmd.current_dir(cwd);
    }
    if tc.is_gui {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| tr!("archive.tool_failed_detail", tool = &tc.tool_name, error = e))?;
        let status = child
            .wait()
            .map_err(|e| tr!("archive.tool_failed_detail", tool = &tc.tool_name, error = e))?;
        if !status.success() {
            cleanup_empty_dir(created_dir, &tc.dest_dir);
            let code = status
                .code()
                .map_or_else(|| "?".to_string(), |c| c.to_string());
            return Err(tr!(
                "archive.extractor_failed",
                tool = &tc.tool_name,
                code = code
            ));
        }
        return Ok(());
    }

    apply_no_window(&mut cmd);
    let output = cmd
        .output()
        .map_err(|e| tr!("archive.tool_failed_detail", tool = &tc.tool_name, error = e))?;
    if !output.status.success() {
        cleanup_empty_dir(created_dir, &tc.dest_dir);
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        if !detail.is_empty() {
            return Err(tr!(
                "archive.tool_failed_detail",
                tool = &tc.tool_name,
                error = detail
            ));
        }
        let code = output
            .status
            .code()
            .map_or_else(|| "?".to_string(), |c| c.to_string());
        return Err(tr!(
            "archive.extractor_failed",
            tool = &tc.tool_name,
            code = code
        ));
    }
    Ok(())
}

fn cleanup_empty_dir(created: bool, dir: &Path) {
    if created && std::fs::read_dir(dir).is_ok_and(|mut rd| rd.next().is_none()) {
        let _ = std::fs::remove_dir(dir);
    }
}

/// Validates archive entry paths and ensures `--here` never overwrites or leaves partial files
/// when running `tar`, `unzip` or the console 7-Zip (which skip silently instead of failing atomically).
pub fn preflight_extract(
    tc: &ToolCommand,
    archive: &Path,
    dest_dir: &Path,
    check_collisions: bool,
) -> Result<(), String> {
    let prog_name = tc
        .program
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_unzip = prog_name == "unzip" || prog_name == "unzip.exe";
    let mut list_cmd = Command::new(&tc.program);
    apply_no_window(&mut list_cmd);
    let is_7zip = tc.is_console_7zip();
    if is_7zip {
        list_cmd.args(["l", "-slt", "-ba", "-sccUTF-8"]).arg(archive);
    } else if is_unzip {
        list_cmd.args(["-Z1"]).arg(archive);
    } else {
        list_cmd.args(["-tf"]).arg(archive);
    }
    let out = list_cmd
        .output()
        .map_err(|e| tr!("archive.tool_failed_detail", tool = &tc.tool_name, error = e))?;
    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !detail.is_empty() {
            return Err(tr!(
                "archive.tool_failed_detail",
                tool = &tc.tool_name,
                error = detail
            ));
        }
        let code = out
            .status
            .code()
            .map_or_else(|| "?".to_string(), |c| c.to_string());
        return Err(tr!(
            "archive.extractor_failed",
            tool = &tc.tool_name,
            code = code
        ));
    }
    let mut listing = String::from_utf8_lossy(&out.stdout).into_owned();
    // A lone `.xz`, `.bz2` or `.zst` carries no name: 7-Zip names the file after the archive, and
    // `a.txz` becomes `a.tar`.
    if is_7zip
        && !listing.lines().any(|l| l.starts_with("Path = "))
        && let Some(stem) = archive.file_stem().and_then(|n| n.to_str())
    {
        let short_tarball = archive
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["tgz", "tbz", "tbz2", "txz", "tzst"].iter().any(|t| e.eq_ignore_ascii_case(t)));
        listing = format!("Path = {stem}{}", if short_tarball { ".tar" } else { "" });
    }
    for raw_line in listing.lines() {
        let mut entry = raw_line.trim_end_matches('\r');
        if is_7zip {
            let Some(path) = entry.strip_prefix("Path = ") else { continue };
            entry = path;
        }
        if entry.is_empty() {
            continue;
        }
        let rel = validate_archive_entry_path(entry)?;
        if check_collisions && let Some(first_comp) = rel.components().next() {
            let candidate = dest_dir.join(rel.as_path());
            let top = dest_dir.join(first_comp.as_os_str());
            if candidate.exists() || (top.is_file() && rel.components().count() > 1) {
                let shown = first_comp.as_os_str().to_string_lossy();
                return Err(tr!("archive.would_overwrite", name = shown));
            }
        }
    }
    Ok(())
}

/// Rejects absolute paths, drive prefixes, and `..` traversal segments in archive listings.
pub fn validate_archive_entry_path(entry: &str) -> Result<PathBuf, String> {
    if entry.starts_with('/') || entry.starts_with('\\') {
        return Err(tr!("archive.invalid_entry_path", path = entry));
    }
    let normalized = entry.replace('\\', "/");
    if normalized.as_bytes().get(1) == Some(&b':') {
        return Err(tr!("archive.invalid_entry_path", path = entry));
    }
    let mut rel = PathBuf::new();
    for seg in normalized.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(tr!("archive.invalid_entry_path", path = entry));
        }
        for comp in Path::new(seg).components() {
            match comp {
                Component::Normal(part) => rel.push(part),
                Component::CurDir => {}
                _ => return Err(tr!("archive.invalid_entry_path", path = entry)),
            }
        }
    }
    Ok(rel)
}

/// Extracts a local `.tar.zst`, `.tzst`, or `.zst` archive in pure Rust for GUI actions.
/// Returns `Ok(Some(msg))` when a `.tar.zst` uses a valid feature unsupported by the built-in
/// unpacker (window > 8 MiB, hardlink, or non-UTF-8 path) so the caller can fall back to an
/// external/system extractor, keeping `msg` if none is available.
pub fn extract_builtin_zstd_gui(
    archive: &Path,
    parent_dir: &Path,
    to_folder: bool,
) -> Result<Option<String>, String> {
    let archive_name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    let dest_dir = if to_folder {
        crate::ops::unique_in(parent_dir, &folder_stem(archive_name))
    } else {
        parent_dir.to_path_buf()
    };
    if is_tar_zst(archive_name) {
        return match extract_tar_zst_inner(archive, &dest_dir, to_folder, ZstdExtractLimits::default())? {
            TarZstResult::Extracted => Ok(None),
            TarZstResult::Unsupported(raw) => Ok(Some(map_tar_zst_err(&raw))),
        };
    }
    if is_plain_zst(archive_name) {
        extract_plain_zst_with_limits(archive, &dest_dir, ZstdExtractLimits::default())?;
        return Ok(None);
    }
    Err(t!("archive.not_an_archive").into())
}

enum TarZstResult {
    Extracted,
    Unsupported(String),
}

fn is_tar_zst_unsupported_by_builtin(err: &str) -> bool {
    if matches!(
        err,
        "archive contains unsupported tar entry type '1'"
            | "non-UTF-8 PAX record"
            | "archive contains non-UTF-8 path"
            | "archive contains non-UTF-8 GNU long path"
            | "archive contains non-UTF-8 GNU long link"
    ) {
        return true;
    }
    if let Some(rest) = err.strip_prefix("could not decompress archive: Zstandard window size ")
        && let Some((w, max)) = rest.split_once(" exceeds limit ")
    {
        return !w.is_empty()
            && !max.is_empty()
            && w.bytes().all(|b| b.is_ascii_digit())
            && max.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn ensure_real_dir(dir: &Path) -> Result<bool, String> {
    match fs::metadata(dir) {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(tr!("archive.would_overwrite", name = dir.display()));
            }
            Ok(false)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(dir).is_ok() {
                return Err(tr!("archive.symlink_refused", path = dir.display()));
            }
            fs::create_dir_all(dir).map_err(|err| {
                tr!(
                    "common.couldnt_create_dir_error",
                    dir = dir.display(),
                    error = err
                )
            })?;
            Ok(true)
        }
        Err(e) => Err(tr!("archive.tool_failed_detail", tool = "zstd", error = e)),
    }
}

fn map_tar_zst_err(err: &str) -> String {
    let lower = err.to_ascii_lowercase();
    if lower.contains("symlink") {
        tr!("archive.symlink_refused", path = err)
    } else if lower.contains("unsafe path")
        || lower.contains("drive-relative")
        || lower.contains("escapes")
        || lower.contains("reserved")
    {
        tr!("archive.invalid_entry_path", path = err)
    } else {
        tr!("archive.tool_failed_detail", tool = "zstd", error = err)
    }
}

fn check_stage_collisions(stage_dir: &Path, rel: &Path, dest_dir: &Path) -> Result<(), String> {
    let cur = if rel.as_os_str().is_empty() {
        stage_dir.to_path_buf()
    } else {
        stage_dir.join(rel)
    };
    for entry in fs::read_dir(&cur)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?
    {
        let entry =
            entry.map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
        let child_rel = rel.join(entry.file_name());
        if rel.as_os_str().is_empty()
            && let (Some(entry_name), Some(stage_name)) = (
                entry.file_name().to_str(),
                stage_dir.file_name().and_then(|n| n.to_str()),
            )
            && (if crate::ops::IGNORES_CASE {
                entry_name.eq_ignore_ascii_case(stage_name)
            } else {
                entry_name == stage_name
            })
        {
            return Err(tr!("archive.would_overwrite", name = entry_name));
        }
        let src_meta = fs::symlink_metadata(entry.path())
            .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
        let dst = dest_dir.join(&child_rel);
        if let Ok(dst_meta) = fs::symlink_metadata(&dst) {
            if dst_meta.file_type().is_symlink() {
                return Err(tr!("archive.symlink_refused", path = child_rel.display()));
            }
            if src_meta.is_dir() && dst_meta.is_dir() {
                check_stage_collisions(stage_dir, &child_rel, dest_dir)?;
            } else {
                let shown = child_rel
                    .components()
                    .next()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .unwrap_or_else(|| child_rel.display().to_string());
                return Err(tr!("archive.would_overwrite", name = shown));
            }
        }
    }
    Ok(())
}

fn move_stage_into(stage_dir: &Path, rel: &Path, dest_dir: &Path) -> Result<(), String> {
    let cur = if rel.as_os_str().is_empty() {
        stage_dir.to_path_buf()
    } else {
        stage_dir.join(rel)
    };
    for entry in fs::read_dir(&cur)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?
    {
        let entry =
            entry.map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
        let src = entry.path();
        let child_rel = rel.join(entry.file_name());
        let dst = dest_dir.join(&child_rel);
        match fs::symlink_metadata(&dst) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::rename(&src, &dst)
                    .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
            }
            Ok(dst_meta) => {
                let src_meta = fs::symlink_metadata(&src)
                    .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
                if src_meta.is_dir() && dst_meta.is_dir() && !dst_meta.file_type().is_symlink() {
                    move_stage_into(stage_dir, &child_rel, dest_dir)?;
                } else {
                    return Err(tr!("archive.would_overwrite", name = child_rel.display()));
                }
            }
            Err(e) => {
                return Err(tr!("archive.tool_failed_detail", tool = "zstd", error = e));
            }
        }
    }
    Ok(())
}

pub(crate) fn extract_tar_zst_with_limits(
    archive: &Path,
    dest_dir: &Path,
    to_folder: bool,
    limits: ZstdExtractLimits,
) -> Result<(), String> {
    match extract_tar_zst_inner(archive, dest_dir, to_folder, limits)? {
        TarZstResult::Extracted => Ok(()),
        TarZstResult::Unsupported(raw) => Err(map_tar_zst_err(&raw)),
    }
}

fn extract_tar_zst_inner(
    archive: &Path,
    dest_dir: &Path,
    to_folder: bool,
    limits: ZstdExtractLimits,
) -> Result<TarZstResult, String> {
    if to_folder && fs::symlink_metadata(dest_dir).is_ok() {
        let name = dest_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("extracted");
        return Err(tr!("archive.would_overwrite", name = name));
    }

    let (stage_parent, created_dest) = if to_folder {
        let parent = dest_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        ensure_real_dir(parent)?;
        (parent.to_path_buf(), false)
    } else {
        let created = ensure_real_dir(dest_dir)?;
        (dest_dir.to_path_buf(), created)
    };
    let mut dest_guard = CreatedDirGuard {
        created: created_dest,
        dir: dest_dir.to_path_buf(),
    };

    let seq = ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = stage_parent.join(format!(".oe-zst-extract-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir(&stage_dir)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
    let _stage_guard = TempDirGuard(stage_dir.clone());

    let policy = rune_update::tar_zst::Policy {
        symlinks: cfg!(unix),
        allow_extended_headers: true,
        portable_names: true,
        required_root: None,
        max_entries: limits.max_entries,
        max_entry_bytes: limits.max_entry_bytes,
        max_total_bytes: limits.max_total_bytes,
        io_buf_bytes: 256 * 1024,
    };
    if let Err(err) = rune_update::tar_zst::unpack_file(archive, &stage_dir, policy) {
        if is_tar_zst_unsupported_by_builtin(&err) {
            return Ok(TarZstResult::Unsupported(err));
        }
        return Err(map_tar_zst_err(&err));
    }

    let res = if to_folder {
        fs::rename(&stage_dir, dest_dir)
            .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))
    } else {
        check_stage_collisions(&stage_dir, Path::new(""), dest_dir)
            .and_then(|()| move_stage_into(&stage_dir, Path::new(""), dest_dir))
    };
    if res.is_ok() {
        dest_guard.disarm();
    }
    res.map(|()| TarZstResult::Extracted)
}

pub(crate) fn plain_zst_output_name(archive: &Path) -> Result<String, String> {
    let raw = archive
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| t!("archive.not_an_archive").to_string())?;
    let lower = raw.to_ascii_lowercase();
    if !lower.ends_with(".zst") || raw.len() <= 4 {
        return Err(t!("archive.not_an_archive").to_string());
    }
    let out = &raw[..raw.len() - 4];
    validate_archive_entry_path(out)?;
    if !rune_update::tar_zst::is_portable_component(out) {
        return Err(tr!("archive.invalid_entry_path", path = out));
    }
    Ok(out.to_string())
}

pub(crate) fn extract_plain_zst_with_limits(
    archive: &Path,
    dest_dir: &Path,
    limits: ZstdExtractLimits,
) -> Result<(), String> {
    let out_name = plain_zst_output_name(archive)?;
    let mut dest_guard = CreatedDirGuard {
        created: ensure_real_dir(dest_dir)?,
        dir: dest_dir.to_path_buf(),
    };
    let final_path = dest_dir.join(&out_name);
    if fs::symlink_metadata(&final_path).is_ok() {
        return Err(tr!("archive.would_overwrite", name = &out_name));
    }

    let file = File::open(archive)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
    let max_bytes_usize = usize::try_from(limits.max_total_bytes).unwrap_or(usize::MAX);
    let decode_limits = rune_zstd::DecodeLimits::new(max_bytes_usize)
        .with_window_log_max(limits.max_window_log)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
    let mut decoder = rune_zstd::Decoder::with_limits(BufReader::with_capacity(64 * 1024, file), decode_limits);

    let seq = ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dest_dir.join(format!(".oe-zst-file-{}-{seq}.tmp", std::process::id()));
    // Declare before `out` so drop order is always: close `out` -> unlink `tmp_path` -> remove
    // empty `dest_dir`. Armed only after `create_new(true)` succeeds so we never unlink a file
    // we did not create.
    let mut tmp_guard = TempFileGuard(None);
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
    tmp_guard.0 = Some(tmp_path.clone());

    let mut buf = [0u8; 64 * 1024];
    let mut written = 0u64;
    let stream_res = loop {
        match decoder.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => {
                written = written.saturating_add(n as u64);
                if written > limits.max_total_bytes {
                    break Err(tr!(
                        "archive.tool_failed_detail",
                        tool = "zstd",
                        error = "decompressed file exceeds size limit"
                    ));
                }
                if let Err(e) = out.write_all(&buf[..n]) {
                    break Err(tr!("archive.tool_failed_detail", tool = "zstd", error = e));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                break Err(tr!("archive.tool_failed_detail", tool = "zstd", error = e));
            }
        }
    };
    stream_res.and_then(|()| {
        out.flush()
            .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))
    })?;
    drop(out);

    if fs::symlink_metadata(&final_path).is_ok() {
        return Err(tr!("archive.would_overwrite", name = &out_name));
    }
    fs::rename(&tmp_path, &final_path)
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "zstd", error = e))?;
    tmp_guard.0 = None;
    dest_guard.disarm();
    Ok(())
}

/// Non-interactive CLI extraction (`openexplorer extract`). Never launches a GUI window.
pub fn extract_cli(
    archive: &Path,
    dest_dir: &Path,
    to_folder: Option<&str>,
    settings: &Settings,
) -> Result<(), String> {
    let parent_dir = archive.parent().unwrap_or(dest_dir);
    let target_dir = match to_folder {
        Some(stem) => crate::ops::unique_in(dest_dir, stem),
        None => dest_dir.to_path_buf(),
    };

    let mut builtin_fallback_err = None;
    if should_use_builtin_zstd(settings, archive) {
        let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if is_tar_zst(name) {
            match extract_tar_zst_inner(
                archive,
                &target_dir,
                to_folder.is_some(),
                ZstdExtractLimits::default(),
            )? {
                TarZstResult::Extracted => return Ok(()),
                TarZstResult::Unsupported(raw) => {
                    builtin_fallback_err = Some(map_tar_zst_err(&raw));
                }
            }
        } else {
            return extract_plain_zst_with_limits(
                archive,
                &target_dir,
                ZstdExtractLimits::default(),
            );
        }
    }

    if settings.archive_extractor == ArchiveExtractor::Custom {
        let tc = build_gui_extract_command(settings, &[], archive, dest_dir, to_folder.is_some())
            .map_err(|e| e.to_message())?;
        return run_tool_command(&ToolCommand {
            dest_dir: target_dir,
            ..tc
        });
    }

    let detected = detect_extractors();
    let preferred = match settings.archive_extractor {
        ArchiveExtractor::Auto => auto_detected_kind(&detected),
        other => other,
    };

    let selected_cli = detected
        .iter()
        .find(|d| d.kind == preferred && d.cli_path.is_some())
        .or_else(|| {
            // Fall back to any headless CLI extractor (HatchZip CLI, 7-Zip, System) rather than launching a GUI.
            [
                ArchiveExtractor::HatchZip,
                ArchiveExtractor::SevenZip,
                ArchiveExtractor::NanaZip,
                ArchiveExtractor::Bandizip,
                ArchiveExtractor::System,
            ]
            .into_iter()
            .find_map(|k| detected.iter().find(|d| d.kind == k && d.cli_path.is_some()))
        })
        .ok_or_else(|| {
            builtin_fallback_err
                .clone()
                .unwrap_or_else(|| ExtractConfigError::NoExtractorFound.to_message())
        })?;
    let selected_cli = if settings.archive_extractor == ArchiveExtractor::Auto {
        let kind = tar_before_7zip(selected_cli.kind, &detected, archive);
        detected.iter().find(|d| d.kind == kind).unwrap_or(selected_cli)
    } else {
        selected_cli
    };

    let tc = build_preset_command(
        selected_cli,
        archive,
        parent_dir,
        &target_dir,
        to_folder.is_some(),
        true,
    )
    .map_err(|e| e.to_message())?;

    if tc.needs_preflight() {
        preflight_extract(&tc, archive, &target_dir, to_folder.is_none())?;
    }

    run_tool_command(&tc)
}

/// Creates a `.zip` archive from local `sources` using the OS native ZIP tool (`tar.exe` on Windows,
/// `zip` / `bsdtar` / `7z` on Linux and macOS). Refuses to overwrite an existing `dest_zip`.
pub fn compress_to_zip_local(sources: &[PathBuf], dest_zip: &Path) -> Result<(), String> {
    if sources.is_empty() {
        return Err(t!("archive.select_items_to_compress").into());
    }
    if dest_zip.exists() {
        let name = dest_zip
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive.zip");
        return Err(tr!("archive.would_overwrite", name = name));
    }
    for src in sources {
        if !src.exists() {
            return Err(tr!(
                "common.couldnt_read_local_error",
                local = src.display(),
                error = std::io::Error::from(std::io::ErrorKind::NotFound)
            ));
        }
        if src.parent().is_none() || src.file_name().is_none() {
            return Err(tr!(
                "cli.invalid_archive_source",
                path = src.display()
            ));
        }
    }

    if let Some(parent) = dest_zip.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            tr!(
                "common.couldnt_create_dir_error",
                dir = parent.display(),
                error = e
            )
        })?;
    }

    #[cfg(windows)]
    {
        compress_with_windows_tar(sources, dest_zip)
    }
    #[cfg(not(windows))]
    {
        compress_with_unix_tools(sources, dest_zip)
    }
}

#[cfg(windows)]
fn compress_with_windows_tar(sources: &[PathBuf], dest_zip: &Path) -> Result<(), String> {
    let tar = detect_one(ArchiveExtractor::System)
        .and_then(|d| d.cli_path)
        .ok_or_else(|| t!("archive.no_zip_tool_found").to_string())?;
    let mut cmd = Command::new(&tar);
    apply_no_window(&mut cmd);
    cmd.args(["-a", "-cf"]).arg(dest_zip);
    for src in sources {
        let parent = src.parent().expect("checked");
        let leaf = src.file_name().expect("checked");
        cmd.arg("-C").arg(parent).arg(leaf);
    }
    let out = cmd
        .output()
        .map_err(|e| tr!("archive.tool_failed_detail", tool = "tar.exe", error = e))?;
    if !out.status.success() {
        let _ = std::fs::remove_file(dest_zip);
        let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if detail.is_empty() {
            tr!(
                "archive.extractor_failed",
                tool = "tar.exe",
                code = out.status.code().unwrap_or(1)
            )
        } else {
            tr!("archive.tool_failed_detail", tool = "tar.exe", error = detail)
        });
    }
    Ok(())
}

#[cfg(not(windows))]
fn compress_with_unix_tools(sources: &[PathBuf], dest_zip: &Path) -> Result<(), String> {
    let abs_dest = if dest_zip.is_absolute() {
        dest_zip.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(dest_zip)
    };
    if let Some(zip_bin) = find_in_path(&["zip"]) {
        for src in sources {
            let parent = src.parent().expect("checked");
            let leaf = src.file_name().expect("checked");
            let mut cmd = Command::new(&zip_bin);
            cmd.current_dir(parent)
                .args(["-r", "-q"])
                .arg(&abs_dest)
                .arg(leaf);
            let out = cmd
                .output()
                .map_err(|e| tr!("archive.tool_failed_detail", tool = "zip", error = e))?;
            if !out.status.success() {
                let _ = std::fs::remove_file(&abs_dest);
                let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(if detail.is_empty() {
                    tr!(
                        "archive.extractor_failed",
                        tool = "zip",
                        code = out.status.code().unwrap_or(1)
                    )
                } else {
                    tr!("archive.tool_failed_detail", tool = "zip", error = detail)
                });
            }
        }
        return Ok(());
    }
    if let Some(bsdtar) = find_in_path(&["bsdtar"]) {
        let mut cmd = Command::new(&bsdtar);
        cmd.args(["-a", "-cf"]).arg(&abs_dest);
        for src in sources {
            let parent = src.parent().expect("checked");
            let leaf = src.file_name().expect("checked");
            cmd.arg("-C").arg(parent).arg(leaf);
        }
        let out = cmd
            .output()
            .map_err(|e| tr!("archive.tool_failed_detail", tool = "bsdtar", error = e))?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&abs_dest);
            let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(tr!("archive.tool_failed_detail", tool = "bsdtar", error = detail));
        }
        return Ok(());
    }
    if let Some(sz) = find_in_path(&["7z", "7zz", "7za"]) {
        for src in sources {
            let parent = src.parent().expect("checked");
            let leaf = src.file_name().expect("checked");
            let out = Command::new(&sz)
                .current_dir(parent)
                .args(["a", "-tzip", "-bd"])
                .arg(&abs_dest)
                .arg(leaf)
                .output()
                .map_err(|e| tr!("archive.tool_failed_detail", tool = "7z", error = e))?;
            if !out.status.success() {
                let _ = std::fs::remove_file(&abs_dest);
                let detail = String::from_utf8_lossy(&out.stderr).trim().to_string();
                return Err(tr!("archive.tool_failed_detail", tool = "7z", error = detail));
            }
        }
        return Ok(());
    }
    Err(t!("archive.no_zip_tool_found").into())
}

#[cfg(test)]
pub(crate) fn build_test_tar_zst(path: &Path, entries: &[(&str, &str, u8, &[u8])]) {
    let mut tar = Vec::new();
    for &(name, link, typeflag, data) in entries {
        let mut h = [0u8; 512];
        let nb = name.as_bytes();
        h[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
        let write_oct = |dst: &mut [u8], val: u64| {
            let w = dst.len() - 1;
            let s = format!("{val:0w$o}");
            dst[..w].copy_from_slice(&s.as_bytes()[..w]);
            dst[w] = 0;
        };
        let size = if matches!(typeflag, b'5' | b'2') { 0 } else { data.len() as u64 };
        write_oct(&mut h[100..108], if typeflag == b'5' { 0o755 } else { 0o644 });
        write_oct(&mut h[108..116], 0);
        write_oct(&mut h[116..124], 0);
        write_oct(&mut h[124..136], size);
        write_oct(&mut h[136..148], 0);
        h[148..156].fill(b' ');
        h[156] = typeflag;
        let lb = link.as_bytes();
        h[157..157 + lb.len().min(100)].copy_from_slice(&lb[..lb.len().min(100)]);
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
        let sum_str = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(sum_str.as_bytes());
        tar.extend_from_slice(&h);
        if size > 0 {
            tar.extend_from_slice(data);
            let pad = (512 - (data.len() % 512)) % 512;
            tar.resize(tar.len() + pad, 0);
        }
    }
    tar.resize(tar.len() + 1024, 0);
    let compressed = rune_zstd::compress(&tar, 3);
    fs::write(path, compressed).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_and_folder_stem_handle_archives_and_compound_suffixes() {
        for ok in [
            "pack.zip",
            "PACK.ZIP",
            "game.7z",
            "backup.rar",
            "src.tar.gz",
            "src.tgz",
            "logs.tar.xz",
            "disk.img.zst",
            "part.7z.001",
            "split.z01",
        ] {
            assert!(is_archive(ok), "expected archive: {ok}");
        }
        for no in ["readme.txt", "notes", ".zip", ".gitignore", "folder.tar.bak"] {
            assert!(!is_archive(no), "expected non-archive: {no}");
        }
        assert!(is_zip("bundle.zip"));
        assert!(is_zip("BUNDLE.ZIP"));
        assert!(!is_zip("bundle.7z"));
        assert!(!is_zip(".zip"));

        assert_eq!(folder_stem("bundle.zip"), "bundle");
        assert_eq!(folder_stem("sample.tar.gz"), "sample");
        assert_eq!(folder_stem("sample.tgz"), "sample");
        assert_eq!(folder_stem("game.7z.001"), "game");
        assert_eq!(folder_stem("archive.rar"), "archive");
        assert_eq!(folder_stem(".zip"), "extracted");
    }

    #[test]
    fn command_builders_format_hatchzip_7zip_winrar_system_and_custom_without_spawning() {
        let dir = std::env::temp_dir().join("oe-archive-builder-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("my game.zip");

        let hatch = DetectedExtractor {
            kind: ArchiveExtractor::HatchZip,
            gui_path: Some(PathBuf::from(r"C:\Apps\HatchZip\hatchzip-gui.exe")),
            cli_path: Some(PathBuf::from(r"C:\Apps\HatchZip\hatchzip.exe")),
        };
        let sz = DetectedExtractor {
            kind: ArchiveExtractor::SevenZip,
            gui_path: Some(PathBuf::from(r"C:\Program Files\7-Zip\7zG.exe")),
            cli_path: Some(PathBuf::from(r"C:\Program Files\7-Zip\7z.exe")),
        };
        let rar = DetectedExtractor {
            kind: ArchiveExtractor::WinRar,
            gui_path: Some(PathBuf::from(r"C:\Program Files\WinRAR\WinRAR.exe")),
            cli_path: None,
        };
        let detected = vec![hatch.clone(), sz.clone(), rar.clone()];

        // Auto prefers HatchZip GUI when installed.
        let s_auto = Settings::default();
        let cmd_here = build_gui_extract_command(&s_auto, &detected, &archive, &dir, false).unwrap();
        assert_eq!(cmd_here.program, PathBuf::from(r"C:\Apps\HatchZip\hatchzip-gui.exe"));
        assert_eq!(cmd_here.args, vec![OsString::from("--extract-here"), archive.as_os_str().to_os_string()]);
        assert!(!cmd_here.creates_target_dir);

        let cmd_to = build_gui_extract_command(&s_auto, &detected, &archive, &dir, true).unwrap();
        assert_eq!(cmd_to.args, vec![OsString::from("--extract-to"), archive.as_os_str().to_os_string()]);
        assert!(cmd_to.creates_target_dir);

        // 7-Zip formats `-o<dest>` with no space.
        let s_sz = Settings {
            archive_extractor: ArchiveExtractor::SevenZip,
            ..Settings::default()
        };
        let cmd_sz = build_gui_extract_command(&s_sz, &detected, &archive, &dir, true).unwrap();
        assert_eq!(cmd_sz.program, PathBuf::from(r"C:\Program Files\7-Zip\7zG.exe"));
        assert!(!cmd_sz.creates_target_dir);
        assert_eq!(cmd_sz.args[0], OsString::from("x"));
        assert!(cmd_sz.args[2].to_string_lossy().starts_with("-o"));

        // WinRAR appends trailing separator to destination folder.
        let s_rar = Settings {
            archive_extractor: ArchiveExtractor::WinRar,
            ..Settings::default()
        };
        let cmd_rar = build_gui_extract_command(&s_rar, &detected, &archive, &dir, true).unwrap();
        assert!(cmd_rar.args[2].to_string_lossy().ends_with(std::path::MAIN_SEPARATOR));

        // Custom executable parses quoted template tokens safely.
        let fake_exe = dir.join("custom-tool.exe");
        std::fs::write(&fake_exe, b"").unwrap();
        let s_custom = Settings {
            archive_extractor: ArchiveExtractor::Custom,
            custom_extractor_path: fake_exe.display().to_string(),
            custom_extractor_here_args: r#"x "{archive}" -o "{dest}""#.into(),
            custom_extractor_folder_args: r#"xf "{archive}" -o "{dest}""#.into(),
            ..Settings::default()
        };
        let cmd_custom = build_gui_extract_command(&s_custom, &detected, &archive, &dir, true).unwrap();
        assert_eq!(cmd_custom.program, fake_exe);
        assert_eq!(
            cmd_custom.args,
            vec![
                OsString::from("xf"),
                archive.as_os_str().to_os_string(),
                OsString::from("-o"),
                dir.join("my game").as_os_str().to_os_string(),
            ]
        );
        assert!(!cmd_custom.creates_target_dir);

        // Missing custom path fails cleanly.
        let bad_custom = Settings {
            archive_extractor: ArchiveExtractor::Custom,
            custom_extractor_path: dir.join("nope.exe").display().to_string(),
            ..Settings::default()
        };
        assert_eq!(
            build_gui_extract_command(&bad_custom, &detected, &archive, &dir, false).unwrap_err(),
            ExtractConfigError::CustomMissing
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_opens_tarballs_with_tar_even_with_7zip_installed() {
        let found = |kind, path: &str| DetectedExtractor { kind, gui_path: None, cli_path: Some(PathBuf::from(path)) };
        let sz = found(ArchiveExtractor::SevenZip, "/usr/bin/7z");
        let sys = found(ArchiveExtractor::System, "/usr/bin/tar");
        let both = [sz.clone(), sys.clone()];
        for name in ["/d/a.tar.gz", "/d/a.TGZ", "/d/a.tar.xz", "/d/a.tar.zst", "/d/a.tar.lzma", "/d/a.tar"] {
            assert_eq!(auto_kind_for(&both, Path::new(name)), ArchiveExtractor::System, "{name}");
        }
        for name in ["/d/a.zip", "/d/a.7z", "/d/a.rar", "/d/a.gz", "/d/a.zip.001"] {
            assert_eq!(auto_kind_for(&both, Path::new(name)), ArchiveExtractor::SevenZip, "{name}");
        }
        assert_eq!(auto_kind_for(&[sz], Path::new("/d/a.tar.gz")), ArchiveExtractor::SevenZip);
        let nz = found(ArchiveExtractor::NanaZip, "/usr/bin/NanaZipC");
        let nz_both = [nz, sys];
        assert_eq!(auto_kind_for(&nz_both, Path::new("/d/a.tar.gz")), ArchiveExtractor::System);
        assert_eq!(auto_kind_for(&nz_both, Path::new("/d/a.zip")), ArchiveExtractor::NanaZip);
    }

    #[test]
    #[cfg(unix)]
    fn preflight_reads_names_from_7zip() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("oe-7z-preflight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ação.txt"), b"old").unwrap();
        let tool = dir.join("7z");
        let check_archive = |archive: &str, names: &str, collisions: bool| {
            std::fs::write(&tool, format!("#!/bin/sh\nprintf '{names}'\n")).unwrap();
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
            let entry = DetectedExtractor { kind: ArchiveExtractor::SevenZip, gui_path: None, cli_path: Some(tool.clone()) };
            let archive = dir.join(archive);
            let tc = build_preset_command(&entry, &archive, &dir, &dir, false, true).unwrap();
            assert!(tc.needs_preflight());
            preflight_extract(&tc, &archive, &dir, collisions)
        };
        let check = |names: &str, collisions: bool| check_archive("a.zip", names, collisions);
        assert!(check("Path = new.txt\\nSize = 1\\n", true).is_ok());
        assert!(check("Path = new.txt\\nSize = 1\\n\\nPath = ação.txt\\n", true).is_err());
        assert!(check("Path = ação.txt\\n", false).is_ok());
        assert!(check("Path = ../out.txt\\n", false).is_err());
        // No name listed: the file is named after the archive (`a.zip` here).
        assert!(check("Size = 6\\n", true).is_ok());
        std::fs::write(dir.join("a"), b"old").unwrap();
        assert!(check("Size = 6\\n", true).is_err());
        assert!(check_archive("a.txz", "Size = 6\\n", true).is_ok());
        std::fs::write(dir.join("a.tar"), b"old").unwrap();
        assert!(check_archive("a.txz", "Size = 6\\n", true).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_archive_entry_path_rejects_traversal_and_absolute_paths() {
        assert!(validate_archive_entry_path("folder/file.txt").is_ok());
        assert!(validate_archive_entry_path("./a/b.txt").is_ok());
        assert!(validate_archive_entry_path("../escape.txt").is_err());
        assert!(validate_archive_entry_path(r"sub\..\..\escape.txt").is_err());
        assert!(validate_archive_entry_path("/etc/passwd").is_err());
        assert!(validate_archive_entry_path(r"C:\Windows\win.ini").is_err());
    }

    #[test]
    fn zst_classification_and_builtin_routing() {
        assert!(is_tar_zst("bundle.tar.zst"));
        assert!(is_tar_zst("BUNDLE.TAR.ZST"));
        assert!(is_tar_zst("bundle.tzst"));
        assert!(!is_tar_zst("notes.txt.zst"));
        assert!(!is_tar_zst(".tar.zst"));
        assert!(!is_tar_zst(".tzst"));

        assert!(is_plain_zst("notes.txt.zst"));
        assert!(is_plain_zst("DATA.ZST"));
        assert!(!is_plain_zst("bundle.tar.zst"));
        assert!(!is_plain_zst("bundle.tzst"));
        assert!(!is_plain_zst(".zst"));

        let s_auto = Settings::default();
        let s_sys = Settings { archive_extractor: ArchiveExtractor::System, ..Settings::default() };
        let s_7z = Settings { archive_extractor: ArchiveExtractor::SevenZip, ..Settings::default() };
        let s_custom = Settings { archive_extractor: ArchiveExtractor::Custom, ..Settings::default() };

        assert!(should_use_builtin_zstd(&s_auto, Path::new("a.tar.zst")));
        assert!(should_use_builtin_zstd(&s_sys, Path::new("a.zst")));
        assert!(should_use_builtin_zstd(&s_auto, Path::new("a.tzst")));
        assert!(!should_use_builtin_zstd(&s_7z, Path::new("a.tar.zst")));
        assert!(!should_use_builtin_zstd(&s_custom, Path::new("a.zst")));
        assert!(!should_use_builtin_zstd(&s_auto, Path::new("a.zip")));
    }

    #[test]
    fn extract_tar_zst_valid_roundtrip_to_folder_and_here_and_collision_atomic() {
        let dir = TempDirGuard(std::env::temp_dir().join(format!(
            "oe-tar-zst-ok-{}-{}",
            std::process::id(),
            ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&dir.0).unwrap();

        let archive = dir.0.join("pack.tar.zst");
        build_test_tar_zst(
            &archive,
            &[
                ("sub/", "", b'5', &[]),
                ("a.txt", "", b'0', b"alpha"),
                ("sub/b.txt", "", b'0', b"beta"),
            ],
        );

        // Extract to a new folder.
        let folder_out = dir.0.join("pack");
        extract_tar_zst_with_limits(&archive, &folder_out, true, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(folder_out.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(folder_out.join("sub/b.txt")).unwrap(), b"beta");

        // Extract here into a clean directory.
        let here_clean = dir.0.join("here_clean");
        fs::create_dir_all(&here_clean).unwrap();
        extract_tar_zst_with_limits(&archive, &here_clean, false, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(here_clean.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(here_clean.join("sub/b.txt")).unwrap(), b"beta");

        // Extract here with a non-first collision leaves zero partial files.
        let here_conflict = dir.0.join("here_conflict");
        fs::create_dir_all(here_conflict.join("sub")).unwrap();
        fs::write(here_conflict.join("sub/b.txt"), b"keep-me").unwrap();
        assert!(extract_tar_zst_with_limits(&archive, &here_conflict, false, ZstdExtractLimits::default()).is_err());
        assert!(!here_conflict.join("a.txt").exists(), "collision must leave zero partial files");
        assert_eq!(fs::read(here_conflict.join("sub/b.txt")).unwrap(), b"keep-me");
    }

    #[test]
    fn extract_tar_zst_rejects_traversal_absolute_drive_symlink_escape_and_zip_bomb() {
        let dir = TempDirGuard(std::env::temp_dir().join(format!(
            "oe-tar-zst-sec-{}-{}",
            std::process::id(),
            ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&dir.0).unwrap();

        type TarEntry<'a> = (&'a str, &'a str, u8, &'a [u8]);
        let bad_entries: &[(&str, &[TarEntry<'_>])] = &[
            ("dotdot.tar.zst", &[("../escape.txt", "", b'0', b"pwn")]),
            ("nested-dotdot.tar.zst", &[("sub/../../escape.txt", "", b'0', b"pwn")]),
            ("abs.tar.zst", &[("/etc/passwd", "", b'0', b"pwn")]),
            ("drive.tar.zst", &[("C:/Windows/win.ini", "", b'0', b"pwn")]),
            ("sym-escape.tar.zst", &[("evil", "../outside", b'2', &[])]),
            ("sym-abs.tar.zst", &[("evil", "/etc/passwd", b'2', &[])]),
        ];

        for (file_name, entries) in bad_entries {
            let archive = dir.0.join(file_name);
            build_test_tar_zst(&archive, entries);
            let out = dir.0.join(format!("out-{file_name}"));
            let res = extract_tar_zst_with_limits(&archive, &out, true, ZstdExtractLimits::default());
            assert!(res.is_err(), "{file_name} must be rejected");
            assert!(!out.exists(), "{file_name} must not create destination folder");
            assert!(!dir.0.join("escape.txt").exists(), "{file_name} escaped parent");
        }

        // Zip-bomb / total unpacked size limit enforcement.
        let bomb = dir.0.join("bomb.tar.zst");
        let big = vec![b'A'; 16 * 1024];
        build_test_tar_zst(&bomb, &[("big.bin", "", b'0', &big)]);
        let bomb_out = dir.0.join("bomb-out");
        let tiny_limits = ZstdExtractLimits {
            max_entry_bytes: 1024,
            max_total_bytes: 2048,
            ..ZstdExtractLimits::default()
        };
        assert!(extract_tar_zst_with_limits(&bomb, &bomb_out, true, tiny_limits).is_err());
        assert!(!bomb_out.exists());
    }

    #[test]
    fn extract_plain_zst_valid_overwrite_guard_unsafe_name_corrupt_and_zip_bomb() {
        let dir = TempDirGuard(std::env::temp_dir().join(format!(
            "oe-plain-zst-{}-{}",
            std::process::id(),
            ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&dir.0).unwrap();

        let payload = b"hello from pure-rust zstd\n".repeat(64);
        let zst_path = dir.0.join("notes.txt.zst");
        fs::write(&zst_path, rune_zstd::compress(&payload, 3)).unwrap();

        let out_dir = dir.0.join("out");
        extract_plain_zst_with_limits(&zst_path, &out_dir, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(out_dir.join("notes.txt")).unwrap(), payload);

        // Overwrite guard refuses clobbering existing file.
        fs::write(out_dir.join("notes.txt"), b"keep").unwrap();
        assert!(extract_plain_zst_with_limits(&zst_path, &out_dir, ZstdExtractLimits::default()).is_err());
        assert_eq!(fs::read(out_dir.join("notes.txt")).unwrap(), b"keep");

        // Unsafe output names derived from filename are rejected.
        for bad in ["..zst", "...zst", "CON.zst", "NUL.zst"] {
            assert!(plain_zst_output_name(Path::new(bad)).is_err(), "{bad} must be rejected");
        }

        // Corrupt non-zstd bytes fail cleanly without creating target file.
        let bad_zst = dir.0.join("corrupt.bin.zst");
        fs::write(&bad_zst, b"not a zstd frame").unwrap();
        assert!(extract_plain_zst_with_limits(&bad_zst, &out_dir, ZstdExtractLimits::default()).is_err());
        assert!(!out_dir.join("corrupt.bin").exists());

        // Size limit (zip-bomb protection) rejects oversized stream cleanly.
        let tiny_limits = ZstdExtractLimits {
            max_total_bytes: 128,
            ..ZstdExtractLimits::default()
        };
        let bomb_dir = dir.0.join("bomb-out");
        assert!(extract_plain_zst_with_limits(&zst_path, &bomb_dir, tiny_limits).is_err());
        assert!(!bomb_dir.exists());

        // Plain `.zst` accepts standard Zstandard's 128 MiB windowLog=27 (e.g. `zstd --long` / `-22`).
        let win27_frame = raw_zstd_frame_with_window_log(b"window27-ok", 27);
        assert_eq!(
            rune_zstd::parse_frame_header(&win27_frame).unwrap().0.window_size,
            1u64 << 27
        );
        let win27_path = dir.0.join("win27.txt.zst");
        fs::write(&win27_path, &win27_frame).unwrap();
        let win27_out = dir.0.join("win27-out");
        extract_plain_zst_with_limits(&win27_path, &win27_out, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(win27_out.join("win27.txt")).unwrap(), b"window27-ok");
    }

    fn raw_zstd_frame_with_window_log(payload: &[u8], window_log: u32) -> Vec<u8> {
        let mut frame = Vec::with_capacity(9 + payload.len());
        frame.extend_from_slice(&rune_zstd::ZSTD_MAGIC_BYTES);
        frame.push(0x00); // FHD: Window_Descriptor present, no Single_Segment / FCS / checksum.
        frame.push(((window_log - 10) << 3) as u8);
        let bh = ((payload.len() as u32) << 3) | 1; // last_block=1, block_type=0 (Raw).
        frame.extend_from_slice(&bh.to_le_bytes()[..3]);
        frame.extend_from_slice(payload);
        frame
    }

    #[cfg(unix)]
    #[test]
    fn extract_zst_allows_symlinked_destination_and_parent_folders() {
        let dir = TempDirGuard(std::env::temp_dir().join(format!(
            "oe-zst-symlink-dest-{}-{}",
            std::process::id(),
            ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        let real_dest = dir.0.join("real");
        let link_dest = dir.0.join("link");
        fs::create_dir_all(&real_dest).unwrap();
        std::os::unix::fs::symlink(&real_dest, &link_dest).unwrap();

        let tz = dir.0.join("pack.tar.zst");
        build_test_tar_zst(&tz, &[("a.txt", "", b'0', b"alpha")]);
        extract_tar_zst_with_limits(&tz, &link_dest, false, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(real_dest.join("a.txt")).unwrap(), b"alpha");

        extract_tar_zst_with_limits(&tz, &link_dest.join("sub"), true, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(real_dest.join("sub/a.txt")).unwrap(), b"alpha");

        let plain = dir.0.join("note.txt.zst");
        fs::write(&plain, rune_zstd::compress(b"plain", 3)).unwrap();
        extract_plain_zst_with_limits(&plain, &link_dest, ZstdExtractLimits::default()).unwrap();
        assert_eq!(fs::read(real_dest.join("note.txt")).unwrap(), b"plain");

        // `to_folder == true` still refuses an existing symlink target.
        let taken = link_dest.join("taken");
        std::os::unix::fs::symlink(&real_dest, &taken).unwrap();
        assert!(extract_tar_zst_with_limits(&tz, &taken, true, ZstdExtractLimits::default()).is_err());
    }

    #[test]
    fn tar_zst_fallback_only_allows_unsupported_builtin_limits_or_entries() {
        assert!(is_tar_zst_unsupported_by_builtin(
            "could not decompress archive: Zstandard window size 134217728 exceeds limit 8388608"
        ));
        assert!(is_tar_zst_unsupported_by_builtin(
            "archive contains unsupported tar entry type '1'"
        ));
        assert!(is_tar_zst_unsupported_by_builtin("non-UTF-8 PAX record"));
        assert!(is_tar_zst_unsupported_by_builtin("archive contains non-UTF-8 path"));
        assert!(is_tar_zst_unsupported_by_builtin("archive contains non-UTF-8 GNU long path"));
        assert!(is_tar_zst_unsupported_by_builtin("archive contains non-UTF-8 GNU long link"));

        // Security and size-limit errors (including attacker-controlled names) must never fall back.
        assert!(!is_tar_zst_unsupported_by_builtin("archive contains unsafe path: \"../escape\""));
        assert!(!is_tar_zst_unsupported_by_builtin("archive contains unsafe path: \"../non-utf-8.txt\""));
        assert!(!is_tar_zst_unsupported_by_builtin("archive symlink escapes root: a -> ../b"));
        assert!(!is_tar_zst_unsupported_by_builtin("archive symlink escapes root: evil -> ../non-utf-8"));
        assert!(!is_tar_zst_unsupported_by_builtin(
            "archive contains unsafe path: \"Zstandard window size 1 exceeds limit 2\""
        ));
        assert!(!is_tar_zst_unsupported_by_builtin(
            "could not decompress archive: Zstandard window size 12x exceeds limit 8"
        ));
        assert!(!is_tar_zst_unsupported_by_builtin("archive exceeds total unpacked size limit"));
        assert!(!is_tar_zst_unsupported_by_builtin(
            "archive contains unsupported tar entry type '3'"
        ));

        // Real `.tar.zst` with windowLog=27 and hardlink both signal Unsupported instead of failing permanently.
        let dir = TempDirGuard(std::env::temp_dir().join(format!(
            "oe-tar-zst-fallback-{}-{}",
            std::process::id(),
            ZSTD_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir_all(&dir.0).unwrap();

        let spoofed = dir.0.join("spoofed.tar.zst");
        build_test_tar_zst(&spoofed, &[("../non-utf-8.txt", "", b'0', b"pwn")]);
        assert!(
            extract_tar_zst_inner(&spoofed, &dir.0.join("out-spoof"), true, ZstdExtractLimits::default()).is_err(),
            "attacker-controlled entry name containing 'non-utf-8' must never trigger fallback"
        );

        let mut tar = Vec::new();
        let mut h = [0u8; 512];
        h[..5].copy_from_slice(b"a.txt");
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        h[124..136].copy_from_slice(b"00000000000\0");
        h[136..148].copy_from_slice(b"00000000000\0");
        h[148..156].fill(b' ');
        h[156] = b'1'; // hardlink
        h[157..162].copy_from_slice(b"b.txt");
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
        let sum_str = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(sum_str.as_bytes());
        tar.extend_from_slice(&h);
        tar.resize(tar.len() + 1024, 0);

        let hardlink_tz = dir.0.join("hardlink.tar.zst");
        fs::write(&hardlink_tz, rune_zstd::compress(&tar, 3)).unwrap();
        assert!(matches!(
            extract_tar_zst_inner(&hardlink_tz, &dir.0.join("out-hl"), true, ZstdExtractLimits::default()),
            Ok(TarZstResult::Unsupported(_))
        ));

        let mut simple_tar = tar.clone();
        simple_tar[156] = b'0';
        simple_tar[148..156].fill(b' ');
        let sum2: u64 = simple_tar[..512].iter().map(|&b| u64::from(b)).sum();
        let sum2_str = format!("{sum2:06o}\0 ");
        simple_tar[148..156].copy_from_slice(sum2_str.as_bytes());
        let win27_tar_frame = raw_zstd_frame_with_window_log(&simple_tar, 27);
        assert_eq!(
            rune_zstd::parse_frame_header(&win27_tar_frame).unwrap().0.window_size,
            1u64 << 27
        );
        let win27_tz = dir.0.join("win27.tar.zst");
        fs::write(&win27_tz, &win27_tar_frame).unwrap();
        assert!(matches!(
            extract_tar_zst_inner(&win27_tz, &dir.0.join("out-w27"), true, ZstdExtractLimits::default()),
            Ok(TarZstResult::Unsupported(_))
        ));
    }
}
