//! OS-registered "New" file templates (`ShellNew` on Windows, `XDG_TEMPLATES_DIR` on Linux,
//! and a built-in Text Document fallback on every platform).
//!
//! Discovery performs registry / filesystem I/O and must run off the UI thread.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

/// How a [`NewTemplate`] creates a new file in a local folder.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateKind {
    /// Creates an empty 0-byte file.
    NullFile,
    /// Writes raw template bytes (for example Windows' 22-byte empty `.zip` header).
    Data(Vec<u8>),
    /// Copies bytes from an existing template file on disk.
    File(PathBuf),
    /// Launches an external creator command (e.g. AutoHotkey's new-script wizard).
    Command { command_line: String },
}

/// One entry in the local "New" menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewTemplate {
    /// Stable identifier (e.g. `"msix:txt"`, `"reg:zip"`, `"xdg:Report.odt"`, `"builtin:txt"`).
    pub id: String,
    /// Localized display label shown in the menu and used to build the default file name.
    pub label: String,
    /// Lowercase extension without a leading dot (empty if extensionless).
    pub ext: String,
    /// Creation mechanism.
    pub kind: TemplateKind,
    /// When `true`, the UI should not open inline rename after creating the file.
    pub dont_rename: bool,
}

/// Result of creating a template inside a local directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedTemplate {
    /// Path of the created file (`None` when an external `Command` owns creation).
    pub path: Option<PathBuf>,
    /// File name inside the target directory (`None` when `path` is `None`).
    pub name: Option<String>,
    /// Whether the UI should select the new file and start inline rename.
    pub should_rename: bool,
}

/// Built-in 0-byte `.txt` template used as a guaranteed fallback on every platform.
pub fn fallback_text_template(label: impl Into<String>) -> NewTemplate {
    let raw = label.into();
    let label = if raw.trim().is_empty() { "Text Document".to_string() } else { raw.trim().to_string() };
    NewTemplate {
        id: "builtin:txt".into(),
        label,
        ext: "txt".into(),
        kind: TemplateKind::NullFile,
        dont_rename: false,
    }
}

/// Discovers OS-registered "New" templates for the current platform.
///
/// Always includes a `.txt` template (using `default_text_label` when the OS does not register one)
/// and returns `.txt` first, followed by the remaining templates sorted case-insensitively by label.
///
/// Performs blocking OS/filesystem reads: call this on a background thread and cache the result.
pub fn discover_templates(default_text_label: &str) -> Vec<NewTemplate> {
    let discovered = discover_platform_templates();
    normalize_and_sort_templates(discovered, default_text_label)
}

/// Creates a new item from `tpl` inside local directory `dir`.
///
/// File-creating templates use atomic `create_new(true)` creation with collision avoidance via
/// [`crate::ops::unique_in`] so an existing file is never overwritten.
pub fn create_in_local_dir(dir: &Path, tpl: &NewTemplate, prefix: &str) -> Result<CreatedTemplate, String> {
    let base_name = build_base_name(&tpl.label, &tpl.ext, prefix)?;

    match &tpl.kind {
        TemplateKind::Command { command_line } => {
            let target_path = crate::ops::unique_in(dir, &base_name);
            let (program, args) = parse_command_line(command_line, &target_path)?;
            std::process::Command::new(&program)
                .args(&args)
                .current_dir(dir)
                .spawn()
                .map_err(|e| e.to_string())?;
            Ok(CreatedTemplate {
                path: None,
                name: None,
                should_rename: false,
            })
        }
        TemplateKind::NullFile => {
            let (path, _file) = create_unique_file(dir, &base_name)?;
            Ok(created_file_result(path, tpl.dont_rename))
        }
        TemplateKind::Data(bytes) => {
            let (path, mut file) = create_unique_file(dir, &base_name)?;
            if let Err(e) = file.write_all(bytes) {
                drop(file);
                let _ = std::fs::remove_file(&path);
                return Err(e.to_string());
            }
            Ok(created_file_result(path, tpl.dont_rename))
        }
        TemplateKind::File(src) => {
            let mut reader = std::fs::File::open(src).map_err(|e| e.to_string())?;
            let (path, mut writer) = create_unique_file(dir, &base_name)?;
            if let Err(e) = std::io::copy(&mut reader, &mut writer) {
                drop(writer);
                let _ = std::fs::remove_file(&path);
                return Err(e.to_string());
            }
            Ok(created_file_result(path, tpl.dont_rename))
        }
    }
}

fn created_file_result(path: PathBuf, dont_rename: bool) -> CreatedTemplate {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    CreatedTemplate {
        path: Some(path),
        name,
        should_rename: !dont_rename,
    }
}

fn create_unique_file(dir: &Path, base_name: &str) -> Result<(PathBuf, std::fs::File), String> {
    for _ in 0..64 {
        let candidate = crate::ops::unique_in(dir, base_name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not allocate a unique file name".into())
}

fn normalize_and_sort_templates(mut templates: Vec<NewTemplate>, default_text_label: &str) -> Vec<NewTemplate> {
    if !templates.iter().any(|t| t.ext.eq_ignore_ascii_case("txt")) {
        templates.push(fallback_text_template(default_text_label));
    }
    templates.sort_by(|a, b| {
        let a_not_txt = !a.ext.eq_ignore_ascii_case("txt");
        let b_not_txt = !b.ext.eq_ignore_ascii_case("txt");
        a_not_txt
            .cmp(&b_not_txt)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.ext.to_ascii_lowercase().cmp(&b.ext.to_ascii_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    templates
}

#[cfg(any(windows, test))]
fn dedupe_by_ext_case_insensitive(templates: Vec<NewTemplate>) -> Vec<NewTemplate> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(templates.len());
    for tpl in templates {
        if seen.insert(tpl.ext.to_ascii_lowercase()) {
            out.push(tpl);
        }
    }
    out
}

fn sanitize_label(label: &str) -> String {
    const FORBIDDEN: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    let mut out: String = label
        .chars()
        .map(|c| if FORBIDDEN.contains(&c) || c.is_control() { '_' } else { c })
        .collect();
    let trimmed = out.trim().trim_end_matches(['.', ' ']);
    if trimmed.len() != out.len() {
        out = trimmed.to_string();
    }
    out
}

fn sanitize_ext(ext: &str) -> String {
    const FORBIDDEN: [char; 9] = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
    ext.trim()
        .trim_start_matches('.')
        .chars()
        .filter(|c| !FORBIDDEN.contains(c) && !c.is_control() && !c.is_whitespace())
        .collect()
}

fn starts_with_prefix_word(label: &str, prefix: &str) -> bool {
    let label_lower = label.to_lowercase();
    let prefix_lower = prefix.to_lowercase();
    label_lower
        .strip_prefix(&prefix_lower)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
}

fn build_base_name(label: &str, ext: &str, prefix: &str) -> Result<String, String> {
    let clean_ext = sanitize_ext(ext);
    let clean_label = sanitize_label(label);
    let stem_label = if clean_label.is_empty() {
        if clean_ext.is_empty() { "file".to_string() } else { clean_ext.to_ascii_uppercase() }
    } else {
        clean_label
    };
    let clean_prefix = sanitize_label(prefix);
    let stem = if clean_prefix.is_empty() || starts_with_prefix_word(&stem_label, &clean_prefix) {
        stem_label
    } else {
        format!("{clean_prefix} {stem_label}")
    };
    let mut candidate = if clean_ext.is_empty() { stem } else { format!("{stem}.{clean_ext}") };
    if crate::ops::invalid_file_name(&candidate).is_some() {
        candidate = crate::ops::windows_name(&candidate);
    }
    if let Some(why) = crate::ops::invalid_file_name(&candidate) {
        return Err(why);
    }
    Ok(candidate)
}

/// Parses a ShellNew `Command` string into `(program, args)` without invoking a shell,
/// substituting `%1` placeholders in arguments with `target`.
fn parse_command_line(command_line: &str, target: &Path) -> Result<(String, Vec<OsString>), String> {
    let tokens = split_windows_command_line(command_line);
    let Some((program, raw_args)) = tokens.split_first() else {
        return Err("empty ShellNew command".into());
    };
    if program.is_empty() {
        return Err("empty ShellNew command".into());
    }
    let target_lossy = target.to_string_lossy();
    let args = raw_args
        .iter()
        .map(|arg| {
            if arg == "%1" {
                target.as_os_str().to_os_string()
            } else if arg.contains("%1") {
                OsString::from(arg.replace("%1", &target_lossy))
            } else {
                OsString::from(arg)
            }
        })
        .collect();
    Ok((program.clone(), args))
}

/// Splits a Windows-style command line following `CommandLineToArgvW` quoting rules.
fn split_windows_command_line(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_whitespace() {
            chars.next();
            continue;
        }
        let mut arg = String::new();
        let mut in_quotes = false;
        while let Some(&ch) = chars.peek() {
            if !in_quotes && ch.is_ascii_whitespace() {
                break;
            }
            if ch == '\\' {
                let mut slashes = 0usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    slashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..(slashes / 2) {
                        arg.push('\\');
                    }
                    chars.next();
                    if slashes & 1 == 1 {
                        arg.push('"');
                    } else {
                        in_quotes = !in_quotes;
                    }
                } else {
                    for _ in 0..slashes {
                        arg.push('\\');
                    }
                }
            } else if ch == '"' {
                chars.next();
                in_quotes = !in_quotes;
            } else {
                chars.next();
                arg.push(ch);
            }
        }
        args.push(arg);
    }
    args
}

// ---------------------------------------------------------------------------
// Shared MSIX manifest & template-path helpers (used on Windows + unit tests)
// ---------------------------------------------------------------------------

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct MsixShellNewEntry {
    ext: String,
    file_name: String,
    display_name: Option<String>,
}

#[cfg(any(windows, test))]
fn xml_local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

#[cfg(any(windows, test))]
fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Extracts `<Identity Name="..."/>` and all `<*:FileType ... ShellNewFileName="...">` entries
/// from an MSIX `AppxManifest.xml`.
#[cfg(any(windows, test))]
fn parse_appx_manifest_shell_new(xml: &str) -> (Option<String>, Vec<MsixShellNewEntry>) {
    let mut identity_name: Option<String> = None;
    let mut entries = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let Some(rel_lt) = xml[i..].find('<') else {
            break;
        };
        let lt = i + rel_lt;

        // Skip XML comments <!-- ... -->
        if xml[lt..].starts_with("<!--") {
            if let Some(end_comment) = xml[lt + 4..].find("-->") {
                i = lt + 4 + end_comment + 3;
                continue;
            }
            break;
        }

        // Skip closing tags, processing instructions, declarations.
        let after_lt = lt + 1;
        if after_lt >= bytes.len() || matches!(bytes[after_lt], b'/' | b'?' | b'!') {
            i = after_lt;
            continue;
        }

        // Read element tag name.
        let mut name_end = after_lt;
        while name_end < bytes.len() && !matches!(bytes[name_end], b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') {
            name_end += 1;
        }
        let tag_local = xml_local_name(&xml[after_lt..name_end]);

        // Find end of opening tag while respecting quoted attribute values.
        let mut pos = name_end;
        let mut quote: Option<u8> = None;
        while pos < bytes.len() {
            let b = bytes[pos];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let tag_end = pos;
        let self_closing = tag_end > name_end && bytes[tag_end - 1] == b'/';
        let attrs_end = if self_closing { tag_end - 1 } else { tag_end };
        let attrs_str = &xml[name_end..attrs_end];

        if tag_local == "Identity" && identity_name.is_none() {
            for (k, v) in parse_xml_attrs(attrs_str) {
                if xml_local_name(k) == "Name" && !v.is_empty() {
                    identity_name = Some(v);
                    break;
                }
            }
        } else if tag_local == "FileType" && !self_closing && attrs_str.contains("ShellNew") {
            let mut file_name: Option<String> = None;
            let mut display_name: Option<String> = None;
            for (k, v) in parse_xml_attrs(attrs_str) {
                match xml_local_name(k) {
                    "ShellNewFileName" if !v.trim().is_empty() => file_name = Some(v.trim().to_string()),
                    "ShellNewDisplayName" if !v.trim().is_empty() => display_name = Some(v.trim().to_string()),
                    _ => {}
                }
            }
            if let Some(file_name) = file_name
                && let Some(close_rel) = xml[tag_end + 1..].find("</")
            {
                let inner = xml_unescape(&xml[tag_end + 1..tag_end + 1 + close_rel]);
                let ext = sanitize_ext(&inner).to_ascii_lowercase();
                if !ext.is_empty() && ext != "lnk" {
                    entries.push(MsixShellNewEntry { ext, file_name, display_name });
                }
                i = tag_end + 1 + close_rel;
                continue;
            }
        }

        i = tag_end + 1;
    }

    (identity_name, entries)
}

#[cfg(any(windows, test))]
fn parse_xml_attrs(attrs: &str) -> Vec<(&str, String)> {
    let mut out = Vec::new();
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let key_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let key = &attrs[key_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'\'') {
            continue;
        }
        let q = bytes[i];
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != q {
            i += 1;
        }
        let val = xml_unescape(&attrs[val_start..i]);
        if i < bytes.len() {
            i += 1;
        }
        if !key.is_empty() {
            out.push((key, val));
        }
    }
    out
}

/// Builds candidate `SHLoadIndirectString` URIs for an MSIX `ms-resource:` display name.
#[cfg(any(windows, test))]
fn msix_indirect_uris(package_full_name: &str, package_name: &str, raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed.get(..12).filter(|p| p.eq_ignore_ascii_case("ms-resource:")).map(|_| &trimmed[12..]) else {
        return Vec::new();
    };
    if rest.starts_with("//") {
        return vec![format!("@{{{package_full_name}?{trimmed}}}")];
    }
    let clean = rest.trim_start_matches('/');
    if clean.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(3);
    if clean.contains('/') {
        out.push(format!("@{{{package_full_name}?ms-resource://{package_name}/{clean}}}"));
    } else {
        out.push(format!("@{{{package_full_name}?ms-resource://{package_name}/Resources/{clean}}}"));
        out.push(format!("@{{{package_full_name}?ms-resource://{package_name}/{clean}}}"));
    }
    out.push(format!("@{{{package_full_name}?ms-resource:{clean}}}"));
    out
}

#[cfg(any(windows, test))]
fn resolve_template_path_in_roots(file_name: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let trimmed = file_name.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }
    let direct = PathBuf::from(trimmed);
    if direct.is_absolute() {
        return direct.is_file().then_some(direct);
    }
    for root in roots {
        let candidate = root.join(&direct);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Windows discovery (MSIX AppxManifest.xml + Classic Registry ShellNew)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn discover_platform_templates() -> Vec<NewTemplate> {
    win::discover_templates()
}

#[cfg(windows)]
mod win {
    use std::collections::HashSet;
    use std::path::PathBuf;

    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, REG_BINARY, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
        RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegGetValueW,
        RegOpenKeyExW, RegQueryValueExW,
    };
    use windows_sys::Win32::UI::Shell::{
        SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHLoadIndirectString,
    };

    use super::{
        NewTemplate, TemplateKind, dedupe_by_ext_case_insensitive, msix_indirect_uris,
        parse_appx_manifest_shell_new, resolve_template_path_in_roots,
    };

    const FTA_EXT_PATH: &str =
        r"Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\PackageRepository\Extensions\windows.fileTypeAssociation";
    const FTA_CONTRACT_PATH: &str = r"Extensions\ContractId\Windows.FileTypeAssociation\PackageId";
    const REPO_PACKAGES_PATH: &str =
        r"Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages";
    const USER_CHOICE_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts";

    struct RegKey(HKEY);

    impl RegKey {
        fn open(root: HKEY, subkey: &str) -> Option<Self> {
            let wide = to_wide(subkey);
            let mut key: HKEY = std::ptr::null_mut();
            // SAFETY: `wide` is NUL-terminated; `key` is closed in `Drop`.
            let code = unsafe { RegOpenKeyExW(root, wide.as_ptr(), 0, KEY_READ, &mut key) };
            if code == ERROR_SUCCESS && !key.is_null() { Some(Self(key)) } else { None }
        }

        fn open_subkey(&self, subkey: &str) -> Option<Self> {
            Self::open(self.0, subkey)
        }

        fn subkeys(&self) -> Vec<String> {
            let mut out = Vec::new();
            let mut buf = [0u16; 260];
            for index in 0u32.. {
                let mut len = buf.len() as u32;
                // SAFETY: `buf` holds `len` UTF-16 units; optional output pointers may be null.
                let code = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        buf.as_mut_ptr(),
                        &mut len,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if code != ERROR_SUCCESS {
                    break;
                }
                let actual = (len as usize).min(buf.len());
                if actual > 0 {
                    out.push(String::from_utf16_lossy(&buf[..actual]));
                }
            }
            out
        }

        fn value_names(&self) -> Vec<String> {
            let mut out = Vec::new();
            let mut buf = vec![0u16; 512];
            for index in 0u32.. {
                loop {
                    let mut len = buf.len() as u32;
                    // SAFETY: `buf` holds `len` UTF-16 units; optional output pointers may be null.
                    let code = unsafe {
                        RegEnumValueW(
                            self.0,
                            index,
                            buf.as_mut_ptr(),
                            &mut len,
                            std::ptr::null(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                            std::ptr::null_mut(),
                        )
                    };
                    if code == ERROR_SUCCESS {
                        let actual = (len as usize).min(buf.len());
                        if actual > 0 {
                            out.push(String::from_utf16_lossy(&buf[..actual]));
                        }
                        break;
                    } else if code == ERROR_MORE_DATA && buf.len() < 16_384 {
                        buf.resize(buf.len() * 2, 0);
                    } else {
                        return out;
                    }
                }
            }
            out
        }

        fn has_value(&self, name: &str) -> bool {
            let wide = to_wide(name);
            // SAFETY: querying value existence with null output pointers.
            let code = unsafe {
                RegQueryValueExW(
                    self.0,
                    wide.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            code == ERROR_SUCCESS
        }

        fn read_string(&self, name: &str) -> Option<String> {
            let value_name = if name.is_empty() { None } else { Some(to_wide(name)) };
            let value_ptr = value_name.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
            let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
            let mut buf = [0u16; 512];
            let mut size = std::mem::size_of_val(&buf) as u32;
            // SAFETY: `self.0` is an open key; `value_ptr` is null or NUL-terminated; `buf` holds `size` bytes.
            let code = unsafe {
                RegGetValueW(
                    self.0,
                    std::ptr::null(),
                    value_ptr,
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut size,
                )
            };
            if code == ERROR_SUCCESS {
                return wide_bytes_to_string(&buf, size);
            }
            if code != ERROR_MORE_DATA || size == 0 {
                return None;
            }
            let mut big = vec![0u16; (size as usize).div_ceil(2)];
            let mut big_size = (big.len() * 2) as u32;
            // SAFETY: `big` holds `big_size` bytes.
            let code = unsafe {
                RegGetValueW(
                    self.0,
                    std::ptr::null(),
                    value_ptr,
                    flags,
                    std::ptr::null_mut(),
                    big.as_mut_ptr().cast(),
                    &mut big_size,
                )
            };
            if code == ERROR_SUCCESS { wide_bytes_to_string(&big, big_size) } else { None }
        }

        fn read_data(&self, name: &str) -> Option<Vec<u8>> {
            let value_name = to_wide(name);
            let mut ty: REG_VALUE_TYPE = 0;
            let mut size: u32 = 0;
            // SAFETY: querying value type and byte length with null data pointer.
            let code = unsafe {
                RegQueryValueExW(self.0, value_name.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut size)
            };
            if code != ERROR_SUCCESS {
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            if size > 0 {
                let mut actual = size;
                // SAFETY: `buf` has `actual` bytes allocated.
                let code = unsafe {
                    RegQueryValueExW(self.0, value_name.as_ptr(), std::ptr::null(), &mut ty, buf.as_mut_ptr(), &mut actual)
                };
                if code != ERROR_SUCCESS {
                    return None;
                }
                buf.truncate(actual as usize);
            }
            match ty {
                REG_BINARY => Some(buf),
                REG_SZ | REG_EXPAND_SZ => {
                    let units: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
                    let len = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                    Some(String::from_utf16_lossy(&units[..len]).into_bytes())
                }
                _ => None,
            }
        }
    }

    impl Drop for RegKey {
        fn drop(&mut self) {
            // SAFETY: `self.0` was opened by `RegOpenKeyExW`.
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn wide_bytes_to_string(buf: &[u16], bytes_written: u32) -> Option<String> {
        let max_units = (bytes_written as usize / 2).min(buf.len());
        let slice = &buf[..max_units];
        let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        Some(String::from_utf16_lossy(&slice[..len]))
    }

    fn load_indirect_string(source: &str) -> Option<String> {
        let wide = to_wide(source);
        let mut buf = [0u16; 512];
        // SAFETY: `wide` is NUL-terminated; `buf` holds `buf.len()` UTF-16 units; `ppvreserved` is null.
        let hr = unsafe { SHLoadIndirectString(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32, std::ptr::null()) };
        if hr < 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        let trimmed = s.trim();
        if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
    }

    fn resolve_registry_label(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('@') {
            load_indirect_string(trimmed)
        } else {
            Some(trimmed.to_string())
        }
    }

    fn resolve_msix_label(package_full_name: &str, package_name: &str, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('@') {
            return load_indirect_string(trimmed);
        }
        let candidates = msix_indirect_uris(package_full_name, package_name, trimmed);
        if !candidates.is_empty() {
            for uri in &candidates {
                if let Some(resolved) = load_indirect_string(uri) {
                    return Some(resolved);
                }
            }
            return None;
        }
        Some(trimmed.to_string())
    }

    fn shell_type_name(ext: &str) -> Option<String> {
        let dummy = to_wide(&format!("a.{ext}"));
        let mut info = SHFILEINFOW::default();
        // SAFETY: `dummy` is NUL-terminated; `info` is valid and sized accurately.
        let ok = unsafe {
            SHGetFileInfoW(
                dummy.as_ptr(),
                FILE_ATTRIBUTE_NORMAL,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
            )
        };
        if ok == 0 {
            return None;
        }
        let len = info.szTypeName.iter().position(|&c| c == 0).unwrap_or(info.szTypeName.len());
        let s = String::from_utf16_lossy(&info.szTypeName[..len]);
        let trimmed = s.trim();
        if trimmed.is_empty() { None } else { Some(trimmed.to_string()) }
    }

    fn classic_template_roots() -> Vec<PathBuf> {
        let mut roots = Vec::with_capacity(3);
        if let Some(sys_root) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")) {
            roots.push(PathBuf::from(sys_root).join("ShellNew"));
        }
        if let Some(program_data) = std::env::var_os("ProgramData") {
            roots.push(PathBuf::from(program_data).join("Microsoft").join("Windows").join("Templates"));
        }
        if let Some(appdata) = std::env::var_os("APPDATA") {
            roots.push(PathBuf::from(appdata).join("Microsoft").join("Windows").join("Templates"));
        }
        roots
    }

    fn collect_fta_packages() -> Vec<String> {
        let mut seen = HashSet::new();
        let mut pkgs = Vec::new();

        if let Some(fta_root) = RegKey::open(HKEY_CLASSES_ROOT, FTA_EXT_PATH) {
            for ext_name in fta_root.subkeys() {
                if !ext_name.starts_with('.') {
                    continue;
                }
                let Some(ext_key) = fta_root.open_subkey(&ext_name) else { continue };
                for progid in ext_key.subkeys() {
                    let Some(prog_key) = ext_key.open_subkey(&progid) else { continue };
                    for pkg in prog_key.value_names() {
                        if seen.insert(pkg.to_ascii_lowercase()) {
                            pkgs.push(pkg);
                        }
                    }
                }
            }
        }

        if let Some(contract_root) = RegKey::open(HKEY_CLASSES_ROOT, FTA_CONTRACT_PATH) {
            for pkg in contract_root.subkeys() {
                if seen.insert(pkg.to_ascii_lowercase()) {
                    pkgs.push(pkg);
                }
            }
        }

        pkgs
    }

    fn discover_msix_templates() -> Vec<NewTemplate> {
        let Some(repo_key) = RegKey::open(HKEY_CLASSES_ROOT, REPO_PACKAGES_PATH) else {
            return Vec::new();
        };
        let mut out = Vec::new();

        for pkg_full in collect_fta_packages() {
            let Some(pkg_key) = repo_key.open_subkey(&pkg_full) else { continue };
            let Some(root_str) = pkg_key.read_string("PackageRootFolder").filter(|s| !s.trim().is_empty()) else {
                continue;
            };
            let root = PathBuf::from(root_str);
            let manifest_path = root.join("AppxManifest.xml");
            let Ok(xml) = std::fs::read_to_string(&manifest_path) else { continue };
            if !xml.contains("ShellNew") {
                continue;
            }
            let (identity_name, entries) = parse_appx_manifest_shell_new(&xml);
            let pkg_name = identity_name
                .as_deref()
                .or_else(|| pkg_full.split('_').next())
                .unwrap_or(&pkg_full);
            let roots = [root];

            for entry in entries {
                let Some(tpl_path) = resolve_template_path_in_roots(&entry.file_name, &roots) else {
                    continue;
                };
                let label = entry
                    .display_name
                    .as_deref()
                    .and_then(|raw| resolve_msix_label(&pkg_full, pkg_name, raw))
                    .or_else(|| shell_type_name(&entry.ext))
                    .unwrap_or_else(|| entry.ext.to_ascii_uppercase());

                out.push(NewTemplate {
                    id: format!("msix:{}", entry.ext),
                    label,
                    ext: entry.ext,
                    kind: TemplateKind::File(tpl_path),
                    dont_rename: false,
                });
            }
        }

        out
    }

    fn user_choice_progid(ext_with_dot: &str) -> Option<String> {
        let path = format!(r"{USER_CHOICE_ROOT}\{ext_with_dot}\UserChoice");
        RegKey::open(HKEY_CURRENT_USER, &path)?
            .read_string("ProgId")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn progid_display_name(progid: &str) -> Option<String> {
        let key = RegKey::open(HKEY_CLASSES_ROOT, progid)?;
        if let Some(friendly) = key.read_string("FriendlyTypeName").and_then(|s| resolve_registry_label(&s)) {
            return Some(friendly);
        }
        key.read_string("").and_then(|s| resolve_registry_label(&s))
    }

    fn parse_classic_shell_new(
        ext: &str,
        active_progid: Option<&str>,
        shell_new: &RegKey,
        roots: &[PathBuf],
    ) -> Option<NewTemplate> {
        if shell_new.has_value("Directory") {
            return None;
        }
        let mut dont_rename = false;
        if let Some(config) = shell_new.open_subkey("Config") {
            if config.has_value("IsOptIn") || config.has_value("IsFolder") {
                return None;
            }
            dont_rename = config.has_value("DontRename");
        }

        let kind = if let Some(file_name) = shell_new.read_string("FileName").filter(|s| !s.trim().is_empty()) {
            let resolved = resolve_template_path_in_roots(&file_name, roots)?;
            TemplateKind::File(resolved)
        } else if let Some(bytes) = shell_new.read_data("Data") {
            TemplateKind::Data(bytes)
        } else if let Some(cmd) = shell_new.read_string("Command").filter(|s| !s.trim().is_empty()) {
            dont_rename = true;
            TemplateKind::Command { command_line: cmd }
        } else if shell_new.has_value("NullFile") {
            TemplateKind::NullFile
        } else {
            return None;
        };

        let label = shell_new
            .read_string("MenuText")
            .and_then(|s| resolve_registry_label(&s))
            .or_else(|| shell_new.read_string("ItemName").and_then(|s| resolve_registry_label(&s)))
            .or_else(|| active_progid.and_then(progid_display_name))
            .or_else(|| shell_type_name(ext))
            .unwrap_or_else(|| ext.to_ascii_uppercase());

        Some(NewTemplate {
            id: format!("reg:{ext}"),
            label,
            ext: ext.to_string(),
            kind,
            dont_rename,
        })
    }

    fn discover_classic_templates(already_found: &HashSet<String>) -> Vec<NewTemplate> {
        let roots = classic_template_roots();
        let mut out = Vec::new();

        // Enumerate top-level `.ext` subkeys directly under HKEY_CLASSES_ROOT.
        let mut buf = [0u16; 260];
        for index in 0u32.. {
            let mut len = buf.len() as u32;
            // SAFETY: `HKEY_CLASSES_ROOT` is a predefined root handle; `buf` holds `len` UTF-16 units.
            let code = unsafe {
                RegEnumKeyExW(
                    HKEY_CLASSES_ROOT,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if code != ERROR_SUCCESS {
                break;
            }
            let actual = (len as usize).min(buf.len());
            if actual == 0 || buf[0] != u16::from(b'.') {
                continue;
            }
            let ext_with_dot = String::from_utf16_lossy(&buf[..actual]);
            let ext = ext_with_dot[1..].to_ascii_lowercase();
            if ext.is_empty() || ext == "lnk" || ext.contains(['\\', '/']) || already_found.contains(&ext) {
                continue;
            }

            let Some(ext_key) = RegKey::open(HKEY_CLASSES_ROOT, &ext_with_dot) else {
                continue;
            };
            let default_progid = ext_key.read_string("").map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let active_progid = user_choice_progid(&ext_with_dot).or(default_progid);

            let parsed = active_progid
                .as_deref()
                .and_then(|pid| ext_key.open_subkey(&format!(r"{pid}\ShellNew")))
                .and_then(|sn| parse_classic_shell_new(&ext, active_progid.as_deref(), &sn, &roots))
                .or_else(|| {
                    ext_key
                        .open_subkey("ShellNew")
                        .and_then(|sn| parse_classic_shell_new(&ext, active_progid.as_deref(), &sn, &roots))
                });

            if let Some(tpl) = parsed {
                out.push(tpl);
            }
        }

        out
    }

    pub(super) fn discover_templates() -> Vec<NewTemplate> {
        let msix = dedupe_by_ext_case_insensitive(discover_msix_templates());
        let found: HashSet<String> = msix.iter().map(|t| t.ext.to_ascii_lowercase()).collect();
        let mut all = msix;
        all.extend(discover_classic_templates(&found));
        dedupe_by_ext_case_insensitive(all)
    }
}

// ---------------------------------------------------------------------------
// Linux discovery (XDG_TEMPLATES_DIR)
// ---------------------------------------------------------------------------

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_xdg_templates_dir(contents: &str, home: &Path) -> Option<PathBuf> {
    let mut resolved: Option<PathBuf> = None;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rhs) = line.strip_prefix("XDG_TEMPLATES_DIR=") else {
            continue;
        };
        let value = unquote_xdg_value(rhs.trim());
        if value.is_empty() {
            resolved = None;
            continue;
        }
        let path = if value == "$HOME" || value == "$HOME/" {
            // Per xdg-user-dirs, pointing XDG_TEMPLATES_DIR directly at $HOME disables it.
            resolved = None;
            continue;
        } else if let Some(rel) = value.strip_prefix("$HOME/") {
            let clean_rel = rel.trim_end_matches('/');
            if clean_rel.is_empty() {
                resolved = None;
                continue;
            }
            home.join(clean_rel)
        } else if value.starts_with('/') {
            let candidate = PathBuf::from(value.trim_end_matches('/'));
            if candidate == home {
                resolved = None;
                continue;
            }
            candidate
        } else {
            continue;
        };
        resolved = Some(path);
    }
    resolved
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn unquote_xdg_value(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\'
                && let Some(next) = chars.next()
            {
                out.push(next);
            } else {
                out.push(c);
            }
        }
        out
    } else if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        inner.to_string()
    } else {
        raw.to_string()
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn discover_xdg_templates_in_dir(dir: &Path) -> Vec<NewTemplate> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let file_name_os = entry.file_name();
        let file_name = file_name_os.to_string_lossy();
        if file_name.starts_with('.') || file_name.ends_with('~') {
            continue;
        }
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let label = path
            .file_stem()
            .map(|s| s.to_string_lossy().trim().to_string())
            .unwrap_or_default();
        if label.is_empty() {
            continue;
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        out.push(NewTemplate {
            id: format!("xdg:{file_name}"),
            label,
            ext,
            kind: TemplateKind::File(path),
            dont_rename: false,
        });
    }
    out
}

#[cfg(all(unix, not(target_os = "macos")))]
fn discover_platform_templates() -> Vec<NewTemplate> {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from) else {
        return Vec::new();
    };
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let user_dirs_path = config_dir.join("user-dirs.dirs");
    let templates_dir = match std::fs::read_to_string(&user_dirs_path) {
        Ok(contents) => {
            if contents.lines().any(|l| l.trim_start().starts_with("XDG_TEMPLATES_DIR=")) {
                match parse_xdg_templates_dir(&contents, &home) {
                    Some(dir) => dir,
                    None => return Vec::new(),
                }
            } else {
                home.join("Templates")
            }
        }
        Err(_) => home.join("Templates"),
    };
    discover_xdg_templates_in_dir(&templates_dir)
}

// ---------------------------------------------------------------------------
// macOS discovery (built-in fallback only)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn discover_platform_templates() -> Vec<NewTemplate> {
    Vec::new()
}

// ---------------------------------------------------------------------------
// Unit tests (cross-platform, zero live registry writes)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn make_temp_dir(tag: &str) -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("openexplorer-shellnew-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn parses_msix_appx_manifest_shell_new_entries() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
         xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
         xmlns:uap4="http://schemas.microsoft.com/appx/manifest/uap/windows10/4">
  <Identity Name="Microsoft.WindowsNotepad" Publisher="CN=Microsoft" Version="11.0.0.0" />
  <Applications>
    <Application Id="App">
      <Extensions>
        <!-- <uap:FileType uap4:ShellNewFileName="Ignored.txt">.ignored</uap:FileType> -->
        <uap:Extension Category="windows.fileTypeAssociation">
          <uap:FileTypeAssociation Name="txtfile">
            <uap:SupportedFileTypes>
              <uap:FileType>.log</uap:FileType>
              <uap:FileType uap4:ShellNewFileName="Assets\NewTextDocument.txt" uap4:ShellNewDisplayName="ms-resource:Resources/ShellNewDisplayName_Txt">.txt</uap:FileType>
              <uap:FileType uap4:ShellNewFileName='Assets\NewBitmapImage.bmp' uap4:ShellNewDisplayName='Bitmap &amp; Image'>.BMP</uap:FileType>
              <uap:FileType uap4:ShellNewFileName="Assets\Shortcut.lnk">.lnk</uap:FileType>
            </uap:SupportedFileTypes>
          </uap:FileTypeAssociation>
        </uap:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>"#;

        let (identity, entries) = parse_appx_manifest_shell_new(xml);
        assert_eq!(identity.as_deref(), Some("Microsoft.WindowsNotepad"));
        assert_eq!(
            entries,
            vec![
                MsixShellNewEntry {
                    ext: "txt".into(),
                    file_name: r"Assets\NewTextDocument.txt".into(),
                    display_name: Some("ms-resource:Resources/ShellNewDisplayName_Txt".into()),
                },
                MsixShellNewEntry {
                    ext: "bmp".into(),
                    file_name: r"Assets\NewBitmapImage.bmp".into(),
                    display_name: Some("Bitmap & Image".into()),
                },
            ]
        );
    }

    #[test]
    fn builds_msix_indirect_resource_uris() {
        let uris = msix_indirect_uris(
            "Microsoft.WindowsNotepad_11.0_x64__8wekyb3d8bbwe",
            "Microsoft.WindowsNotepad",
            "ms-resource:Resources/ShellNewDisplayName_Txt",
        );
        assert_eq!(
            uris[0],
            "@{Microsoft.WindowsNotepad_11.0_x64__8wekyb3d8bbwe?ms-resource://Microsoft.WindowsNotepad/Resources/ShellNewDisplayName_Txt}"
        );

        let short = msix_indirect_uris("Pkg_1.0__abc", "Pkg", "ms-resource:DisplayName");
        assert_eq!(short[0], "@{Pkg_1.0__abc?ms-resource://Pkg/Resources/DisplayName}");
        assert_eq!(short[1], "@{Pkg_1.0__abc?ms-resource://Pkg/DisplayName}");
    }

    #[test]
    fn parses_linux_xdg_templates_dir() {
        let home = Path::new("/home/alice");

        let pt = r#"
# This file is written by xdg-user-dirs-update
XDG_DESKTOP_DIR="$HOME/Área de Trabalho"
XDG_TEMPLATES_DIR="$HOME/Modelos"
"#;
        assert_eq!(parse_xdg_templates_dir(pt, home), Some(home.join("Modelos")));

        let escaped = "XDG_TEMPLATES_DIR=\"$HOME/My \\\"Templates\\\"\"\n";
        assert_eq!(parse_xdg_templates_dir(escaped, home), Some(home.join("My \"Templates\"")));

        let abs = "XDG_TEMPLATES_DIR=\"/srv/shared/templates\"\n";
        assert_eq!(parse_xdg_templates_dir(abs, home), Some(PathBuf::from("/srv/shared/templates")));

        let disabled = "XDG_TEMPLATES_DIR=\"$HOME\"\n";
        assert_eq!(parse_xdg_templates_dir(disabled, home), None);

        let disabled_slash = "XDG_TEMPLATES_DIR=\"$HOME/\"\n";
        assert_eq!(parse_xdg_templates_dir(disabled_slash, home), None);
    }

    #[test]
    fn discovers_xdg_templates_skipping_hidden_backups_and_dirs() {
        let dir = make_temp_dir("xdg-dir");
        std::fs::write(dir.join("Letter.odt"), b"odt-bytes").unwrap();
        std::fs::write(dir.join("Plain.TXT"), b"txt-bytes").unwrap();
        std::fs::write(dir.join(".hidden.txt"), b"nope").unwrap();
        std::fs::write(dir.join("Draft.txt~"), b"nope").unwrap();
        std::fs::create_dir(dir.join("Subfolder")).unwrap();

        let found = discover_xdg_templates_in_dir(&dir);
        let mut names: Vec<(String, String)> = found.iter().map(|t| (t.label.clone(), t.ext.clone())).collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                ("Letter".to_string(), "odt".to_string()),
                ("Plain".to_string(), "txt".to_string()),
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deduplicates_case_insensitively_and_sorts_txt_first() {
        let input = vec![
            NewTemplate {
                id: "msix:bmp".into(),
                label: "Bitmap Image".into(),
                ext: "bmp".into(),
                kind: TemplateKind::NullFile,
                dont_rename: false,
            },
            NewTemplate {
                id: "reg:BMP".into(),
                label: "Stale Bitmap".into(),
                ext: "BMP".into(),
                kind: TemplateKind::NullFile,
                dont_rename: false,
            },
            NewTemplate {
                id: "reg:ahk".into(),
                label: "AutoHotkey Script".into(),
                ext: "ahk".into(),
                kind: TemplateKind::Command { command_line: "ahk.exe \"%1\"".into() },
                dont_rename: true,
            },
        ];

        let deduped = dedupe_by_ext_case_insensitive(input);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].id, "msix:bmp");

        let sorted = normalize_and_sort_templates(deduped, "Text Document");
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0].ext, "txt");
        assert_eq!(sorted[0].label, "Text Document");
        assert_eq!(sorted[1].label, "AutoHotkey Script");
        assert_eq!(sorted[2].label, "Bitmap Image");
    }

    #[test]
    fn sanitizes_base_name_and_avoids_duplicate_prefix() {
        assert_eq!(build_base_name("Text Document", "txt", "New").unwrap(), "New Text Document.txt");
        assert_eq!(build_base_name("New Text Document", "txt", "New").unwrap(), "New Text Document.txt");
        assert_eq!(build_base_name("a/b:c*d?e\"f<g>h|i", "bmp", "New").unwrap(), "New a_b_c_d_e_f_g_h_i.bmp");
        assert_eq!(build_base_name("CON", "txt", "").unwrap(), "CON_.txt");
        assert_eq!(build_base_name("   ", ".md", "New").unwrap(), "New MD.md");
    }

    #[test]
    fn parses_command_line_and_substitutes_percent_one() {
        let target = Path::new(r"C:\Users\Alice\New AutoHotkey Script.ahk");
        let cmd = r#""C:\Program Files\AutoHotkey\UX\AutoHotkeyUX.exe" "C:\Program Files\AutoHotkey\UX\ui-newscript.ahk" "%1""#;
        let (program, args) = parse_command_line(cmd, target).unwrap();
        assert_eq!(program, r"C:\Program Files\AutoHotkey\UX\AutoHotkeyUX.exe");
        assert_eq!(
            args,
            vec![
                OsString::from(r"C:\Program Files\AutoHotkey\UX\ui-newscript.ahk"),
                target.as_os_str().to_os_string(),
            ]
        );

        let (p2, a2) = parse_command_line(r#"tool.exe /out="%1" --flag"#, target).unwrap();
        assert_eq!(p2, "tool.exe");
        assert_eq!(
            a2,
            vec![
                OsString::from(format!("/out={}", target.display())),
                OsString::from("--flag"),
            ]
        );

        assert!(parse_command_line("   ", target).is_err());
    }

    #[test]
    fn resolves_template_file_across_roots() {
        let root1 = make_temp_dir("root1");
        let root2 = make_temp_dir("root2");
        let nested = root2.join("Assets");
        std::fs::create_dir_all(&nested).unwrap();
        let file = nested.join("NewBitmapImage.bmp");
        std::fs::write(&file, b"BM").unwrap();

        let roots = vec![root1.clone(), root2.clone()];
        assert_eq!(resolve_template_path_in_roots("Assets/NewBitmapImage.bmp", &roots), Some(file.clone()));
        assert_eq!(resolve_template_path_in_roots(&file.to_string_lossy(), &roots), Some(file));
        assert_eq!(resolve_template_path_in_roots("missing.bmp", &roots), None);

        let _ = std::fs::remove_dir_all(&root1);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[test]
    fn creates_null_data_and_file_templates_without_overwriting() {
        let dir = make_temp_dir("create");

        // 1. NullFile + collision avoidance
        let txt_tpl = fallback_text_template("Text Document");
        let first = create_in_local_dir(&dir, &txt_tpl, "New").unwrap();
        let first_path = first.path.clone().expect("path created");
        assert_eq!(first.name.as_deref(), Some("New Text Document.txt"));
        assert!(first.should_rename);
        assert_eq!(std::fs::read(&first_path).unwrap(), b"");

        // Put sentinel content in first file and create again: original must never be overwritten.
        std::fs::write(&first_path, b"keep-me").unwrap();
        let second = create_in_local_dir(&dir, &txt_tpl, "New").unwrap();
        let second_path = second.path.clone().expect("second path created");
        assert_ne!(second_path, first_path);
        assert_eq!(std::fs::read(&first_path).unwrap(), b"keep-me");
        assert_eq!(std::fs::read(&second_path).unwrap(), b"");

        // 2. Data (22-byte empty ZIP EOCD)
        let eocd: Vec<u8> = vec![
            0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let zip_tpl = NewTemplate {
            id: "reg:zip".into(),
            label: "Compressed Folder".into(),
            ext: "zip".into(),
            kind: TemplateKind::Data(eocd.clone()),
            dont_rename: false,
        };
        let zip_created = create_in_local_dir(&dir, &zip_tpl, "New").unwrap();
        let zip_path = zip_created.path.expect("zip created");
        assert_eq!(std::fs::read(&zip_path).unwrap(), eocd);

        // 3. File copy + dont_rename respected
        let src = dir.join("source-template.bmp");
        std::fs::write(&src, b"BM-template-bytes").unwrap();
        let bmp_tpl = NewTemplate {
            id: "msix:bmp".into(),
            label: "Bitmap Image".into(),
            ext: "bmp".into(),
            kind: TemplateKind::File(src),
            dont_rename: true,
        };
        let bmp_created = create_in_local_dir(&dir, &bmp_tpl, "New").unwrap();
        let bmp_path = bmp_created.path.expect("bmp created");
        assert!(!bmp_created.should_rename);
        assert_eq!(std::fs::read(&bmp_path).unwrap(), b"BM-template-bytes");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
