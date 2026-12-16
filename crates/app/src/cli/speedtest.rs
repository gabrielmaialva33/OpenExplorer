use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::atomic::Ordering;

use openexplorer_i18n::{t, tr};
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::actions::ClipMode;
use crate::model::{Entry, Location, Space, format_size_exact};
use crate::{State, servers};

use super::list::{ListingTarget, resolve_listing_target};
use super::ops_cmd::{CliTempDir, run_purge_and_verify};
use super::resolve::{display_location, drive_for, list_pane, names_match};
use super::transfer::{
    ConnectionsJson, TransferOpts, TransferRunResult, apply_transfer_limit, bytes_per_second, format_elapsed,
    format_speed, run_transfer_locs, write_transfers_line,
};
use super::{INTERRUPTED, STOPPABLE};

#[derive(Serialize)]
struct SpeedPhaseJson {
    bytes: u64,
    seconds: f64,
    bytes_per_second: u64,
    transfers: usize,
    connections: Option<ConnectionsJson>,
}

#[derive(Serialize)]
struct SpeedtestJson {
    upload: SpeedPhaseJson,
    download: SpeedPhaseJson,
    verified: bool,
}

fn sha256_file(path: &std::path::Path) -> Result<(u64, [u8; 32]), String> {
    let mut file = std::fs::File::open(path).map_err(|e| tr!("common.couldnt_open_local_error", local = path.display(), error = e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| tr!("common.couldnt_read_local_error", local = path.display(), error = e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hasher.finalize().into()))
}

fn write_random_file(path: &std::path::Path, size: u64, rng: &mut SmallRng) -> Result<[u8; 32], String> {
    let mut file = std::fs::File::create(path).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; (size as usize).clamp(1, 1024 * 1024)];
    let mut left = size;
    while left > 0 {
        // Ctrl+C stops it here too (see `cmd_speedtest`): an empty error, and the folder goes.
        if INTERRUPTED.load(Ordering::SeqCst) {
            return Err(String::new());
        }
        let chunk = (left as usize).min(buf.len());
        rng.fill_bytes(&mut buf[..chunk]);
        file.write_all(&buf[..chunk]).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
        hasher.update(&buf[..chunk]);
        left -= chunk as u64;
    }
    file.flush().map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
    Ok(hasher.finalize().into())
}

fn create_child_folder(s: &mut State, parent: &Location, name: &str) -> Result<Location, String> {
    match parent {
        Location::Local(dir) => {
            let child = dir.join(name);
            std::fs::create_dir(&child).map_err(|e| tr!("cli.couldnt_create_folder", path = child.display(), error = e))?;
            Ok(Location::Local(child))
        }
        Location::Server { server, path, .. } => {
            let mut segs = path.clone();
            segs.push(name.to_string());
            let full = server.path(&segs);
            servers::with(&s.servers.pool, server, |c| c.mkdir(&full))?;
            Ok(servers::folder(server, segs))
        }
        Location::Drive { email, space, path } => {
            let drive = drive_for(s, email)?;
            let parent_id = match path.last() {
                Some((id, _)) => id.as_str(),
                None => match space {
                    Space::MyDrive => "root",
                    Space::Shared { id, .. } => id.as_str(),
                    _ => return Err(tr!("cli.cant_create_here", path = display_location(parent))),
                },
            };
            let created = drive.create_folder(name, parent_id)?;
            let mut segs = path.clone();
            segs.push((created.id, created.name));
            Ok(Location::Drive { email: email.clone(), space: space.clone(), path: segs })
        }
        _ => Err(tr!("cli.cant_create_here", path = display_location(parent))),
    }
}

/// Returns `true` only when every item in `listed` is a file whose name is one we generated
/// (never a folder, never a foreign name). A subset is allowed so partial uploads still clean up.
fn verify_speedtest_folder_contents(listed: &[Entry], expected: &HashSet<String>) -> bool {
    listed.iter().all(|e| !e.is_dir && expected.contains(&e.name))
}

/// Verifies the speedtest remote folder holds only our generated files and permanently deletes it
/// through `Dialog::Purge` → `actions::purge`. Refuses (leaving the folder intact) if any foreign
/// item is present.
pub(super) fn cleanup_speedtest_remote(
    s: &mut State,
    parent_loc: &Location,
    test_loc: &Location,
    folder_name: &str,
    expected: &HashSet<String>,
) -> Result<(), String> {
    let listed = list_pane(s, test_loc.clone())?;
    if !verify_speedtest_folder_contents(&listed, expected) {
        return Err(tr!("cli.speedtest_cleanup_refused", path = display_location(test_loc)));
    }
    let parent_entries = list_pane(s, parent_loc.clone())?;
    let entry = parent_entries
        .into_iter()
        .find(|e| e.is_dir && names_match(parent_loc, &e.name, folder_name))
        .ok_or_else(|| tr!("cli.path_not_found", path = display_location(test_loc)))?;
    run_purge_and_verify(s, parent_loc.clone(), entry, &display_location(test_loc))
}

fn phase_json(res: &TransferRunResult) -> SpeedPhaseJson {
    SpeedPhaseJson {
        bytes: res.bytes,
        seconds: res.elapsed.as_secs_f64(),
        bytes_per_second: bytes_per_second(res.bytes, res.elapsed),
        transfers: res.transfers,
        connections: res.connections_num,
    }
}

/// Runs a round-trip speedtest (random upload → download → size + SHA-256 verification → safe
/// permanent cleanup) inside `target`. Returns `Ok(true)` if verified and cleaned up, `Ok(false)`
/// if verification failed.
#[allow(clippy::too_many_arguments)]
pub(super) fn cmd_speedtest(
    s: &mut State,
    target: &str,
    size: u64,
    files: usize,
    transfers: Option<u8>,
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<bool, String> {
    apply_transfer_limit(s, transfers);

    let parent_loc = match resolve_listing_target(s, target)? {
        ListingTarget::Dir(loc) => loc,
        ListingTarget::File { .. } => return Err(tr!("cli.expected_folder_not_file", path = target)),
    };

    let mut rng = SmallRng::seed_from_u64(rand::random());
    let mut suffix = [0u8; 4];
    rng.fill_bytes(&mut suffix);
    let hex_suffix = format!("{:02x}{:02x}{:02x}{:02x}", suffix[0], suffix[1], suffix[2], suffix[3]);
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let folder_name = format!("oe-speedtest-{stamp}-{hex_suffix}");

    // Refuse if the generated folder name somehow already exists.
    let existing = list_pane(s, parent_loc.clone())?;
    if existing.iter().any(|e| names_match(&parent_loc, &e.name, &folder_name)) {
        return Err(tr!("cli.speedtest_folder_exists", path = folder_name));
    }

    let work_root = CliTempDir::new(&format!("{folder_name}-local"))?;
    let up_dir = work_root.path().join("up");
    let down_dir = work_root.path().join("down");
    std::fs::create_dir_all(&up_dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;
    std::fs::create_dir_all(&down_dir).map_err(|e| tr!("common.couldnt_create_the_temporary_folder", error = e))?;

    let mut expected_files: Vec<(String, u64, [u8; 32])> = Vec::with_capacity(files);
    let mut expected_names: HashSet<String> = HashSet::with_capacity(files);
    // Writing the test data stops cleanly on Ctrl+C, as the transfers do: `work_root` takes
    // the local folder away on drop.
    STOPPABLE.store(true, Ordering::SeqCst);
    for idx in 1..=files {
        let name = format!("oe-speedtest-{idx:04}.bin");
        let hash = write_random_file(&up_dir.join(&name), size, &mut rng)?;
        expected_names.insert(name.clone());
        expected_files.push((name, size, hash));
    }
    STOPPABLE.store(false, Ordering::SeqCst);

    let test_loc = create_child_folder(s, &parent_loc, &folder_name)?;
    let up_items = list_pane(s, Location::Local(up_dir.clone()))?;
    let quiet_opts = TransferOpts {
        mode: ClipMode::Copy,
        transfers,
        verbose: false,
        progress: false,
        update: false,
        dry_run: false,
        json: false,
        err_tty: false,
    };

    let run_io = (|| -> Result<(TransferRunResult, TransferRunResult), String> {
        let up_res = run_transfer_locs(s, Location::Local(up_dir), up_items, test_loc.clone(), quiet_opts, err)?;
        // Ctrl+C stops the test where it is: an empty error cleans up and prints no result, and
        // `run` says it was stopped.
        let stopped = || if INTERRUPTED.load(Ordering::SeqCst) { Err(String::new()) } else { Ok(()) };
        stopped()?;
        let remote_items: Vec<Entry> = list_pane(s, test_loc.clone())?
            .into_iter()
            .filter(|e| !e.is_dir && expected_names.contains(&e.name))
            .collect();
        let down_res = run_transfer_locs(s, test_loc.clone(), remote_items, Location::Local(down_dir.clone()), quiet_opts, err)?;
        stopped()?;
        Ok((up_res, down_res))
    })();

    let (up_res, down_res) = match run_io {
        Ok(pair) => pair,
        Err(run_err) => {
            if let Err(clean_err) = cleanup_speedtest_remote(s, &parent_loc, &test_loc, &folder_name, &expected_names) {
                return Err(if run_err.is_empty() { clean_err } else { format!("{run_err}\n{clean_err}") });
            }
            return Err(run_err);
        }
    };

    let mut verified = up_res.errors == 0 && down_res.errors == 0;
    if verified {
        for (name, exp_size, exp_hash) in &expected_files {
            match sha256_file(&down_dir.join(name)) {
                Ok((got_size, got_hash)) if got_size == *exp_size && got_hash == *exp_hash => {}
                _ => {
                    verified = false;
                    break;
                }
            }
        }
    }

    // Cleanup remote folder permanently only after proving it contains solely our generated files.
    cleanup_speedtest_remote(s, &parent_loc, &test_loc, &folder_name, &expected_names)?;

    if json {
        let payload = SpeedtestJson {
            upload: phase_json(&up_res),
            download: phase_json(&down_res),
            verified,
        };
        let encoded = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
        let _ = writeln!(out, "{encoded}");
    } else {
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "cli.speedtest_upload",
                size = format_size_exact(up_res.bytes),
                elapsed = format_elapsed(up_res.elapsed),
                speed = format_speed(up_res.bytes, up_res.elapsed)
            )
        );
        write_transfers_line(out, up_res.transfers, up_res.connections.as_deref());
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "cli.speedtest_download",
                size = format_size_exact(down_res.bytes),
                elapsed = format_elapsed(down_res.elapsed),
                speed = format_speed(down_res.bytes, down_res.elapsed)
            )
        );
        write_transfers_line(out, down_res.transfers, down_res.connections.as_deref());
        if verified {
            let _ = writeln!(out, "{}", t!("cli.speedtest_verified"));
        } else {
            let _ = writeln!(err, "{}", t!("cli.speedtest_verify_failed"));
        }
    }
    Ok(verified)
}
