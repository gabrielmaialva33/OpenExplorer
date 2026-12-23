//! Cross-platform "Open with..." helper: validates selected local files, configures the OS
//! application picker dialog, resolves `.desktop` `Exec=` commands on Linux, and dispatches
//! launches through [`rune::Tx::open_paths_with`], or directly for the command line.

use std::fmt;
use std::path::{Path, PathBuf};

use openexplorer_i18n::{t, tr};
use rune::Tx;

use crate::model::{Entry, Location};

/// Why "Open with..." refused a selection, application choice, or launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenWithError {
    /// No files were selected.
    EmptySelection,
    /// The active location is not a local filesystem folder or local search result.
    NonLocalLocation,
    /// At least one selected item is a folder; v1 opens files only.
    IncludesFolder,
    /// A selected entry has no local path.
    MissingPath,
    /// No application path was provided.
    EmptyApplication,
    /// A Linux `.desktop` file had no usable `Exec=` command.
    #[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
    InvalidDesktopEntry(String),
    /// Rune or the OS rejected launching the application.
    LaunchFailed(String),
}

impl fmt::Display for OpenWithError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySelection => f.write_str(t!("common.select_just_one_item")),
            Self::NonLocalLocation | Self::IncludesFolder | Self::MissingPath => {
                f.write_str(t!("open_with.only_local_files"))
            }
            Self::EmptyApplication => f.write_str(t!("open_with.choose_application")),
            Self::InvalidDesktopEntry(path) => f.write_str(&tr!(
                "common.couldnt_open_local_error",
                local = path,
                error = t!("actions.this_cant_be_done_here")
            )),
            Self::LaunchFailed(why) => f.write_str(&tr!(
                "common.couldnt_open_local_error",
                local = t!("open_with.choose_application"),
                error = why
            )),
        }
    }
}

impl std::error::Error for OpenWithError {}

/// Validates that `loc` is local (`Location::Local` or `Location::Found`) and `selected`
/// contains at least one non-directory local file.
pub fn validate_local_files(loc: &Location, selected: &[Entry]) -> Result<Vec<PathBuf>, OpenWithError> {
    if !loc.is_local() {
        return Err(OpenWithError::NonLocalLocation);
    }
    if selected.is_empty() {
        return Err(OpenWithError::EmptySelection);
    }
    let mut paths = Vec::with_capacity(selected.len());
    for entry in selected {
        if entry.is_dir {
            return Err(OpenWithError::IncludesFolder);
        }
        let path = loc.local_path(entry).filter(|p| !p.as_os_str().is_empty()).ok_or(OpenWithError::MissingPath)?;
        paths.push(path);
    }
    Ok(paths)
}

/// Default OS file-dialog options for picking an application executable or bundle.
#[cfg(test)]
pub fn app_picker_options() -> rune::FileDialogOptions {
    app_picker_options_with(t!("ui.open_with_the_system"))
}

/// OS file-dialog options for picking an application with a custom localized dialog title.
pub fn app_picker_options_with(title: impl Into<String>) -> rune::FileDialogOptions {
    let mut opts = rune::FileDialogOptions {
        title: title.into(),
        ..Default::default()
    };
    #[cfg(windows)]
    {
        opts.directory = std::env::var_os("ProgramFiles").map(PathBuf::from).filter(|p| p.is_dir());
        opts = opts.filter(t!("common.file"), &["exe", "bat", "cmd"]);
    }
    #[cfg(target_os = "macos")]
    {
        let apps = PathBuf::from("/Applications");
        if apps.is_dir() {
            opts.directory = Some(apps);
        }
        opts = opts.filter(t!("common.file"), &["app"]);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let bin = PathBuf::from("/usr/bin");
        if bin.is_dir() {
            opts.directory = Some(bin);
        } else {
            let apps = PathBuf::from("/usr/share/applications");
            if apps.is_dir() {
                opts.directory = Some(apps);
            }
            opts = opts.filter(t!("common.file"), &["desktop"]);
        }
    }
    opts
}

/// Resolves the chosen application path for [`rune::open_paths_with`].
///
/// On Linux, `.desktop` files cannot be executed directly via `Command::new`; this parses the
/// `[Desktop Entry]` `Exec=` line, strips field codes (`%f`, `%F`, `%u`, `%U`, `%i`, `%c`, `%k`),
/// and resolves the executable path. On Windows and macOS the path is returned as-is.
pub fn resolve_chosen_application(chosen: &Path) -> Result<PathBuf, OpenWithError> {
    if chosen.as_os_str().is_empty() {
        return Err(OpenWithError::EmptyApplication);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    if chosen.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("desktop")) {
        let contents = std::fs::read_to_string(chosen)
            .map_err(|_| OpenWithError::InvalidDesktopEntry(chosen.display().to_string()))?;
        let exec = parse_desktop_exec(&contents)
            .ok_or_else(|| OpenWithError::InvalidDesktopEntry(chosen.display().to_string()))?;
        return Ok(resolve_executable_on_path(&exec));
    }
    Ok(chosen.to_path_buf())
}

/// Queues opening `files` in `app` via [`Tx::open_paths_with`] once the handler's frame finishes.
pub fn launch_with_app(tx: &mut Tx, app: PathBuf, files: Vec<PathBuf>) -> Result<(), OpenWithError> {
    if files.is_empty() {
        return Err(OpenWithError::EmptySelection);
    }
    let resolved = resolve_chosen_application(&app)?;
    tx.open_paths_with(resolved, files).map_err(|e| OpenWithError::LaunchFailed(e.to_string()))
}

/// Starts `app` with `files` and returns once it started, for the command line: Rune's launcher
/// only queues the request, and the process would end before the queue is read.
pub fn launch_with_app_blocking(app: &Path, files: &[PathBuf]) -> Result<(), String> {
    if files.is_empty() {
        return Err(OpenWithError::EmptySelection.to_string());
    }
    let resolved = resolve_chosen_application(app).map_err(|e| e.to_string())?;
    let files = files.iter().map(std::path::absolute).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
    let failed = |e: String| tr!("common.couldnt_open_local_error", local = resolved.display(), error = e);
    // A macOS application is a folder, which only `open` can start.
    if cfg!(target_os = "macos") && resolved.is_dir() {
        let out = std::process::Command::new("open").arg("-a").arg(&resolved).args(files).output().map_err(|e| failed(e.to_string()))?;
        return if out.status.success() { Ok(()) } else { Err(failed(String::from_utf8_lossy(&out.stderr).trim().into())) };
    }
    let quiet = std::process::Stdio::null;
    std::process::Command::new(&resolved)
        .args(files)
        .stdin(quiet())
        .stdout(quiet())
        .stderr(quiet())
        .spawn()
        .map(|_| ())
        .map_err(|e| failed(e.to_string()))
}

/// Extracts the executable token from a freedesktop `.desktop` file's `[Desktop Entry]` `Exec=`
/// line, stripping quoting, backslash escapes, `env VAR=VAL` wrappers, and `%f`/`%F`/`%u`/`%U`/
/// `%i`/`%c`/`%k` field-code placeholders.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub fn parse_desktop_exec(desktop_contents: &str) -> Option<String> {
    let mut in_desktop_entry = false;
    let mut seen_any_section = false;
    let mut raw_exec = None;

    for raw_line in desktop_contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            seen_any_section = true;
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if seen_any_section && !in_desktop_entry {
            continue;
        }
        if let Some((key, val)) = line.split_once('=')
            && key.trim() == "Exec"
        {
            raw_exec = Some(val.trim());
            break;
        }
    }

    let exec_val = raw_exec?;
    let tokens = split_desktop_exec_tokens(exec_val);
    let mut iter = tokens.into_iter().filter(|tok| !is_desktop_field_code(tok));
    let first = iter.next()?;
    let prog = if is_env_command(&first) {
        unwrap_env_command(&mut iter)?
    } else {
        first
    };

    if is_disallowed_desktop_wrapper(&prog) {
        return None;
    }

    // Refuse Exec= commands that pass required subcommands, inline code flags, or non-field-code
    // positional arguments (such as `flatpak run org.gimp.GIMP %U` or `sh -c '...' %f`).
    for arg in iter {
        if !arg.starts_with('-') || is_disallowed_wrapper_flag(&arg) {
            return None;
        }
    }

    Some(prog)
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_env_command(tok: &str) -> bool {
    tok == "env" || tok.ends_with("/env")
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn unwrap_env_command(iter: &mut impl Iterator<Item = String>) -> Option<String> {
    while let Some(tok) = iter.next() {
        if tok == "--" {
            return iter.next();
        }
        if is_env_assignment(&tok) {
            continue;
        }
        if tok == "-u" || tok == "-C" || tok == "--unset" || tok == "--chdir" {
            let _ = iter.next()?;
            continue;
        }
        if tok == "-S" || tok == "--split-string" || tok.starts_with("-S") || tok.starts_with("--split-string=") {
            return None;
        }
        if tok.starts_with("--unset=") || tok.starts_with("--chdir=") || matches!(tok.as_str(), "-i" | "--ignore-environment" | "-0" | "--null") {
            continue;
        }
        if tok.starts_with('-') {
            return None;
        }
        return Some(tok);
    }
    None
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_disallowed_desktop_wrapper(exec: &str) -> bool {
    let base = exec.rsplit('/').next().unwrap_or(exec).to_ascii_lowercase();
    if matches!(
        base.as_str(),
        "sh" | "bash" | "dash" | "zsh" | "fish" | "ksh" | "csh" | "tcsh" | "ash" | "pwsh"
            | "perl" | "ruby" | "node" | "nodejs" | "deno" | "bun" | "php" | "lua" | "awk" | "gawk"
            | "flatpak" | "snap" | "env"
    ) {
        return true;
    }
    base == "python"
        || base
            .strip_prefix("python")
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_disallowed_wrapper_flag(arg: &str) -> bool {
    matches!(arg, "-c" | "-e" | "--command" | "--eval" | "-Command" | "-EncodedCommand")
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_env_assignment(tok: &str) -> bool {
    let Some((name, _)) = tok.split_once('=') else {
        return false;
    };
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn is_desktop_field_code(tok: &str) -> bool {
    matches!(
        tok,
        "%f" | "%F" | "%u" | "%U" | "%i" | "%c" | "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m"
    )
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn split_desktop_exec_tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`')
                    {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push('\\');
                    }
                } else {
                    cur.push(c);
                }
            }
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => {
                if c.is_whitespace() {
                    if in_token {
                        out.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                } else if c == '"' || c == '\'' {
                    quote = Some(c);
                    in_token = true;
                } else if c == '\\' {
                    in_token = true;
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                } else {
                    in_token = true;
                    cur.push(c);
                }
            }
        }
    }
    if in_token {
        out.push(cur);
    }
    out
}

#[cfg(all(unix, not(target_os = "macos")))]
fn resolve_executable_on_path(exec: &str) -> PathBuf {
    let candidate = PathBuf::from(exec);
    if candidate.is_absolute() || exec.contains('/') {
        return candidate;
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let full = dir.join(exec);
            if full.is_file() {
                return full;
            }
        }
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Space;

    fn file(name: &str) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: false,
            size: Some(128),
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn folder(name: &str) -> Entry {
        Entry { is_dir: true, size: None, ..file(name) }
    }

    #[test]
    fn validates_local_and_found_files_and_refuses_folders_and_cloud() {
        let local = Location::Local(PathBuf::from("C:/docs"));
        assert_eq!(
            validate_local_files(&local, &[file("a.txt"), file("b.pdf")]),
            Ok(vec![PathBuf::from("C:/docs/a.txt"), PathBuf::from("C:/docs/b.pdf")])
        );

        let found = Location::Found(Box::new(crate::model::Found {
            text: "a".into(),
            within: None,
            place: String::new(),
        }));
        let found_entry = Entry { id: "C:/docs/sub/a.txt".into(), ..file("a.txt") };
        assert_eq!(
            validate_local_files(&found, &[found_entry]),
            Ok(vec![PathBuf::from("C:/docs/sub/a.txt")])
        );

        assert_eq!(validate_local_files(&local, &[]), Err(OpenWithError::EmptySelection));
        assert_eq!(validate_local_files(&local, &[folder("src")]), Err(OpenWithError::IncludesFolder));
        assert_eq!(
            validate_local_files(&local, &[file("a.txt"), folder("src")]),
            Err(OpenWithError::IncludesFolder)
        );

        let drive = Location::drive("user@example.com", Space::MyDrive);
        assert_eq!(validate_local_files(&drive, &[file("a.txt")]), Err(OpenWithError::NonLocalLocation));
        assert_eq!(
            validate_local_files(&Location::Mock(Vec::new()), &[file("a.txt")]),
            Err(OpenWithError::NonLocalLocation)
        );
        assert_eq!(
            validate_local_files(&Location::Computer, &[file("a.txt")]),
            Err(OpenWithError::NonLocalLocation)
        );
        let server = crate::servers::folder(&openexplorer_remote::Server::mega("user@example.com"), vec![]);
        assert_eq!(validate_local_files(&server, &[file("a.txt")]), Err(OpenWithError::NonLocalLocation));
    }

    #[test]
    fn parses_linux_desktop_exec_lines_with_quotes_and_field_codes() {
        let simple = "[Desktop Entry]\nName=Code\nExec=/usr/bin/code --new-window %F\n";
        assert_eq!(parse_desktop_exec(simple).as_deref(), Some("/usr/bin/code"));

        let quoted = "[Desktop Action New]\nExec=/bin/false\n[Desktop Entry]\nExec=\"/opt/My Editor/bin/editor\" %U\n";
        assert_eq!(parse_desktop_exec(quoted).as_deref(), Some("/opt/My Editor/bin/editor"));

        let escaped = "[Desktop Entry]\nExec=/usr/local/bin/my\\ app %f\n";
        assert_eq!(parse_desktop_exec(escaped).as_deref(), Some("/usr/local/bin/my app"));

        let with_env = "[Desktop Entry]\nExec=env WAYLAND_DISPLAY=wayland-1 /usr/bin/gedit %U\n";
        assert_eq!(parse_desktop_exec(with_env).as_deref(), Some("/usr/bin/gedit"));

        let with_env_unset = "[Desktop Entry]\nExec=env -u WAYLAND_DISPLAY -i --unset=FOO /usr/bin/app %f\n";
        assert_eq!(parse_desktop_exec(with_env_unset).as_deref(), Some("/usr/bin/app"));

        let shell_wrapper = "[Desktop Entry]\nExec=sh -c 'cat \"$1\"' _ %f\n";
        assert_eq!(parse_desktop_exec(shell_wrapper), None);

        let python_wrapper = "[Desktop Entry]\nExec=/usr/bin/python3 /opt/tool.py %f\n";
        assert_eq!(parse_desktop_exec(python_wrapper), None);

        let flatpak_wrapper = "[Desktop Entry]\nExec=flatpak run org.gimp.GIMP %U\n";
        assert_eq!(parse_desktop_exec(flatpak_wrapper), None);

        let missing = "[Desktop Entry]\nName=NoExec\nType=Application\n";
        assert_eq!(parse_desktop_exec(missing), None);
    }

    #[test]
    fn app_picker_options_populates_defaults() {
        let opts = app_picker_options();
        assert!(!opts.title.is_empty());
        #[cfg(windows)]
        {
            assert!(!opts.filters.is_empty());
            assert!(opts.filters.iter().all(|(_, exts)| !exts.iter().any(|e| e.eq_ignore_ascii_case("lnk"))));
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if opts.directory.as_deref() == Some(Path::new("/usr/bin")) {
            assert!(opts.filters.is_empty());
        }
    }

    #[test]
    fn headless_runtime_records_open_with_requests() {
        let mut rt = rune::Runtime::new((), |_, _| rune::el().size(20.0, 20.0), (40.0, 40.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let mut res = None;
        rt.update(|_, tx| {
            res = Some(launch_with_app(
                tx,
                PathBuf::from("/usr/bin/code"),
                vec![PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")],
            ));
        });
        assert_eq!(res, Some(Ok(())));
        assert_eq!(
            rt.take_open_with_requests(),
            vec![rune::OpenWithRequest::new(
                "/usr/bin/code",
                ["/tmp/a.txt", "/tmp/b.txt"],
            )]
        );
        assert!(rt.take_open_with_requests().is_empty());
    }
}
