use openexplorer_i18n::{t, tr};

use crate::settings::MAX_AT_ONCE;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HelpTopic {
    Main,
    Version,
    ListRemotes,
    Lsf,
    LsJson,
    Lsd,
    Ls,
    Lsl,
    Size,
    About,
    Check,
    Speedtest,
    Mkdir,
    OpenWith,
    Touch,
    Extract,
    Compress,
    Copy,
    CopyTo,
    Move,
    MoveTo,
    Sync,
    DeleteFile,
    Purge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Filter {
    All,
    DirsOnly,
    FilesOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ParsedTransfer {
    pub(super) source: String,
    pub(super) dest: String,
    pub(super) transfers: Option<u8>,
    pub(super) verbose: bool,
    pub(super) progress: bool,
    pub(super) update: bool,
    pub(super) dry_run: bool,
    pub(super) json: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Version,
    Help(HelpTopic),
    ListRemotes { long: bool },
    Lsf { path: String, filter: Filter, recursive: bool, max_depth: Option<usize> },
    LsJson { path: String, recursive: bool, max_depth: Option<usize> },
    Lsd { path: String, recursive: bool, max_depth: Option<usize> },
    Ls { path: String, max_depth: Option<usize> },
    Lsl { path: String, max_depth: Option<usize> },
    Size { path: String, json: bool },
    About { remote: String, json: bool },
    Check { source: String, dest: String, one_way: bool },
    Speedtest { target: String, size: u64, files: usize, transfers: Option<u8>, json: bool },
    Mkdir { path: String },
    OpenWith { app: String, paths: Vec<String> },
    Touch { paths: Vec<String> },
    Extract { archive: String, dest: Option<String>, here: bool },
    Compress { sources: Vec<String>, dest: String },
    Copy(ParsedTransfer),
    CopyTo(ParsedTransfer),
    Move(ParsedTransfer),
    MoveTo(ParsedTransfer),
    Sync { source: String, dest: String, dry_run: bool, update: bool, permanent: bool, json: bool },
    DeleteFile { path: String, dry_run: bool, permanent: bool },
    Purge { path: String, dry_run: bool, permanent: bool },
}

fn help_flag(arg: &str) -> bool {
    matches!(arg, "--help" | "-h")
}

fn topic_for(cmd: &str) -> Option<HelpTopic> {
    Some(match cmd {
        "version" => HelpTopic::Version,
        "listremotes" => HelpTopic::ListRemotes,
        "lsf" => HelpTopic::Lsf,
        "lsjson" => HelpTopic::LsJson,
        "lsd" => HelpTopic::Lsd,
        "ls" => HelpTopic::Ls,
        "lsl" => HelpTopic::Lsl,
        "size" => HelpTopic::Size,
        "about" => HelpTopic::About,
        "check" => HelpTopic::Check,
        "speedtest" => HelpTopic::Speedtest,
        "mkdir" => HelpTopic::Mkdir,
        "open-with" => HelpTopic::OpenWith,
        "touch" => HelpTopic::Touch,
        "extract" => HelpTopic::Extract,
        "compress" => HelpTopic::Compress,
        "copy" => HelpTopic::Copy,
        "copyto" => HelpTopic::CopyTo,
        "move" => HelpTopic::Move,
        "moveto" => HelpTopic::MoveTo,
        "sync" => HelpTopic::Sync,
        "deletefile" => HelpTopic::DeleteFile,
        "purge" => HelpTopic::Purge,
        _ => return None,
    })
}

/// Parses `--flag value` or `--flag=value` at `rest[*i]`, advancing `*i` when matched.
fn take_flag_value<'a>(
    rest: &'a [String],
    i: &mut usize,
    flag: &str,
    missing: impl FnOnce() -> String,
) -> Option<Result<&'a str, String>> {
    let arg = rest[*i].as_str();
    if arg == flag {
        return Some(match rest.get(*i + 1) {
            Some(val) => {
                *i += 2;
                Ok(val.as_str())
            }
            None => Err(missing()),
        });
    }
    let val = arg.strip_prefix(flag)?.strip_prefix('=')?;
    *i += 1;
    Some(Ok(val))
}

fn err_missing_arg(command: &str) -> String {
    err_missing_arg_with(command, &cli_name())
}

pub(super) fn err_missing_arg_with(command: &str, name: &str) -> String {
    tr!("cli.missing_argument", command, name)
}

fn err_too_many_args(command: &str) -> String {
    err_too_many_args_with(command, &cli_name())
}

pub(super) fn err_too_many_args_with(command: &str, name: &str) -> String {
    tr!("cli.too_many_arguments", command, name)
}

pub(super) fn err_unknown_remote_with(remote: &str, name: &str) -> String {
    tr!("cli.unknown_remote", remote, name)
}

pub(super) fn parse_args(args: &[String]) -> Result<Command, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(Command::Help(HelpTopic::Main));
    };
    let first = first.as_str();
    if matches!(first, "--version" | "-V") {
        if let Some(bad) = rest.first() {
            return Err(if bad.starts_with('-') {
                tr!("cli.unknown_flag", flag = bad)
            } else {
                err_too_many_args("version")
            });
        }
        return Ok(Command::Version);
    }
    if matches!(first, "help" | "--help" | "-h") {
        let topic = match rest.first().map(String::as_str) {
            None | Some("help") => HelpTopic::Main,
            Some(other) => topic_for(other).ok_or_else(|| tr!("cli.unknown_command", command = other))?,
        };
        if rest.len() > 1 {
            return Err(err_too_many_args("help"));
        }
        return Ok(Command::Help(topic));
    }
    if let Some(topic) = topic_for(first)
        && rest.iter().any(|a| help_flag(a))
    {
        return Ok(Command::Help(topic));
    }
    match first {
        "version" => {
            if let Some(bad) = rest.first() {
                return Err(if bad.starts_with('-') {
                    tr!("cli.unknown_flag", flag = bad)
                } else {
                    err_too_many_args("version")
                });
            }
            Ok(Command::Version)
        }
        "listremotes" => {
            let mut long = false;
            for arg in rest {
                match arg.as_str() {
                    "--long" => long = true,
                    s if s.starts_with('-') => return Err(tr!("cli.unknown_flag", flag = s)),
                    _ => return Err(err_too_many_args("listremotes")),
                }
            }
            Ok(Command::ListRemotes { long })
        }
        "lsf" => {
            let l = parse_list_args("lsf", true, true, rest)?;
            Ok(Command::Lsf { path: l.path, filter: l.filter, recursive: l.recursive, max_depth: l.max_depth })
        }
        "lsjson" => {
            let l = parse_list_args("lsjson", false, true, rest)?;
            Ok(Command::LsJson { path: l.path, recursive: l.recursive, max_depth: l.max_depth })
        }
        "lsd" => {
            let l = parse_list_args("lsd", false, true, rest)?;
            Ok(Command::Lsd { path: l.path, recursive: l.recursive, max_depth: l.max_depth })
        }
        "ls" => {
            let l = parse_list_args("ls", false, false, rest)?;
            Ok(Command::Ls { path: l.path, max_depth: l.max_depth })
        }
        "lsl" => {
            let l = parse_list_args("lsl", false, false, rest)?;
            Ok(Command::Lsl { path: l.path, max_depth: l.max_depth })
        }
        "size" => {
            let (path, json) = parse_single_path_json("size", rest)?;
            Ok(Command::Size { path, json })
        }
        "about" => {
            let (remote, json) = parse_single_path_json("about", rest)?;
            Ok(Command::About { remote, json })
        }
        "check" => {
            let (source, dest, one_way) = parse_check_args(rest)?;
            Ok(Command::Check { source, dest, one_way })
        }
        "speedtest" => parse_speedtest_args(rest),
        "mkdir" => Ok(Command::Mkdir { path: parse_single_path("mkdir", rest)? }),
        "open-with" => parse_open_with_args(rest),
        "touch" => Ok(Command::Touch { paths: parse_touch_args(rest)? }),
        "extract" => {
            let (archive, dest, here) = parse_extract_args(rest)?;
            Ok(Command::Extract { archive, dest, here })
        }
        "compress" => {
            let (sources, dest) = parse_compress_args(rest)?;
            Ok(Command::Compress { sources, dest })
        }
        "copy" => Ok(Command::Copy(parse_transfer_args("copy", false, rest)?)),
        "copyto" => Ok(Command::CopyTo(parse_transfer_args("copyto", false, rest)?)),
        "move" => Ok(Command::Move(parse_transfer_args("move", true, rest)?)),
        "moveto" => Ok(Command::MoveTo(parse_transfer_args("moveto", true, rest)?)),
        "sync" => parse_sync_args(rest),
        "deletefile" => {
            let (path, dry_run, permanent) = parse_delete_args("deletefile", rest)?;
            Ok(Command::DeleteFile { path, dry_run, permanent })
        }
        "purge" => {
            let (path, dry_run, permanent) = parse_delete_args("purge", rest)?;
            Ok(Command::Purge { path, dry_run, permanent })
        }
        other => Err(tr!("cli.unknown_command", command = other)),
    }
}

struct ParsedList {
    path: String,
    filter: Filter,
    recursive: bool,
    max_depth: Option<usize>,
}

fn parse_max_depth(raw: &str) -> Result<usize, String> {
    parse_positive_usize(raw, || tr!("cli.invalid_max_depth", value = raw))
}

fn parse_list_args(command: &str, allow_filters: bool, allow_recursive: bool, rest: &[String]) -> Result<ParsedList, String> {
    let mut dirs_only = false;
    let mut files_only = false;
    let mut recursive = false;
    let mut max_depth: Option<usize> = None;
    let mut path: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if allow_filters && arg == "--dirs-only" {
            dirs_only = true;
            i += 1;
        } else if allow_filters && arg == "--files-only" {
            files_only = true;
            i += 1;
        } else if allow_recursive && (arg == "-R" || arg == "--recursive") {
            recursive = true;
            i += 1;
        } else if let Some(val) = take_flag_value(rest, &mut i, "--max-depth", || t!("cli.missing_max_depth_value").into()) {
            max_depth = Some(parse_max_depth(val?)?);
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if path.is_some() {
            return Err(err_too_many_args(command));
        } else {
            path = Some(rest[i].clone());
            i += 1;
        }
    }
    if dirs_only && files_only {
        return Err(t!("cli.dirs_and_files_only").into());
    }
    let path = path.ok_or_else(|| err_missing_arg(command))?;
    let filter = if dirs_only {
        Filter::DirsOnly
    } else if files_only {
        Filter::FilesOnly
    } else {
        Filter::All
    };
    Ok(ParsedList { path, filter, recursive, max_depth })
}

fn parse_single_path_json(command: &str, rest: &[String]) -> Result<(String, bool), String> {
    let mut path: Option<String> = None;
    let mut json = false;
    for arg in rest {
        if arg == "--json" {
            json = true;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if path.is_some() {
            return Err(err_too_many_args(command));
        } else {
            path = Some(arg.clone());
        }
    }
    let path = path.ok_or_else(|| err_missing_arg(command))?;
    Ok((path, json))
}

fn parse_check_args(rest: &[String]) -> Result<(String, String, bool), String> {
    let mut positional: Vec<String> = Vec::new();
    let mut one_way = false;
    for arg in rest {
        if arg == "--one-way" {
            one_way = true;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else {
            positional.push(arg.clone());
        }
    }
    match positional.len() {
        0 | 1 => Err(err_missing_arg("check")),
        2 => Ok((positional.remove(0), positional.remove(0), one_way)),
        _ => Err(err_too_many_args("check")),
    }
}

pub(super) const DEFAULT_SPEEDTEST_SIZE: u64 = 100 * 1024 * 1024;

pub(super) fn parse_byte_size(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(tr!("cli.invalid_size", value = raw));
    }
    let split = trimmed.find(|c: char| !c.is_ascii_digit()).unwrap_or(trimmed.len());
    let (num_str, unit) = trimmed.split_at(split);
    let n: u64 = num_str.parse().map_err(|_| tr!("cli.invalid_size", value = raw))?;
    if n == 0 {
        return Err(tr!("cli.invalid_size", value = raw));
    }
    let mult: u64 = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return Err(tr!("cli.invalid_size", value = raw)),
    };
    n.checked_mul(mult).ok_or_else(|| tr!("cli.invalid_size", value = raw))
}

fn parse_positive_usize(raw: &str, err_fn: impl FnOnce() -> String) -> Result<usize, String> {
    match raw.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => Err(err_fn()),
    }
}

fn parse_speedtest_args(rest: &[String]) -> Result<Command, String> {
    let mut target: Option<String> = None;
    let mut size = DEFAULT_SPEEDTEST_SIZE;
    let mut files = 1usize;
    let mut transfers: Option<u8> = None;
    let mut json = false;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if arg == "--json" {
            json = true;
            i += 1;
        } else if let Some(val) = take_flag_value(rest, &mut i, "--size", || t!("cli.missing_size_value").into()) {
            size = parse_byte_size(val?)?;
        } else if let Some(val) = take_flag_value(rest, &mut i, "--files", || t!("cli.missing_files_value").into()) {
            let val = val?;
            files = parse_positive_usize(val, || tr!("cli.invalid_files", value = val))?;
        } else if let Some(val) = take_flag_value(rest, &mut i, "--transfers", || tr!("cli.missing_transfers_value", max = MAX_AT_ONCE)) {
            transfers = Some(parse_transfers(val?)?);
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if target.is_some() {
            return Err(err_too_many_args("speedtest"));
        } else {
            target = Some(rest[i].clone());
            i += 1;
        }
    }
    let target = target.ok_or_else(|| err_missing_arg("speedtest"))?;
    Ok(Command::Speedtest { target, size, files, transfers, json })
}

fn parse_transfer_args(command: &str, allow_dry_run: bool, rest: &[String]) -> Result<ParsedTransfer, String> {
    let mut positional: Vec<String> = Vec::new();
    let mut transfers: Option<u8> = None;
    let mut verbose = false;
    let mut progress = false;
    let mut update = false;
    let mut dry_run = false;
    let mut json = false;
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if arg == "-v" || arg == "--verbose" {
            verbose = true;
            i += 1;
        } else if arg == "-P" || arg == "--progress" {
            progress = true;
            i += 1;
        } else if arg == "-u" || arg == "--update" {
            update = true;
            i += 1;
        } else if arg == "--json" {
            json = true;
            i += 1;
        } else if allow_dry_run && arg == "--dry-run" {
            dry_run = true;
            i += 1;
        } else if let Some(val) = take_flag_value(rest, &mut i, "--transfers", || tr!("cli.missing_transfers_value", max = MAX_AT_ONCE)) {
            transfers = Some(parse_transfers(val?)?);
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else {
            positional.push(rest[i].clone());
            i += 1;
        }
    }
    if json && dry_run {
        return Err(t!("cli.json_and_dry_run").into());
    }
    match positional.len() {
        0 | 1 => Err(err_missing_arg(command)),
        2 => Ok(ParsedTransfer { source: positional.remove(0), dest: positional.remove(0), transfers, verbose, progress, update, dry_run, json }),
        _ => Err(err_too_many_args(command)),
    }
}

fn parse_sync_args(rest: &[String]) -> Result<Command, String> {
    let mut positional: Vec<String> = Vec::new();
    let (mut dry_run, mut update, mut permanent, mut json) = (false, false, false, false);
    for arg in rest {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "-u" | "--update" => update = true,
            "--permanent" => permanent = true,
            "--json" => json = true,
            s if s.starts_with('-') => return Err(tr!("cli.unknown_flag", flag = s)),
            _ => positional.push(arg.clone()),
        }
    }
    if json && dry_run {
        return Err(t!("cli.json_and_dry_run").into());
    }
    match positional.len() {
        0 | 1 => Err(err_missing_arg("sync")),
        2 => Ok(Command::Sync { source: positional.remove(0), dest: positional.remove(0), dry_run, update, permanent, json }),
        _ => Err(err_too_many_args("sync")),
    }
}

fn parse_delete_args(command: &str, rest: &[String]) -> Result<(String, bool, bool), String> {
    let mut path: Option<String> = None;
    let mut dry_run = false;
    let mut permanent = false;
    for arg in rest {
        if arg == "--dry-run" {
            dry_run = true;
        } else if arg == "--permanent" {
            permanent = true;
        } else if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        } else if path.is_some() {
            return Err(err_too_many_args(command));
        } else {
            path = Some(arg.clone());
        }
    }
    let path = path.ok_or_else(|| err_missing_arg(command))?;
    Ok((path, dry_run, permanent))
}

fn parse_single_path(command: &str, rest: &[String]) -> Result<String, String> {
    let mut path: Option<String> = None;
    for arg in rest {
        if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        }
        if path.is_some() {
            return Err(err_too_many_args(command));
        }
        path = Some(arg.clone());
    }
    path.ok_or_else(|| err_missing_arg(command))
}

fn parse_open_with_args(rest: &[String]) -> Result<Command, String> {
    let mut positional = Vec::new();
    for arg in rest {
        if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        }
        positional.push(arg.clone());
    }
    if positional.len() < 2 {
        return Err(err_missing_arg("open-with"));
    }
    let app = positional.remove(0);
    Ok(Command::OpenWith { app, paths: positional })
}

fn parse_touch_args(rest: &[String]) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    for arg in rest {
        if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        }
        paths.push(arg.clone());
    }
    if paths.is_empty() {
        return Err(err_missing_arg("touch"));
    }
    Ok(paths)
}

fn parse_extract_args(rest: &[String]) -> Result<(String, Option<String>, bool), String> {
    let mut here = false;
    let mut positional = Vec::new();
    for arg in rest {
        match arg.as_str() {
            "--here" => here = true,
            s if s.starts_with('-') => return Err(tr!("cli.unknown_flag", flag = s)),
            _ => positional.push(arg.clone()),
        }
    }
    if positional.is_empty() {
        return Err(err_missing_arg("extract"));
    }
    if positional.len() > 2 {
        return Err(err_too_many_args("extract"));
    }
    let archive = positional.remove(0);
    let dest = positional.pop();
    if here && dest.is_some() {
        return Err(t!("cli.extract_here_and_dest").into());
    }
    Ok((archive, dest, here))
}

fn parse_compress_args(rest: &[String]) -> Result<(Vec<String>, String), String> {
    let mut positional = Vec::new();
    for arg in rest {
        if arg.starts_with('-') {
            return Err(tr!("cli.unknown_flag", flag = arg));
        }
        positional.push(arg.clone());
    }
    if positional.len() < 2 {
        return Err(err_missing_arg("compress"));
    }
    let dest = positional.pop().unwrap();
    let lower = dest.to_ascii_lowercase();
    if !lower.ends_with(".zip") {
        return Err(tr!("cli.compress_needs_zip", path = &dest));
    }
    Ok((positional, dest))
}

fn parse_transfers(raw: &str) -> Result<u8, String> {
    match raw.parse::<u8>() {
        Ok(n) if (1..=MAX_AT_ONCE).contains(&n) => Ok(n),
        _ => Err(tr!("cli.invalid_transfers", value = raw, max = MAX_AT_ONCE)),
    }
}

const CLI_NAME_ENV: &str = "OPENEXPLORER_CLI_NAME";

pub(super) fn cli_name() -> String {
    cli_name_from(std::env::var(CLI_NAME_ENV).ok().as_deref())
}

pub(super) fn cli_name_from(raw: Option<&str>) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("openexplorer")
        .to_string()
}

pub(super) fn help_text(topic: HelpTopic) -> String {
    help_text_with(topic, &cli_name())
}

pub(super) fn help_text_with(topic: HelpTopic, name: &str) -> String {
    match topic {
        HelpTopic::Main => tr!("cli.help_main", name),
        HelpTopic::Version => tr!("cli.help_version", name),
        HelpTopic::ListRemotes => tr!("cli.help_listremotes", name),
        HelpTopic::Lsf => tr!("cli.help_lsf", name),
        HelpTopic::LsJson => tr!("cli.help_lsjson", name),
        HelpTopic::Lsd => tr!("cli.help_lsd", name),
        HelpTopic::Ls => tr!("cli.help_ls", name),
        HelpTopic::Lsl => tr!("cli.help_lsl", name),
        HelpTopic::Size => tr!("cli.help_size", name),
        HelpTopic::About => tr!("cli.help_about", name),
        HelpTopic::Check => tr!("cli.help_check", name),
        HelpTopic::Speedtest => tr!("cli.help_speedtest", name, max = MAX_AT_ONCE),
        HelpTopic::Mkdir => tr!("cli.help_mkdir", name),
        HelpTopic::OpenWith => tr!("cli.help_open_with", name),
        HelpTopic::Touch => tr!("cli.help_touch", name),
        HelpTopic::Extract => tr!("cli.help_extract", name),
        HelpTopic::Compress => tr!("cli.help_compress", name),
        HelpTopic::Copy => tr!("cli.help_copy", name, max = MAX_AT_ONCE),
        HelpTopic::CopyTo => tr!("cli.help_copyto", name, max = MAX_AT_ONCE),
        HelpTopic::Move => tr!("cli.help_move", name, max = MAX_AT_ONCE),
        HelpTopic::MoveTo => tr!("cli.help_moveto", name, max = MAX_AT_ONCE),
        HelpTopic::Sync => tr!("cli.help_sync", name),
        HelpTopic::DeleteFile => tr!("cli.help_deletefile", name),
        HelpTopic::Purge => tr!("cli.help_purge", name),
    }
}
