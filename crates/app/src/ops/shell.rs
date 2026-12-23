//! Opening a folder in the system's terminal or file manager, on each system.

use super::*;

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommandSpec {
    pub program: String,
    pub args: Vec<std::ffi::OsString>,
    pub current_dir: Option<PathBuf>,
    pub new_console: bool,
}

/// The program that opens an item as a double click in the system's file manager does.
#[cfg(not(windows))]
pub(super) const OPENER: &str = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };

/// An opener that fails later than this had opened the item: on some desktops `xdg-open` lasts as
/// long as the program it started, and ends with that program's exit code.
#[cfg(not(windows))]
const OPENER_FAILS_WITHIN: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(not(windows))]
type Tell = Box<dyn Fn(String) + Send>;

/// Who hears that an item [`open`] started to open didn't.
#[cfg(not(windows))]
pub(super) static OPEN_FAILED: Mutex<Option<Tell>> = Mutex::new(None);

#[cfg(not(windows))]
pub fn on_open_failed(tell: impl Fn(String) + Send + 'static) {
    *OPEN_FAILED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(tell));
}

/// Waits for `child` on a thread, so it doesn't stay as a zombie, and calls `failed` if it fails
/// soon after it started.
#[cfg(not(windows))]
pub(super) fn watch_opener(mut child: std::process::Child, failed: impl FnOnce() + Send + 'static) {
    let started = Instant::now();
    std::thread::spawn(move || {
        if child.wait().is_ok_and(|status| !status.success()) && started.elapsed() < OPENER_FAILS_WITHIN {
            failed();
        }
    });
}

impl CommandSpec {
    /// Starts the program without waiting for it.
    fn start(&self) -> std::io::Result<()> {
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
        let _child = cmd.spawn()?;
        #[cfg(not(windows))]
        watch_opener(_child, || {});
        Ok(())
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
        match spec.start() {
            Ok(()) => return Ok(()),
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
            .start()
            .map_err(|e| tr!("common.couldnt_open_local_error", local = path.display(), error = e))
    }
    #[cfg(target_os = "macos")]
    {
        macos_reveal_command(path)
            .start()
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
        xdg.start()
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
    let started = CommandSpec {
        program: "explorer.exe".into(),
        args: vec![dir.as_os_str().to_os_string()],
        current_dir: None,
        new_console: false,
    }
    .start();
    #[cfg(not(windows))]
    let started = open(dir);
    started
        .map_err(|e| tr!("common.couldnt_open_local_error", local = dir.display(), error = e))
}
