//! Command-line mode modeled on rclone: `version`, `listremotes`, `lsf`, `lsjson`, `lsd`, `ls`,
//! `lsl`, `size`, `about`, `check`, `speedtest`, `mkdir`, `copy`, `copyto`, `move`, `moveto`,
//! `sync`, `deletefile`, `purge` and `help`, operating on the accounts and servers already
//! connected in Open Explorer without opening a window. `settings.json`, `history.json` and
//! `syncs.json` are never written; the cloud crates keep their usual caches.

mod args;
mod list;
mod ops_cmd;
mod resolve;
mod speedtest;
mod sync_cmd;
mod transfer;

#[cfg(test)]
mod s3_tests;
#[cfg(test)]
mod tests;

use std::io::{IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::time::Duration;

use openexplorer_i18n::t;

use crate::State;
use crate::actions::ClipMode;

use args::{Command, ParsedTransfer, help_text, parse_args};
use list::{cmd_about, cmd_listremotes, cmd_ls, cmd_lsd, cmd_lsf, cmd_lsjson, cmd_lsl, cmd_size};
use ops_cmd::{cmd_compress, cmd_delete, cmd_extract, cmd_mkdir, cmd_open_with, cmd_touch};
use speedtest::cmd_speedtest;
use sync_cmd::{SyncOpts, cmd_check, cmd_sync};
use transfer::{TransferOpts, cmd_transfer, cmd_transfer_to};

const EXIT_OK: i32 = 0;
const EXIT_ERR: i32 = 1;
const EXIT_USAGE: i32 = 2;

/// Whether `args` invokes the rclone-style CLI rather than the GUI or another startup mode.
pub fn handles(args: &[String]) -> bool {
    if args.first().is_some_and(|a| crate::uri_scheme::is_uri_arg(a)) {
        return false;
    }
    matches!(
        args.first().map(String::as_str),
        Some(
            "version"
                | "--version"
                | "-V"
                | "listremotes"
                | "lsf"
                | "lsjson"
                | "lsd"
                | "ls"
                | "lsl"
                | "size"
                | "about"
                | "check"
                | "speedtest"
                | "mkdir"
                | "open-with"
                | "touch"
                | "extract"
                | "compress"
                | "copy"
                | "copyto"
                | "move"
                | "moveto"
                | "sync"
                | "deletefile"
                | "purge"
                | "help"
                | "--help"
                | "-h"
        )
    )
}

/// Exit code of a command Ctrl+C stopped, as shells give it.
const EXIT_INTERRUPTED: i32 = 130;

/// Set by Ctrl+C (or the console closing, SIGTERM, SIGHUP) while a copy or a sync can stop
/// cleanly: they are cancelled through Cancelar's own path, which takes a half-copied file
/// away, where ending the process at once would leave it under its real name.
pub(super) static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Whether a copy or a sync is running that stops cleanly on [`INTERRUPTED`]. Otherwise Ctrl+C
/// ends the process at once, as it always did, and so does a second one.
pub(super) static STOPPABLE: AtomicBool = AtomicBool::new(false);

/// What Ctrl+C does now: `true` when a running copy will stop cleanly, `false` to end at once.
fn interrupt() -> bool {
    STOPPABLE.load(Ordering::SeqCst) && !INTERRUPTED.swap(true, Ordering::SeqCst)
}

/// Hears Ctrl+C, the console closing, SIGTERM and SIGHUP (see [`INTERRUPTED`]).
#[cfg(windows)]
fn hear_interrupts() {
    use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler};
    unsafe extern "system" fn heard(event: u32) -> windows_sys::core::BOOL {
        if !matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT) {
            return 0;
        }
        if !interrupt() {
            // At once, as Ctrl+C always ended it: `exit` from this thread can wait on locks the
            // command's own threads hold.
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            // SAFETY: ends this process.
            unsafe { TerminateProcess(GetCurrentProcess(), EXIT_INTERRUPTED as u32) };
        }
        if event == CTRL_CLOSE_EVENT {
            // Windows ends the process when this returns, and gives it five seconds at most.
            std::thread::sleep(Duration::from_millis(4500));
        }
        1
    }
    // SAFETY: a handler with the signature Windows calls, for the whole process.
    unsafe { SetConsoleCtrlHandler(Some(heard), 1) };
}

/// The signal that stopped a copy, raised again at the end so the shell sees the command
/// killed by it (a loop around it stops too), as it would without this handler.
#[cfg(unix)]
static HEARD_SIGNAL: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

#[cfg(unix)]
fn hear_interrupts() {
    extern "C" fn heard(signal: libc::c_int) {
        if interrupt() {
            HEARD_SIGNAL.store(signal, Ordering::SeqCst);
        } else {
            // At once, by the signal's own default action. SAFETY: all three calls are
            // async-signal-safe; the signal is blocked while its handler runs, hence the unblock.
            unsafe {
                libc::signal(signal, libc::SIG_DFL);
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigaddset(&mut set, signal);
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut());
                libc::raise(signal);
                libc::_exit(128 + signal);
            }
        }
    }
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only touches atomics or ends the process. A signal the parent
        // set to be ignored (`nohup`, a background job) stays ignored.
        unsafe {
            if libc::signal(signal, heard as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
}

/// Ends the process by the signal that stopped it, if one did (see [`HEARD_SIGNAL`]).
#[cfg(unix)]
fn raise_heard_signal() {
    let signal = HEARD_SIGNAL.load(Ordering::SeqCst);
    if signal != 0 {
        let _ = std::io::stdout().flush();
        // SAFETY: restores the default action and raises the signal on this thread.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
    }
}

/// Runs the CLI command in `args` and returns its exit code (0 ok, 1 error, 2 usage, 130
/// stopped by Ctrl+C on Windows; on Linux and macOS the process ends by the signal instead).
pub fn run(args: &[String]) -> i32 {
    #[cfg(windows)]
    openexplorer_index::cli::attach_parent_console();

    if !cfg!(test) {
        openexplorer_i18n::set_locale(openexplorer_i18n::system_locale());
        hear_interrupts();
    }
    let code = run_command(args);
    if INTERRUPTED.load(Ordering::SeqCst) {
        let _ = writeln!(std::io::stderr(), "{}", t!("cli.interrupted"));
        #[cfg(unix)]
        raise_heard_signal();
        return EXIT_INTERRUPTED;
    }
    code
}

fn run_command(args: &[String]) -> i32 {
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();

    let cmd = match parse_args(args) {
        Ok(c) => c,
        Err(msg) => {
            let _ = writeln!(err, "{msg}");
            return EXIT_USAGE;
        }
    };

    match cmd {
        Command::Version => {
            let _ = writeln!(out, "openexplorer {}", crate::updater::VERSION);
            return EXIT_OK;
        }
        Command::Help(topic) => {
            let _ = writeln!(out, "{}", help_text(topic));
            return EXIT_OK;
        }
        _ => {}
    }

    let err_tty = err.is_terminal();
    crate::accounts::start();
    let mut s = init_state();
    execute(&mut s, cmd, &mut out, &mut err, err_tty)
}

fn init_state() -> State {
    crate::init_cli()
}

fn transfer_opts(mode: ClipMode, t: &ParsedTransfer, err_tty: bool) -> TransferOpts {
    TransferOpts {
        mode,
        transfers: t.transfers,
        verbose: t.verbose,
        progress: t.progress,
        update: t.update,
        dry_run: t.dry_run,
        json: t.json,
        err_tty,
    }
}

fn execute_inner(s: &mut State, cmd: Command, out: &mut dyn Write, err: &mut dyn Write, err_tty: bool) -> Result<bool, String> {
    match cmd {
        Command::Version => {
            let _ = writeln!(out, "openexplorer {}", crate::updater::VERSION);
            Ok(true)
        }
        Command::Help(topic) => {
            let _ = writeln!(out, "{}", help_text(topic));
            Ok(true)
        }
        Command::ListRemotes { long } => {
            cmd_listremotes(s, long, out);
            Ok(true)
        }
        Command::Lsf { path, filter, recursive, max_depth } => cmd_lsf(s, &path, filter, recursive, max_depth, out, err).map(|()| true),
        Command::LsJson { path, recursive, max_depth } => cmd_lsjson(s, &path, recursive, max_depth, out, err).map(|()| true),
        Command::Lsd { path, recursive, max_depth } => cmd_lsd(s, &path, recursive, max_depth, out, err).map(|()| true),
        Command::Ls { path, max_depth } => cmd_ls(s, &path, max_depth, out, err).map(|()| true),
        Command::Lsl { path, max_depth } => cmd_lsl(s, &path, max_depth, out, err).map(|()| true),
        Command::Size { path, json } => cmd_size(s, &path, json, out, err).map(|()| true),
        Command::About { remote, json } => cmd_about(s, &remote, json, out).map(|()| true),
        Command::Check { source, dest, one_way } => cmd_check(s, &source, &dest, one_way, err).map(|diffs| diffs == 0),
        Command::Speedtest { target, size, files, transfers, json } => cmd_speedtest(s, &target, size, files, transfers, json, out, err),
        Command::Mkdir { path } => cmd_mkdir(s, &path).map(|()| true),
        Command::OpenWith { app, paths } => cmd_open_with(&app, &paths).map(|()| true),
        Command::Touch { paths } => cmd_touch(s, &paths).map(|()| true),
        Command::Extract { archive, dest, here } => cmd_extract(s, &archive, dest.as_deref(), here).map(|()| true),
        Command::Compress { sources, dest } => cmd_compress(s, &sources, &dest).map(|()| true),
        Command::Copy(t) => cmd_transfer(s, &t.source, &t.dest, transfer_opts(ClipMode::Copy, &t, err_tty), out, err).map(|e| e == 0),
        Command::CopyTo(t) => cmd_transfer_to(s, &t.source, &t.dest, transfer_opts(ClipMode::Copy, &t, err_tty), out, err).map(|e| e == 0),
        Command::Move(t) => cmd_transfer(s, &t.source, &t.dest, transfer_opts(ClipMode::Cut, &t, err_tty), out, err).map(|e| e == 0),
        Command::MoveTo(t) => cmd_transfer_to(s, &t.source, &t.dest, transfer_opts(ClipMode::Cut, &t, err_tty), out, err).map(|e| e == 0),
        Command::Sync { source, dest, dry_run, update, permanent, json } => {
            cmd_sync(s, &source, &dest, SyncOpts { dry_run, update, permanent, json }, out, err)
        }
        Command::DeleteFile { path, dry_run, permanent } => cmd_delete(s, &path, false, dry_run, permanent, out).map(|()| true),
        Command::Purge { path, dry_run, permanent } => cmd_delete(s, &path, true, dry_run, permanent, out).map(|()| true),
    }
}

fn execute(s: &mut State, cmd: Command, out: &mut dyn Write, err: &mut dyn Write, err_tty: bool) -> i32 {
    match execute_inner(s, cmd, out, err, err_tty) {
        Ok(true) => EXIT_OK,
        Ok(false) => EXIT_ERR,
        Err(e) => {
            if !e.is_empty() {
                let _ = writeln!(err, "{e}");
            }
            EXIT_ERR
        }
    }
}
