//! Release-time pure-Rust delta patch generator for Open Explorer updates.
//!
//! Creates a self-verifying `rnpatch-v1` delta patch between two single-file payloads (for
//! example, an older portable executable and the newly built one) using `rune-update`'s
//! `delta::create_patch` and verifies that `delta::apply_patch` reconstructs the exact target
//! SHA-256 before exiting.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_update::delta::{DiffOptions, apply_patch, create_patch};
use sha2::{Digest, Sha256};

const PAYLOAD_ENTRY: &str = "payload";
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

const HELP: &str = "\
Usage: make_delta --old <old_file> --new <new_file> --out <out.patch> [options]

Options:
  --old <path>          Base file from the previous release
  --new <path>          Target file from the new release
  --out <path>          Output .patch file path
  --zstd-level <1..22>  Zstandard compression level (default: 6)
  --max-ratio-pct <n>   Skip patch if patch >= n% of new file size (default: 90)
  -h, --help            Print this help message
";

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Result<Self, String> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "oe-make-delta-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create temp dir {}: {e}", dir.display()))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Args {
    old: PathBuf,
    new: PathBuf,
    out: PathBuf,
    zstd_level: i32,
    max_ratio_pct: u64,
}

fn next_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_args(args: &[String]) -> Result<Option<Args>, String> {
    let mut old = None;
    let mut new = None;
    let mut out = None;
    let mut zstd_level = 6i32;
    let mut max_ratio_pct = 90u64;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(None),
            "--old" => old = Some(PathBuf::from(next_val(args, &mut i, "--old")?)),
            "--new" => new = Some(PathBuf::from(next_val(args, &mut i, "--new")?)),
            "--out" => out = Some(PathBuf::from(next_val(args, &mut i, "--out")?)),
            "--zstd-level" => {
                let raw = next_val(args, &mut i, "--zstd-level")?;
                let lvl: i32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --zstd-level '{raw}'"))?;
                if !(1..=22).contains(&lvl) {
                    return Err("--zstd-level must be between 1 and 22".into());
                }
                zstd_level = lvl;
            }
            "--max-ratio-pct" => {
                let raw = next_val(args, &mut i, "--max-ratio-pct")?;
                let pct: u64 = raw
                    .parse()
                    .map_err(|_| format!("invalid --max-ratio-pct '{raw}'"))?;
                if pct == 0 || pct > 100 {
                    return Err("--max-ratio-pct must be between 1 and 100".into());
                }
                max_ratio_pct = pct;
            }
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }

    let old = old.ok_or_else(|| "--old is required".to_string())?;
    let new = new.ok_or_else(|| "--new is required".to_string())?;
    let out = out.ok_or_else(|| "--out is required".to_string())?;
    Ok(Some(Args {
        old,
        new,
        out,
        zstd_level,
        max_ratio_pct,
    }))
}

fn sha256_file(path: &Path) -> Result<(u64, String), String> {
    let mut file =
        File::open(path).map_err(|e| format!("could not open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("could not read {}: {e}", path.display())),
        };
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn stage_payload(src: &Path, dst: &Path) -> Result<(), String> {
    let real = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
    if fs::hard_link(&real, dst).is_err() {
        fs::copy(&real, dst)
            .map_err(|e| format!("could not stage {}: {e}", real.display()))?;
    }
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    let Some(cfg) = parse_args(args)? else {
        print!("{HELP}");
        return Ok(());
    };

    let (old_size, from_sha256) = sha256_file(&cfg.old)?;
    let (new_size, to_sha256) = sha256_file(&cfg.new)?;
    if new_size == 0 {
        return Err("target file is empty".into());
    }

    let work = TempDirGuard::new("work")?;
    let old_dir = work.path().join("old");
    let new_dir = work.path().join("new");
    let verify_dir = work.path().join("verify");
    fs::create_dir_all(&old_dir).map_err(|e| format!("create old dir: {e}"))?;
    fs::create_dir_all(&new_dir).map_err(|e| format!("create new dir: {e}"))?;
    stage_payload(&cfg.old, &old_dir.join(PAYLOAD_ENTRY))?;
    stage_payload(&cfg.new, &new_dir.join(PAYLOAD_ENTRY))?;

    if let Some(parent) = cfg.out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("could not create output dir {}: {e}", parent.display()))?;
    }

    let opts = DiffOptions {
        zstd_level: cfg.zstd_level,
        from_sha256: Some(from_sha256.clone()),
        to_sha256: Some(to_sha256.clone()),
        ..DiffOptions::default()
    };
    let stats = create_patch(&old_dir, &new_dir, &cfg.out, &opts).inspect_err(|_| {
        let _ = fs::remove_file(&cfg.out);
    })?;

    if stats.patch_file_bytes.saturating_mul(100) >= new_size.saturating_mul(cfg.max_ratio_pct) {
        let _ = fs::remove_file(&cfg.out);
        println!(
            "skipped {}: patch {} B >= {}% of new {} B",
            cfg.out.display(),
            stats.patch_file_bytes,
            cfg.max_ratio_pct,
            new_size
        );
        return Ok(());
    }

    if let Err(err) = apply_patch(
        &old_dir,
        &cfg.out,
        &verify_dir,
        Some(&from_sha256),
        Some(&to_sha256),
        None,
    ) {
        let _ = fs::remove_file(&cfg.out);
        return Err(format!("patch self-verification failed: {err}"));
    }
    let (_, verified_sha) = match sha256_file(&verify_dir.join(PAYLOAD_ENTRY)) {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&cfg.out);
            return Err(format!("patch self-verification read failed: {e}"));
        }
    };
    if !verified_sha.eq_ignore_ascii_case(&to_sha256) {
        let _ = fs::remove_file(&cfg.out);
        return Err(format!(
            "patch self-verification SHA-256 mismatch: got {verified_sha}, expected {to_sha256}"
        ));
    }

    let saved_pct = 100.0 * (1.0 - (stats.patch_file_bytes as f64 / new_size as f64));
    println!(
        "created {}: old={} B, new={} B, patch={} B (saves {:.1}%)",
        cfg.out.display(),
        old_size,
        new_size,
        stats.patch_file_bytes,
        saved_pct
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}
