use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use openexplorer_box::fake::Fake as BoxFake;
use openexplorer_dropbox::fake::Fake as DropboxFake;
use openexplorer_gdrive::store::StoredAccount;
use openexplorer_i18n::{t, tn, tr};
use openexplorer_remote::{Protocol, Server};
use openexplorer_seafile::fake::Fake as SeafileFake;
use openexplorer_telegram::fake::Fake as TelegramFake;

use super::args::{
    Command, DEFAULT_SPEEDTEST_SIZE, Filter, HelpTopic, ParsedTransfer, cli_name_from, err_missing_arg_with,
    err_too_many_args_with, err_unknown_remote_with, help_text_with, parse_args, parse_byte_size,
};
use super::resolve::{
    PathSpec, check_dest_relation, display_item, display_location, entry_from_local_file, find_remote, parse_spec,
    resolve_item, server_place, server_remote_name,
};
use super::speedtest::cleanup_speedtest_remote;
use super::transfer::{ProgressSnap, concurrency_used, format_progress_line};
use super::*;
use crate::actions::{self, Act, Dialog};
use crate::address;
use crate::model::{Entry, Location, Space, format_size_exact};
use crate::servers;
use crate::sync;

fn s_vec(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

pub(super) fn run_on(s: &mut State, args: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = match parse_args(&s_vec(args)) {
        Ok(cmd) => execute(s, cmd, &mut out, &mut err, false),
        Err(msg) => {
            let _ = writeln!(err, "{msg}");
            EXIT_USAGE
        }
    };
    (code, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
}

pub(super) struct TempDir(PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("oe-cli-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn clean_state() -> State {
    let mut s = init_state();
    s.accounts.clear();
    s.servers.list.clear();
    s
}

/// Whether the command line does what a right-click menu action does.
enum Parity {
    /// The commands that do it.
    Cli(&'static [&'static str]),
    /// Why only the window does it, in a few words.
    GuiOnly(&'static str),
}

/// Every right-click menu action ([`Act`]) against the command line as it is. A new `Act`
/// doesn't build until it is answered here: name the commands that do the same (the test
/// below checks each is a real command), or say why the window keeps it to itself. No `_`
/// arm, on purpose.
fn parity(a: Act) -> Parity {
    use Parity::{Cli, GuiOnly};
    match a {
        Act::Open => GuiOnly("opens the file in its app, or the folder in the pane"),
        Act::OpenWith => Cli(&["open-with"]),
        Act::ShowInFolder => GuiOnly("leaves a search's results for the item's folder; the command line doesn't search"),
        Act::Cut => Cli(&["move", "moveto"]),
        Act::Copy => Cli(&["copy", "copyto"]),
        Act::Paste => Cli(&["copy", "copyto", "move", "moveto"]),
        // A file with deletefile, a folder with purge: to the Recycle Bin or the cloud's
        // trash where there is one, for good with --permanent where there isn't.
        Act::Delete => Cli(&["deletefile", "purge"]),
        // moveto to a new name in the same folder renames in place.
        Act::Rename => Cli(&["moveto"]),
        Act::BatchRename => GuiOnly("rules and a preview in a dialog"),
        Act::Compare => GuiOnly("opens visual side-by-side/swipe image comparison or text diff in a dialog; `check` compares folders and hashes on the command line"),
        Act::AddStar | Act::RemoveStar => GuiOnly("Drive's stars have no command"),
        Act::CopyLink => GuiOnly("puts a sharing or public link on the clipboard; no command makes links"),
        Act::Share => GuiOnly("Drive's sharing dialog"),
        Act::ShareFile => GuiOnly("opens the OS native share sheet for local files"),
        Act::RemoveLink => GuiOnly("no command makes or removes links"),
        Act::DeleteEveryVersion => GuiOnly("B2's older versions have no command"),
        Act::UnfinishedUploads => GuiOnly("a dialog of a B2 bucket's unfinished uploads"),
        Act::NewFolder => Cli(&["mkdir"]),
        // Made or found in the window, where its password is asked; the command line then
        // goes through an encrypted folder the app keeps.
        Act::NewEncryptedFolder | Act::OpenAsEncryptedFolder => GuiOnly("asks for the encrypted folder's password in a dialog"),
        Act::DeletedItems => GuiOnly("a dialog of what a Dropbox folder lost, to bring back"),
        Act::Properties => GuiOnly("a dialog of details; size and lsjson print some of them"),
        Act::Restore | Act::EmptyTrash => GuiOnly("the command line has no trash commands"),
        // Shown in a trash, it takes items out of it for good. deletefile and purge do that
        // with --permanent in MEGA's Rubbish Bin only, where every delete is for good;
        // Drive's trash can't be reached by a path (address.rs), and elsewhere they still
        // send to a trash wherever there is one.
        Act::DeletePermanently => Cli(&["deletefile", "purge"]),
        Act::Expand | Act::Collapse => GuiOnly("opens or closes a folder in the tree on screen"),
        // `about` reads any account's space; which tiles Este Computador shows is the screen's.
        Act::ShowInDrives => GuiOnly("picks which accounts Este Computador's Clouds show on screen"),
        Act::NewFile => Cli(&["touch"]),
        Act::ExtractHere | Act::ExtractToFolder => Cli(&["extract"]),
        Act::CompressToZip => Cli(&["compress"]),
        Act::CopyPath => GuiOnly("copies the selected item path to the OS clipboard"),
        Act::PinFolder | Act::UnpinFolder => GuiOnly("pins or unpins a folder in the Quick Access tree"),
        Act::RemoveRecentFile | Act::ClearRecentFiles => GuiOnly("manages recently opened files in the Quick Access tree"),
        Act::OpenInNewTab => GuiOnly("opens a folder in a new tab in the window"),
        Act::OpenInSideColumn => GuiOnly("opens a folder in a side-by-side Miller column in the window"),
        Act::Duplicate => GuiOnly("duplicates in place beside the item; the CLI copies to an explicit destination with `copy`"),
        Act::OpenInTerminal => GuiOnly("launches an OS terminal window in a local folder"),
        Act::RevealInOs => GuiOnly("opens the OS file manager to highlight a local item"),
        Act::SelectAll | Act::InvertSelection => GuiOnly("changes selection in the active file pane"),
        Act::Refresh => GuiOnly("reloads the active pane on screen"),
        Act::NewFromTemplate => GuiOnly("creates a file from an OS-registered desktop template with inline rename; the CLI creates files with `touch` or `copy`"),
        Act::CustomizeMenu => GuiOnly("opens the Options dialog to customize the right-click context menu"),
        Act::HideSection | Act::CustomizeSidebar => GuiOnly("customizes sidebar sections and display options in the window"),
    }
}

/// Each command [`parity`] names is one the command line runs and has help for; each
/// action left to the window says why.
#[test]
fn menu_actions_name_real_commands() {
    for a in Act::ALL {
        match parity(a) {
            Parity::Cli(names) => {
                assert!(!names.is_empty(), "{a:?} names no command");
                for &name in names {
                    assert!(handles(&s_vec(&[name])), "{a:?}: `{name}` isn't a command");
                    let help = parse_args(&s_vec(&["help", name]));
                    assert!(matches!(help, Ok(Command::Help(topic)) if topic != HelpTopic::Main), "{a:?}: `help {name}` gives {help:?}");
                }
            }
            Parity::GuiOnly(why) => assert!(!why.trim().is_empty(), "{a:?} says no reason"),
        }
    }
}

#[test]
fn argument_and_spec_parsing() {
    assert!(handles(&s_vec(&["version"])));
    assert!(handles(&s_vec(&["--version"])));
    assert!(handles(&s_vec(&["-V"])));
    assert!(handles(&s_vec(&["listremotes"])));
    assert!(handles(&s_vec(&["lsf", "."])));
    assert!(handles(&s_vec(&["lsjson", "."])));
    assert!(handles(&s_vec(&["lsd", "."])));
    assert!(handles(&s_vec(&["ls", "."])));
    assert!(handles(&s_vec(&["lsl", "."])));
    assert!(handles(&s_vec(&["size", "."])));
    assert!(handles(&s_vec(&["about", "NAS:"])));
    assert!(handles(&s_vec(&["check", "a", "b"])));
    assert!(handles(&s_vec(&["mkdir", "a"])));
    assert!(handles(&s_vec(&["copy", "a", "b"])));
    assert!(handles(&s_vec(&["copyto", "a", "b"])));
    assert!(handles(&s_vec(&["move", "a", "b"])));
    assert!(handles(&s_vec(&["moveto", "a", "b"])));
    assert!(handles(&s_vec(&["deletefile", "a"])));
    assert!(handles(&s_vec(&["purge", "a"])));
    assert!(handles(&s_vec(&["speedtest", "a"])));
    assert!(handles(&s_vec(&["help"])));
    assert!(!handles(&s_vec(&["rmdir", "a"])));
    assert!(!handles(&s_vec(&["--scene", "stress"])));
    assert!(!handles(&s_vec(&[])));

    assert_eq!(parse_spec(r"C:\Photos\2026"), PathSpec::Local(r"C:\Photos\2026"));
    assert_eq!(parse_spec("C:/Photos"), PathSpec::Local("C:/Photos"));
    assert_eq!(parse_spec("C:"), PathSpec::Local("C:"));
    assert_eq!(parse_spec("./local/dir"), PathSpec::Local("./local/dir"));
    assert_eq!(parse_spec("/tmp/a:b"), PathSpec::Local("/tmp/a:b"));
    assert_eq!(
        parse_spec("gdrive-ana@gmail.com:Photos/2026"),
        PathSpec::Remote { name: "gdrive-ana@gmail.com", path: "Photos/2026" }
    );
    assert_eq!(parse_spec("NAS:"), PathSpec::Remote { name: "NAS", path: "" });
    assert_eq!(
        parse_spec("My Server:docs/file.txt"),
        PathSpec::Remote { name: "My Server", path: "docs/file.txt" }
    );

    assert_eq!(parse_args(&s_vec(&["listremotes", "--long"])), Ok(Command::ListRemotes { long: true }));
    assert_eq!(
        parse_args(&s_vec(&["lsf", "NAS:docs", "--dirs-only"])),
        Ok(Command::Lsf { path: "NAS:docs".into(), filter: Filter::DirsOnly, recursive: false, max_depth: None })
    );
    assert_eq!(
        parse_args(&s_vec(&["lsf", "NAS:docs", "-R", "--max-depth", "2"])),
        Ok(Command::Lsf { path: "NAS:docs".into(), filter: Filter::All, recursive: true, max_depth: Some(2) })
    );
    assert_eq!(
        parse_args(&s_vec(&["lsjson", "NAS:docs", "-R", "--max-depth=3"])),
        Ok(Command::LsJson { path: "NAS:docs".into(), recursive: true, max_depth: Some(3) })
    );
    assert_eq!(
        parse_args(&s_vec(&["lsd", "NAS:docs", "-R"])),
        Ok(Command::Lsd { path: "NAS:docs".into(), recursive: true, max_depth: None })
    );
    assert_eq!(
        parse_args(&s_vec(&["ls", "NAS:docs", "--max-depth", "2"])),
        Ok(Command::Ls { path: "NAS:docs".into(), max_depth: Some(2) })
    );
    assert_eq!(
        parse_args(&s_vec(&["lsl", "NAS:docs", "--max-depth=1"])),
        Ok(Command::Lsl { path: "NAS:docs".into(), max_depth: Some(1) })
    );
    assert_eq!(
        parse_args(&s_vec(&["size", "NAS:docs", "--json"])),
        Ok(Command::Size { path: "NAS:docs".into(), json: true })
    );
    assert_eq!(
        parse_args(&s_vec(&["about", "NAS:", "--json"])),
        Ok(Command::About { remote: "NAS:".into(), json: true })
    );
    assert_eq!(
        parse_args(&s_vec(&["check", "a", "b", "--one-way"])),
        Ok(Command::Check { source: "a".into(), dest: "b".into(), one_way: true })
    );
    assert_eq!(
        parse_args(&s_vec(&["copy", "a", "b", "--transfers", "4", "-v"])),
        Ok(Command::Copy(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: Some(4),
            verbose: true,
            progress: false,
            update: false,
            dry_run: false,
            json: false,
        }))
    );
    assert_eq!(
        parse_args(&s_vec(&["copy", "a", "b", "--transfers=2", "-P", "--json", "-u"])),
        Ok(Command::Copy(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: Some(2),
            verbose: false,
            progress: true,
            update: true,
            dry_run: false,
            json: true,
        }))
    );
    assert_eq!(
        parse_args(&s_vec(&["copy", "--progress", "--update", "a", "b"])),
        Ok(Command::Copy(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: None,
            verbose: false,
            progress: true,
            update: true,
            dry_run: false,
            json: false,
        }))
    );
    assert_eq!(
        parse_args(&s_vec(&["copyto", "a", "b", "-u", "-v"])),
        Ok(Command::CopyTo(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: None,
            verbose: true,
            progress: false,
            update: true,
            dry_run: false,
            json: false,
        }))
    );
    assert_eq!(
        parse_args(&s_vec(&["move", "a", "b", "--transfers", "3", "-v", "-P", "--update", "--json"])),
        Ok(Command::Move(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: Some(3),
            verbose: true,
            progress: true,
            update: true,
            dry_run: false,
            json: true,
        }))
    );
    assert_eq!(
        parse_args(&s_vec(&["moveto", "a", "b", "-u", "--dry-run"])),
        Ok(Command::MoveTo(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: None,
            verbose: false,
            progress: false,
            update: true,
            dry_run: true,
            json: false,
        }))
    );
    assert!(parse_args(&s_vec(&["move", "a", "b", "--json", "--dry-run"])).is_err());
    assert!(parse_args(&s_vec(&["moveto", "a", "b", "--json", "--dry-run"])).is_err());
    assert!(parse_args(&s_vec(&["copy", "a", "b", "--json", "--dry-run"])).is_err());
    assert!(parse_args(&s_vec(&["copyto", "a", "b", "--dry-run"])).is_err());
    assert_eq!(
        parse_args(&s_vec(&["move", "--dry-run", "a", "b"])),
        Ok(Command::Move(ParsedTransfer {
            source: "a".into(),
            dest: "b".into(),
            transfers: None,
            verbose: false,
            progress: false,
            update: false,
            dry_run: true,
            json: false,
        }))
    );
    assert_eq!(
        parse_args(&s_vec(&["deletefile", "a"])),
        Ok(Command::DeleteFile { path: "a".into(), dry_run: false, permanent: false })
    );
    assert_eq!(
        parse_args(&s_vec(&["deletefile", "--dry-run", "--permanent", "a"])),
        Ok(Command::DeleteFile { path: "a".into(), dry_run: true, permanent: true })
    );
    assert_eq!(
        parse_args(&s_vec(&["purge", "a"])),
        Ok(Command::Purge { path: "a".into(), dry_run: false, permanent: false })
    );
    assert_eq!(
        parse_args(&s_vec(&["purge", "a", "--dry-run", "--permanent"])),
        Ok(Command::Purge { path: "a".into(), dry_run: true, permanent: true })
    );
    assert_eq!(
        parse_args(&s_vec(&["speedtest", "NAS:"])),
        Ok(Command::Speedtest {
            target: "NAS:".into(),
            size: DEFAULT_SPEEDTEST_SIZE,
            files: 1,
            transfers: None,
            json: false,
        })
    );
    assert_eq!(
        parse_args(&s_vec(&["speedtest", "NAS:Tmp", "--size", "20M", "--files=4", "--transfers", "3", "--json"])),
        Ok(Command::Speedtest {
            target: "NAS:Tmp".into(),
            size: 20 * 1024 * 1024,
            files: 4,
            transfers: Some(3),
            json: true,
        })
    );
    assert_eq!(parse_byte_size("512K"), Ok(512 * 1024));
    assert_eq!(parse_byte_size("20m"), Ok(20 * 1024 * 1024));
    assert_eq!(parse_byte_size("2G"), Ok(2 * 1024 * 1024 * 1024));
    assert_eq!(parse_byte_size("1024"), Ok(1024));
    assert!(parse_byte_size("0").is_err());
    assert!(parse_byte_size("0M").is_err());
    assert!(parse_byte_size("10T").is_err());
    assert!(parse_byte_size("abc").is_err());
    assert_eq!(parse_args(&s_vec(&["help", "lsd"])), Ok(Command::Help(HelpTopic::Lsd)));
    assert_eq!(parse_args(&s_vec(&["help", "ls"])), Ok(Command::Help(HelpTopic::Ls)));
    assert_eq!(parse_args(&s_vec(&["help", "lsl"])), Ok(Command::Help(HelpTopic::Lsl)));
    assert_eq!(parse_args(&s_vec(&["help", "size"])), Ok(Command::Help(HelpTopic::Size)));
    assert_eq!(parse_args(&s_vec(&["help", "about"])), Ok(Command::Help(HelpTopic::About)));
    assert_eq!(parse_args(&s_vec(&["help", "check"])), Ok(Command::Help(HelpTopic::Check)));
    assert_eq!(parse_args(&s_vec(&["help", "copyto"])), Ok(Command::Help(HelpTopic::CopyTo)));
    assert_eq!(parse_args(&s_vec(&["help", "move"])), Ok(Command::Help(HelpTopic::Move)));
    assert_eq!(parse_args(&s_vec(&["help", "moveto"])), Ok(Command::Help(HelpTopic::MoveTo)));
    assert_eq!(parse_args(&s_vec(&["help", "deletefile"])), Ok(Command::Help(HelpTopic::DeleteFile)));
    assert_eq!(parse_args(&s_vec(&["help", "purge"])), Ok(Command::Help(HelpTopic::Purge)));
    assert_eq!(parse_args(&s_vec(&["help", "speedtest"])), Ok(Command::Help(HelpTopic::Speedtest)));
    assert_eq!(parse_args(&s_vec(&["lsd", "--help"])), Ok(Command::Help(HelpTopic::Lsd)));
    assert_eq!(parse_args(&s_vec(&["ls", "-h"])), Ok(Command::Help(HelpTopic::Ls)));
    assert_eq!(parse_args(&s_vec(&["lsl", "--help"])), Ok(Command::Help(HelpTopic::Lsl)));
    assert_eq!(parse_args(&s_vec(&["size", "-h"])), Ok(Command::Help(HelpTopic::Size)));
    assert_eq!(parse_args(&s_vec(&["about", "--help"])), Ok(Command::Help(HelpTopic::About)));
    assert_eq!(parse_args(&s_vec(&["check", "-h"])), Ok(Command::Help(HelpTopic::Check)));
    assert_eq!(parse_args(&s_vec(&["copyto", "--help"])), Ok(Command::Help(HelpTopic::CopyTo)));
    assert_eq!(parse_args(&s_vec(&["move", "--help"])), Ok(Command::Help(HelpTopic::Move)));
    assert_eq!(parse_args(&s_vec(&["moveto", "-h"])), Ok(Command::Help(HelpTopic::MoveTo)));
    assert_eq!(parse_args(&s_vec(&["deletefile", "-h"])), Ok(Command::Help(HelpTopic::DeleteFile)));
    assert_eq!(parse_args(&s_vec(&["purge", "--help"])), Ok(Command::Help(HelpTopic::Purge)));
    assert_eq!(parse_args(&s_vec(&["speedtest", "-h"])), Ok(Command::Help(HelpTopic::Speedtest)));

    // Usage errors.
    assert!(parse_args(&s_vec(&["lsf", "a", "--dirs-only", "--files-only"])).is_err());
    assert!(parse_args(&s_vec(&["lsf", "a", "--max-depth", "0"])).is_err());
    assert!(parse_args(&s_vec(&["lsf", "a", "--max-depth", "abc"])).is_err());
    assert!(parse_args(&s_vec(&["lsf", "a", "--max-depth"])).is_err());
    assert!(parse_args(&s_vec(&["ls", "a", "-R"])).is_err());
    assert!(parse_args(&s_vec(&["ls"])).is_err());
    assert!(parse_args(&s_vec(&["lsl"])).is_err());
    assert!(parse_args(&s_vec(&["lsd"])).is_err());
    assert!(parse_args(&s_vec(&["size"])).is_err());
    assert!(parse_args(&s_vec(&["size", "a", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["about"])).is_err());
    assert!(parse_args(&s_vec(&["about", "a", "b"])).is_err());
    assert!(parse_args(&s_vec(&["check", "only-one"])).is_err());
    assert!(parse_args(&s_vec(&["check", "a", "b", "c"])).is_err());
    assert!(parse_args(&s_vec(&["check", "a", "b", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["copy", "a", "b", "--transfers", "0"])).is_err());
    assert!(parse_args(&s_vec(&["copy", "a", "b", "--transfers", "99"])).is_err());
    assert!(parse_args(&s_vec(&["copy", "a", "b", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["copy", "a", "b", "--dry-run"])).is_err());
    assert!(parse_args(&s_vec(&["copy", "only-one"])).is_err());
    assert!(parse_args(&s_vec(&["move", "only-one"])).is_err());
    assert!(parse_args(&s_vec(&["move", "a", "b", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["deletefile"])).is_err());
    assert!(parse_args(&s_vec(&["deletefile", "a", "b"])).is_err());
    assert!(parse_args(&s_vec(&["deletefile", "a", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["purge"])).is_err());
    assert!(parse_args(&s_vec(&["purge", "a", "b"])).is_err());
    assert!(parse_args(&s_vec(&["purge", "a", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "b"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "--size", "0"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "--size"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "--files", "0"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "--files"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "--transfers", "0"])).is_err());
    assert!(parse_args(&s_vec(&["speedtest", "a", "--bad-flag"])).is_err());
    assert!(parse_args(&s_vec(&["copyto", "only-one"])).is_err());
    assert!(parse_args(&s_vec(&["moveto", "only-one"])).is_err());
    assert!(parse_args(&s_vec(&["rmdir", "a"])).is_err());
    assert!(parse_args(&s_vec(&["lsjson"])).is_err());
    assert!(parse_args(&s_vec(&["mkdir"])).is_err());
    let ver_err = parse_args(&s_vec(&["--version", "extra"])).unwrap_err();
    assert!(ver_err.contains("openexplorer version --help"), "{ver_err}");
}

#[test]
fn progress_line_formatting_for_sized_unsized_and_zero_byte_cases() {
    // Sized: bytes done/total, %, speed, ETA and elapsed.
    let mib = 1024 * 1024;
    let sized = format_progress_line(&ProgressSnap {
        done_bytes: 50 * mib,
        total_bytes: 200 * mib,
        all_sized: true,
        items_done: 1,
        items_total: 4,
        speed_bps: (10 * mib) as f64,
        elapsed: Duration::from_secs(5),
    });
    assert!(sized.contains("50,00 / 200,00 MB") && sized.contains("(25%)"), "{sized}");
    assert!(sized.contains("10,00 MB/s") && sized.contains("0h 0m 15s") && sized.contains("5.00s"), "{sized}");

    // Unsized with partial total: no fake % and ETA is "-".
    let unsized_partial = format_progress_line(&ProgressSnap {
        done_bytes: 50 * mib,
        total_bytes: 200 * mib,
        all_sized: false,
        items_done: 0,
        items_total: 4,
        speed_bps: (10 * mib) as f64,
        elapsed: Duration::from_secs(5),
    });
    assert!(unsized_partial.contains("50,00 / 200,00 MB") && unsized_partial.contains("(-)"), "{unsized_partial}");
    assert!(unsized_partial.contains("restante -") && !unsized_partial.contains('%'), "{unsized_partial}");

    // Unsized stream with total == 0 and bytes > 0: bytes moved, speed, ETA "-".
    let unsized_stream = format_progress_line(&ProgressSnap {
        done_bytes: 12 * mib,
        total_bytes: 0,
        all_sized: false,
        items_done: 0,
        items_total: 2,
        speed_bps: (4 * mib) as f64,
        elapsed: Duration::from_secs(3),
    });
    assert!(unsized_stream.contains("12,00 MB") && unsized_stream.contains("4,00 MB/s") && unsized_stream.contains("restante -"), "{unsized_stream}");
    assert!(!unsized_stream.contains('%'), "{unsized_stream}");

    // 0-byte / Drive server-side copy: items done / items, no fake %.
    let drive_like = format_progress_line(&ProgressSnap {
        done_bytes: 0,
        total_bytes: 0,
        all_sized: false,
        items_done: 2,
        items_total: 5,
        speed_bps: 0.0,
        elapsed: Duration::from_secs(3),
    });
    assert!(drive_like.contains("2 / 5 itens") && drive_like.contains("3.00s"), "{drive_like}");
    assert!(!drive_like.contains('%'), "{drive_like}");
}

#[test]
fn duplicate_remote_name_is_refused() {
    let mut s = clean_state();
    s.accounts.push(StoredAccount { email: "ana@gmail.com".into(), name: "Ana".into(), client_id: String::new() });
    let sv1 = Server {
        id: "s1".into(),
        name: "NAS".into(),
        protocol: Protocol::Dav,
        brand: None,
        host: "10.0.0.1".into(),
        port: 80,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    let sv2 = Server { id: "s2".into(), host: "10.0.0.2".into(), ..sv1.clone() };
    s.servers.list = vec![sv1, sv2, Server::dropbox("ana@db.test")];

    let (code, out, _) = run_on(&mut s, &["listremotes", "--long"]);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("gdrive-ana@gmail.com:"));
    assert!(out.contains("Google Drive"));
    assert!(out.contains("dropbox-ana@db.test:"));
    assert!(out.contains("Dropbox"));

    let err = find_remote(&s, "NAS").unwrap_err();
    assert!(err.contains("NAS") && err.contains('2'), "unexpected error: {err}");

    let (code, _, stderr) = run_on(&mut s, &["lsf", "NAS:"]);
    assert_eq!(code, EXIT_ERR);
    assert!(stderr.contains("NAS"), "{stderr}");
}

pub(super) fn assert_counts(err: &str, copied: usize, skipped: usize, errors: usize) {
    let expected = tr!("cli.stats_counts", copied, skipped, errors);
    assert!(err.lines().any(|l| l == expected), "expected line {expected:?} in:\n{err}");
}

fn assert_move_counts(err: &str, moved: usize, skipped: usize, kept: usize, errors: usize) {
    let expected = tr!("cli.stats_move_counts", moved, skipped, kept, errors);
    assert!(err.lines().any(|l| l == expected), "expected line {expected:?} in:\n{err}");
}

#[cfg(windows)]
fn mark_hidden(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    assert_ne!(ok, 0, "SetFileAttributesW failed for {}", path.display());
}

#[test]
fn hidden_and_dot_files_are_listed_and_copied() {
    let tmp = TempDir::new("hidden");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join(".env"), b"KEY=1").unwrap();
    std::fs::write(src.join("visible.txt"), b"hello").unwrap();
    let hidden_file = src.join("secret.txt");
    std::fs::write(&hidden_file, b"hidden").unwrap();
    #[cfg(windows)]
    mark_hidden(&hidden_file);

    let mut s = clean_state();

    let (code, out, err) = run_on(&mut s, &["lsf", &src.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.contains(&".env"), "lsf missed .env: {out}");
    assert!(lines.contains(&"secret.txt"), "lsf missed hidden file: {out}");
    assert!(lines.contains(&"visible.txt"), "lsf missed visible file: {out}");

    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join(".env")).unwrap(), b"KEY=1");
    assert_eq!(std::fs::read(dst.join("secret.txt")).unwrap(), b"hidden");
    assert_eq!(std::fs::read(dst.join("visible.txt")).unwrap(), b"hello");
    assert_counts(&err, 3, 0, 0);
}

#[test]
fn new_empty_and_zero_byte_folders_count_as_copied_alongside_conflict() {
    let tmp = TempDir::new("zero-dirs");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(src.join("empty_dir")).unwrap();
    std::fs::create_dir_all(src.join("zero_dir")).unwrap();
    std::fs::write(src.join("zero_dir/z1.txt"), b"").unwrap();
    std::fs::write(src.join("zero_dir/z2.txt"), b"").unwrap();
    std::fs::write(src.join("conflict.txt"), b"incoming").unwrap();

    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("conflict.txt"), b"keep").unwrap();

    let mut s = clean_state();
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join("conflict.txt")).unwrap(), b"keep");
    assert!(dst.join("empty_dir").is_dir());
    assert_eq!(std::fs::read(dst.join("zero_dir/z1.txt")).unwrap(), b"");
    assert_eq!(std::fs::read(dst.join("zero_dir/z2.txt")).unwrap(), b"");
    assert_counts(&err, 2, 1, 0);
}

#[test]
fn local_lsf_lsjson_mkdir_copy_and_skip_on_second_run() {
    let tmp = TempDir::new("local");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    let made = tmp.path().join("nested/created");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("alpha.txt"), b"hello world").unwrap();
    std::fs::write(src.join("sub/beta.bin"), vec![b'B'; 4096]).unwrap();

    let mut s = clean_state();

    // mkdir (creates nested folders, idempotent).
    let (code, _, err) = run_on(&mut s, &["mkdir", &made.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(made.is_dir());
    let (code, _, err) = run_on(&mut s, &["mkdir", &made.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");

    // lsf with filters.
    let (code, out, err) = run_on(&mut s, &["lsf", &src.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.contains(&"sub/") && lines.contains(&"alpha.txt"), "{out}");

    let (code, out, _) = run_on(&mut s, &["lsf", &src.display().to_string(), "--dirs-only"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["sub/"]);

    let (code, out, _) = run_on(&mut s, &["lsf", &src.display().to_string(), "--files-only"]);
    assert_eq!(code, EXIT_OK);
    assert_eq!(out.lines().collect::<Vec<_>>(), vec!["alpha.txt"]);

    // lsjson schema.
    let (code, out, err) = run_on(&mut s, &["lsjson", &src.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    let arr = parsed.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    let alpha = arr.iter().find(|v| v["Name"] == "alpha.txt").unwrap();
    assert_eq!(alpha["Path"], "alpha.txt");
    assert_eq!(alpha["Size"], 11);
    assert_eq!(alpha["IsDir"], false);
    assert!(alpha["ModTime"].as_str().unwrap().ends_with('Z'));
    let sub = arr.iter().find(|v| v["Name"] == "sub").unwrap();
    assert_eq!(sub["Size"], -1);
    assert_eq!(sub["IsDir"], true);

    // First copy: creates missing dst and copies contents.
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join("alpha.txt")).unwrap(), b"hello world");
    assert_eq!(std::fs::read(dst.join("sub/beta.bin")).unwrap(), vec![b'B'; 4096]);
    assert_counts(&err, 2, 0, 0);

    // Second copy into the same folder: skips all existing items and reports it.
    std::fs::write(dst.join("alpha.txt"), b"original").unwrap();
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join("alpha.txt")).unwrap(), b"original", "existing file must stay untouched");
    assert!(err.contains("0 B"), "second copy must move 0 B: {err}");
    assert_counts(&err, 0, 2, 0);

    // Single-file copy into a missing destination folder.
    let single_dst = tmp.path().join("single_dst");
    let (code, _, err) = run_on(&mut s, &["copy", &src.join("alpha.txt").display().to_string(), &single_dst.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(single_dst.join("alpha.txt")).unwrap(), b"hello world");
    assert_counts(&err, 1, 0, 0);
}

#[test]
fn dropbox_fake_upload_list_skip_and_download() {
    let fake = DropboxFake::start();
    let email = "cli-roundtrip@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let server = Server::dropbox(email);
    let mut s = clean_state();
    s.servers.list = vec![server];

    let tmp = TempDir::new("dropbox");
    let src = tmp.path().join("up");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(src.join("nested")).unwrap();
    std::fs::write(src.join("one.txt"), b"dropbox payload").unwrap();
    std::fs::write(src.join("nested/two.txt"), b"second file").unwrap();

    let remote_dir = format!("dropbox-{email}:Backup/Run1");
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote_dir, "--transfers", "2", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("/Backup/Run1/one.txt"));
    assert!(fake.has("/Backup/Run1/nested/two.txt"));
    assert_counts(&err, 2, 0, 0);

    // Listing the uploaded remote folder.
    let (code, out, err) = run_on(&mut s, &["lsf", &remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("one.txt") && out.contains("nested/"), "{out}");

    // Second upload skips existing files.
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains("0 B"), "{err}");
    assert_counts(&err, 0, 2, 0);

    // Download back to a local folder.
    let (code, _, err) = run_on(&mut s, &["copy", &remote_dir, &down.display().to_string(), "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("one.txt")).unwrap(), b"dropbox payload");
    assert_eq!(std::fs::read(down.join("nested/two.txt")).unwrap(), b"second file");
    assert_counts(&err, 2, 0, 0);
}

#[test]
fn telegram_fake_upload_list_skip_and_download() {
    let fake = Arc::new(TelegramFake::new());
    let id = 7101;
    openexplorer_telegram::open::adopt(id, Arc::new(openexplorer_telegram::Account::open(id, "CliTG", Box::new(fake.clone()), None)));
    let server = Server::telegram(id, "CliTG");
    let mut s = clean_state();
    s.servers.list = vec![server];

    let tmp = TempDir::new("telegram");
    let src = tmp.path().join("up");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(src.join("docs")).unwrap();
    std::fs::write(src.join("hello.txt"), b"telegram payload").unwrap();
    std::fs::write(src.join("docs/note.txt"), b"nested telegram").unwrap();

    let remote_dir = "telegram-CliTG:Archive";
    let (code, _, err) = run_on(&mut s, &["mkdir", remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), remote_dir, "--transfers", "2", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_counts(&err, 2, 0, 0);

    let (code, out, err) = run_on(&mut s, &["lsf", remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("hello.txt") && out.contains("docs/"), "{out}");

    // Second upload skips existing files.
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains("0 B"), "{err}");
    assert_counts(&err, 0, 2, 0);

    // Download back to a local folder.
    let (code, _, err) = run_on(&mut s, &["copy", remote_dir, &down.display().to_string(), "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("hello.txt")).unwrap(), b"telegram payload");
    assert_eq!(std::fs::read(down.join("docs/note.txt")).unwrap(), b"nested telegram");
    assert_counts(&err, 2, 0, 0);
}

#[test]
fn seafile_fake_cli_roundtrip_about_delete_and_locked_library() {
    let fake = SeafileFake::start();
    fake.add_repo("repo-enc", "Vault", "rw", Some("secret-pw"), false);
    fake.set_quota(2 * 1024 * 1024 * 1024, 10 * 1024 * 1024 * 1024);

    let key = format!("cli-seafile-{}", std::process::id());
    openexplorer_seafile::account::adopt(&key, Arc::new(fake.account()));
    let server = Server::seafile(&key, &fake.base, "CliSeafile");
    let mut s = clean_state();
    s.servers.list = vec![server];

    // listremotes names the remote seafile-<name>.
    let (code, out, err) = run_on(&mut s, &["listremotes", "--long"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("seafile-CliSeafile") && out.contains("Seafile"), "{out}");

    // about reports finite quota (total / used / free) and unlimited quota (total <= 0).
    let (code, out, err) = run_on(&mut s, &["about", "seafile-CliSeafile:"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(t!("cli.about_total")) && out.contains(t!("cli.about_used")) && out.contains(t!("cli.about_free")), "{out}");

    fake.set_quota(1024 * 1024, -2);
    let (code, out, err) = run_on(&mut s, &["about", "seafile-CliSeafile:"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(t!("cli.about_unlimited")) && out.contains(t!("cli.about_used")), "{out}");

    // lsf at account root lists libraries.
    let (code, out, err) = run_on(&mut s, &["lsf", "seafile-CliSeafile:"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("My Library/") && out.contains("Vault/"), "{out}");

    // mkdir inside a library works; copy uploads and downloads back.
    let remote_dir = "seafile-CliSeafile:My Library/Backup";
    let (code, _, err) = run_on(&mut s, &["mkdir", remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");

    let tmp = TempDir::new("seafile");
    let src = tmp.path().join("up");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("alpha.txt"), b"seafile payload").unwrap();
    std::fs::write(src.join("sub/beta.txt"), b"nested seafile").unwrap();

    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), remote_dir, "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_counts(&err, 2, 0, 0);

    let (code, out, err) = run_on(&mut s, &["ls", remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("alpha.txt") && out.contains("sub/beta.txt"), "{out}");

    let (code, _, err) = run_on(&mut s, &["copy", remote_dir, &down.display().to_string(), "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("alpha.txt")).unwrap(), b"seafile payload");
    assert_eq!(std::fs::read(down.join("sub/beta.txt")).unwrap(), b"nested seafile");

    // deletefile works without --permanent (Seafile moves items to library trash).
    let (code, _, err) = run_on(&mut s, &["deletefile", "seafile-CliSeafile:My Library/Backup/alpha.txt"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, out, err) = run_on(&mut s, &["lsf", remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!out.contains("alpha.txt") && out.contains("sub/"), "{out}");

    // Listing a locked encrypted library fails with the localized locked message and leaves no dialog.
    let (code, _, err) = run_on(&mut s, &["lsf", "seafile-CliSeafile:Vault"]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains(&tr!("seafile.library_is_locked", name = "Vault")), "{err}");
    assert!(s.dialog.is_none());
}

#[test]
fn box_fake_cli_roundtrip_about_copy_move_delete_and_trash() {
    let fake = BoxFake::start();
    fake.set_quota(2 * 1024 * 1024 * 1024, 10 * 1024 * 1024 * 1024);
    let email = format!("cli-box-{}@box.test", std::process::id());
    openexplorer_box::account::adopt(&email, Arc::new(fake.account()));
    let server = Server::box_cloud(&email);
    let mut s = clean_state();
    s.servers.list = vec![server];

    // listremotes names the remote box-<email>.
    let (code, out, err) = run_on(&mut s, &["listremotes", "--long"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(&format!("box-{email}")) && out.contains("Box"), "{out}");

    // about reports finite quota (human & JSON) and unlimited quota (-1).
    let (code, out, err) = run_on(&mut s, &["about", &format!("box-{email}:")]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(t!("cli.about_total")) && out.contains(t!("cli.about_used")) && out.contains(t!("cli.about_free")), "{out}");

    let (code, json_out, err) = run_on(&mut s, &["about", &format!("box-{email}:"), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let qv: serde_json::Value = serde_json::from_str(json_out.trim()).unwrap();
    assert_eq!(qv["total"], 10 * 1024 * 1024 * 1024u64);
    assert_eq!(qv["used"], 2 * 1024 * 1024 * 1024u64);

    fake.set_quota(1024, -1);
    let (code, out, err) = run_on(&mut s, &["about", &format!("box-{email}:")]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(t!("cli.about_unlimited")) && out.contains(t!("cli.about_used")), "{out}");

    // mkdir + copy upload + ls + lsf + download roundtrip.
    let remote_dir = format!("box-{email}:All Files/Backup");
    let (code, _, err) = run_on(&mut s, &["mkdir", &remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");

    let tmp = TempDir::new("box");
    let src = tmp.path().join("up");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("alpha.txt"), b"box payload").unwrap();
    std::fs::write(src.join("sub/beta.txt"), b"nested box").unwrap();

    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote_dir, "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_counts(&err, 2, 0, 0);

    let (code, out, err) = run_on(&mut s, &["ls", &remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("alpha.txt") && out.contains("sub/beta.txt"), "{out}");

    let (code, out, err) = run_on(&mut s, &["lsf", &remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("alpha.txt") && out.contains("sub/"), "{out}");

    let (code, _, err) = run_on(&mut s, &["copy", &remote_dir, &down.display().to_string(), "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("alpha.txt")).unwrap(), b"box payload");
    assert_eq!(std::fs::read(down.join("sub/beta.txt")).unwrap(), b"nested box");

    // copyto & moveto within Box (copyto targets another folder because Backup already contains alpha.txt).
    let remote_dir2 = format!("box-{email}:All Files/Backup2");
    let (code, _, err) = run_on(&mut s, &["mkdir", &remote_dir2]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, _, err) = run_on(&mut s, &["copyto", &format!("{remote_dir}/alpha.txt"), &format!("{remote_dir2}/copy.txt")]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("Backup2/copy.txt"));

    let (code, _, err) = run_on(&mut s, &["moveto", &format!("{remote_dir2}/copy.txt"), &format!("{remote_dir2}/moved.txt")]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!fake.has("Backup2/copy.txt") && fake.has("Backup2/moved.txt"));

    // deletefile moves to Box Trash without --permanent.
    let (code, _, err) = run_on(&mut s, &["deletefile", &format!("{remote_dir2}/moved.txt")]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!fake.has("Backup2/moved.txt"));

    // Inside Box Trash, deletefile requires --permanent.
    let trash_item = format!("box-{email}:{}/moved.txt", openexplorer_box::Area::Trash.label());
    let (code, _, err) = run_on(&mut s, &["deletefile", &trash_item]);
    assert_eq!(code, EXIT_ERR, "expected refusal without --permanent: {err}");
    let (code, _, err) = run_on(&mut s, &["deletefile", &trash_item, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(openexplorer_box::account::cached(&email).unwrap().list_trash().unwrap().is_empty());
}

/// End-to-end CLI test against a local `rclone serve webdav` instance.
/// Run with: `mbx test -p openexplorer -- --ignored cli::tests::webdav_rclone_cli_roundtrip`
#[test]
#[ignore]
fn webdav_rclone_cli_roundtrip() {
    let tmp = TempDir::new("rclone-webdav");
    let served = tmp.path().join("served");
    let src = tmp.path().join("src");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(&served).unwrap();
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("file.bin"), vec![b'X'; 512 * 1024]).unwrap();
    std::fs::write(src.join("sub/info.txt"), b"webdav ok").unwrap();

    let (_guard, server) = serve_webdav_named(&served, 28591, "cli-webdav-test", "LocalDAV");
    let mut s = clean_state();
    s.servers.list = vec![server];

    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), "LocalDAV:Upload", "--transfers", "2", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(served.join("Upload/file.bin").is_file());
    assert_eq!(std::fs::read(served.join("Upload/sub/info.txt")).unwrap(), b"webdav ok");
    assert_counts(&err, 2, 0, 0);

    let (code, out, err) = run_on(&mut s, &["lsjson", "LocalDAV:Upload"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let arr: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(arr.as_array().unwrap().len(), 2);

    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), "LocalDAV:Upload"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains("0 B"), "{err}");
    assert_counts(&err, 0, 2, 0);

    let (code, _, err) = run_on(&mut s, &["copy", "LocalDAV:Upload", &down.display().to_string(), "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("file.bin")).unwrap().len(), 512 * 1024);
    assert_eq!(std::fs::read(down.join("sub/info.txt")).unwrap(), b"webdav ok");
    assert_counts(&err, 2, 0, 0);

    // WebDAV keeps no trash: deletefile and purge must refuse and leave files intact.
    let refused: String = t!("cli.delete_permanent_refused").into();
    let (code, _, err) = run_on(&mut s, &["deletefile", "LocalDAV:Upload/file.bin"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&refused), "{err}");
    assert!(served.join("Upload/file.bin").is_file(), "refused deletefile must not delete file");

    let (code, _, err) = run_on(&mut s, &["purge", "LocalDAV:Upload/sub"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&refused), "{err}");
    assert!(served.join("Upload/sub/info.txt").is_file(), "refused purge must not delete folder");

    // With --permanent, deletefile removes the file on WebDAV.
    let (code, _, err) = run_on(&mut s, &["deletefile", "LocalDAV:Upload/file.bin", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!served.join("Upload/file.bin").exists(), "permanent deletefile must remove file");

    // speedtest round-trip on WebDAV verifies SHA-256 and leaves no oe-speedtest-* folder behind.
    let (code, out, err) = run_on(&mut s, &["speedtest", "LocalDAV:", "--size", "4M", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("speedtest json");
    assert_eq!(v["verified"], true, "{v}");
    assert_eq!(v["upload"]["bytes"], 4 * 1024 * 1024);
    assert_eq!(v["download"]["bytes"], 4 * 1024 * 1024);
    let leftovers: Vec<_> = std::fs::read_dir(&served)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("oe-speedtest-"))
        .collect();
    assert!(leftovers.is_empty(), "speedtest must clean up its remote folder: {leftovers:?}");
}

#[test]
fn move_local_removes_arrived_keeps_skipped_and_dry_run_changes_nothing() {
    let tmp = TempDir::new("move-local");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    let fresh_dst = tmp.path().join("not-created");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("go.txt"), b"move me").unwrap();
    std::fs::write(src.join("keep.txt"), b"incoming").unwrap();
    std::fs::write(src.join("sub/inner.txt"), b"nested").unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("keep.txt"), b"stay").unwrap();

    let mut s = clean_state();

    // --dry-run on a missing dest prints resolved paths/locations and creates/moves nothing.
    let (code, out, err) = run_on(&mut s, &["move", &src.display().to_string(), &fresh_dst.display().to_string(), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let src_canon = address::reach_local(&src).unwrap().loc;
    let expected_go = display_item(&src_canon, &entry_from_local_file(&src.join("go.txt")).unwrap());
    assert!(out.contains(&expected_go), "{out}");
    assert!(out.contains("keep.txt") && out.contains("sub/"), "{out}");
    assert!(out.contains(&fresh_dst.display().to_string()), "{out}");
    assert!(!fresh_dst.exists(), "dry-run must not create destination folder");
    assert!(src.join("go.txt").is_file() && src.join("sub/inner.txt").is_file());

    // Real move: contents move, source folder stays, skipped item stays at source.
    let (code, _, err) = run_on(&mut s, &["move", &src.display().to_string(), &dst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(src.is_dir(), "move moves contents of src; src folder itself stays");
    assert!(!src.join("go.txt").exists(), "moved file must leave source");
    assert!(!src.join("sub").exists(), "moved folder must leave source");
    assert_eq!(std::fs::read(src.join("keep.txt")).unwrap(), b"incoming", "skipped file must stay at source");
    assert_eq!(std::fs::read(dst.join("go.txt")).unwrap(), b"move me");
    assert_eq!(std::fs::read(dst.join("sub/inner.txt")).unwrap(), b"nested");
    assert_eq!(std::fs::read(dst.join("keep.txt")).unwrap(), b"stay");
    assert_move_counts(&err, 2, 1, 1, 0);

    // Merged folder with a skipped child: msrc{a.txt, b.txt, sub/s1.txt, sub/s2.txt} -> mdst{b.txt, sub/s2.txt}.
    // `sub` still holds s2.txt at source, so it must be reported "partly moved", counted in
    // "kept at source", and NOT counted in "moved".
    let msrc = tmp.path().join("msrc");
    let mdst = tmp.path().join("mdst");
    std::fs::create_dir_all(msrc.join("sub")).unwrap();
    std::fs::create_dir_all(mdst.join("sub")).unwrap();
    std::fs::write(msrc.join("a.txt"), b"aaaa").unwrap();
    std::fs::write(msrc.join("b.txt"), b"src-b").unwrap();
    std::fs::write(msrc.join("sub/s1.txt"), b"1111").unwrap();
    std::fs::write(msrc.join("sub/s2.txt"), b"src-s2").unwrap();
    std::fs::write(mdst.join("b.txt"), b"dst-b").unwrap();
    std::fs::write(mdst.join("sub/s2.txt"), b"dst-s2").unwrap();

    let (code, _, err) = run_on(&mut s, &["move", &msrc.display().to_string(), &mdst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!msrc.join("a.txt").exists());
    assert_eq!(std::fs::read(mdst.join("a.txt")).unwrap(), b"aaaa");
    assert_eq!(std::fs::read(msrc.join("b.txt")).unwrap(), b"src-b");
    assert_eq!(std::fs::read(mdst.join("b.txt")).unwrap(), b"dst-b");
    assert!(!msrc.join("sub/s1.txt").exists());
    assert_eq!(std::fs::read(mdst.join("sub/s1.txt")).unwrap(), b"1111");
    assert_eq!(std::fs::read(msrc.join("sub/s2.txt")).unwrap(), b"src-s2");
    assert_eq!(std::fs::read(mdst.join("sub/s2.txt")).unwrap(), b"dst-s2");

    let partly_line = tr!("cli.item_partly_moved", name = "sub");
    assert!(err.lines().any(|l| l == partly_line), "expected {partly_line:?} in:\n{err}");
    assert_move_counts(&err, 1, 1, 2, 0);

    // A merged folder whose every child was skipped moved nothing: a skip, not a partial move.
    let asrc = tmp.path().join("asrc");
    let adst = tmp.path().join("adst");
    std::fs::create_dir_all(asrc.join("sub")).unwrap();
    std::fs::create_dir_all(adst.join("sub")).unwrap();
    std::fs::write(asrc.join("sub/s.txt"), b"src-s").unwrap();
    std::fs::write(adst.join("sub/s.txt"), b"dst-s").unwrap();
    let (code, _, err) = run_on(&mut s, &["move", &asrc.display().to_string(), &adst.display().to_string(), "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(asrc.join("sub/s.txt")).unwrap(), b"src-s");
    let skipped_line = tr!("cli.item_skipped", name = "sub");
    assert!(err.lines().any(|l| l == skipped_line), "expected {skipped_line:?} in:\n{err}");
    assert_move_counts(&err, 0, 1, 1, 0);
}

#[test]
fn move_refuses_dest_inside_source_up_front() {
    let tmp = TempDir::new("dest-inside-src");
    let a = tmp.path().join("a");
    let sub = a.join("sub");
    let fresh_sub = a.join("newsub").join("deep");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(a.join("file.txt"), b"hello").unwrap();

    let mut s = clean_state();
    let inside_err: String = t!("cli.dest_inside_source").into();

    // Existing subfolder: refused in --dry-run and real run, nothing moved.
    for args in [
        &["move", &a.display().to_string(), &sub.display().to_string(), "--dry-run"][..],
        &["move", &a.display().to_string(), &sub.display().to_string()][..],
    ] {
        let (code, _, err) = run_on(&mut s, args);
        assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
        assert!(err.contains(&inside_err), "{args:?}: {err}");
        assert!(a.join("file.txt").is_file(), "source file must remain untouched");
    }

    // Non-existent nested subfolder: refused up front without creating it.
    let (code, _, err) = run_on(&mut s, &["move", &a.display().to_string(), &fresh_sub.display().to_string()]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&inside_err), "{err}");
    assert!(!a.join("newsub").exists(), "refused move must not create destination folder");

    // Moving a single file into a subfolder of its parent IS allowed.
    let (code, _, err) = run_on(&mut s, &["move", &a.join("file.txt").display().to_string(), &sub.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!a.join("file.txt").exists());
    assert_eq!(std::fs::read(sub.join("file.txt")).unwrap(), b"hello");

    // Remote same server: dest segments starting with src segments are refused.
    let fake = DropboxFake::start();
    let email = "cli-inside@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    s.servers.list = vec![Server::dropbox(email)];
    let seed = tmp.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::write(seed.join("x.txt"), b"x").unwrap();
    let area = format!("dropbox-{email}:Area");
    let area_sub = format!("dropbox-{email}:Area/sub");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &area]);
    assert_eq!(code, EXIT_OK, "{err}");

    for args in [&["move", &area, &area_sub, "--dry-run"][..], &["move", &area, &area_sub][..]] {
        let (code, _, err) = run_on(&mut s, args);
        assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
        assert!(err.contains(&inside_err), "{args:?}: {err}");
        assert!(fake.has("/Area/x.txt"));
    }

    // Drive: same email + space and dest path IDs starting with src path IDs are refused.
    let drive_src = Location::Drive {
        email: "a@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("id1".into(), "Photos".into())],
    };
    let drive_sub = Location::Drive {
        email: "a@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("id1".into(), "Photos".into()), ("id2".into(), "2026".into())],
    };
    let drive_sibling = Location::Drive {
        email: "a@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("id9".into(), "Other".into())],
    };
    let drive_other_acct = Location::Drive {
        email: "b@gmail.com".into(),
        space: Space::MyDrive,
        path: vec![("id1".into(), "Photos".into()), ("id2".into(), "2026".into())],
    };
    assert_eq!(check_dest_relation(&drive_src, true, &drive_sub).unwrap_err(), inside_err);
    assert!(check_dest_relation(&drive_src, false, &drive_sub).is_ok());
    assert!(check_dest_relation(&drive_src, true, &drive_sibling).is_ok());
    assert!(check_dest_relation(&drive_src, true, &drive_other_acct).is_ok());
}

#[test]
fn move_upload_and_download_on_dropbox_fake() {
    let fake = DropboxFake::start();
    let email = "cli-move@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let mut s = clean_state();
    s.servers.list = vec![Server::dropbox(email)];

    let tmp = TempDir::new("move-dropbox");
    let seed = tmp.path().join("seed");
    let up = tmp.path().join("up");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::create_dir_all(&up).unwrap();
    std::fs::create_dir_all(&down).unwrap();

    // Pre-populate Dropbox with one conflicting file for upload and two files for download.
    std::fs::write(seed.join("stay-local.txt"), b"remote original").unwrap();
    let remote_box = format!("dropbox-{email}:Box");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &remote_box]);
    assert_eq!(code, EXIT_OK, "{err}");

    std::fs::write(up.join("oe-cli3-test-move-up.txt"), b"move upload ok").unwrap();
    std::fs::write(up.join("stay-local.txt"), b"local duplicate").unwrap();

    // Move upload: arrived file leaves local (to Recycle Bin); skipped file stays at local.
    let (code, _, err) = run_on(&mut s, &["move", &up.display().to_string(), &remote_box, "--transfers", "2", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("/Box/oe-cli3-test-move-up.txt"));
    assert!(!up.join("oe-cli3-test-move-up.txt").exists(), "moved upload must leave local source");
    assert_eq!(std::fs::read(up.join("stay-local.txt")).unwrap(), b"local duplicate", "skipped upload must stay at local");
    assert_move_counts(&err, 1, 1, 1, 0);

    // Move download: arrived file leaves Dropbox; skipped file stays on Dropbox and locally.
    std::fs::write(down.join("stay-local.txt"), b"keep local").unwrap();
    let (code, _, err) = run_on(&mut s, &["move", &remote_box, &down.display().to_string(), "--transfers", "2", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("oe-cli3-test-move-up.txt")).unwrap(), b"move upload ok");
    assert_eq!(std::fs::read(down.join("stay-local.txt")).unwrap(), b"keep local");
    assert!(!fake.has("/Box/oe-cli3-test-move-up.txt"), "moved download must be deleted from Dropbox");
    assert!(fake.has("/Box/stay-local.txt"), "skipped download must stay on Dropbox");
    assert_move_counts(&err, 1, 1, 1, 0);
}

#[test]
fn deletefile_and_purge_on_dropbox_fake_and_dry_run() {
    let fake = DropboxFake::start();
    let email = "cli-del@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let mut s = clean_state();
    s.servers.list = vec![Server::dropbox(email)];

    let tmp = TempDir::new("del-dropbox");
    let seed = tmp.path().join("seed");
    std::fs::create_dir_all(seed.join("folder")).unwrap();
    std::fs::write(seed.join("solo.txt"), b"bye").unwrap();
    std::fs::write(seed.join("folder/inside.txt"), b"nested").unwrap();

    let root = format!("dropbox-{email}:Area");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &root]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("/Area/solo.txt") && fake.has("/Area/folder/inside.txt"));

    let file_spec = format!("dropbox-{email}:Area/solo.txt");
    let dir_spec = format!("dropbox-{email}:Area/folder");

    // Dry-run deletefile prints resolved remote path and leaves file untouched.
    let (code, out, err) = run_on(&mut s, &["deletefile", &file_spec, "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(&file_spec), "{out}");
    assert!(fake.has("/Area/solo.txt"));

    // Real deletefile removes file and proves via relist.
    let (code, _, err) = run_on(&mut s, &["deletefile", &file_spec]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!fake.has("/Area/solo.txt"));
    let (code, out, err) = run_on(&mut s, &["lsf", &root]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!out.contains("solo.txt") && out.contains("folder/"), "{out}");

    // Dry-run purge prints resolved remote path and leaves folder untouched.
    let (code, out, err) = run_on(&mut s, &["purge", &dir_spec, "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(&dir_spec), "{out}");
    assert!(fake.has("/Area/folder/inside.txt"));

    // Real purge removes folder and its contents and proves via relist.
    let (code, _, err) = run_on(&mut s, &["purge", &dir_spec]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!fake.has("/Area/folder/inside.txt"));
    let (code, out, err) = run_on(&mut s, &["lsf", &root]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.trim().is_empty(), "expected empty Area after purge, got:\n{out}");
}

#[test]
fn delete_refuses_permanent_places_roots_and_type_mismatches() {
    let tg_fake = Arc::new(TelegramFake::new());
    let tg_id = 7102;
    openexplorer_telegram::open::adopt(
        tg_id,
        Arc::new(openexplorer_telegram::Account::open(tg_id, "CliTGDel", Box::new(tg_fake.clone()), None)),
    );
    let db_fake = DropboxFake::start();
    let db_email = "cli-refuse@cli.teste";
    openexplorer_dropbox::account::adopt(db_email, Arc::new(db_fake.account()));

    let mut s = clean_state();
    s.servers.list = vec![Server::telegram(tg_id, "CliTGDel"), Server::dropbox(db_email)];

    let tmp = TempDir::new("del-refuse");
    let seed = tmp.path().join("seed");
    std::fs::create_dir_all(seed.join("sub")).unwrap();
    std::fs::write(seed.join("file.txt"), b"keep").unwrap();
    std::fs::write(seed.join("sub/child.txt"), b"keep2").unwrap();

    let (code, _, err) = run_on(&mut s, &["mkdir", "telegram-CliTGDel:Area"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), "telegram-CliTGDel:Area"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let db_area = format!("dropbox-{db_email}:Area");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &db_area]);
    assert_eq!(code, EXIT_OK, "{err}");

    let refused: String = t!("cli.delete_permanent_refused").into();

    // Permanent remote (Telegram): deletefile, dry-run, and purge all refuse and leave items intact.
    for args in [
        &["deletefile", "telegram-CliTGDel:Area/file.txt"][..],
        &["deletefile", "telegram-CliTGDel:Area/file.txt", "--dry-run"][..],
        &["purge", "telegram-CliTGDel:Area/sub"][..],
    ] {
        let (code, _, err) = run_on(&mut s, args);
        assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
        assert!(err.contains(&refused), "{args:?}: {err}");
    }
    let (code, out, err) = run_on(&mut s, &["lsf", "telegram-CliTGDel:Area"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("file.txt") && out.contains("sub/"), "{out}");

    // Local with skip_recycle_bin = true: permanent delete is refused.
    s.settings.skip_recycle_bin = true;
    let local_file = seed.join("file.txt").display().to_string();
    let local_dir = seed.join("sub").display().to_string();
    let (code, _, err) = run_on(&mut s, &["deletefile", &local_file]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&refused), "{err}");
    assert!(seed.join("file.txt").is_file());
    let (code, _, err) = run_on(&mut s, &["purge", &local_dir]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&refused), "{err}");
    assert!(seed.join("sub/child.txt").is_file());

    // Local dry-run with Recycle Bin enabled reports Recycle Bin and leaves items intact.
    s.settings.skip_recycle_bin = false;
    let (code, out, err) = run_on(&mut s, &["deletefile", &local_file, "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("file.txt"), "{out}");
    assert!(seed.join("file.txt").is_file());
    let (code, out, err) = run_on(&mut s, &["purge", &local_dir, "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("sub"), "{out}");
    assert!(seed.join("sub/child.txt").is_file());

    // Roots refused.
    let local_root = if cfg!(windows) { r"C:\" } else { "/" };
    let (code, _, err) = run_on(&mut s, &["purge", local_root, "--dry-run"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(local_root), "{err}");

    let db_root = format!("dropbox-{db_email}:");
    let (code, _, err) = run_on(&mut s, &["purge", &db_root]);
    assert_eq!(code, EXIT_ERR, "{err}");
    let (code, _, err) = run_on(&mut s, &["deletefile", &db_root]);
    assert_eq!(code, EXIT_ERR, "{err}");

    // File vs folder type mismatches refused (local and remote).
    let (code, _, err) = run_on(&mut s, &["deletefile", &local_dir]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(seed.join("sub/child.txt").is_file());

    let (code, _, err) = run_on(&mut s, &["purge", &local_file]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(seed.join("file.txt").is_file());

    let (code, _, err) = run_on(&mut s, &["deletefile", &format!("dropbox-{db_email}:Area/sub")]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(db_fake.has("/Area/sub/child.txt"));

    let (code, _, err) = run_on(&mut s, &["purge", &format!("dropbox-{db_email}:Area/file.txt")]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(db_fake.has("/Area/file.txt"));
}

/// Creates a directory link (junction on Windows, symlink on Unix) from `link` to `target`.
/// Returns `false` if the OS refuses link creation so the test skips only that assertion.
fn try_dir_link(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &link.display().to_string(), &target.display().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|st| st.success())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (link, target);
        false
    }
}

/// Creates a file symlink from `link` to `target`. Returns `false` if the OS refuses symlink
/// creation (e.g. Windows without Developer Mode or elevation).
fn try_file_link(link: &Path, target: &Path) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", &link.display().to_string(), &target.display().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|st| st.success())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (link, target);
        false
    }
}

#[test]
fn recursive_listings_depth_hidden_and_links_not_followed() {
    let tmp = TempDir::new("rec-local");
    let root = tmp.path().join("tree");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(root.join("sub/deep")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(root.join("top.txt"), b"12345").unwrap();
    std::fs::write(root.join(".env"), b"K=1").unwrap();
    let hidden = root.join("hidden.txt");
    std::fs::write(&hidden, b"hi").unwrap();
    #[cfg(windows)]
    mark_hidden(&hidden);
    std::fs::write(root.join("sub/mid.txt"), b"0123456789").unwrap();
    std::fs::write(root.join("sub/deep/leaf.txt"), b"abcd").unwrap();
    std::fs::write(outside.join("outside_secret.txt"), b"should-not-appear").unwrap();

    let dir_linked = try_dir_link(&root.join("linkdir"), &outside);
    let file_linked = try_file_link(&root.join("linkfile.txt"), &outside.join("outside_secret.txt"));

    let mut s = clean_state();
    let root_str = root.display().to_string();

    // Depth 1 lsf: links (junction and file symlink) are absent, with stderr notices.
    let (code, out, err) = run_on(&mut s, &["lsf", &root_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines, vec![".env", "hidden.txt", "sub/", "top.txt"], "{out}");
    if dir_linked {
        assert!(!lines.iter().any(|l| l.contains("linkdir")), "junction must be skipped at depth 1: {out}");
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkdir")), "{err}");
    }
    if file_linked {
        assert!(!lines.iter().any(|l| l.contains("linkfile.txt")), "file symlink must be skipped at depth 1: {out}");
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkfile.txt")), "{err}");
    }

    // lsf -R: level-by-level (depth, path) ordering; hidden/dot included; links absent + noticed.
    let (code, out, err) = run_on(&mut s, &["lsf", &root_str, "-R"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        vec![".env", "hidden.txt", "sub/", "top.txt", "sub/deep/", "sub/mid.txt", "sub/deep/leaf.txt"],
        "{out}"
    );
    if dir_linked {
        assert!(!out.contains("linkdir") && !out.contains("outside_secret.txt"), "{out}");
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkdir")), "{err}");
    }
    if file_linked {
        assert!(!out.contains("linkfile.txt"), "{out}");
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkfile.txt")), "{err}");
    }

    // lsf -R --max-depth 2: excludes depth 3 (`sub/deep/leaf.txt`), still level by level.
    let (code, out, err) = run_on(&mut s, &["lsf", &root_str, "-R", "--max-depth", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines, vec![".env", "hidden.txt", "sub/", "top.txt", "sub/deep/", "sub/mid.txt"], "{out}");

    // lsf --max-depth 1: depth 1 only.
    let (code, out, err) = run_on(&mut s, &["lsf", &root_str, "--max-depth=1"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(out.lines().collect::<Vec<_>>(), vec![".env", "hidden.txt", "sub/", "top.txt"], "{out}");

    // lsjson -R --max-depth 2: level-by-level order, Path is relative with `/`, Name is last segment.
    let (code, out, err) = run_on(&mut s, &["lsjson", &root_str, "-R", "--max-depth", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let arr: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
    let paths: Vec<&str> = arr.iter().map(|v| v["Path"].as_str().unwrap()).collect();
    assert_eq!(paths, vec![".env", "hidden.txt", "sub", "top.txt", "sub/deep", "sub/mid.txt"]);
    let mid = arr.iter().find(|v| v["Path"] == "sub/mid.txt").expect("sub/mid.txt in lsjson");
    assert_eq!(mid["Name"], "mid.txt");
    assert_eq!(mid["Size"], 10);
    assert_eq!(mid["IsDir"], false);

    // lsd depth 1 vs -R: local dirs show 0 in column 1, links skipped, level-by-level order.
    let (code, out, err) = run_on(&mut s, &["lsd", &root_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    let d_lines: Vec<&str> = out.lines().collect();
    assert_eq!(d_lines.len(), 1, "{out}");
    assert!(d_lines[0].starts_with("           0 ") && d_lines[0].ends_with("        -1 sub"), "{out}");

    let (code, out, err) = run_on(&mut s, &["lsd", &root_str, "-R"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let d_lines: Vec<&str> = out.lines().collect();
    assert_eq!(d_lines.len(), 2, "{out}");
    assert!(d_lines[0].starts_with("           0 ") && d_lines[0].ends_with("        -1 sub"), "{out}");
    assert!(d_lines[1].starts_with("           0 ") && d_lines[1].ends_with("        -1 sub/deep"), "{out}");

    // ls: recursive by default, files only, width-9 right-aligned size, level-by-level, no links.
    let (code, out, err) = run_on(&mut s, &["ls", &root_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        vec![
            "        3 .env",
            "        2 hidden.txt",
            "        5 top.txt",
            "       10 sub/mid.txt",
            "        4 sub/deep/leaf.txt",
        ],
        "{out}"
    );

    let (code, out, err) = run_on(&mut s, &["ls", &root_str, "--max-depth", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("sub/mid.txt") && !out.contains("sub/deep/leaf.txt"), "{out}");

    // lsl: recursive files only, level-by-level, size + nanosecond timestamp + path.
    let (code, out, err) = run_on(&mut s, &["lsl", &root_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lsl_paths: Vec<&str> = out.lines().map(|l| l.split_whitespace().last().unwrap()).collect();
    assert_eq!(lsl_paths, vec![".env", "hidden.txt", "top.txt", "sub/mid.txt", "sub/deep/leaf.txt"]);
    let mid_line = out.lines().find(|l| l.ends_with(" sub/mid.txt")).expect("sub/mid.txt in lsl");
    assert!(mid_line.starts_with("       10 "), "{mid_line}");
    let parts: Vec<&str> = mid_line.split_whitespace().collect();
    assert_eq!(parts.len(), 4, "{mid_line}");
    assert_eq!(parts[0], "10");
    assert_eq!(parts[1].len(), 10, "date YYYY-MM-DD: {mid_line}");
    assert_eq!(parts[2].len(), 18, "time HH:MM:SS.NNNNNNNNN: {mid_line}");
    assert_eq!(parts[3], "sub/mid.txt");

    // size & size --json: 5 files totaling 5 + 3 + 2 + 10 + 4 = 24 bytes (excluding links & targets).
    let (code, out, err) = run_on(&mut s, &["size", &root_str, "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let sz: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sz["count"], 5);
    assert_eq!(sz["bytes"], 24);
    if dir_linked {
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "linkdir")), "{err}");
    }

    let (code, out, err) = run_on(&mut s, &["size", &root_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("5") && out.contains("24"), "{out}");
}

#[test]
fn recursive_listings_on_dropbox_fake() {
    let fake = DropboxFake::start();
    let email = "cli-rec@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let mut s = clean_state();
    s.servers.list = vec![Server::dropbox(email)];

    let tmp = TempDir::new("rec-dropbox");
    let src = tmp.path().join("src");
    std::fs::create_dir_all(src.join("a/b")).unwrap();
    std::fs::write(src.join("root.txt"), b"hello").unwrap();
    std::fs::write(src.join("a/mid.txt"), b"world!!").unwrap();
    std::fs::write(src.join("a/b/deep.txt"), b"xyz").unwrap();

    let remote = format!("dropbox-{email}:Tree");
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &remote]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, out, err) = run_on(&mut s, &["lsf", &remote, "-R"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines, vec!["a/", "root.txt", "a/b/", "a/mid.txt", "a/b/deep.txt"], "{out}");

    let (code, out, err) = run_on(&mut s, &["lsd", &remote, "-R"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let d_lines: Vec<&str> = out.lines().collect();
    assert_eq!(d_lines.len(), 2, "{out}");
    assert!(d_lines[0].starts_with("          -1 ") && d_lines[0].ends_with("        -1 a"), "{out}");
    assert!(d_lines[1].starts_with("          -1 ") && d_lines[1].ends_with("        -1 a/b"), "{out}");

    let (code, out, err) = run_on(&mut s, &["lsf", &remote, "-R", "--max-depth", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("a/mid.txt") && out.contains("a/b/") && !out.contains("a/b/deep.txt"), "{out}");

    let (code, out, err) = run_on(&mut s, &["lsjson", &remote, "-R"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let arr: Vec<serde_json::Value> = serde_json::from_str(&out).unwrap();
    let deep = arr.iter().find(|v| v["Path"] == "a/b/deep.txt").unwrap();
    assert_eq!(deep["Name"], "deep.txt");
    assert_eq!(deep["Size"], 3);

    let (code, out, err) = run_on(&mut s, &["ls", &remote]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("        5 root.txt") && out.contains("        7 a/mid.txt") && out.contains("        3 a/b/deep.txt"), "{out}");

    let (code, out, err) = run_on(&mut s, &["size", &remote, "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let sz: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(sz["count"], 3);
    assert_eq!(sz["bytes"], 15);
}

#[test]
fn check_classifies_by_existence_and_size_and_supports_one_way() {
    let tmp = TempDir::new("check");
    let left = tmp.path().join("left");
    let right = tmp.path().join("right");
    std::fs::create_dir_all(left.join("sub")).unwrap();
    std::fs::create_dir_all(right.join("sub")).unwrap();
    std::fs::write(left.join("same.txt"), b"12345").unwrap();
    std::fs::write(right.join("same.txt"), b"12345").unwrap();
    std::fs::write(left.join("sub/nested.txt"), b"abc").unwrap();
    std::fs::write(right.join("sub/nested.txt"), b"abc").unwrap();

    // Give `right/same.txt` a much older mtime so Sync's modtime logic would plan a copy,
    // proving `check` classifies by existence and file size, not `row.action`.
    let older = SystemTime::now() - Duration::from_secs(3600);
    let f = std::fs::File::options().write(true).open(right.join("same.txt")).unwrap();
    let _ = f.set_modified(older);

    let mut s = clean_state();
    let l_str = left.display().to_string();
    let r_str = right.display().to_string();

    // Identical trees -> exit 0.
    let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains(&tn!("cli.check_differences", 0)), "{err}");
    assert!(err.contains(&tn!("cli.check_matching", 2)), "{err}");

    // Extra file on destination only -> exit 1 normally, exit 0 with --one-way.
    std::fs::write(right.join("extra.txt"), b"only-right").unwrap();
    let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains("extra.txt"), "{err}");
    assert!(err.contains(&tn!("cli.check_differences", 1)), "{err}");

    let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str, "--one-way"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!err.contains("extra.txt"), "{err}");
    assert!(err.contains(&tn!("cli.check_differences", 0)), "{err}");

    // Missing on dest + size differs + extra on dest -> 3 diffs normally, 2 with --one-way.
    std::fs::write(left.join("only_left.txt"), b"missing-dst").unwrap();
    std::fs::write(right.join("sub/nested.txt"), b"longer-bytes").unwrap();

    let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains("only_left.txt") && err.contains("extra.txt") && err.contains("sub/nested.txt"), "{err}");
    assert!(err.contains(&tn!("cli.check_differences", 3)), "{err}");
    assert!(err.contains(&tn!("cli.check_matching", 1)), "{err}");

    let (code, _, err) = run_on(&mut s, &["check", &l_str, &r_str, "--one-way"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains("only_left.txt") && err.contains("sub/nested.txt") && !err.contains("extra.txt"), "{err}");
    assert!(err.contains(&tn!("cli.check_differences", 2)), "{err}");

    // Overlapping folders refused by Sync's overlap guard.
    let (code, _, err) = run_on(&mut s, &["check", &l_str, &left.join("sub").display().to_string()]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(!err.is_empty());
}

#[test]
fn about_returns_quota_on_dropbox_fake_and_refuses_unsupported() {
    let fake = DropboxFake::start();
    let email = "cli-about@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let webdav = Server {
        id: "about-dav".into(),
        name: "LocalDAV".into(),
        protocol: Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port: 8080,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    let mut s = clean_state();
    s.servers.list = vec![Server::dropbox(email), webdav, Server::telegram(7199, "CliTGAbout")];

    let tmp = TempDir::new("about");
    let seed = tmp.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::write(seed.join("payload.bin"), vec![b'A'; 1234]).unwrap();

    let remote_root = format!("dropbox-{email}:");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &format!("{remote_root}Data")]);
    assert_eq!(code, EXIT_OK, "{err}");

    // Human output on Dropbox fake.
    let (code, out, err) = run_on(&mut s, &["about", &remote_root]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(t!("cli.about_total")) && out.contains(t!("cli.about_used")) && out.contains(t!("cli.about_free")), "{out}");
    assert!(!out.contains(t!("cli.about_trashed")), "Dropbox has no trash quota figure: {out}");

    // JSON output on Dropbox fake.
    let (code, out, err) = run_on(&mut s, &["about", &remote_root, "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let q: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(q["total"], 2u64 << 30);
    assert_eq!(q["used"], 1234);
    assert_eq!(q["free"], (2u64 << 30) - 1234);
    assert!(q.get("trashed").is_none() || q["trashed"].is_null(), "{q}");

    // A local path: the disk holding it, as Este Computador shows it.
    let (code, out, err) = run_on(&mut s, &["about", &seed.display().to_string(), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let q: serde_json::Value = serde_json::from_str(&out).unwrap();
    let (total, used, free) = (q["total"].as_u64().unwrap(), q["used"].as_u64().unwrap(), q["free"].as_u64().unwrap());
    assert!(total > 0 && free <= total && used + free == total, "{q}");
    assert!(q.get("trashed").is_none(), "{q}");
    let (code, out, err) = run_on(&mut s, &["about", &seed.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(t!("cli.about_total")) && out.contains(t!("cli.about_used")) && out.contains(t!("cli.about_free")), "{out}");
    // A file: the disk holding it.
    let (code, out, err) = run_on(&mut s, &["about", &seed.join("payload.bin").display().to_string(), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["total"], total, "{out}");
    // A path that isn't there says so.
    let gone = tmp.path().join("gone").display().to_string();
    let (code, _, err) = run_on(&mut s, &["about", &gone]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tr!("cli.path_not_found", path = gone.as_str())), "{err}");

    // Unsupported places: WebDAV, Telegram.
    let unsupported: String = t!("cli.about_not_supported").into();
    for target in ["LocalDAV:".to_string(), "telegram-CliTGAbout:".to_string()] {
        let (code, _, err) = run_on(&mut s, &["about", &target]);
        assert_eq!(code, EXIT_ERR, "{target}: {err}");
        assert!(err.contains(&unsupported), "{target}: {err}");
    }
}

#[test]
fn copy_and_move_json_output_is_machine_readable() {
    let tmp = TempDir::new("json-stats");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"hello world").unwrap();
    std::fs::write(src.join("b.txt"), b"12345").unwrap();

    let mut s = clean_state();

    // copy --json -v: JSON on stdout, -v lines on stderr, no human stats block on stderr.
    let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "--json", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("stdout must be valid JSON");
    assert_eq!(v["bytes"], 16);
    assert!(v["seconds"].is_number() && v["bytes_per_second"].is_number(), "{v}");
    assert_eq!(v["copied"], 2);
    assert!(v.get("moved").is_none());
    assert_eq!(v["skipped"], 0);
    assert!(v.get("partly_moved").is_none(), "copy --json must omit partly_moved: {v}");
    assert!(v.get("kept").is_none(), "copy --json must omit kept: {v}");
    assert_eq!(v["errors"], 0);
    // As many at once as the disk takes.
    assert_eq!(v["transfers"], crate::ops::copy_threads(false, &[src.join("a.txt"), src.join("b.txt")], &dst));
    assert!(v["connections"].is_null());
    assert!(err.contains("a.txt"), "-v lines stay on stderr: {err}");
    assert!(!err.contains(&tr!("cli.stats_counts", copied = 2, skipped = 0, errors = 0)), "human stats must not print with --json:\n{err}");

    // move --json --dry-run is a usage error (exit 2).
    let (code, _, _) = run_on(&mut s, &["move", &src.display().to_string(), &dst.display().to_string(), "--json", "--dry-run"]);
    assert_eq!(code, EXIT_USAGE);

    // Two different servers emit `[a, b]` for JSON connections, one server emits a number.
    let sv_a = Server {
        id: "sv-a".into(),
        name: "A".into(),
        protocol: Protocol::Dav,
        brand: None,
        host: "10.0.0.1".into(),
        port: 80,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 3,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    let sv_b = Server { id: "sv-b".into(), name: "B".into(), connections: 5, ..sv_a.clone() };
    let loc_a = servers::folder(&sv_a, Vec::new());
    let loc_b = servers::folder(&sv_b, Vec::new());
    let (_, text_two, json_two) = concurrency_used(&s, &loc_a, &loc_b);
    assert_eq!(text_two.as_deref(), Some("3 / 5"));
    assert_eq!(serde_json::to_value(json_two).unwrap(), serde_json::json!([3, 5]));
    let (_, text_one, json_one) = concurrency_used(&s, &loc_a, &loc_a);
    assert_eq!(text_one.as_deref(), Some("3"));
    assert_eq!(serde_json::to_value(json_one).unwrap(), serde_json::json!(3));

    // move --json with one moved, one skipped, one partly moved folder.
    let msrc = tmp.path().join("msrc");
    let mdst = tmp.path().join("mdst");
    std::fs::create_dir_all(msrc.join("sub")).unwrap();
    std::fs::create_dir_all(mdst.join("sub")).unwrap();
    std::fs::write(msrc.join("go.txt"), b"aaaa").unwrap();
    std::fs::write(msrc.join("keep.txt"), b"src").unwrap();
    std::fs::write(msrc.join("sub/s1.txt"), b"1111").unwrap();
    std::fs::write(msrc.join("sub/s2.txt"), b"src2").unwrap();
    std::fs::write(mdst.join("keep.txt"), b"dst").unwrap();
    std::fs::write(mdst.join("sub/s2.txt"), b"dst2").unwrap();

    let (code, out, err) = run_on(&mut s, &["move", &msrc.display().to_string(), &mdst.display().to_string(), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("stdout must be valid JSON");
    assert_eq!(v["bytes"], 8);
    assert_eq!(v["moved"], 1);
    assert!(v.get("copied").is_none());
    assert_eq!(v["skipped"], 1);
    assert_eq!(v["partly_moved"], 1);
    assert_eq!(v["kept"], 2);
    assert_eq!(v["errors"], 0);
    // A move within one volume is renames: one at a time.
    let moved = [msrc.join("go.txt"), msrc.join("keep.txt"), msrc.join("sub")];
    assert_eq!(crate::ops::copy_threads(true, &moved, &mdst), 1);
    assert_eq!(v["transfers"], 1);
    assert!(v["connections"].is_null());
    assert!(err.trim().is_empty(), "stderr must stay quiet without -v or errors:\n{err}");

    // Remote copy --json populates `connections` as a number.
    let fake = DropboxFake::start();
    let email = "cli-json@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    s.servers.list = vec![Server::dropbox(email)];
    let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("dropbox-{email}:JsonTest"), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["copied"], 2);
    assert!(v["connections"].as_u64().is_some_and(|n| n > 0), "expected numeric connections: {v}");
}

#[test]
fn help_uses_cli_name_env_var() {
    assert_eq!(cli_name_from(None), "openexplorer");
    assert_eq!(cli_name_from(Some("   ")), "openexplorer");
    assert_eq!(cli_name_from(Some("openexplorer-cli")), "openexplorer-cli");

    let default_help = help_text_with(HelpTopic::Main, "openexplorer");
    assert!(default_help.contains("openexplorer ") && !default_help.contains("openexplorer-cli"), "{default_help}");
    let launcher_help = help_text_with(HelpTopic::Main, "openexplorer-cli");
    assert!(launcher_help.contains("openexplorer-cli <"), "{launcher_help}");
    let check_help = help_text_with(HelpTopic::Check, "openexplorer-cli");
    assert!(check_help.contains("openexplorer-cli check "), "{check_help}");

    assert!(err_missing_arg_with("lsf", "openexplorer-cli").contains("openexplorer-cli lsf --help"));
    assert!(err_too_many_args_with("version", "openexplorer-cli").contains("openexplorer-cli version --help"));
    assert!(err_unknown_remote_with("nosuch", "openexplorer-cli").contains("openexplorer-cli listremotes"));
}

fn set_mtime(path: &Path, time: std::time::SystemTime) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(time).unwrap();
}

#[test]
fn deletes_for_good_predicate_matches_gui_delete_vs_purge_cases() {
    let mut s = clean_state();
    let tmp = TempDir::new("del-pred");
    let local_loc = Location::Local(tmp.path().to_path_buf());
    let dummy_file = Entry {
        id: "f1".into(),
        name: "f.txt".into(),
        is_dir: false,
        size: Some(4),
        modified: None,
        target: None,
        mime: None,
        md5: None,
        starred: false,
        drive_origin: None,
    };

    // Helper asserting deletes_for_good and ask_delete_item agree on Delete vs Purge.
    let check = |s: &mut State, loc: &Location, expected_permanent: bool, label: &str| {
        assert_eq!(actions::deletes_for_good(s, loc), expected_permanent, "{label}: deletes_for_good");
        s.dialog = None;
        actions::ask_delete_item(s, 0, loc.clone(), dummy_file.clone());
        let got_purge = matches!(s.dialog, Some(Dialog::Purge { .. }));
        let got_delete = matches!(s.dialog, Some(Dialog::Delete { .. }));
        assert!(got_purge || got_delete, "{label}: expected Delete or Purge dialog, got {:?}", s.dialog.is_some());
        assert_eq!(got_purge, expected_permanent, "{label}: ask_delete_item dialog mismatch");
    };

    // Local disk with Recycle Bin on vs off.
    s.settings.skip_recycle_bin = false;
    check(&mut s, &local_loc, false, "local recycle bin on");
    s.settings.skip_recycle_bin = true;
    check(&mut s, &local_loc, true, "local skip_recycle_bin");
    s.settings.skip_recycle_bin = false;

    // Windows network UNC path is always permanent.
    #[cfg(windows)]
    {
        let unc = Location::Local(PathBuf::from(r"\\server\share\dir"));
        check(&mut s, &unc, true, "windows unc");
    }

    // WebDAV server has no trash -> permanent.
    let dav = Server {
        id: "pred-dav".into(),
        name: "DAV".into(),
        protocol: Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port: 8080,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 2,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    check(&mut s, &servers::folder(&dav, vec!["Sub".into()]), true, "webdav");

    // Telegram has no trash -> permanent.
    let tg = Server::telegram(7200, "PredTG");
    check(&mut s, &servers::folder(&tg, vec!["Area".into()]), true, "telegram");

    // Dropbox keeps deleted items -> not permanent.
    let db = Server::dropbox("pred@cli.teste");
    check(&mut s, &servers::folder(&db, vec!["Area".into()]), false, "dropbox");

    // MEGA: Cloud Drive goes to Rubbish Bin (false), Rubbish Bin & inside Incoming share delete for good (true).
    let mega_sv = Server::mega("pred-mega@cli.teste");
    check(&mut s, &servers::folder(&mega_sv, vec!["Cloud Drive".into()]), false, "mega cloud drive");
    assert!(actions::deletes_for_good(&s, &servers::folder(&mega_sv, vec!["Rubbish Bin".into()])));
    check(
        &mut s,
        &servers::folder(&mega_sv, vec!["Incoming shares".into(), "TheirFolder".into()]),
        true,
        "mega incoming share subfolder",
    );
}

#[test]
fn permanent_delete_and_purge_require_flag_and_delete_for_good() {
    let tg_fake = Arc::new(TelegramFake::new());
    let tg_id = 7201;
    openexplorer_telegram::open::adopt(
        tg_id,
        Arc::new(openexplorer_telegram::Account::open(tg_id, "CliTGPerm", Box::new(tg_fake.clone()), None)),
    );

    let mut s = clean_state();
    s.servers.list = vec![Server::telegram(tg_id, "CliTGPerm")];

    let tmp = TempDir::new("perm-del");
    let dir = tmp.path().join("work");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a.txt"), b"local-a").unwrap();
    std::fs::write(dir.join("sub/b.txt"), b"local-b").unwrap();

    // Seed Telegram fake as well.
    let (code, _, err) = run_on(&mut s, &["mkdir", "telegram-CliTGPerm:Area"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, _, err) = run_on(&mut s, &["copy", &dir.display().to_string(), "telegram-CliTGPerm:Area"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let refused: String = t!("cli.delete_permanent_refused").into();

    // 1. Local with skip_recycle_bin = true: refused without --permanent.
    s.settings.skip_recycle_bin = true;
    let a_path = dir.join("a.txt").display().to_string();
    let sub_path = dir.join("sub").display().to_string();
    let (code, _, err) = run_on(&mut s, &["deletefile", &a_path]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&refused), "{err}");
    assert!(dir.join("a.txt").is_file());

    // --dry-run --permanent prints permanent message and leaves intact.
    let (code, out, err) = run_on(&mut s, &["deletefile", &a_path, "--dry-run", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("a.txt"), "{out}");
    assert!(dir.join("a.txt").is_file());

    // --permanent actually deletes file & folder permanently.
    let (code, _, err) = run_on(&mut s, &["deletefile", &a_path, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!dir.join("a.txt").exists());

    let (code, _, err) = run_on(&mut s, &["purge", &sub_path, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!dir.join("sub").exists());

    // 2. Telegram (always permanent): refused without --permanent, allowed with --permanent.
    let (code, _, err) = run_on(&mut s, &["deletefile", "telegram-CliTGPerm:Area/a.txt"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&refused), "{err}");

    let (code, out, err) = run_on(&mut s, &["deletefile", "telegram-CliTGPerm:Area/a.txt", "--dry-run", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("Area/a.txt"), "{out}");

    let (code, _, err) = run_on(&mut s, &["deletefile", "telegram-CliTGPerm:Area/a.txt", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, _, err) = run_on(&mut s, &["purge", "telegram-CliTGPerm:Area/sub", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, out, err) = run_on(&mut s, &["lsf", "telegram-CliTGPerm:Area"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.trim().is_empty(), "expected empty Area after permanent delete/purge, got:\n{out}");

    // 3. Roots and type mismatches are still refused even with --permanent.
    let (code, _, err) = run_on(&mut s, &["purge", "telegram-CliTGPerm:", "--permanent"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    std::fs::write(dir.join("still_file.txt"), b"x").unwrap();
    let (code, _, err) = run_on(&mut s, &["purge", &dir.join("still_file.txt").display().to_string(), "--permanent"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(dir.join("still_file.txt").is_file());
    let (code, _, err) = run_on(&mut s, &["deletefile", &dir.display().to_string(), "--permanent"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(dir.is_dir());
}

#[test]
fn update_replaces_only_newer_reports_clash_and_move_keeps_older() {
    let tmp = TempDir::new("update-flag");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(dst.join("clash")).unwrap();

    let now = std::time::SystemTime::now();
    let t_old = now - Duration::from_secs(7200);
    let t_mid = now - Duration::from_secs(3600);
    let t_new = now - Duration::from_secs(60);

    // newer.txt: src newer than dst -> should replace
    std::fs::write(src.join("newer.txt"), b"from-src-newer").unwrap();
    std::fs::write(dst.join("newer.txt"), b"old-dst").unwrap();
    set_mtime(&src.join("newer.txt"), t_new);
    set_mtime(&dst.join("newer.txt"), t_old);

    // older.txt: src older than dst -> should skip
    std::fs::write(src.join("older.txt"), b"from-src-older").unwrap();
    std::fs::write(dst.join("older.txt"), b"newer-dst").unwrap();
    set_mtime(&src.join("older.txt"), t_old);
    set_mtime(&dst.join("older.txt"), t_new);

    // same.txt: same mtime -> should skip
    std::fs::write(src.join("same.txt"), b"from-src-same").unwrap();
    std::fs::write(dst.join("same.txt"), b"dst-same").unwrap();
    set_mtime(&src.join("same.txt"), t_mid);
    set_mtime(&dst.join("same.txt"), t_mid);

    // fresh.txt: missing at dst -> should copy
    std::fs::write(src.join("fresh.txt"), b"brand-new").unwrap();
    set_mtime(&src.join("fresh.txt"), t_mid);

    // clash: file at src newer than folder at dst -> kept both as "clash (2)" and reported
    // unconditionally on stderr (never silently counted as replaced).
    std::fs::write(dst.join("clash/inside.txt"), b"stay").unwrap();
    std::fs::write(src.join("clash"), b"clash-file").unwrap();
    set_mtime(&src.join("clash"), now + Duration::from_secs(10));

    let mut s = clean_state();
    let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst.display().to_string(), "--update", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("copy --update --json");
    assert_eq!(v["replaced"], 1, "{v}");
    assert_eq!(v["copied"], 2, "{v}"); // fresh.txt + clash (kept both as clash (2))
    assert_eq!(v["skipped"], 2, "{v}"); // older.txt + same.txt
    assert_eq!(v["errors"], 0, "{v}");
    // Clash notice must appear on stderr even without -v.
    assert!(err.contains("clash"), "expected file/folder clash notice on stderr, got:\n{err}");

    assert_eq!(std::fs::read(dst.join("newer.txt")).unwrap(), b"from-src-newer");
    assert_eq!(std::fs::read(dst.join("older.txt")).unwrap(), b"newer-dst");
    assert_eq!(std::fs::read(dst.join("same.txt")).unwrap(), b"dst-same");
    assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"brand-new");
    assert!(dst.join("clash").is_dir() && dst.join("clash/inside.txt").is_file());

    // Human output with -v mentions replaced count.
    let src2 = tmp.path().join("src2");
    let dst2 = tmp.path().join("dst2");
    std::fs::create_dir_all(&src2).unwrap();
    std::fs::create_dir_all(&dst2).unwrap();
    std::fs::write(src2.join("up.txt"), b"v2").unwrap();
    std::fs::write(dst2.join("up.txt"), b"v1").unwrap();
    set_mtime(&src2.join("up.txt"), t_new);
    set_mtime(&dst2.join("up.txt"), t_old);
    let (code, _, err) = run_on(&mut s, &["copy", &src2.display().to_string(), &dst2.display().to_string(), "-u", "-v"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains(&tr!("cli.item_replaced", name = "up.txt", size = format_size_exact(2))), "{err}");
    assert!(err.contains(&tr!("cli.stats_counts_update", copied = 0, replaced = 1, skipped = 0, errors = 0)), "{err}");

    // move --update removes moved/replaced sources and keeps older source at source.
    let msrc = tmp.path().join("msrc");
    let mdst = tmp.path().join("mdst");
    std::fs::create_dir_all(&msrc).unwrap();
    std::fs::create_dir_all(&mdst).unwrap();
    std::fs::write(msrc.join("newer.txt"), b"move-newer").unwrap();
    std::fs::write(mdst.join("newer.txt"), b"old-dst").unwrap();
    set_mtime(&msrc.join("newer.txt"), t_new);
    set_mtime(&mdst.join("newer.txt"), t_old);

    std::fs::write(msrc.join("older.txt"), b"move-older").unwrap();
    std::fs::write(mdst.join("older.txt"), b"keep-dst").unwrap();
    set_mtime(&msrc.join("older.txt"), t_old);
    set_mtime(&mdst.join("older.txt"), t_new);

    let (code, out, err) = run_on(&mut s, &["move", &msrc.display().to_string(), &mdst.display().to_string(), "--update", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("move --update --json");
    assert_eq!(v["replaced"], 1, "{v}");
    assert_eq!(v["moved"], 0, "{v}");
    assert_eq!(v["skipped"], 1, "{v}");
    assert_eq!(v["kept"], 1, "{v}");
    assert!(!msrc.join("newer.txt").exists(), "replaced source must be removed by move --update");
    assert_eq!(std::fs::read(mdst.join("newer.txt")).unwrap(), b"move-newer");
    assert!(msrc.join("older.txt").is_file(), "skipped older source must remain at source");
    assert_eq!(std::fs::read(mdst.join("older.txt")).unwrap(), b"keep-dst");
}

#[test]
fn speedtest_local_and_dropbox_fake_and_foreign_file_blocks_cleanup() {
    let tmp = TempDir::new("speedtest");
    let local_target = tmp.path().join("target");
    std::fs::create_dir_all(&local_target).unwrap();

    let mut s = clean_state();

    // 1. Local speedtest (--json) with 2 files of 128K each.
    let (code, out, err) = run_on(
        &mut s,
        &["speedtest", &local_target.display().to_string(), "--size", "128K", "--files", "2", "--json"],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("speedtest json");
    assert_eq!(v["verified"], true, "{v}");
    assert_eq!(v["upload"]["bytes"], 256 * 1024);
    assert_eq!(v["download"]["bytes"], 256 * 1024);
    assert!(v["upload"]["seconds"].as_f64().is_some());
    assert!(v["download"]["seconds"].as_f64().is_some());
    assert_eq!(std::fs::read_dir(&local_target).unwrap().count(), 0, "no leftover speedtest folder");

    // 2. Dropbox fake speedtest (--json) reports numeric connections and cleans up permanently.
    let fake = DropboxFake::start();
    let email = "cli-speed-db@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    s.servers.list = vec![Server::dropbox(email)];
    let db_target = format!("dropbox-{email}:SpeedArea");
    let (code, _, err) = run_on(&mut s, &["mkdir", &db_target]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, out, err) = run_on(&mut s, &["speedtest", &db_target, "--size", "64K", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("dropbox speedtest json");
    assert_eq!(v["verified"], true, "{v}");
    assert_eq!(v["upload"]["bytes"], 64 * 1024);
    assert_eq!(v["download"]["bytes"], 64 * 1024);
    assert!(v["upload"]["connections"].as_u64().is_some_and(|n| n > 0), "{v}");
    let (code, out, err) = run_on(&mut s, &["lsf", &db_target]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.trim().is_empty(), "expected empty SpeedArea after speedtest, got:\n{out}");

    // 3. Foreign item or subfolder inside speedtest folder blocks cleanup and leaves folder intact.
    let folder_name = "oe-speedtest-20260101-000000-deadbeef";
    let test_dir = local_target.join(folder_name);
    std::fs::create_dir_all(&test_dir).unwrap();
    std::fs::write(test_dir.join("oe-speedtest-0001.bin"), b"ours").unwrap();
    std::fs::write(test_dir.join("user-note.txt"), b"foreign").unwrap();

    let parent_loc = address::reach_local(&local_target).unwrap().loc;
    let test_loc = address::reach_local(&test_dir).unwrap().loc;
    let mut expected = HashSet::new();
    expected.insert("oe-speedtest-0001.bin".to_string());
    expected.insert("oe-speedtest-0002.bin".to_string());
    let res = cleanup_speedtest_remote(&mut s, &parent_loc, &test_loc, folder_name, &expected);
    assert!(res.is_err(), "cleanup must refuse when a foreign item is present");
    let msg = res.unwrap_err();
    assert!(msg.contains(folder_name), "error must name folder path: {msg}");
    assert!(test_dir.join("user-note.txt").is_file(), "foreign file must stay untouched");
    assert!(test_dir.join("oe-speedtest-0001.bin").is_file(), "folder must stay intact when cleanup refuses");

    // Subfolder matching a generated name must also be refused.
    std::fs::remove_file(test_dir.join("user-note.txt")).unwrap();
    std::fs::create_dir_all(test_dir.join("oe-speedtest-0002.bin")).unwrap();
    let res = cleanup_speedtest_remote(&mut s, &parent_loc, &test_loc, folder_name, &expected);
    assert!(res.is_err(), "cleanup must refuse when a subfolder is present");
    std::fs::remove_dir(test_dir.join("oe-speedtest-0002.bin")).unwrap();

    // 4. Subset of generated files (e.g. partial upload: only 1 of 2 files) still cleans up cleanly.
    let res = cleanup_speedtest_remote(&mut s, &parent_loc, &test_loc, folder_name, &expected);
    assert!(res.is_ok(), "subset of generated files must clean up: {res:?}");
    assert!(!test_dir.exists(), "speedtest folder with subset of our files must be removed");
}

#[test]
fn cli_transfers_flag_caps_local_copy_and_reports_actual_count() {
    let tmp = TempDir::new("cli-local-cap");
    let src = tmp.path().join("src");
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();

    let mut s = clean_state();
    let auto = crate::ops::copy_threads(false, &[src.join("a.txt"), src.join("sub")], &tmp.path().join("dst1"));

    // Explicit `--transfers 1` caps local copy to 1 and reports 1 in `--json`.
    let dst1 = tmp.path().join("dst1");
    let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst1.display().to_string(), "--transfers", "1", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["transfers"], 1, "explicit --transfers 1 must cap local copy: {v}");
    assert_eq!(v["copied"], 2);
    assert_eq!(std::fs::read(dst1.join("sub/b.txt")).unwrap(), b"beta");

    // Explicit `--transfers 2` caps local copy to min(auto, 2).
    let dst2 = tmp.path().join("dst2");
    let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst2.display().to_string(), "--transfers", "2", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["transfers"], auto.min(2), "explicit --transfers 2 must cap local copy: {v}");

    // Without `--transfers`, the cap resets and full auto threads are restored.
    let dst3 = tmp.path().join("dst3");
    let (code, out, err) = run_on(&mut s, &["copy", &src.display().to_string(), &dst3.display().to_string(), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["transfers"], auto, "without --transfers, full auto threads apply: {v}");

    // Empty source folder is consistent with non-empty folders both with and without cap.
    let dst4 = tmp.path().join("dst4");
    let (code, out, err) = run_on(&mut s, &["copy", &empty.display().to_string(), &dst4.display().to_string(), "--transfers", "1", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["transfers"], 1, "empty dir with --transfers 1: {v}");

    let dst5 = tmp.path().join("dst5");
    let (code, out, err) = run_on(&mut s, &["copy", &empty.display().to_string(), &dst5.display().to_string(), "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["transfers"], auto, "empty dir without --transfers matches auto: {v}");

    // Local speedtest also honours `--transfers 1`.
    let st_dir = tmp.path().join("speed");
    std::fs::create_dir_all(&st_dir).unwrap();
    let (code, out, err) = run_on(&mut s, &["speedtest", &st_dir.display().to_string(), "--size", "64K", "--files", "2", "--transfers", "1", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["upload"]["transfers"], 1, "speedtest upload cap: {v}");
    assert_eq!(v["download"]["transfers"], 1, "speedtest download cap: {v}");
}

#[test]
fn copyto_and_moveto_rename_and_refuse_clashes() {
    let tmp = TempDir::new("copyto-moveto");
    let src_dir = tmp.path().join("src");
    let dst_dir = tmp.path().join("dst");
    std::fs::create_dir_all(src_dir.join("folder")).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();
    std::fs::write(src_dir.join("a.txt"), b"hello-a").unwrap();
    std::fs::write(src_dir.join("folder/inner.txt"), b"inside-folder").unwrap();

    let mut s = clean_state();

    // 1. copyto file rename.
    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("b.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst_dir.join("b.txt")).unwrap(), b"hello-a");
    assert!(!dst_dir.join("a.txt").exists());
    assert!(src_dir.join("a.txt").is_file());

    // 2. copyto folder rename.
    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src_dir.join("folder").display().to_string(), &dst_dir.join("renamed_dir").display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst_dir.join("renamed_dir/inner.txt")).unwrap(), b"inside-folder");
    assert!(!dst_dir.join("folder").exists());

    // 3. copyto refuses when destination already exists.
    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("b.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains("b.txt"), "{err}");

    // 4. copyto refuses when source's own name already exists in dest parent.
    std::fs::write(dst_dir.join("a.txt"), b"unrelated").unwrap();
    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("c.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains("a.txt"), "{err}");
    assert!(!dst_dir.join("c.txt").exists());
    assert_eq!(std::fs::read(dst_dir.join("a.txt")).unwrap(), b"unrelated");

    // 5. moveto across folders moves and renames.
    std::fs::write(src_dir.join("m.txt"), b"move-data").unwrap();
    let (code, _, err) = run_on(
        &mut s,
        &["moveto", &src_dir.join("m.txt").display().to_string(), &dst_dir.join("moved_new.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!src_dir.join("m.txt").exists());
    assert_eq!(std::fs::read(dst_dir.join("moved_new.txt")).unwrap(), b"move-data");

    // 6. moveto in-place rename (same folder), including case-only rename.
    let (code, _, err) = run_on(
        &mut s,
        &["moveto", &dst_dir.join("moved_new.txt").display().to_string(), &dst_dir.join("in_place.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!dst_dir.join("moved_new.txt").exists());
    assert_eq!(std::fs::read(dst_dir.join("in_place.txt")).unwrap(), b"move-data");

    let (code, _, err) = run_on(
        &mut s,
        &["moveto", &dst_dir.join("in_place.txt").display().to_string(), &dst_dir.join("IN_PLACE.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    let exact_names: Vec<String> = std::fs::read_dir(&dst_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(exact_names.iter().any(|n| n == "IN_PLACE.txt"), "case-only rename did not change case: {exact_names:?}");
    assert_eq!(std::fs::read(dst_dir.join("IN_PLACE.txt")).unwrap(), b"move-data");

    // 6b. copyto with 0 items transferred (same name already exists without -u) exits 1, never silent 0.
    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src_dir.join("a.txt").display().to_string(), &dst_dir.join("a.txt").display().to_string()],
    );
    assert_eq!(code, EXIT_ERR, "0-copied copyto must exit 1: {err}");

    // 7. copyto and moveto on Dropbox fake.
    let fake = DropboxFake::start();
    let email = "cli-copyto-db@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    s.servers.list = vec![Server::dropbox(email)];
    let (code, _, err) = run_on(&mut s, &["mkdir", &format!("dropbox-{email}:Dest")]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src_dir.join("a.txt").display().to_string(), &format!("dropbox-{email}:Dest/remote_b.txt")],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("/Dest/remote_b.txt"));
    assert!(!fake.has("/Dest/a.txt"));

    let (code, _, err) = run_on(
        &mut s,
        &["moveto", &format!("dropbox-{email}:Dest/remote_b.txt"), &format!("dropbox-{email}:Dest/remote_c.txt")],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("/Dest/remote_c.txt"));
    assert!(!fake.has("/Dest/remote_b.txt"));
}

#[test]
fn permanent_flag_still_uses_trash_where_trash_exists() {
    let mut s = clean_state();

    // 1. Local disk with Recycle Bin enabled: --permanent must still use the Recycle Bin.
    s.settings.skip_recycle_bin = false;
    let tmp = TempDir::new("perm-with-trash");
    let unique_name = format!("oe-cli-perm-trash-{}.txt", std::process::id());
    let local_file = tmp.path().join(&unique_name);
    std::fs::write(&local_file, b"bin").unwrap();

    let (code, out, err) = run_on(&mut s, &["deletefile", &local_file.display().to_string(), "--dry-run", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let expected_local_dry = tr!(
        "cli.dry_run_delete_recycle_bin",
        path = display_item(&address::reach_local(tmp.path()).unwrap().loc, &entry_from_local_file(&local_file).unwrap())
    );
    assert!(out.contains(&expected_local_dry), "expected Recycle Bin dry-run wording, got:\n{out}");
    assert!(local_file.is_file());

    let undo_before = s.undo.lens().0;
    let (code, _, err) = run_on(&mut s, &["deletefile", &local_file.display().to_string(), "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!local_file.exists(), "file should be removed from folder");
    let expected_bin_status = tr!("actions.moved_to_the_recycle_bin", items = tn!("common.items", 1));
    assert_eq!(s.status, expected_bin_status, "expected Recycle Bin status, not permanent purge");
    assert_eq!(s.undo.lens().0, undo_before + 1, "Recycle Bin delete must record an undo step");

    // 2. Dropbox fake (keeps trash): --permanent must still take the trash/delete_v2 route.
    let fake = DropboxFake::start();
    let email = "cli-perm-trash-db@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    s.servers.list = vec![Server::dropbox(email)];
    let seed = tmp.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::write(seed.join("note.txt"), b"hello").unwrap();
    let db_area = format!("dropbox-{email}:Area");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &db_area]);
    assert_eq!(code, EXIT_OK, "{err}");

    let db_file = format!("{db_area}/note.txt");
    let (code, out, err) = run_on(&mut s, &["deletefile", &db_file, "--dry-run", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(&tr!("cli.dry_run_delete_trash", path = db_file)), "expected trash dry-run wording, got:\n{out}");
    assert!(fake.has("/Area/note.txt"));

    let undo_before = s.undo.lens().0;
    let (code, _, err) = run_on(&mut s, &["deletefile", &db_file, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!fake.has("/Area/note.txt"));
    assert_eq!(s.undo.lens().0, undo_before + 1, "Dropbox delete with --permanent must still use dropbox::delete (undoable trash route)");
}

#[cfg(windows)]
#[test]
fn copyto_and_moveto_unicode_case_clash_refused() {
    let tmp = TempDir::new("unicode-clash");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();

    let now = std::time::SystemTime::now();
    std::fs::write(src.join("ção.txt"), b"from-src").unwrap();
    std::fs::write(dst.join("ÇÃO.txt"), b"unrelated-stay").unwrap();
    set_mtime(&src.join("ção.txt"), now - Duration::from_secs(10));
    set_mtime(&dst.join("ÇÃO.txt"), now - Duration::from_secs(3600));

    let mut s = clean_state();

    let expected_clash = tr!("cli.copyto_source_name_clash", name = "ção.txt");
    // 1. Local NTFS: copyto, copyto -u, and moveto -u must all refuse and keep ÇÃO.txt intact.
    for args in [
        vec!["copyto", "src", "dst"],
        vec!["copyto", "src", "dst", "-u"],
        vec!["moveto", "src", "dst", "-u"],
    ] {
        let src_s = src.join("ção.txt").display().to_string();
        let dst_s = dst.join("novo.txt").display().to_string();
        let mut cmd: Vec<&str> = vec![args[0], &src_s, &dst_s];
        if args.len() > 3 {
            cmd.push(args[3]);
        }
        let (code, _, err) = run_on(&mut s, &cmd);
        assert_eq!(code, EXIT_ERR, "{cmd:?} must refuse Unicode clash: {err}");
        assert!(err.contains(&expected_clash), "{cmd:?} expected clash refusal, got: {err}");
        assert!(!dst.join("novo.txt").exists(), "{cmd:?} must not create target");
        assert_eq!(std::fs::read(dst.join("ÇÃO.txt")).unwrap(), b"unrelated-stay", "{cmd:?} corrupted unrelated file");
        assert!(src.join("ção.txt").is_file(), "{cmd:?} must leave source intact");
    }

    // 2. Remote server (DropboxFake, no local fs shortcut): names_match must catch ção.txt vs ÇÃO.txt.
    let fake = DropboxFake::start();
    let email = "cli-unicode-db@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    s.servers.list = vec![Server::dropbox(email)];
    let (code, _, err) = run_on(&mut s, &["copy", &dst.display().to_string(), &format!("dropbox-{email}:Dest")]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake.has("/Dest/ÇÃO.txt"));

    let (code, _, err) = run_on(
        &mut s,
        &["copyto", &src.join("ção.txt").display().to_string(), &format!("dropbox-{email}:Dest/novo.txt"), "-u"],
    );
    assert_eq!(code, EXIT_ERR, "remote copyto -u must refuse Unicode source-name clash: {err}");
    assert!(err.contains(&expected_clash), "expected source-name clash refusal, got: {err}");
    assert!(fake.has("/Dest/ÇÃO.txt"));
    assert!(!fake.has("/Dest/novo.txt"));
}

#[test]
fn max_depth_notice_printed_once_for_lsf_and_check_and_absent_with_max_depth_flag() {
    let tmp = TempDir::new("max-depth");
    let tree = tmp.path().join("t");
    let other = tmp.path().join("o");
    std::fs::create_dir_all(&other).unwrap();
    let mut cur = tree.clone();
    for _ in 0..66 {
        cur = cur.join("a");
    }
    std::fs::create_dir_all(&cur).unwrap();
    std::fs::write(cur.join("leaf.txt"), b"deep").unwrap();

    let mut s = clean_state();
    let notice = tr!("cli.notice_max_depth", max = sync::MAX_DEPTH);

    // 1. lsf -R prints MAX_DEPTH notice exactly once on stderr.
    let (code, _, err) = run_on(&mut s, &["lsf", &tree.display().to_string(), "-R"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(err.matches(&notice).count(), 1, "expected notice once in lsf -R stderr:\n{err}");

    // 2. check prints MAX_DEPTH notice exactly once on stderr.
    let (code, _, err) = run_on(&mut s, &["check", &tree.display().to_string(), &other.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(err.matches(&notice).count(), 1, "expected notice once in check stderr:\n{err}");

    // 3. lsf -R --max-depth 3 must NOT emit the MAX_DEPTH notice.
    let (code, _, err) = run_on(&mut s, &["lsf", &tree.display().to_string(), "-R", "--max-depth", "3"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!err.contains(&notice), "user --max-depth 3 must not emit MAX_DEPTH notice:\n{err}");
}

/// Every file and folder under `root` by its path from there with `/`, a file with its size.
fn tree_of(root: &Path) -> std::collections::BTreeMap<String, Option<u64>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let meta = std::fs::symlink_metadata(e.path()).unwrap();
            if meta.is_dir() {
                out.insert(path.clone(), None);
                stack.push((e.path(), path));
            } else {
                out.insert(path, Some(meta.len()));
            }
        }
    }
    out
}

/// Size and date of the app's saved syncs file, if there is one: read only, to prove a run
/// leaves it as it was.
fn saved_syncs_stamp() -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(openexplorer_gdrive::config_dir().join("syncs.json")).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

#[test]
fn sync_arguments_and_help() {
    assert!(handles(&s_vec(&["sync", "a", "b"])));
    assert_eq!(
        parse_args(&s_vec(&["sync", "a", "b"])),
        Ok(Command::Sync { source: "a".into(), dest: "b".into(), dry_run: false, update: false, permanent: false, json: false })
    );
    assert_eq!(
        parse_args(&s_vec(&["sync", "--dry-run", "a", "-u", "b", "--permanent"])),
        Ok(Command::Sync { source: "a".into(), dest: "b".into(), dry_run: true, update: true, permanent: true, json: false })
    );
    assert_eq!(
        parse_args(&s_vec(&["sync", "a", "b", "--update", "--json"])),
        Ok(Command::Sync { source: "a".into(), dest: "b".into(), dry_run: false, update: true, permanent: false, json: true })
    );
    assert_eq!(parse_args(&s_vec(&["sync", "--help"])), Ok(Command::Help(HelpTopic::Sync)));
    assert_eq!(parse_args(&s_vec(&["help", "sync"])), Ok(Command::Help(HelpTopic::Sync)));
    assert!(parse_args(&s_vec(&["sync", "a", "b", "--json", "--dry-run"])).is_err());
    assert!(parse_args(&s_vec(&["sync", "only-one"])).is_err());
    assert!(parse_args(&s_vec(&["sync", "a", "b", "c"])).is_err());
    assert!(parse_args(&s_vec(&["sync", "a", "b", "--transfers", "2"])).is_err());

    let help = help_text_with(HelpTopic::Sync, "openexplorer-cli");
    assert!(help.contains("openexplorer-cli sync "), "{help}");
    let main = help_text_with(HelpTopic::Main, "openexplorer-cli");
    assert!(main.contains("  sync <"), "{main}");
    assert!(err_missing_arg_with("sync", "openexplorer-cli").contains("openexplorer-cli sync --help"));
}

/// Deletions at the destination are made permanent (Recycle Bin skipped, as in Options) so
/// the test never fills the maintainer's Recycle Bin: that also makes `--permanent` needed.
#[test]
fn sync_mirrors_local_and_permanent_deletes_need_the_flag() {
    let tmp = TempDir::new("sync-mirror");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(src.join("sub/deep")).unwrap();
    std::fs::create_dir_all(src.join("empty")).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"beta-beta").unwrap();
    std::fs::write(src.join("sub/deep/c.bin"), vec![7u8; 300]).unwrap();
    std::fs::create_dir_all(dst.join("sub")).unwrap();
    std::fs::create_dir_all(dst.join("oldsub")).unwrap();
    std::fs::write(dst.join("a.txt"), b"old").unwrap();
    set_mtime(&dst.join("a.txt"), SystemTime::now() - Duration::from_secs(3600));
    std::fs::write(dst.join("extra.txt"), b"extra").unwrap();
    std::fs::write(dst.join("oldsub/x.txt"), b"x").unwrap();
    std::fs::write(dst.join("sub/stale.txt"), b"stale").unwrap();
    let src_tree = tree_of(&src);

    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let saved_before = s.sync.saved.len();
    let stamp_before = saved_syncs_stamp();
    let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());

    // Without --permanent: refused before anything changes, saying how many would go.
    let dst_before = tree_of(&dst);
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tn!("cli.sync_permanent_refused", 4)), "{err}");
    assert_eq!(tree_of(&dst), dst_before, "a refused sync must change nothing");
    assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"old");

    // With --permanent: dest becomes identical to src, src untouched.
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(tree_of(&dst), src_tree, "dest must list as src does");
    assert_eq!(tree_of(&src), src_tree, "src must never change");
    assert_eq!(std::fs::read(dst.join("a.txt")).unwrap(), b"alpha");
    let counts = tr!("cli.stats_sync_counts", copied = 4, replaced = 1, deleted = 4, errors = 0);
    assert!(err.lines().any(|l| l == counts), "expected {counts:?} in:\n{err}");

    // Already identical: nothing to do, exit 0.
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains(t!("cli.sync_nothing_to_do")), "{err}");

    // Nothing went to saved syncs, in memory or on disk.
    assert_eq!(s.sync.saved.len(), saved_before);
    assert!(s.sync.active_saved_id.is_none());
    assert_eq!(saved_syncs_stamp(), stamp_before, "syncs.json must not be written");
}

#[test]
fn sync_update_keeps_newer_destination_files() {
    let tmp = TempDir::new("sync-update");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let now = SystemTime::now();
    let (old, new) = (now - Duration::from_secs(7200), now - Duration::from_secs(60));
    std::fs::write(src.join("keep.txt"), b"src-old").unwrap();
    std::fs::write(dst.join("keep.txt"), b"dst-newer").unwrap();
    set_mtime(&src.join("keep.txt"), old);
    set_mtime(&dst.join("keep.txt"), new);
    std::fs::write(src.join("take.txt"), b"src-newer").unwrap();
    std::fs::write(dst.join("take.txt"), b"dst-old").unwrap();
    set_mtime(&src.join("take.txt"), new);
    set_mtime(&dst.join("take.txt"), old);

    let mut s = clean_state();
    let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).expect("sync --json");
    assert_eq!((v["replaced"].as_u64(), v["kept"].as_u64(), v["copied"].as_u64()), (Some(1), Some(1), Some(0)), "{v}");
    assert_eq!(std::fs::read(dst.join("keep.txt")).unwrap(), b"dst-newer", "--update keeps a newer dest file");
    assert_eq!(std::fs::read(dst.join("take.txt")).unwrap(), b"src-newer");

    // Only the newer dest file differs now: the counts say it is kept, not "nothing to do".
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!err.contains(t!("cli.sync_nothing_to_do")), "{err}");
    let counts = tr!("cli.stats_sync_counts_update", copied = 0, replaced = 0, deleted = 0, kept = 1, errors = 0);
    assert!(err.lines().any(|l| l == counts), "expected {counts:?} in:\n{err}");
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let summary = tr!("cli.dry_run_sync_summary_update", copied = 0, replaced = 0, deleted = 0, kept = 1, size = format_size_exact(0));
    assert!(out.lines().any(|l| l == summary), "expected {summary:?} in:\n{out}");

    // Without --update a mirror replaces the newer dest file too.
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join("keep.txt")).unwrap(), b"src-old");
}

#[test]
fn sync_deletes_nothing_when_a_copy_fails() {
    let tmp = TempDir::new("sync-failed-copy");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("ok.txt"), b"fine").unwrap();
    let locked = src.join("locked.txt");
    std::fs::write(&locked, b"cannot read me").unwrap();
    std::fs::write(dst.join("extra.txt"), b"must stay").unwrap();

    // Held open with no sharing, so copying it fails.
    #[cfg(windows)]
    let _lock = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(&locked).unwrap()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&locked).is_ok() {
            return; // root reads it anyway: no way to make the copy fail here.
        }
    }

    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let (code, _, err) = run_on(&mut s, &["sync", &src.display().to_string(), &dst.display().to_string(), "--permanent"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(dst.join("extra.txt").is_file(), "a failed copy must leave every deletion undone:\n{err}");
    assert!(err.contains(&tn!("cli.sync_deletes_skipped", 1)), "{err}");
    assert!(err.contains("locked.txt"), "{err}");
    assert_eq!(std::fs::read(dst.join("ok.txt")).unwrap(), b"fine", "the copies that can go still go");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o644));
    }
}

#[test]
fn sync_dry_run_changes_nothing() {
    let tmp = TempDir::new("sync-dry-run");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    let missing = tmp.path().join("not-created");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("a.txt"), b"different").unwrap();
    std::fs::write(dst.join("extra.txt"), b"extra").unwrap();
    let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());

    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let before = tree_of(&dst);
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(tree_of(&dst), before, "--dry-run must change nothing");
    let lines: Vec<&str> = out.lines().collect();
    for want in [
        tr!("cli.dry_run_sync_replace", path = "a.txt"),
        tr!("cli.dry_run_sync_copy", path = "sub/"),
        tr!("cli.dry_run_sync_copy", path = "sub/b.txt"),
        tr!("cli.dry_run_delete_permanent", path = "extra.txt"),
        // Without --update the summary says nothing of what --update would keep.
        tr!("cli.dry_run_sync_summary", copied = 2, replaced = 1, deleted = 1, size = format_size_exact(9)),
    ] {
        assert!(lines.contains(&want.as_str()), "expected {want:?} in:\n{out}");
    }

    // Without --permanent the dry run refuses as the real run would.
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tn!("cli.sync_permanent_refused", 1)), "{err}");

    // Where there is a Recycle Bin, a dry run says the deletions go there.
    s.settings.skip_recycle_bin = false;
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains(&tr!("cli.dry_run_delete_recycle_bin", path = "extra.txt")), "{out}");
    assert_eq!(tree_of(&dst), before);

    // A destination not there yet is not created; everything would be copied.
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &missing.display().to_string(), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!missing.exists(), "--dry-run must not create the destination");
    assert!(out.contains(&tr!("cli.dry_run_sync_copy", path = "a.txt")), "{out}");

    // --json with --dry-run is a usage error, as for copy.
    let (code, _, _) = run_on(&mut s, &["sync", &src_s, &dst_s, "--dry-run", "--json"]);
    assert_eq!(code, EXIT_USAGE);
}

/// Each refusal is checked by its own message: the engine's comparison refuses overlapping
/// sides as well, but only after an absent destination would have been created.
#[test]
fn sync_refuses_overlaps_before_changing_anything() {
    let tmp = TempDir::new("sync-overlap");
    let a = tmp.path().join("a");
    let sub = a.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(a.join("file.txt"), b"hello").unwrap();
    std::fs::write(sub.join("s.txt"), b"inner").unwrap();
    let (a_s, sub_s) = (a.display().to_string(), sub.display().to_string());
    let fresh = a.join("newsub").display().to_string();

    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let before = tree_of(&a);
    let same: String = t!("cli.same_source_and_dest").into();
    let inside: String = t!("cli.dest_inside_source").into();
    let around: String = t!("cli.source_inside_dest").into();
    for (args, want) in [
        (vec!["sync", &a_s, &a_s, "--permanent"], &same),
        (vec!["sync", &a_s, &sub_s, "--permanent"], &inside),
        (vec!["sync", &a_s, &fresh, "--permanent"], &inside),
        (vec!["sync", &sub_s, &a_s, "--permanent"], &around),
        (vec!["sync", &sub_s, &a_s, "--permanent", "--dry-run"], &around),
    ] {
        let (code, _, err) = run_on(&mut s, &args);
        assert_eq!(code, EXIT_ERR, "{args:?}: {err}");
        assert!(err.contains(want.as_str()), "{args:?}: expected {want:?} in {err}");
        assert_eq!(tree_of(&a), before, "{args:?} must change nothing");
    }
}

#[test]
fn sync_does_not_follow_links() {
    let tmp = TempDir::new("sync-links");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(src.join("real.txt"), b"real").unwrap();
    std::fs::write(outside.join("secret.txt"), b"not to be copied").unwrap();
    if !try_dir_link(&src.join("linkdir"), &outside) {
        return; // The OS refused the link: nothing to check.
    }
    // dest has a real folder where src has the link: left alone, not deleted.
    std::fs::create_dir_all(dst.join("linkdir")).unwrap();
    std::fs::write(dst.join("linkdir/keep.txt"), b"keep").unwrap();

    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let (code, _, err) = run_on(&mut s, &["sync", &src.display().to_string(), &dst.display().to_string(), "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join("real.txt")).unwrap(), b"real");
    assert!(!dst.join("linkdir/secret.txt").exists(), "the link must not be followed");
    assert!(dst.join("linkdir/keep.txt").is_file(), "what dest has at a link's path stays");
    let notice = tr!("cli.notice_skipped_link", path = "linkdir");
    assert_eq!(err.matches(&notice).count(), 1, "expected the link notice once in:\n{err}");
    assert!(outside.join("secret.txt").is_file());
}

/// The JSON has fixed English field names: tests run in Portuguese, so a translated name
/// would show here.
#[test]
fn sync_json_and_cloud_places_on_fakes() {
    assert_eq!(openexplorer_i18n::locale().id(), "pt-BR", "tests run in Portuguese");
    let fake = DropboxFake::start();
    let email = "cli-sync@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let tg_fake = Arc::new(TelegramFake::new());
    let tg_id = 7301;
    openexplorer_telegram::open::adopt(tg_id, Arc::new(openexplorer_telegram::Account::open(tg_id, "CliTGSync", Box::new(tg_fake.clone()), None)));
    let mut s = clean_state();
    s.servers.list = vec![Server::dropbox(email), Server::telegram(tg_id, "CliTGSync")];

    let tmp = TempDir::new("sync-cloud");
    let seed = tmp.path().join("seed");
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(seed.join("a.txt"), b"old").unwrap();
    std::fs::write(seed.join("extra.txt"), b"extra").unwrap();
    std::fs::write(src.join("a.txt"), b"alpha-new").unwrap();
    std::fs::write(src.join("b.txt"), b"beta").unwrap();
    let src_s = src.display().to_string();

    // Dropbox keeps what is deleted: no --permanent needed, the deletion goes to its trash.
    let area = format!("dropbox-{email}:Mirror");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &area]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &area, "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("stdout must be one JSON object");
    let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = vec!["bytes", "seconds", "bytes_per_second", "copied", "replaced", "deleted", "kept", "case_kept", "errors"];
    want.sort_unstable();
    let mut got = keys.clone();
    got.sort_unstable();
    assert_eq!(got, want, "{v}");
    assert_eq!((v["copied"].as_u64(), v["replaced"].as_u64(), v["deleted"].as_u64(), v["errors"].as_u64()), (Some(1), Some(1), Some(1), Some(0)), "{v}");
    assert_eq!(v["bytes"], 13);
    assert!(!fake.has("/Mirror/extra.txt") && fake.has("/Mirror/b.txt"));

    // Telegram keeps no trash: refused without --permanent, then done with it.
    let tg_area = "telegram-CliTGSync:Area";
    let (code, _, err) = run_on(&mut s, &["mkdir", tg_area]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), tg_area]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, tg_area]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tn!("cli.sync_permanent_refused", 1)), "{err}");
    let (_, listed, _) = run_on(&mut s, &["lsf", tg_area]);
    assert!(listed.lines().any(|l| l == "extra.txt"), "{listed}");
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, tg_area, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let (_, listed, _) = run_on(&mut s, &["lsf", tg_area]);
    let mut names: Vec<&str> = listed.lines().collect();
    names.sort_unstable();
    assert_eq!(names, vec!["a.txt", "b.txt"], "{listed}");
}

/// Stops the `rclone` it holds when dropped.
struct Kill(std::process::Child);
impl Drop for Kill {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `rclone serve webdav` of `served` on `port`, listening, and the server named `name` that
/// reaches it. The server stops when the returned [`Kill`] drops.
fn serve_webdav_named(served: &Path, port: u16, id: &str, name: &str) -> (Kill, Server) {
    let child = std::process::Command::new("rclone")
        .args(["serve", "webdav", &served.display().to_string(), "--addr", &format!("127.0.0.1:{port}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("rclone on PATH");
    let mut guard = Kill(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        if let Ok(Some(status)) = guard.0.try_wait() {
            panic!("rclone serve webdav exited early with {status}");
        }
        assert!(Instant::now() < deadline, "rclone serve webdav did not listen on 127.0.0.1:{port} within 10s");
        std::thread::sleep(Duration::from_millis(100));
    }
    let server = Server {
        id: id.into(),
        name: name.into(),
        protocol: Protocol::Dav,
        brand: None,
        host: "127.0.0.1".into(),
        port,
        user: String::new(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    (guard, server)
}

fn serve_webdav(served: &Path, port: u16) -> (Kill, Server) {
    serve_webdav_named(served, port, "cli-sync-webdav-test", "SyncDAV")
}

/// `sync` to a local `rclone serve webdav`: WebDAV keeps no trash, so deletions need
/// `--permanent`, and then dest lists as src does.
/// Run with: `mbx test -p openexplorer -- --ignored cli::tests::sync_webdav_rclone_roundtrip`
#[test]
#[ignore]
fn sync_webdav_rclone_roundtrip() {
    let tmp = TempDir::new("sync-rclone-webdav");
    let served = tmp.path().join("served");
    let src = tmp.path().join("src");
    std::fs::create_dir_all(served.join("Mirror/oldsub")).unwrap();
    std::fs::write(served.join("Mirror/extra.txt"), b"extra").unwrap();
    std::fs::write(served.join("Mirror/oldsub/x.txt"), b"x").unwrap();
    std::fs::write(served.join("Mirror/a.txt"), b"old").unwrap();
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha-new").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();

    let (_rclone, server) = serve_webdav(&served, 28592);
    let mut s = clean_state();
    s.servers.list = vec![server];
    let src_s = src.display().to_string();

    let before = tree_of(&served);
    let (code, _, err) = run_on(&mut s, &["sync", &src_s, "SyncDAV:Mirror"]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tn!("cli.sync_permanent_refused", 3)), "{err}");
    assert_eq!(tree_of(&served), before, "a refused sync must change nothing");

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, "SyncDAV:Mirror", "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert_eq!((v["copied"].as_u64(), v["replaced"].as_u64(), v["deleted"].as_u64(), v["errors"].as_u64()), (Some(2), Some(1), Some(3), Some(0)), "{v}");
    assert_eq!(tree_of(&served.join("Mirror")), tree_of(&src));
    assert_eq!(std::fs::read(served.join("Mirror/a.txt")).unwrap(), b"alpha-new");
}

/// A WebDAV server on a disk that ignores case (`rclone serve webdav` of a Windows or macOS
/// folder): the engine takes a server for one that tells case apart, so the command line's
/// own guard keeps `docs/…` and `oe-qa-sync-case.txt` as the source's twins, replaced and
/// said, never copied onto and then deleted.
/// Run with: `mbx test -p openexplorer -- --ignored cli::tests::sync_keeps_case_twins_on_a_webdav_server_that_ignores_case`
#[test]
#[ignore]
fn sync_keeps_case_twins_on_a_webdav_server_that_ignores_case() {
    let tmp = TempDir::new("sync-case-webdav");
    let (src, served) = (tmp.path().join("src"), tmp.path().join("served"));
    write_case_shape(&src, &served.join("Mirror"));
    if !served.join("Mirror/DOCS").exists() {
        return; // Case matters on this disk: two items, nothing to guard.
    }
    let (_rclone, server) = serve_webdav(&served, 28593);
    let mut s = clean_state();
    s.servers.list = vec![server];
    let src_s = src.display().to_string();

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, "SyncDAV:Mirror", "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert_eq!(std::fs::read(served.join("Mirror/docs/oe-qa-sync-in.txt")).unwrap(), b"source in", "{v}\n{err}");
    assert_eq!(std::fs::read(served.join("Mirror/oe-qa-sync-case.txt")).unwrap(), b"source case", "{v}\n{err}");
    assert_eq!(["copied", "replaced", "deleted", "case_kept", "errors"].map(|k| v[k].as_u64().unwrap()), [0, 2, 0, 3, 0], "{v}");
    assert!(err.contains(&tr!("cli.notice_case_kept", path = "docs/", source = "Docs/")), "{err}");
}

/// QA's case: `Docs/…` (source) and `docs/…` (destination) are one item where case is
/// ignored, never a copy plus a deletion of it (the engine pairs them, see `sync::keyed`).
fn write_case_shape(src: &Path, dst_seed: &Path) {
    std::fs::create_dir_all(src.join("Docs")).unwrap();
    std::fs::write(src.join("Docs/oe-qa-sync-in.txt"), b"source in").unwrap();
    std::fs::write(src.join("oe-qa-sync-Case.txt"), b"source case").unwrap();
    std::fs::create_dir_all(dst_seed.join("docs")).unwrap();
    std::fs::write(dst_seed.join("docs/oe-qa-sync-in.txt"), b"old in").unwrap();
    std::fs::write(dst_seed.join("oe-qa-sync-case.txt"), b"old case").unwrap();
}

#[test]
fn sync_keeps_destination_names_differing_only_in_case_local() {
    let tmp = TempDir::new("sync-case-local");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    write_case_shape(&src, &dst);
    let case_insensitive = dst.join("DOCS").exists();

    // The source an hour older: its files still replace the twins, by size.
    let hour_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
    set_mtime(&src.join("Docs/oe-qa-sync-in.txt"), hour_ago);
    set_mtime(&src.join("oe-qa-sync-Case.txt"), hour_ago);

    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
    if !case_insensitive {
        // Where case matters the two names are two items: an ordinary mirror.
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
        assert_eq!(code, EXIT_OK, "{err}");
        assert_eq!(tree_of(&dst), tree_of(&src));
        return;
    }

    // A dry run: two replacements, no copy of the folder there, no deletion of them.
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    for path in ["docs/oe-qa-sync-in.txt", "oe-qa-sync-case.txt"] {
        let line = tr!("cli.dry_run_sync_replace", path);
        assert!(out.lines().any(|l| l == line), "expected {line:?} in:\n{out}");
    }
    assert!(!out.lines().any(|l| l == tr!("cli.dry_run_sync_copy", path = "Docs/")), "{out}");
    for path in ["docs/", "docs/oe-qa-sync-in.txt", "oe-qa-sync-case.txt"] {
        let delete = tr!("cli.dry_run_delete_permanent", path);
        assert!(!out.lines().any(|l| l == delete), "{delete:?} must not be planned:\n{out}");
    }
    assert!(out.lines().any(|l| l == tr!("cli.dry_run_sync_summary", copied = 0, replaced = 2, deleted = 0, size = format_size_exact(20))), "{out}");

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert_eq!(std::fs::read(dst.join("docs/oe-qa-sync-in.txt")).unwrap(), b"source in", "{err}");
    assert_eq!(std::fs::read(dst.join("oe-qa-sync-case.txt")).unwrap(), b"source case", "{err}");
    let counts = |v: &serde_json::Value| ["copied", "replaced", "deleted", "errors"].map(|k| v[k].as_u64().unwrap());
    assert_eq!(counts(&v), [0, 2, 0, 0], "{v}");

    // Once alike, as one name spelled alike: nothing to do.
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert_eq!(counts(&v), [0, 0, 0, 0], "{v}\n{err}");
}

/// QA's case: a file at the destination newer than its twin at the source, spelled
/// otherwise. `-u` keeps it, as it keeps a newer file spelled alike; a mirror replaces it.
#[test]
fn sync_update_keeps_a_newer_case_twin() {
    let tmp = TempDir::new("sync-case-update");
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let now = std::time::SystemTime::now();
    std::fs::write(src.join("oe-qa-sync-Case.txt"), b"src old").unwrap();
    set_mtime(&src.join("oe-qa-sync-Case.txt"), now - Duration::from_secs(2 * 3600));
    std::fs::write(dst.join("oe-qa-sync-case.txt"), b"dst NEWER edit").unwrap();
    set_mtime(&dst.join("oe-qa-sync-case.txt"), now - Duration::from_secs(60));
    if !dst.join("OE-QA-SYNC-CASE.TXT").exists() {
        return; // Case matters here: two items, nothing to guard.
    }
    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
    let counts = |v: &serde_json::Value| ["copied", "replaced", "deleted", "kept", "errors"].map(|k| v[k].as_u64().unwrap());

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--permanent", "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let summary = tr!("cli.dry_run_sync_summary_update", copied = 0, replaced = 0, deleted = 0, kept = 1, size = format_size_exact(0));
    assert!(out.lines().any(|l| l == summary), "expected {summary:?} in:\n{out}");

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "-u", "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert_eq!(std::fs::read(dst.join("oe-qa-sync-case.txt")).unwrap(), b"dst NEWER edit", "-u must keep the newer file: {v}\n{err}");
    assert_eq!(counts(&v), [0, 0, 0, 1, 0], "{v}");

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert_eq!(std::fs::read(dst.join("oe-qa-sync-case.txt")).unwrap(), b"src old", "a mirror replaces it: {v}\n{err}");
    assert_eq!(counts(&v), [0, 1, 0, 0, 0], "{v}");
}

/// A file at one side and a folder at the other, spelled otherwise: not one item, so not
/// compared. The destination's stays as it was, and the failed copy is an error.
#[test]
fn sync_keeps_a_case_twin_of_the_other_kind() {
    let tmp = TempDir::new("sync-case-kind");
    std::fs::write(tmp.path().join("probe"), b"").unwrap();
    if !tmp.path().join("PROBE").exists() {
        return; // Case matters here: two items, nothing to guard.
    }
    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    // (source file, destination folder) and (source folder, destination file).
    for (case, src_is_dir) in [("file-onto-folder", false), ("folder-onto-file", true)] {
        let (src, dst) = (tmp.path().join(format!("src-{case}")), tmp.path().join(format!("dst-{case}")));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let (src_name, dst_name) = ("oe-qa-sync-X", "oe-qa-sync-x");
        if src_is_dir {
            std::fs::create_dir_all(src.join(src_name)).unwrap();
            std::fs::write(src.join(src_name).join("in.txt"), b"source in").unwrap();
            std::fs::write(dst.join(dst_name), b"dest file").unwrap();
        } else {
            std::fs::write(src.join(src_name), b"source file").unwrap();
            std::fs::create_dir_all(dst.join(dst_name)).unwrap();
            std::fs::write(dst.join(dst_name).join("inner.txt"), b"dest inner").unwrap();
        }
        let before = tree_of(&dst);
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
        let (code, _, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent"]);
        assert_eq!(code, EXIT_ERR, "{case}: the failed copy is an error:\n{err}");
        assert_eq!(tree_of(&dst), before, "{case}: the destination's item stays as it was:\n{err}");
    }
}

/// QA's case: a link at the source (`Lnk`) and a real folder at the destination spelled
/// otherwise (`lnk/…`). As under a link spelled alike, nothing there is deleted.
#[test]
fn sync_leaves_alone_a_destination_folder_whose_case_twin_is_a_source_link() {
    let tmp = TempDir::new("sync-case-src-link");
    let (src, dst, outside) = (tmp.path().join("src"), tmp.path().join("dst"), tmp.path().join("outside"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(dst.join("lnk")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("o.txt"), b"outside").unwrap();
    std::fs::write(dst.join("lnk/oe-qa-sync-keep.txt"), b"keep me").unwrap();
    if !dst.join("LNK").exists() {
        return; // Case matters here: two items, nothing to guard.
    }
    if !try_dir_link(&src.join("Lnk"), &outside) {
        eprintln!("skipped: no link could be made here");
        return;
    }
    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    for path in ["lnk/", "lnk/oe-qa-sync-keep.txt"] {
        let delete = tr!("cli.dry_run_delete_permanent", path);
        assert!(!out.lines().any(|l| l == delete), "{delete:?} must not be planned:\n{out}");
    }
    // One item on both sides, named as the engine spells its row (the destination's here).
    assert!(err.contains(&tr!("cli.notice_skipped_link", path = "lnk")), "{err}");

    let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(dst.join("lnk/oe-qa-sync-keep.txt")).unwrap(), b"keep me", "{out}\n{err}");
    assert_eq!(std::fs::read(outside.join("o.txt")).unwrap(), b"outside");
}

/// QA's case: a link at the destination (`lnk` → a folder outside it) and a real folder at
/// the source spelled otherwise (`Lnk/…`). Nothing is written through the link, as nothing
/// is under a link spelled alike; both end the same, with exit 0 and the link's notice.
#[test]
fn sync_never_writes_through_a_destination_link_spelled_otherwise() {
    let tmp = TempDir::new("sync-case-dest-link");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    if !tmp.path().join("OUTSIDE").exists() {
        return; // Case matters here: two items, nothing to guard.
    }
    let mut s = clean_state();
    s.settings.skip_recycle_bin = true;
    for (case, src_name) in [("otherwise", "Lnk"), ("alike", "lnk")] {
        std::fs::write(outside.join("oe-qa-sync-f.txt"), b"PRECIOUS outside").unwrap();
        let (src, dst) = (tmp.path().join(format!("src-{case}")), tmp.path().join(format!("dst-{case}")));
        std::fs::create_dir_all(src.join(src_name)).unwrap();
        std::fs::write(src.join(src_name).join("oe-qa-sync-f.txt"), b"source f").unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        if !try_dir_link(&dst.join("lnk"), &outside) {
            eprintln!("skipped: no link could be made here");
            return;
        }
        let (src_s, dst_s) = (src.display().to_string(), dst.display().to_string());
        let (code, out, err) = run_on(&mut s, &["sync", &src_s, &dst_s, "--permanent", "--json"]);
        assert_eq!(code, EXIT_OK, "{case}: {err}");
        assert_eq!(std::fs::read(outside.join("oe-qa-sync-f.txt")).unwrap(), b"PRECIOUS outside", "{case}: written through the link:\n{out}\n{err}");
        let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
        assert_eq!(["copied", "replaced", "deleted", "errors"].map(|k| v[k].as_u64().unwrap()), [0, 0, 0, 0], "{case}: {v}");
        assert!(err.contains(&tr!("cli.notice_skipped_link", path = "lnk")), "{case}: {err}");
        assert!(std::fs::symlink_metadata(dst.join("lnk")).is_ok_and(|m| !m.is_dir() || m.file_type().is_symlink()), "{case}: the link stays");
    }
}

#[test]
fn sync_keeps_destination_names_differing_only_in_case_on_dropbox_fake() {
    let fake = DropboxFake::start();
    let email = "cli-sync-case@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let mut s = clean_state();
    s.servers.list = vec![Server::dropbox(email)];

    let tmp = TempDir::new("sync-case-dropbox");
    let src = tmp.path().join("src");
    let seed = tmp.path().join("seed");
    write_case_shape(&src, &seed);
    let area = format!("dropbox-{email}:Area");
    let (code, _, err) = run_on(&mut s, &["copy", &seed.display().to_string(), &area]);
    assert_eq!(code, EXIT_OK, "{err}");

    let (code, out, err) = run_on(&mut s, &["sync", &src.display().to_string(), &area, "--json"]);
    assert_eq!(code, EXIT_OK, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("sync --json");
    assert!(fake.has("/Area/docs/oe-qa-sync-in.txt") && fake.has("/Area/oe-qa-sync-case.txt"), "dest must not end empty: {v}\n{err}");
    assert_eq!(fake.content("/Area/docs/oe-qa-sync-in.txt"), b"source in");
    assert_eq!(fake.content("/Area/oe-qa-sync-case.txt"), b"source case");
    assert_eq!(["copied", "replaced", "deleted", "errors"].map(|k| v[k].as_u64().unwrap()), [0, 2, 0, 0], "{v}");
}

#[test]
fn sync_and_check_say_a_file_is_not_a_folder() {
    let tmp = TempDir::new("sync-file-arg");
    let file = tmp.path().join("one.txt");
    std::fs::write(&file, b"x").unwrap();
    let (file_s, dir_s) = (file.display().to_string(), tmp.path().join("d").display().to_string());
    let mut s = clean_state();
    let (code, _, err) = run_on(&mut s, &["sync", &file_s, &dir_s]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tr!("cli.sync_source_is_file", path = file_s)), "{err}");
    assert!(!tmp.path().join("d").exists());
    let (code, _, err) = run_on(&mut s, &["check", &file_s, &tmp.path().display().to_string()]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&tr!("cli.check_path_is_file", path = file_s)), "{err}");
}

const CHILD_SRC: &str = "OE_CLI_SYNC_CHILD_SRC";
const CHILD_DEST: &str = "OE_CLI_SYNC_CHILD_DEST";

/// A `--dry-run` to an absent destination whose source holds the system temp folder (a
/// home folder, a drive root): nothing may be made in the source, and nothing may stand
/// for the destination there. The temp folder is the process's, so the run happens in a
/// child process of this test binary with TMP and TEMP inside the source; the other tests,
/// running at the same time, keep theirs.
#[test]
fn sync_dry_run_to_absent_dest_with_temp_inside_src() {
    let tmp = TempDir::new("sync-temp-inside");
    let src = tmp.path().join("src");
    let inner_temp = src.join("tmp");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(&inner_temp).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"beta").unwrap();
    let dest = tmp.path().join("absent");

    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "cli::tests::sync_dry_run_child_with_temp_inside_src", "--nocapture", "--test-threads=1"])
        .env("TMP", &inner_temp)
        .env("TEMP", &inner_temp)
        .env("TMPDIR", &inner_temp)
        .env(CHILD_SRC, &src)
        .env(CHILD_DEST, &dest)
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&child.stdout), String::from_utf8_lossy(&child.stderr));
    assert!(child.status.success(), "{said}");
    assert!(said.contains("1 passed"), "the child must have run the check:\n{said}");
    assert!(!dest.exists());
}

/// Run only by [`sync_dry_run_to_absent_dest_with_temp_inside_src`], in a child process;
/// does nothing without its variables.
#[test]
#[ignore]
fn sync_dry_run_child_with_temp_inside_src() {
    let (Some(src), Some(dest)) = (std::env::var_os(CHILD_SRC), std::env::var_os(CHILD_DEST)) else { return };
    let (src, dest) = (PathBuf::from(src), PathBuf::from(dest));
    assert!(std::env::temp_dir().starts_with(&src), "temp {} must be inside {}", std::env::temp_dir().display(), src.display());
    let mut s = clean_state();
    let before = tree_of(&src);
    let (code, out, err) = run_on(&mut s, &["sync", &src.display().to_string(), &dest.display().to_string(), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    for path in ["a.txt", "sub/", "sub/b.txt"] {
        let line = tr!("cli.dry_run_sync_copy", path);
        assert!(out.lines().any(|l| l == line), "expected {line:?} in:\n{out}");
    }
    assert_eq!(tree_of(&src), before, "the source must not change");
    assert!(!dest.exists(), "--dry-run must not create the destination");
}

#[test]
fn sync_reports_max_depth_like_check() {
    let tmp = TempDir::new("sync-max-depth");
    let tree = tmp.path().join("t");
    let other = tmp.path().join("o");
    std::fs::create_dir_all(&other).unwrap();
    let mut cur = tree.clone();
    for _ in 0..66 {
        cur = cur.join("a");
    }
    std::fs::create_dir_all(&cur).unwrap();
    let mut s = clean_state();
    let notice = tr!("cli.notice_max_depth", max = sync::MAX_DEPTH);
    let (code, _, err) = run_on(&mut s, &["sync", &tree.display().to_string(), &other.display().to_string(), "--dry-run"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(err.matches(&notice).count(), 1, "expected notice once in sync stderr:\n{err}");
}

fn segs(path: &[&str]) -> Vec<String> {
    path.iter().map(|p| p.to_string()).collect()
}

/// Server `NAS` holding encrypted folder `Docs/Private`.
fn nas_with_private() -> (State, Server, Server) {
    let nas = Server {
        id: "nas".into(),
        name: "NAS".into(),
        protocol: Protocol::Sftp,
        brand: None,
        host: "10.0.0.1".into(),
        port: 22,
        user: "ana".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        connections: 4,
        implicit: false,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    };
    let private = crate::encrypted::folder_on(&nas, segs(&["Docs", "Private"]), "Private".into());
    let mut s = clean_state();
    s.servers.list = vec![nas.clone(), private.clone()];
    (s, nas, private)
}

/// An encrypted folder isn't a remote of its own, as it isn't an account on the Accounts
/// page: it's reached through the folder that holds it.
#[test]
fn an_encrypted_folder_is_not_a_remote() {
    let (mut s, _, private) = nas_with_private();
    let (code, out, err) = run_on(&mut s, &["listremotes", "--long"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("NAS:"), "{out}");
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(find_remote(&s, &server_remote_name(&private)).is_err());
}

/// A server path at or inside a kept encrypted folder is that encrypted folder's own place,
/// the path below it kept; shown, it's the place it's kept; one beside it stays as stored;
/// and a folder copied into the encrypted folder it holds is a copy into itself.
#[test]
fn a_server_path_in_an_encrypted_folder_goes_into_it() {
    let (s, nas, private) = nas_with_private();
    let place = |rel: &str| server_place(&s, &nas, rel, rel).unwrap();
    let (loc, server, path) = place("Docs/Private/Sub/x");
    assert_eq!(loc, servers::folder(&private, segs(&["Sub", "x"])));
    assert_eq!((server.id.as_str(), path), (private.id.as_str(), segs(&["Sub", "x"])));
    assert_eq!(place("Docs/Private").0, servers::folder(&private, Vec::new()));
    assert_eq!(place("Docs/Other").0, servers::folder(&nas, segs(&["Docs", "Other"])));
    assert_eq!(place("Docs/PrivateX").0, servers::folder(&nas, segs(&["Docs", "PrivateX"])));
    assert_eq!(display_location(&place("Docs/Private/Sub").0), "NAS:Docs/Private/Sub");
    let docs = servers::folder(&nas, segs(&["Docs"]));
    assert_eq!(check_dest_relation(&docs, true, &place("Docs/Private/Sub").0).unwrap_err(), t!("cli.dest_inside_source"));
    assert!(check_dest_relation(&docs, true, &place("Other").0).is_ok());
    // Read as typed: `.` steps dropped, `..` ones refused; other capitals refused too.
    assert_eq!(place("Docs/./Private/Sub").0, servers::folder(&private, segs(&["Sub"])));
    assert_eq!(server_place(&s, &nas, "Docs/X/../Private", "p").unwrap_err(), tr!("cli.invalid_remote_address", path = "p"));
    let other_case = tr!("cli.encrypted_folder_spelled_differently", path = "p", kept = "NAS:Docs/Private");
    assert_eq!(server_place(&s, &nas, "docs/PRIVATE/Sub", "p").unwrap_err(), other_case);
    assert_eq!(server_place(&s, &nas, "Docs/private", "p").unwrap_err(), other_case);
}

/// Through the command line, a kept encrypted folder is used as the app uses it: a copy
/// into it is stored encrypted, listed and read back under its real names, an item in it
/// is the encrypted folder's, the folder itself an item of the one holding it, and a file
/// deleted in it goes through its encryption.
#[test]
fn a_kept_encrypted_folder_is_used_through_its_encryption() {
    let fake = DropboxFake::start();
    let email = "cli-crypt@cli.teste";
    openexplorer_dropbox::account::adopt(email, Arc::new(fake.account()));
    let account = Server::dropbox(email);
    fake.make_dir("/Docs/Private");
    let private = Server {
        id: format!("teste-cli-crypt-{}", std::process::id()),
        ..crate::encrypted::folder_on(&account, segs(&["Docs", "Private"]), "Private".into())
    };
    openexplorer_remote::store::hold(&private.id, "s3nha");
    let mut s = clean_state();
    s.servers.list = vec![account.clone(), private.clone()];

    let tmp = TempDir::new("crypt");
    let src = tmp.path().join("up");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("secret.txt"), b"plain words").unwrap();
    let inside = format!("dropbox-{email}:Docs/Private");
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &inside]);
    assert_eq!(code, EXIT_OK, "{err}");
    // Stored under a name and with bytes only its password reads.
    assert!(!fake.has("/Docs/Private/secret.txt"));
    let stored = servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_ne!(fake.content(&format!("/Docs/Private/{}", stored[0].name)), b"plain words");

    let (code, out, err) = run_on(&mut s, &["lsf", &inside]);
    assert_eq!((code, out.trim()), (EXIT_OK, "secret.txt"), "{err}");
    let down = tmp.path().join("down");
    let (code, _, err) = run_on(&mut s, &["copy", &inside, &down.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("secret.txt")).unwrap(), b"plain words");
    // Moved to another place under a new name, it's copied there as the app copies it (its
    // stored files, as kept), the original left in place.
    let got = tmp.path().join("got");
    let (code, _, err) = run_on(&mut s, &["moveto", &inside, &got.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(err.contains(&*t!("encrypted.copying_not_moving_it_holds")), "{err}");
    let copied: Vec<_> = std::fs::read_dir(&got).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(copied, [std::ffi::OsString::from(&stored[0].name)]);
    assert_eq!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().len(), 1);
    // One whose password isn't kept here says so.
    fake.make_dir("/Docs/Locked");
    let locked = Server { id: format!("{}-locked", private.id), ..crate::encrypted::folder_on(&account, segs(&["Docs", "Locked"]), "Locked".into()) };
    s.servers.list.push(locked);
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("dropbox-{email}:Docs/Locked")]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&*t!("remote.crypt_password_needed")), "{err}");
    assert!(!fake.has("/Docs/Locked/secret.txt"));
    // One whose kept password no longer opens it (rewritten with another): nothing written.
    openexplorer_remote::store::hold(&private.id, "other");
    s.servers.pool.forget(&private.id);
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("{inside}/Sub")]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&*t!("remote.crypt_wrong_password")), "{err}");
    assert_eq!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().len(), 1);
    openexplorer_remote::store::hold(&private.id, "s3nha");
    s.servers.pool.forget(&private.id);
    // Spelled with other capitals, which Dropbox takes for the same folder: refused.
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), &format!("dropbox-{email}:docs/private")]);
    assert_eq!(code, EXIT_ERR, "{err}");
    assert!(err.contains(&format!("dropbox-{email}:Docs/Private")), "{err}");
    assert!(!fake.has("/Docs/Private/secret.txt"));
    assert_eq!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().len(), 1);
    // The folder itself named so, to move or delete it: refused too.
    let other_case = tr!("cli.encrypted_folder_spelled_differently", path = format!("dropbox-{email}:docs/private"), kept = inside.clone());
    assert_eq!(resolve_item(&mut s, &format!("dropbox-{email}:docs/private")).unwrap_err(), other_case);

    let (parent, item) = resolve_item(&mut s, &format!("{inside}/secret.txt")).unwrap();
    assert_eq!((parent, item.name.as_str()), (servers::folder(&private, Vec::new()), "secret.txt"));
    let (parent, item) = resolve_item(&mut s, &inside).unwrap();
    assert_eq!((parent, item.name.as_str(), item.is_dir), (servers::folder(&account, segs(&["Docs"])), "Private", true));

    let (code, _, err) = run_on(&mut s, &["deletefile", &format!("{inside}/secret.txt"), "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(servers::with(&s.servers.pool, &account, |c| c.list("/Docs/Private")).unwrap().is_empty());
    assert!(fake.has("/Docs/Private"));
}

#[test]
fn open_with_handles_uri_args_parsing_and_refusals() {
    assert!(!handles(&s_vec(&["openexplorer://open?path=C:/tmp"])));
    assert!(!handles(&s_vec(&["OpenExplorer://search?q=notes"])));
    assert!(handles(&s_vec(&["open-with", "notepad.exe", "a.txt"])));

    assert_eq!(
        parse_args(&s_vec(&["open-with", "--help"])),
        Ok(Command::Help(HelpTopic::OpenWith))
    );
    assert_eq!(
        parse_args(&s_vec(&["open-with", "notepad.exe", "a.txt", "b.txt"])),
        Ok(Command::OpenWith {
            app: "notepad.exe".into(),
            paths: s_vec(&["a.txt", "b.txt"]),
        })
    );
    assert!(parse_args(&s_vec(&["open-with", "notepad.exe"])).is_err());
    assert!(parse_args(&s_vec(&["open-with", "--unknown", "a.txt"])).is_err());

    let tmp = TempDir::new("cli-open-with");
    let dir = tmp.path().join("folder");
    std::fs::create_dir_all(&dir).unwrap();
    let file = tmp.path().join("note.txt");
    std::fs::write(&file, b"hello").unwrap();

    let mut s = clean_state();
    let (code, _, err) = run_on(&mut s, &["open-with", "app.exe", &dir.display().to_string()]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains(&tr!("cli.expected_file_not_folder", path = dir.display())), "{err}");

    let missing = tmp.path().join("missing.txt");
    let (code, _, err) = run_on(&mut s, &["open-with", "app.exe", &missing.display().to_string()]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains(&tr!("cli.path_not_found", path = missing.display())), "{err}");

    let (code, _, err) = run_on(&mut s, &["open-with", "app.exe", "gdrive-a@b.com:note.txt"]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains(&*t!("open_with.only_local_files")), "{err}");
}

#[cfg(unix)]
#[test]
fn open_with_starts_the_program_or_fails() {
    let tmp = TempDir::new("cli-open-with-start");
    let [from, to] = ["a b.txt", "-c.txt"].map(|n| tmp.path().join(n));
    std::fs::write(&from, b"opened").unwrap();
    std::fs::write(&to, b"").unwrap();
    let [from_arg, to_arg] = [&from, &to].map(|p| p.display().to_string());

    let mut s = clean_state();
    let (code, _, err) = run_on(&mut s, &["open-with", "cp", &from_arg, &to_arg]);
    assert_eq!(code, EXIT_OK, "{err}");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::fs::read(&to).unwrap() != b"opened" && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(std::fs::read(&to).unwrap(), b"opened");

    let (code, _, err) = run_on(&mut s, &["open-with", &from_arg, &to_arg]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains(&from_arg), "{err}");
}

#[test]
fn touch_creates_empty_files_and_refuses_existing() {
    let tmp = TempDir::new("cli-touch");
    let f1 = tmp.path().join("alpha.txt");
    let f2 = tmp.path().join("beta.md");
    let mut s = clean_state();

    let (code, _, err) = run_on(&mut s, &["touch", &f1.display().to_string(), &f2.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(f1.is_file() && std::fs::metadata(&f1).unwrap().len() == 0);
    assert!(f2.is_file() && std::fs::metadata(&f2).unwrap().len() == 0);

    // Existing file must fail and not overwrite content.
    std::fs::write(&f1, b"preserve").unwrap();
    let (code, _, err) = run_on(&mut s, &["touch", &f1.display().to_string()]);
    assert_eq!(code, EXIT_ERR);
    assert!(!err.is_empty());
    assert_eq!(std::fs::read(&f1).unwrap(), b"preserve");

    // Missing file argument -> EXIT_USAGE.
    let (code, _, _) = run_on(&mut s, &["touch"]);
    assert_eq!(code, EXIT_USAGE);
}

#[test]
fn compress_and_extract_round_trip_and_usage_guards() {
    let tmp = TempDir::new("cli-archive");
    let src_dir = tmp.path().join("docs");
    std::fs::create_dir_all(src_dir.join("nested")).unwrap();
    std::fs::write(tmp.path().join("top.txt"), b"top-content").unwrap();
    std::fs::write(src_dir.join("nested/inner.txt"), b"inner-content").unwrap();

    let mut s = clean_state();

    // compress destination without .zip -> EXIT_USAGE.
    let bad_dest = tmp.path().join("out.tar");
    let (code, _, _) = run_on(
        &mut s,
        &["compress", &tmp.path().join("top.txt").display().to_string(), &bad_dest.display().to_string()],
    );
    assert_eq!(code, EXIT_USAGE);
    assert!(!bad_dest.exists());

    // compress into .zip succeeds.
    let archive_zip = tmp.path().join("bundle.zip");
    let (code, _, err) = run_on(
        &mut s,
        &[
            "compress",
            &tmp.path().join("top.txt").display().to_string(),
            &src_dir.display().to_string(),
            &archive_zip.display().to_string(),
        ],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(archive_zip.is_file());

    // compress refuses to overwrite existing .zip.
    let before_zip = std::fs::read(&archive_zip).unwrap();
    let (code, _, _) = run_on(
        &mut s,
        &["compress", &tmp.path().join("top.txt").display().to_string(), &archive_zip.display().to_string()],
    );
    assert_eq!(code, EXIT_ERR);
    assert_eq!(std::fs::read(&archive_zip).unwrap(), before_zip);

    // extract with both [dest] and --here -> EXIT_USAGE.
    let explicit_dest = tmp.path().join("explicit");
    let (code, _, _) = run_on(
        &mut s,
        &["extract", &archive_zip.display().to_string(), &explicit_dest.display().to_string(), "--here"],
    );
    assert_eq!(code, EXIT_USAGE);

    // default extract puts contents into folder named after archive (`bundle/`).
    let (code, _, err) = run_on(&mut s, &["extract", &archive_zip.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    let default_out = tmp.path().join("bundle");
    assert_eq!(std::fs::read(default_out.join("top.txt")).unwrap(), b"top-content");
    assert_eq!(
        std::fs::read(default_out.join("docs/nested/inner.txt")).unwrap(),
        b"inner-content"
    );

    // extract into explicit [dest] succeeds.
    let (code, _, err) = run_on(
        &mut s,
        &["extract", &archive_zip.display().to_string(), &explicit_dest.display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(explicit_dest.join("top.txt")).unwrap(), b"top-content");

    // extract --here refuses overwrite when top.txt already exists beside archive.
    let (code, _, _) = run_on(&mut s, &["extract", &archive_zip.display().to_string(), "--here"]);
    assert_eq!(code, EXIT_ERR);

    // extract --here in clean folder unpacks directly into parent folder.
    let here_dir = tmp.path().join("here_dir");
    std::fs::create_dir_all(&here_dir).unwrap();
    let here_zip = here_dir.join("bundle.zip");
    std::fs::copy(&archive_zip, &here_zip).unwrap();
    let (code, _, err) = run_on(&mut s, &["extract", &here_zip.display().to_string(), "--here"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(here_dir.join("top.txt")).unwrap(), b"top-content");

    // Zip-Slip path traversal in a crafted .zip is refused.
    let evil_zip = tmp.path().join("evil.zip");
    write_stored_zip(&evil_zip, &[("../escape.txt", b"pwn")]);
    let safe_dest = tmp.path().join("safe_dest");
    let (code, _, _) = run_on(
        &mut s,
        &["extract", &evil_zip.display().to_string(), &safe_dest.display().to_string()],
    );
    assert_eq!(code, EXIT_ERR);
    assert!(!tmp.path().join("escape.txt").exists());
}

fn write_stored_zip(path: &Path, entries: &[(&str, &[u8])]) {
    use std::io::Write as _;
    let mut data = Vec::new();
    let mut central = Vec::new();
    for (name, body) in entries {
        let name_bytes = name.as_bytes();
        let crc = crc32fast::hash(body);
        let len = body.len() as u32;
        let offset = data.len() as u32;
        data.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        data.extend_from_slice(&20u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(&crc.to_le_bytes());
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        data.extend_from_slice(name_bytes);
        data.extend_from_slice(body);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = data.len() as u32;
    let cd_size = central.len() as u32;
    data.extend_from_slice(&central);
    data.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    data.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    data.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    data.extend_from_slice(&cd_size.to_le_bytes());
    data.extend_from_slice(&cd_offset.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    let mut f = std::fs::File::create(path).unwrap();
    f.write_all(&data).unwrap();
}

#[test]
fn touch_preflight_refuses_multi_target_before_creating_any_file() {
    let tmp = TempDir::new("cli-touch-preflight");
    let fresh = tmp.path().join("fresh.txt");
    let existing = tmp.path().join("existing.txt");
    std::fs::write(&existing, b"keep").unwrap();
    let mut s = clean_state();

    let (code, _, _) = run_on(
        &mut s,
        &["touch", &fresh.display().to_string(), &existing.display().to_string()],
    );
    assert_eq!(code, EXIT_ERR);
    assert!(!fresh.exists(), "preflight failure on existing second arg must not create first file");
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep");

    // Whitespace-only remote leaf is refused before creating any prior arg.
    s.servers.list.push(openexplorer_remote::Server {
        id: "s1".into(),
        name: "NAS".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "127.0.0.1".into(),
        port: 22,
        user: "u".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        implicit: false,
        connections: 0,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    });
    let (code, _, _) = run_on(&mut s, &["touch", &fresh.display().to_string(), "NAS:   "]);
    assert_eq!(code, EXIT_ERR);
    assert!(!fresh.exists());
}

#[test]
fn extract_here_non_first_conflict_leaves_no_partial_files_and_rejects_remote_archive() {
    let tmp = TempDir::new("cli-extract-atomic");
    let here_dir = tmp.path().join("here");
    std::fs::create_dir_all(&here_dir).unwrap();
    std::fs::write(here_dir.join("b.txt"), b"existing-b").unwrap();

    let conflict_zip = tmp.path().join("two.zip");
    write_stored_zip(&conflict_zip, &[("a.txt", b"new-a"), ("b.txt", b"new-b")]);
    let here_zip = here_dir.join("two.zip");
    std::fs::copy(&conflict_zip, &here_zip).unwrap();

    let mut s = clean_state();
    let (code, _, _) = run_on(&mut s, &["extract", &here_zip.display().to_string(), "--here"]);
    assert_eq!(code, EXIT_ERR);
    assert!(!here_dir.join("a.txt").exists(), "non-first conflict must leave zero partial files");
    assert_eq!(std::fs::read(here_dir.join("b.txt")).unwrap(), b"existing-b");

    // Multi-source compress from two directories keeps both entries cleanly.
    let dir_a = tmp.path().join("dir_a");
    let dir_b = tmp.path().join("dir_b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("alpha.txt"), b"from-a").unwrap();
    std::fs::write(dir_b.join("beta.txt"), b"from-b").unwrap();
    let multi_zip = tmp.path().join("multi.zip");
    let (code, _, err) = run_on(
        &mut s,
        &[
            "compress",
            &dir_a.join("alpha.txt").display().to_string(),
            &dir_b.join("beta.txt").display().to_string(),
            &multi_zip.display().to_string(),
        ],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(multi_zip.is_file());
    let multi_out = tmp.path().join("multi_out");
    let (code, _, err) = run_on(
        &mut s,
        &["extract", &multi_zip.display().to_string(), &multi_out.display().to_string()],
    );
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(multi_out.join("alpha.txt")).unwrap(), b"from-a");
    assert_eq!(std::fs::read(multi_out.join("beta.txt")).unwrap(), b"from-b");

    // Remote paths are cleanly refused for archive commands (local only).
    s.servers.list.push(openexplorer_remote::Server {
        id: "s1".into(),
        name: "NAS".into(),
        protocol: openexplorer_remote::Protocol::Sftp,
        brand: None,
        host: "127.0.0.1".into(),
        port: 22,
        user: "u".into(),
        root: "/".into(),
        key: None,
        host_key: None,
        cert: None,
        implicit: false,
        connections: 0,
        base_id: String::new(),
        base_path: Vec::new(),
        base: None,
    });
    let (code, _, err) = run_on(&mut s, &["extract", "NAS:/pack.zip"]);
    assert_eq!(code, EXIT_ERR);
    assert_eq!(err.trim(), tr!("cli.archive_local_only", path = "NAS:/pack.zip"));

    // Bare root source returns invalid_archive_source instead of cant_delete_root.
    let root_path = crate::test_path("").display().to_string();
    let (code, _, err) = run_on(&mut s, &["extract", &root_path]);
    assert_eq!(code, EXIT_ERR);
    assert_eq!(err.trim(), tr!("cli.invalid_archive_source", path = &root_path));
}

#[test]
fn extract_cli_handles_tar_zst_and_zst_and_refuses_traversal() {
    let tmp = TempDir::new("cli-zst");
    let mut s = clean_state();

    // Valid .tar.zst: default folder, explicit dest, --here overwrite guard.
    let tz = tmp.path().join("pkg.tar.zst");
    crate::archive::build_test_tar_zst(
        &tz,
        &[("hello.txt", "", b'0', b"world"), ("dir/inner.txt", "", b'0', b"inside")],
    );

    let (code, _, err) = run_on(&mut s, &["extract", &tz.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(tmp.path().join("pkg/hello.txt")).unwrap(), b"world");
    assert_eq!(std::fs::read(tmp.path().join("pkg/dir/inner.txt")).unwrap(), b"inside");

    let explicit = tmp.path().join("explicit");
    let (code, _, err) = run_on(&mut s, &["extract", &tz.display().to_string(), &explicit.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(explicit.join("hello.txt")).unwrap(), b"world");

    std::fs::write(tmp.path().join("hello.txt"), b"existing").unwrap();
    let (code, _, _) = run_on(&mut s, &["extract", &tz.display().to_string(), "--here"]);
    assert_eq!(code, EXIT_ERR);
    assert_eq!(std::fs::read(tmp.path().join("hello.txt")).unwrap(), b"existing");

    // Traversal in .tar.zst is refused without writing outside.
    let evil_tz = tmp.path().join("evil.tar.zst");
    crate::archive::build_test_tar_zst(&evil_tz, &[("../escaped.txt", "", b'0', b"nope")]);
    let safe = tmp.path().join("safe");
    let (code, _, _) = run_on(&mut s, &["extract", &evil_tz.display().to_string(), &safe.display().to_string()]);
    assert_eq!(code, EXIT_ERR);
    assert!(!tmp.path().join("escaped.txt").exists());

    // Valid plain .zst: default folder, --here, overwrite guard.
    let zst_dir = tmp.path().join("single");
    std::fs::create_dir_all(&zst_dir).unwrap();
    let zst = zst_dir.join("note.txt.zst");
    std::fs::write(&zst, rune_zstd::compress(b"plain zstd body", 3)).unwrap();

    let (code, _, err) = run_on(&mut s, &["extract", &zst.display().to_string()]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(zst_dir.join("note.txt/note.txt")).unwrap(), b"plain zstd body");

    let here_zst_dir = tmp.path().join("single-here");
    std::fs::create_dir_all(&here_zst_dir).unwrap();
    let here_zst = here_zst_dir.join("note.txt.zst");
    std::fs::copy(&zst, &here_zst).unwrap();
    let (code, _, err) = run_on(&mut s, &["extract", &here_zst.display().to_string(), "--here"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(here_zst_dir.join("note.txt")).unwrap(), b"plain zstd body");

    // Overwrite refused when target exists.
    let (code, _, _) = run_on(&mut s, &["extract", &here_zst.display().to_string(), "--here"]);
    assert_eq!(code, EXIT_ERR);
}
