use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use openexplorer_i18n::{t, tn, tr};

use crate::actions::{self, Dialog};
use crate::address::{self, Reached};
use crate::model::{Entry, Location, Space};
use crate::{State, servers};

use super::resolve::{
    PathSpec, RemoteKind, display_item, drive_for, drive_way, ensure_folder, find_remote, list_pane, parse_local_path,
    parse_spec, resolve_item, resolve_item_for_archive, server_location,
};

pub(super) struct CliTempDir(PathBuf);

impl CliTempDir {
    pub(super) fn new(prefix: &str) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
        Ok(Self(dir))
    }

    pub(super) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for CliTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn cmd_open_with(app: &str, raw_paths: &[String]) -> Result<(), String> {
    if !matches!(parse_spec(app), PathSpec::Local(_)) {
        return Err(t!("open_with.only_local_files").into());
    }
    let resolved_app = crate::open_with::resolve_chosen_application(std::path::Path::new(app)).map_err(|e| e.to_string())?;
    let mut files = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        if !matches!(parse_spec(raw), PathSpec::Local(_)) {
            return Err(t!("open_with.only_local_files").into());
        }
        let path = PathBuf::from(raw);
        if !path.exists() {
            return Err(tr!("cli.path_not_found", path = path.display()));
        }
        if path.is_dir() {
            return Err(tr!("cli.expected_file_not_folder", path = path.display()));
        }
        files.push(path);
    }
    crate::open_with::launch_with_app_blocking(&resolved_app, &files)
}

pub(super) fn cmd_mkdir(s: &mut State, path: &str) -> Result<(), String> {
    ensure_folder(s, path).map(|_| ())
}

fn resolve_new_file_parent(s: &mut State, raw: &str) -> Result<(Location, String), String> {
    match parse_spec(raw) {
        PathSpec::Local(local) => {
            let path = parse_local_path(local)?;
            let Some(parent) = path.parent() else {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            };
            let Some(leaf) = path.file_name().and_then(|n| n.to_str()) else {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            };
            if let Some(why) = crate::ops::invalid_file_name(leaf) {
                return Err(why);
            }
            if !parent.is_dir() {
                return Err(tr!("cli.path_not_found", path = parent.display()));
            }
            let reached = address::reach_local(parent)?;
            Ok((reached.loc, leaf.to_string()))
        }
        PathSpec::Remote { name, path } => {
            let trimmed = path.trim_start_matches('/');
            if trimmed.is_empty() || path.ends_with(['/', '\\']) {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            }
            let (parent_rel, leaf) = match trimmed.rsplit_once('/') {
                Some((p, l)) => (p, l),
                None => ("", trimmed),
            };
            let trimmed_leaf = leaf.trim();
            if trimmed_leaf.is_empty()
                || trimmed_leaf != leaf
                || trimmed_leaf == "."
                || trimmed_leaf == ".."
                || trimmed_leaf.contains('\\')
            {
                return Err(tr!("cli.invalid_dest_path", path = raw));
            }
            let remote = find_remote(s, name)?;
            let parent_loc = match remote.kind {
                RemoteKind::Drive { email } => {
                    if parent_rel.is_empty() {
                        Location::drive(&email, Space::MyDrive)
                    } else {
                        let way = drive_way(&email, parent_rel)?;
                        let drive = drive_for(s, &email)?;
                        let Reached { loc, reveal } = address::reach_drive(&drive, email, way)?;
                        if reveal.is_some() {
                            return Err(tr!("cli.dest_is_file", path = raw));
                        }
                        loc
                    }
                }
                RemoteKind::Server(server) => {
                    let loc = server_location(&server, parent_rel, raw)?;
                    if !parent_rel.is_empty() {
                        let Some((_, remote_dir)) = servers::target(&loc) else {
                            return Err(tr!("cli.cant_create_here", path = raw));
                        };
                        let stat = servers::with(&s.servers.pool, &server, |c| {
                            c.stat(&remote_dir).map_err(|e| e.to_string())
                        })?;
                        match stat {
                            Some(item) if item.is_dir => {}
                            Some(_) => return Err(tr!("cli.dest_is_file", path = raw)),
                            None => return Err(tr!("cli.path_not_found", path = parent_rel)),
                        }
                    }
                    loc
                }
            };
            if actions::in_any_trash(&parent_loc) || !actions::editable(&parent_loc) {
                return Err(tr!("cli.cant_create_here", path = raw));
            }
            Ok((parent_loc, trimmed_leaf.to_string()))
        }
    }
}

fn touch_target_exists(s: &mut State, parent_loc: &Location, leaf: &str, raw: &str) -> Result<bool, String> {
    match parent_loc {
        Location::Local(dir) => Ok(dir.join(leaf).exists()),
        Location::Drive { email, .. } => {
            let Some((_, parent_id)) = actions::drive_folder(parent_loc) else {
                return Err(tr!("cli.cant_create_here", path = raw));
            };
            let shared_drive = actions::drive_shared_id(parent_loc);
            let typed_name = crate::model::typed(leaf);
            let drive = drive_for(s, email)?;
            Ok(drive.child_named(&parent_id, shared_drive.as_deref(), &typed_name)?.is_some())
        }
        Location::Server { .. } => {
            let Some((sv, dir)) = servers::target(parent_loc) else {
                return Err(tr!("cli.cant_create_here", path = raw));
            };
            servers::with(&s.servers.pool, sv, |c| {
                Ok(c.stat(&servers::child(&dir, leaf)).map_err(|e| e.to_string())?.is_some())
            })
        }
        _ => Err(tr!("cli.cant_create_here", path = raw)),
    }
}

pub(super) fn cmd_touch(s: &mut State, paths: &[String]) -> Result<(), String> {
    // Preflight all target paths and check existing targets before creating any file.
    let mut plan = Vec::with_capacity(paths.len());
    let mut seen_local = HashSet::new();
    for raw in paths {
        let (parent_loc, leaf) = resolve_new_file_parent(s, raw)?;
        if let Location::Local(dir) = &parent_loc {
            let target = dir.join(&leaf);
            let key = if crate::ops::IGNORES_CASE {
                target.to_string_lossy().to_lowercase()
            } else {
                target.to_string_lossy().into_owned()
            };
            if !seen_local.insert(key) {
                return Err(tr!("cli.touch_exists", path = raw));
            }
        }
        if touch_target_exists(s, &parent_loc, &leaf, raw)? {
            return Err(tr!("cli.touch_exists", path = raw));
        }
        plan.push((raw.as_str(), parent_loc, leaf));
    }

    for (raw, parent_loc, leaf) in plan {
        match &parent_loc {
            Location::Local(dir) => {
                if touch_target_exists(s, &parent_loc, &leaf, raw)? {
                    return Err(tr!("cli.touch_exists", path = raw));
                }
                crate::ops::new_file(dir, &leaf)?;
            }
            Location::Drive { email, .. } => {
                if touch_target_exists(s, &parent_loc, &leaf, raw)? {
                    return Err(tr!("cli.touch_exists", path = raw));
                }
                let Some((_, parent_id)) = actions::drive_folder(&parent_loc) else {
                    return Err(tr!("cli.cant_create_here", path = raw));
                };
                let typed_name = crate::model::typed(&leaf);
                let drive = drive_for(s, email)?;
                let stage = CliTempDir::new("oe-cli-touch")?;
                let empty = stage.path().join("empty");
                std::fs::File::create(&empty)
                    .map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                drive.upload(&empty, &parent_id, &typed_name, &mut |_| true)?;
            }
            Location::Server { .. } => {
                let Some((sv, dir)) = servers::target(&parent_loc) else {
                    return Err(tr!("cli.cant_create_here", path = raw));
                };
                servers::with(&s.servers.pool, sv, |c| {
                    if c.stat(&servers::child(&dir, &leaf))
                        .map_err(|e| e.to_string())?
                        .is_some()
                    {
                        return Err(tr!("cli.touch_exists", path = raw));
                    }
                    servers::create_empty_file_on_conn(c, &dir, &leaf, &crate::model::shown(&leaf))?;
                    Ok(())
                })?;
            }
            _ => return Err(tr!("cli.cant_create_here", path = raw)),
        }
    }
    Ok(())
}

pub(super) fn cmd_extract(s: &mut State, archive: &str, dest: Option<&str>, here: bool) -> Result<(), String> {
    if !matches!(parse_spec(archive), PathSpec::Local(_)) {
        return Err(tr!("cli.archive_local_only", path = archive));
    }
    if let Some(d) = dest
        && !matches!(parse_spec(d), PathSpec::Local(_))
    {
        return Err(tr!("cli.archive_local_only", path = d));
    }
    let (src_parent, src_entry) = resolve_item_for_archive(s, archive)?;
    if src_entry.is_dir {
        return Err(tr!("cli.extract_not_a_file", path = archive));
    }
    if !crate::archive::is_archive(&src_entry.name) {
        return Err(t!("archive.not_an_archive").into());
    }
    let Location::Local(src_dir) = &src_parent else {
        return Err(tr!("cli.archive_local_only", path = archive));
    };
    if crate::network::is_server(src_dir) {
        return Err(tr!("cli.archive_local_only", path = archive));
    }
    let to_folder = if dest.is_none() && !here {
        Some(crate::archive::folder_stem(&src_entry.name))
    } else {
        None
    };
    let dest_loc = match dest {
        Some(d) => ensure_folder(s, d)?,
        None => src_parent.clone(),
    };
    let Location::Local(dst_dir) = &dest_loc else {
        return Err(tr!("cli.archive_local_only", path = address::text(&dest_loc)));
    };
    if crate::network::is_server(dst_dir) {
        return Err(tr!("cli.archive_local_only", path = address::text(&dest_loc)));
    }
    let archive_path = src_dir.join(&src_entry.name);
    crate::archive::extract_cli(&archive_path, dst_dir, to_folder.as_deref(), &s.settings)
}

pub(super) fn cmd_compress(s: &mut State, sources: &[String], dest: &str) -> Result<(), String> {
    if sources.is_empty() {
        return Err(t!("cli.compress_missing_source").into());
    }
    if !matches!(parse_spec(dest), PathSpec::Local(_)) {
        return Err(tr!("cli.archive_local_only", path = dest));
    }
    for raw_src in sources {
        if !matches!(parse_spec(raw_src), PathSpec::Local(_)) {
            return Err(tr!("cli.archive_local_only", path = raw_src));
        }
    }
    let (dest_parent, dest_leaf) = resolve_new_file_parent(s, dest)?;
    if !dest_leaf.to_ascii_lowercase().ends_with(".zip") {
        return Err(tr!("cli.compress_needs_zip", path = dest));
    }
    let Location::Local(dst_dir) = &dest_parent else {
        return Err(tr!("cli.archive_local_only", path = dest));
    };
    if crate::network::is_server(dst_dir) {
        return Err(tr!("cli.archive_local_only", path = dest));
    }
    let dest_zip = dst_dir.join(&dest_leaf);
    if dest_zip.exists() {
        return Err(tr!("cli.compress_dest_exists", path = dest));
    }
    let mut local_sources = Vec::with_capacity(sources.len());
    for raw_src in sources {
        let (src_parent, src_entry) = resolve_item_for_archive(s, raw_src)?;
        let Location::Local(src_dir) = &src_parent else {
            return Err(tr!("cli.archive_local_only", path = raw_src));
        };
        if crate::network::is_server(src_dir) {
            return Err(tr!("cli.archive_local_only", path = raw_src));
        }
        local_sources.push(src_dir.join(&src_entry.name));
    }
    crate::archive::compress_to_zip_local(&local_sources, &dest_zip)
}

/// Polls an in-flight delete or purge until its status changes, then proves via a fresh parent
/// listing that `entry_id` is gone.
fn wait_delete_and_verify(s: &mut State, parent: Location, entry_id: &str, resolved: &str, pending: &str) -> Result<(), String> {
    let mut tx = rune::Tx::default();
    let started = Instant::now();
    // Generous: leaving early ends the process mid-delete. A big folder sent to the
    // Recycle Bin can take minutes; this only keeps a stuck delete from hanging forever.
    let timeout = Duration::from_secs(30 * 60);
    while started.elapsed() < timeout {
        crate::poll(s, started.elapsed().as_secs_f64(), &mut tx);
        if !s.status_alert.is_empty() || (!s.status.is_empty() && s.status != pending) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let alert = s.status_alert.clone();
    let status = s.status.clone();

    let after = list_pane(s, parent)?;
    if after.iter().any(|e| e.id == entry_id) {
        let msg = if !alert.is_empty() {
            alert
        } else if !status.is_empty() && status != pending {
            status
        } else {
            tr!("cli.delete_still_present", path = resolved)
        };
        return Err(msg);
    }
    if !alert.is_empty() {
        return Err(alert);
    }
    Ok(())
}

/// Permanently deletes `entry` inside `parent` through `Dialog::Purge` → `actions::purge`,
/// polls until completion, and proves via a fresh parent listing that the item is gone.
pub(super) fn run_purge_and_verify(s: &mut State, parent: Location, entry: Entry, resolved: &str) -> Result<(), String> {
    s.panes[0].loc = parent.clone();
    s.dialog = Some(Dialog::Purge { loc: parent.clone(), items: vec![entry.clone()] });
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();

    let pending = tr!("actions.deleting_forever_items", items = tn!("common.items", 1));
    actions::purge(s);
    wait_delete_and_verify(s, parent, &entry.id, resolved, &pending)
}

/// Moves one file (`expect_dir == false`) or one folder (`expect_dir == true`) to the Recycle Bin
/// or cloud trash. Places without a trash require `--permanent`; places with a trash still use the
/// trash even when `--permanent` is passed. Refuses roots and file/folder mismatches.
pub(super) fn cmd_delete(s: &mut State, raw: &str, expect_dir: bool, dry_run: bool, permanent: bool, out: &mut dyn Write) -> Result<(), String> {
    let (parent, entry) = resolve_item(s, raw)?;
    let resolved = display_item(&parent, &entry);
    if expect_dir && !entry.is_dir {
        return Err(tr!("cli.expected_folder_not_file", path = raw));
    }
    if !expect_dir && entry.is_dir {
        return Err(tr!("cli.expected_file_not_folder", path = raw));
    }

    s.panes[0].loc = parent.clone();
    s.dialog = None;
    s.status.clear();
    s.status_seen.clear();
    s.status_alert.clear();
    actions::ask_delete_item(s, 0, parent.clone(), entry.clone());

    match s.dialog.as_ref() {
        Some(Dialog::Purge { .. }) => {
            s.dialog = None;
            if !permanent {
                return Err(t!("cli.delete_permanent_refused").into());
            }
            if dry_run {
                let _ = writeln!(out, "{}", tr!("cli.dry_run_delete_permanent", path = resolved));
                return Ok(());
            }
            run_purge_and_verify(s, parent, entry, &resolved)
        }
        Some(Dialog::Delete { loc, .. }) => {
            let local = matches!(loc, Location::Local(_) | Location::Found(_));
            if dry_run {
                s.dialog = None;
                let msg = if local {
                    tr!("cli.dry_run_delete_recycle_bin", path = resolved)
                } else {
                    tr!("cli.dry_run_delete_trash", path = resolved)
                };
                let _ = writeln!(out, "{msg}");
                return Ok(());
            }

            let pending = tr!("actions.deleting_items", items = tn!("common.items", 1));
            actions::delete(s);
            wait_delete_and_verify(s, parent, &entry.id, &resolved, &pending)
        }
        _ => {
            s.dialog = None;
            let msg = if !s.status_alert.is_empty() {
                s.status_alert.clone()
            } else if !s.status.is_empty() {
                s.status.clone()
            } else {
                t!("cli.delete_permanent_refused").into()
            };
            Err(msg)
        }
    }
}
