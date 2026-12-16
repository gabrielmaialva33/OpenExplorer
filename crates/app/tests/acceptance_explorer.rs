use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TestEnv {
    root: PathBuf,
    env_dir: PathBuf,
}

impl TestEnv {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("oe-accept-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let env_dir = root.join("isolated-env");
        for sub in ["appdata", "localappdata", "home", "xdg", "tmp", "work"] {
            fs::create_dir_all(if sub == "work" { root.join(sub) } else { env_dir.join(sub) }).unwrap();
        }
        Self { root, env_dir }
    }

    fn work(&self) -> PathBuf {
        self.root.join("work")
    }

    fn run(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_openexplorer"))
            .args(args)
            .current_dir(cwd)
            .env("APPDATA", self.env_dir.join("appdata"))
            .env("LOCALAPPDATA", self.env_dir.join("localappdata"))
            .env("HOME", self.env_dir.join("home"))
            .env("XDG_CONFIG_HOME", self.env_dir.join("xdg"))
            .env("TMP", self.env_dir.join("tmp"))
            .env("TEMP", self.env_dir.join("tmp"))
            .env("TMPDIR", self.env_dir.join("tmp"))
            .output()
            .expect("failed to execute openexplorer binary")
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stderr_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn write_stored_zip(path: &Path, files: &[(&str, &[u8])]) {
    let mut data = Vec::new();
    let mut central = Vec::new();
    for (name, body) in files {
        let name_bytes = name.as_bytes();
        let crc = crc32_ieee(body);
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
    data.extend_from_slice(&(files.len() as u16).to_le_bytes());
    data.extend_from_slice(&(files.len() as u16).to_le_bytes());
    data.extend_from_slice(&cd_size.to_le_bytes());
    data.extend_from_slice(&cd_offset.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    let mut f = File::create(path).unwrap();
    f.write_all(&data).unwrap();
}

fn write_tar_with_os(stage_dir: &Path, archive: &Path, gzip: bool, files: &[(&str, &[u8])]) {
    let src = stage_dir.join(format!("tar-src-{}", SEQ.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir_all(&src).unwrap();
    let mut rels = Vec::with_capacity(files.len());
    for (rel, body) in files {
        let p = src.join(rel);
        if let Some(par) = p.parent() {
            fs::create_dir_all(par).unwrap();
        }
        fs::write(&p, body).unwrap();
        rels.push(*rel);
    }
    let tar_exe = if cfg!(windows) { "tar.exe" } else { "tar" };
    let mut cmd = Command::new(tar_exe);
    if gzip {
        cmd.arg("-czf");
    } else {
        cmd.arg("-cf");
    }
    cmd.arg(archive).arg("-C").arg(&src).args(&rels);
    let out = cmd.output().expect("OS tar tool required");
    assert!(
        out.status.success(),
        "OS tar failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn dir_names(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|de| de.file_name().to_string_lossy().into_owned()))
        .collect()
}

#[test]
fn cli_touch_creates_multiple_files_refuses_overwrite_and_rejects_invalid_names() {
    let env = TestEnv::new("touch");
    let work = env.work();
    let sub = work.join("sub");
    fs::create_dir_all(&sub).unwrap();

    let f1 = work.join("alpha.txt");
    let f2 = sub.join("beta.md");
    let f3 = work.join(".gitignore");
    let (s1, s2, s3) = (
        f1.display().to_string(),
        f2.display().to_string(),
        f3.display().to_string(),
    );

    let out = env.run(&work, &["touch", &s1, &s2, &s3]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    for f in [&f1, &f2, &f3] {
        assert!(f.is_file(), "expected file {} to exist", f.display());
        assert_eq!(fs::metadata(f).unwrap().len(), 0);
    }

    // Existing file must never be overwritten or truncated.
    fs::write(&f1, b"preserve-user-bytes").unwrap();
    let out = env.run(&work, &["touch", &s1]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr_text(&out).trim().is_empty());
    assert_eq!(fs::read(&f1).unwrap(), b"preserve-user-bytes");

    // Missing arguments -> EXIT_USAGE (2).
    let out = env.run(&work, &["touch"]);
    assert_eq!(out.status.code(), Some(2));

    // Invalid and reserved Windows device names must be rejected without creating files.
    let sandbox = work.join("invalid-sandbox");
    fs::create_dir_all(&sandbox).unwrap();
    for bad in [
        "CON",
        "con.txt",
        "PRN",
        "AUX",
        "NUL",
        "LPT1",
        "com9.log",
        "bad*name.txt",
        "bad?name.txt",
        "trailing.",
        "..",
    ] {
        let target = format!("{}{}{}", sandbox.display(), std::path::MAIN_SEPARATOR, bad);
        let out = env.run(&sandbox, &["touch", &target]);
        assert!(!out.status.success(), "expected {bad:?} to fail");
        assert!(
            dir_names(&sandbox).is_empty(),
            "expected no file created for {bad:?}, found {:?}",
            dir_names(&sandbox)
        );
    }
}

#[test]
fn cli_extract_supports_zip_targz_tar_and_unique_folder_collisions() {
    let env = TestEnv::new("extract-formats");
    let work = env.work();

    // 1) .zip extraction + collision sequence (<stem>, first collision, second collision with `(2)`).
    let zip_dir = work.join("zip_case");
    fs::create_dir_all(&zip_dir).unwrap();
    let zip_path = zip_dir.join("bundle.zip");
    write_stored_zip(
        &zip_path,
        &[("top.txt", b"top-payload"), ("dir/hello.txt", b"nested-payload")],
    );
    let zip_arg = zip_path.display().to_string();

    let out = env.run(&zip_dir, &["extract", &zip_arg]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    let first_dir = zip_dir.join("bundle");
    assert_eq!(fs::read(first_dir.join("top.txt")).unwrap(), b"top-payload");
    assert_eq!(fs::read(first_dir.join("dir/hello.txt")).unwrap(), b"nested-payload");

    // Plant sentinel inside existing `bundle/` to prove collisions never touch it.
    fs::write(first_dir.join("keep.txt"), b"user-sentinel").unwrap();

    let out = env.run(&zip_dir, &["extract", &zip_arg]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert_eq!(fs::read(first_dir.join("keep.txt")).unwrap(), b"user-sentinel");
    let after_second: Vec<String> = dir_names(&zip_dir)
        .into_iter()
        .filter(|n| n != "bundle.zip" && n != "bundle")
        .collect();
    assert_eq!(after_second.len(), 1, "expected 1 new collision folder: {after_second:?}");
    let second_dir = zip_dir.join(&after_second[0]);
    assert_eq!(fs::read(second_dir.join("top.txt")).unwrap(), b"top-payload");
    assert_eq!(fs::read(second_dir.join("dir/hello.txt")).unwrap(), b"nested-payload");

    let out = env.run(&zip_dir, &["extract", &zip_arg]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    let after_third: Vec<String> = dir_names(&zip_dir)
        .into_iter()
        .filter(|n| n != "bundle.zip" && n != "bundle" && n != &after_second[0])
        .collect();
    assert_eq!(after_third.len(), 1, "expected 2nd collision folder: {after_third:?}");
    assert!(
        after_third[0].contains("(2)"),
        "expected `(2)` in second collision folder name, got {:?}",
        after_third[0]
    );
    let third_dir = zip_dir.join(&after_third[0]);
    assert_eq!(fs::read(third_dir.join("top.txt")).unwrap(), b"top-payload");

    // 2) .tar.gz and .tgz extraction into default stem folders.
    let tgz_dir = work.join("tgz_case");
    fs::create_dir_all(&tgz_dir).unwrap();
    let tgz_path = tgz_dir.join("sample.tar.gz");
    write_tar_with_os(&work, &tgz_path, true, &[("pkg/mod.rs", b"pub fn ok() {}")]);
    let out = env.run(&tgz_dir, &["extract", &tgz_path.display().to_string()]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert_eq!(fs::read(tgz_dir.join("sample/pkg/mod.rs")).unwrap(), b"pub fn ok() {}");

    let short_tgz = tgz_dir.join("short.tgz");
    write_tar_with_os(&work, &short_tgz, true, &[("readme.md", b"# hi")]);
    let out = env.run(&tgz_dir, &["extract", &short_tgz.display().to_string()]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert_eq!(fs::read(tgz_dir.join("short/readme.md")).unwrap(), b"# hi");

    // 3) .tar extraction into default stem folder.
    let tar_dir = work.join("tar_case");
    fs::create_dir_all(&tar_dir).unwrap();
    let tar_path = tar_dir.join("plain.tar");
    write_tar_with_os(&work, &tar_path, false, &[("sub/data.txt", b"tar-data")]);
    let out = env.run(&tar_dir, &["extract", &tar_path.display().to_string()]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert_eq!(fs::read(tar_dir.join("plain/sub/data.txt")).unwrap(), b"tar-data");
}

#[test]
fn cli_extract_here_and_usage_and_overwrite_guards() {
    let env = TestEnv::new("extract-here");
    let work = env.work();
    let zip_path = work.join("pack.zip");
    write_stored_zip(
        &zip_path,
        &[("alpha.txt", b"alpha-v1"), ("sub/beta.txt", b"beta-v1")],
    );
    let zip_arg = zip_path.display().to_string();

    // [dest] + --here together must fail with EXIT_USAGE (2) without creating [dest].
    let bogus_dest = work.join("bogus_dest");
    let out = env.run(
        &work,
        &["extract", &zip_arg, &bogus_dest.display().to_string(), "--here"],
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(!bogus_dest.exists());

    // Clean folder: --here unpacks directly into parent folder.
    let out = env.run(&work, &["extract", &zip_arg, "--here"]);
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert_eq!(fs::read(work.join("alpha.txt")).unwrap(), b"alpha-v1");
    assert_eq!(fs::read(work.join("sub/beta.txt")).unwrap(), b"beta-v1");

    // Existing file conflict: --here must refuse overwrite cleanly and preserve user data.
    fs::write(work.join("alpha.txt"), b"user-modified").unwrap();
    let out = env.run(&work, &["extract", &zip_arg, "--here"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr_text(&out).trim().is_empty());
    assert_eq!(fs::read(work.join("alpha.txt")).unwrap(), b"user-modified");

    // Multi-entry --here conflict atomicity: if the 1st entry is fresh and the 2nd conflicts,
    // abort cleanly leaving neither the fresh 1st entry nor touching the conflicting file.
    let atomic_dir = work.join("atomic_here");
    fs::create_dir_all(&atomic_dir).unwrap();
    fs::write(atomic_dir.join("conflict.txt"), b"existing-user-file").unwrap();
    let atomic_zip = atomic_dir.join("ordered.zip");
    write_stored_zip(
        &atomic_zip,
        &[
            ("fresh_before_conflict.txt", b"should-not-remain"),
            ("conflict.txt", b"overwrite-attempt"),
        ],
    );
    let out = env.run(&atomic_dir, &["extract", &atomic_zip.display().to_string(), "--here"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr_text(&out).trim().is_empty());
    assert_eq!(fs::read(atomic_dir.join("conflict.txt")).unwrap(), b"existing-user-file");
    assert!(
        !atomic_dir.join("fresh_before_conflict.txt").exists(),
        "non-conflicting earlier entry must not remain after --here conflict abort"
    );
}

#[test]
fn cli_extract_refuses_zip_slip_and_non_archives() {
    let env = TestEnv::new("extract-security");
    let work = env.work();
    let stage = work.join("stage");
    fs::create_dir_all(&stage).unwrap();

    // 1) POSIX and Windows-backslash Zip-Slip traversal attempts.
    for (name, entry_name, escaped_file) in [
        ("slip_posix.zip", "../escaped_posix.txt", "escaped_posix.txt"),
        ("slip_win.zip", r"sub\..\..\escaped_win.txt", "escaped_win.txt"),
    ] {
        let zip_path = stage.join(name);
        write_stored_zip(&zip_path, &[(entry_name, b"evil")]);
        let dest = stage.join(format!("out_{name}"));
        let out = env.run(
            &stage,
            &["extract", &zip_path.display().to_string(), &dest.display().to_string()],
        );
        assert_eq!(out.status.code(), Some(1), "expected {name} to be refused");
        assert!(!work.join(escaped_file).exists());
        assert!(!stage.join(escaped_file).exists());
        if dest.exists() {
            assert!(dir_names(&dest).is_empty(), "dest {dest:?} should be empty");
        }
    }

    // 2) Non-archives (.txt) are refused cleanly.
    let plain = stage.join("plain.txt");
    fs::write(&plain, b"hello").unwrap();
    let out = env.run(&stage, &["extract", &plain.display().to_string()]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr_text(&out).trim().is_empty());
}

#[test]
fn cli_compress_packs_files_and_nested_dirs_and_enforces_guards() {
    let env = TestEnv::new("compress");
    let work = env.work();
    let tree = work.join("project");
    fs::create_dir_all(tree.join("src/nested")).unwrap();
    let top_file = work.join("readme.txt");
    fs::write(&top_file, b"readme-body").unwrap();
    fs::write(tree.join("src/main.rs"), b"fn main() {}").unwrap();
    fs::write(tree.join("src/nested/cfg.toml"), b"k = 1").unwrap();

    // Non-.zip target -> EXIT_USAGE (2) and nothing written.
    for bad_ext in ["bundle.tar", "bundle.7z", "bundle"] {
        let bad_dest = work.join(bad_ext);
        let out = env.run(
            &work,
            &[
                "compress",
                &top_file.display().to_string(),
                &bad_dest.display().to_string(),
            ],
        );
        assert_eq!(out.status.code(), Some(2), "expected EXIT_USAGE for {bad_ext}");
        assert!(!bad_dest.exists());
    }

    // Valid compress of file + nested folder into .zip.
    let dest_zip = work.join("release.zip");
    let out = env.run(
        &work,
        &[
            "compress",
            &top_file.display().to_string(),
            &tree.display().to_string(),
            &dest_zip.display().to_string(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert!(dest_zip.is_file());

    // Round-trip extract via CLI verifies interoperability and exact contents.
    let verify_dir = work.join("verify");
    let out = env.run(
        &work,
        &[
            "extract",
            &dest_zip.display().to_string(),
            &verify_dir.display().to_string(),
        ],
    );
    assert!(out.status.success(), "stderr: {}", stderr_text(&out));
    assert_eq!(fs::read(verify_dir.join("readme.txt")).unwrap(), b"readme-body");
    assert_eq!(
        fs::read(verify_dir.join("project/src/main.rs")).unwrap(),
        b"fn main() {}"
    );
    assert_eq!(
        fs::read(verify_dir.join("project/src/nested/cfg.toml")).unwrap(),
        b"k = 1"
    );

    // Refuses overwrite if dest.zip already exists.
    let original_bytes = fs::read(&dest_zip).unwrap();
    let out = env.run(
        &work,
        &[
            "compress",
            &top_file.display().to_string(),
            &dest_zip.display().to_string(),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(!stderr_text(&out).trim().is_empty());
    assert_eq!(fs::read(&dest_zip).unwrap(), original_bytes);

    // Missing source -> EXIT_ERR (1) without creating dest.zip.
    let missing_dest = work.join("missing_out.zip");
    let out = env.run(
        &work,
        &[
            "compress",
            &work.join("does-not-exist.txt").display().to_string(),
            &missing_dest.display().to_string(),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(!missing_dest.exists());
}
