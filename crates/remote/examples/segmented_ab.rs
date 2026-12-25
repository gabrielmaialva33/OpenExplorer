//! Alternating-pair A/B benchmark for `openexplorer_remote::Conn::download_file`.
//!
//! Compares single-stream (`segmented = false`, Before) vs work-stealing segmented
//! (`segmented = true`, After) in alternating pairs on real configured accounts, verifying
//! identical byte length and SHA-256 hash on every run.
//!
//! Usage:
//!   segmented_ab onedrive <drive-id> <remote-path> [--pairs 3]
//!   segmented_ab dropbox  <email>    <remote-path> [--pairs 3]
//!   segmented_ab mega     <email>    <remote-path> [--pairs 3]
//!   segmented_ab b2       <key-id>   <remote-path> [--pairs 3]
//!   segmented_ab server   <id-or-name> <remote-path> [--pairs 3]
//!   segmented_ab <provider> <account> --roundtrip-mb <MB> --dir <remote-dir> [--pairs 3]

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use openexplorer_remote::{Conn, Server, Store};
use sha2::{Digest, Sha256};

struct Noise {
    left: u64,
    x: u64,
}

impl Read for Noise {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        for chunk in buf[..n].chunks_mut(8) {
            self.x ^= self.x << 13;
            self.x ^= self.x >> 7;
            self.x ^= self.x << 17;
            chunk.copy_from_slice(&self.x.to_le_bytes()[..chunk.len()]);
        }
        self.left -= n as u64;
        Ok(n)
    }
}

fn connect_target(kind: &str, account: &str) -> Result<(Box<dyn Conn>, String), String> {
    let server = match kind {
        "onedrive" => Server::onedrive(account, account),
        "dropbox" => Server::dropbox(account),
        "mega" => Server::mega(account),
        "b2" => Server::b2(account, account),
        "server" | "dav" | "davs" => {
            let appdata = std::env::var("APPDATA").map_err(|_| "APPDATA not set".to_string())?;
            let store = Store::at(PathBuf::from(appdata).join("OpenExplorer").join("servers.json"));
            let list = store.servers();
            let found = list
                .into_iter()
                .find(|s| s.id == account || s.name.eq_ignore_ascii_case(account) || s.host.eq_ignore_ascii_case(account))
                .ok_or_else(|| format!("server not found in servers.json: {account}"))?;
            let secret = openexplorer_remote::store::secret(&found.id);
            let label = format!("{} ({})", found.name, found.host);
            let conn = openexplorer_remote::connect(&found, secret.as_deref())?;
            return Ok((conn, label));
        }
        other => return Err(format!("unknown kind: {other} (expected onedrive|dropbox|mega|b2|server)")),
    };
    let label = format!("{kind}:{account}");
    let conn = openexplorer_remote::connect(&server, None)?;
    Ok((conn, label))
}

fn sha256_file(file: &File) -> Result<(u64, String), String> {
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    openexplorer_cloud::segmented::read_file_chunks(file, |chunk| {
        hasher.update(chunk);
        total += chunk.len() as u64;
        Ok(())
    })?;
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((total, hex))
}

fn median(vals: &[f64]) -> f64 {
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = s.len();
    if n == 0 {
        0.0
    } else if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    }
}

fn child_path(dir: &str, name: &str) -> String {
    let d = dir.trim_end_matches('/');
    if d.is_empty() { format!("/{name}") } else { format!("{d}/{name}") }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("Usage:");
        eprintln!("  segmented_ab <kind> <account> <remote-path> [--pairs N]");
        eprintln!("  segmented_ab <kind> <account> --list <remote-dir>");
        eprintln!("  segmented_ab <kind> <account> --roundtrip-mb <MB> --dir <remote-dir> [--pairs N]");
        std::process::exit(2);
    }
    let kind = &args[0];
    let account = &args[1];
    let mut pairs: usize = 3;
    let mut list_dir: Option<String> = None;
    let mut roundtrip_mb: Option<u64> = None;
    let mut rt_dir: Option<String> = None;
    let mut remote_path: Option<String> = None;
    let mut verbose = false;
    let mut seg_first = false;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--verbose" | "-v" => {
                verbose = true;
            }
            "--seg-first" => {
                seg_first = true;
            }
            "--pairs" => {
                i += 1;
                pairs = args.get(i).and_then(|s| s.parse().ok()).expect("--pairs <N>");
            }
            "--list" => {
                i += 1;
                list_dir = Some(args.get(i).cloned().expect("--list <dir>"));
            }
            "--roundtrip-mb" => {
                i += 1;
                roundtrip_mb = Some(args.get(i).and_then(|s| s.parse().ok()).expect("--roundtrip-mb <MB>"));
            }
            "--dir" => {
                i += 1;
                rt_dir = Some(args.get(i).cloned().expect("--dir <dir>"));
            }
            other if other.starts_with("--") => {
                eprintln!("unknown flag: {other}");
                std::process::exit(2);
            }
            pos => {
                remote_path = Some(pos.to_string());
            }
        }
        i += 1;
    }

    if verbose {
        fn print_log(line: &str) {
            let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() % 100_000).unwrap_or(0);
            eprintln!("[{ms:05}ms] {line}");
        }
        openexplorer_onedrive::set_log(print_log);
        openexplorer_dropbox::set_log(print_log);
        openexplorer_mega::set_log(print_log);
        openexplorer_b2::set_log(print_log);
        openexplorer_seafile::set_log(print_log);
        openexplorer_remote::set_dav_log(print_log);
    }

    let (mut conn, label) = connect_target(kind, account).unwrap_or_else(|e| {
        eprintln!("CONNECT ERROR ({kind}): {e}");
        std::process::exit(1);
    });

    if let Some(dir) = list_dir {
        let items = conn.list(&dir).unwrap_or_else(|e| {
            eprintln!("LIST ERROR {dir}: {e}");
            std::process::exit(1);
        });
        for it in items {
            println!("{}\t{}\t{}", if it.is_dir { "D" } else { "F" }, it.size.unwrap_or(0), it.name);
        }
        return;
    }

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
    let mut cleanup_remote: Option<String> = None;
    let target_path = if let Some(mb) = roundtrip_mb {
        let parent = rt_dir.unwrap_or_else(|| "/".to_string());
        let remote = child_path(&parent, &format!("oe-seg-ab-{stamp}-{mb}mb.bin"));
        let size = mb << 20;
        let tmp_up = std::env::temp_dir().join(format!("oe-seg-ab-up-{stamp}.bin"));
        {
            let mut f = File::create(&tmp_up).expect("create temp upload");
            let mut noise = Noise { left: size, x: 0x9E37_79B9_7F4A_7C15 ^ stamp as u64 };
            std::io::copy(&mut noise, &mut f).expect("write temp upload");
            f.flush().expect("flush temp upload");
        }
        println!("target: {label} -> uploading temporary {mb} MiB file to {remote}");
        let t_up = Instant::now();
        let up_res = conn.upload_file(&remote, &tmp_up, &mut |_| true);
        let _ = fs::remove_file(&tmp_up);
        up_res.unwrap_or_else(|e| {
            eprintln!("UPLOAD ERROR: {e}");
            std::process::exit(1);
        });
        println!("uploaded {mb} MiB in {:.2} s ({:.1} MiB/s)", t_up.elapsed().as_secs_f64(), mb as f64 / t_up.elapsed().as_secs_f64().max(0.001));
        cleanup_remote = Some(remote.clone());
        remote
    } else {
        remote_path.unwrap_or_else(|| {
            eprintln!("missing <remote-path> or --roundtrip-mb");
            std::process::exit(2);
        })
    };

    let stat = conn.stat(&target_path).unwrap_or_else(|e| {
        if let Some(r) = &cleanup_remote {
            let _ = conn.remove_file(r);
        }
        eprintln!("STAT ERROR {target_path}: {e}");
        std::process::exit(1);
    });
    let size_hint = stat.as_ref().and_then(|s| s.size).unwrap_or(0);
    println!("=== {label} | {target_path} | {} bytes ({:.1} MiB) | {pairs} alternating pairs ===", size_hint, size_hint as f64 / 1_048_576.0);

    let mut single_secs = Vec::new();
    let mut seg_secs = Vec::new();
    let mut ref_hash: Option<(u64, String)> = None;
    let mut seg_wins = 0usize;
    let mut failed: Option<String> = None;

    'pairs: for p in 1..=pairs {
        let mut pair_time = [0.0f64; 2];
        let order = if (p % 2 == 1) ^ seg_first { [(0usize, false), (1usize, true)] } else { [(1usize, true), (0usize, false)] };
        for (idx, segmented) in order {
            let mode = if segmented { "segmented" } else { "single" };
            let tmp = std::env::temp_dir().join(format!("oe-seg-ab-{stamp}-p{p}-{mode}.bin"));
            let _ = fs::remove_file(&tmp);
            let file = OpenOptions::new().read(true).write(true).create_new(true).open(&tmp).expect("create temp download");
            let t0 = Instant::now();
            let res = conn.download_file(&target_path, &file, segmented, &mut |_| true);
            let dt = t0.elapsed().as_secs_f64();
            if let Err(e) = res {
                let _ = fs::remove_file(&tmp);
                failed = Some(format!("pair {p} {mode} failed: {e}"));
                break 'pairs;
            }
            let th0 = Instant::now();
            let (len, hash) = sha256_file(&file).expect("sha256");
            let hash_ms = th0.elapsed().as_millis();
            drop(file);
            let _ = fs::remove_file(&tmp);
            if let Some((want_len, ref want_hash)) = ref_hash {
                if len != want_len || &hash != want_hash {
                    failed = Some(format!("HASH MISMATCH pair {p} {mode}: got {len} {hash}, want {want_len} {want_hash}"));
                    break 'pairs;
                }
            } else {
                ref_hash = Some((len, hash.clone()));
            }
            let mib_s = (len as f64 / 1_048_576.0) / dt.max(0.0001);
            println!("  pair {p}/{pairs} {mode:<9}: {dt:6.2} s  ({mib_s:6.1} MiB/s)  sha256={}  hash={hash_ms}ms", &hash[..12]);
            pair_time[idx] = dt;
            if segmented {
                seg_secs.push(dt);
            } else {
                single_secs.push(dt);
            }
        }
        if pair_time[1] < pair_time[0] {
            seg_wins += 1;
        }
    }

    if let Some(r) = &cleanup_remote {
        match conn.remove_file(r) {
            Ok(()) => println!("cleaned up remote temp file {r}"),
            Err(e) => eprintln!("CLEANUP WARNING {r}: {e}"),
        }
    }

    if let Some(err) = failed {
        eprintln!("ERROR: {err}");
        std::process::exit(1);
    }

    let (len, _) = ref_hash.unwrap();
    let mib = len as f64 / 1_048_576.0;
    let med_single = median(&single_secs);
    let med_seg = median(&seg_secs);
    let speedup = med_single / med_seg.max(0.0001);
    println!(
        "SUMMARY {label}: single={med_single:.2}s ({:.1} MiB/s) | segmented={med_seg:.2}s ({:.1} MiB/s) | speedup={speedup:.2}x | seg_wins={seg_wins}/{pairs}",
        mib / med_single.max(0.0001),
        mib / med_seg.max(0.0001),
    );
}
