use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use crate::account::{Fresh, ListError};
use crate::api::{Refused, login};
use crate::fake::Fake;
use crate::watch::Polled;
use crate::{CANCELLED, cache};

#[test]
fn login_handles_normal_bad_creds_and_two_factor_variants() {
    let fake = Fake::start();

    // Normal login
    let tok = login(&fake.base, "ana@exemplo.com", "secret", None).unwrap();
    assert_eq!(tok, fake.token());

    // Wrong password
    assert!(matches!(login(&fake.base, "ana@exemplo.com", "wrong", None), Err(Refused::Failed(_))));

    // 2FA enabled: both header + body
    fake.set_auth("ana@exemplo.com", "secret", Some("123456"));
    assert_eq!(login(&fake.base, "ana@exemplo.com", "secret", None), Err(Refused::NeedsCode));
    assert_eq!(login(&fake.base, "ana@exemplo.com", "secret", Some("000000")), Err(Refused::WrongCode));
    assert_eq!(login(&fake.base, "ana@exemplo.com", "secret", Some("123456")).unwrap(), fake.token());

    // 2FA wrong OTP even when server ALSO returns `X-SEAFILE-OTP: required` header
    fake.set_otp_header_on_invalid(true);
    assert_eq!(login(&fake.base, "ana@exemplo.com", "secret", Some("999999")), Err(Refused::WrongCode));
    fake.set_otp_header_on_invalid(false);

    // 2FA header-only detection
    fake.set_otp_challenge_mode(true, false);
    assert_eq!(login(&fake.base, "ana@exemplo.com", "secret", None), Err(Refused::NeedsCode));

    // 2FA body-only detection
    fake.set_otp_challenge_mode(false, true);
    assert_eq!(login(&fake.base, "ana@exemplo.com", "secret", None), Err(Refused::NeedsCode));
}

#[test]
fn libraries_deduplicate_skip_virtual_and_disambiguate_deterministically() {
    let fake = Fake::start();
    fake.set_duplicate_repo_in_listing(true);
    fake.add_repo("r-b", "Docs", "rw", None, false);
    fake.add_repo("r-a", "Docs", "rw", None, false);
    fake.add_repo("r-d", "Docs (2)", "rw", None, false);
    fake.add_repo("r-c", "Docs (2)", "rw", None, false);
    fake.add_repo("r-slash", "Team/Ops", "rw", None, false);
    fake.add_repo("r-v", "Virtual", "rw", None, true);
    fake.put_file("r-a", "/from-a.txt", b"A");
    fake.put_file("r-b", "/from-b.txt", b"B");
    fake.put_file("r-c", "/from-c.txt", b"C");
    fake.put_file("r-d", "/from-d.txt", b"D");
    fake.put_file("r-slash", "/ops.txt", b"O");

    let a = fake.account();
    let libs = a.libraries().unwrap();
    // Virtual skipped; duplicates by id collapsed (My Library + 5 added = 6).
    assert_eq!(libs.len(), 6);
    assert!(!libs.iter().any(|l| l.name == "Virtual"));

    let by_id = |id: &str| libs.iter().find(|l| l.id == id).unwrap().display_name.clone();
    // Deterministic ordering across runs:
    // "Docs" (r-a) keeps "Docs", "Docs" (r-b) avoids "Docs (2)" -> "Docs (3)"
    // "Docs (2)" (r-c) keeps "Docs (2)", "Docs (2)" (r-d) -> "Docs (2) (2)"
    // "Team/Ops" sanitized to "Team_Ops"
    assert_eq!(by_id("r-a"), "Docs");
    assert_eq!(by_id("r-b"), "Docs (3)");
    assert_eq!(by_id("r-c"), "Docs (2)");
    assert_eq!(by_id("r-d"), "Docs (2) (2)");
    assert_eq!(by_id("r-slash"), "Team_Ops");

    assert_eq!(a.list("/Docs").unwrap()[0].name, "from-a.txt");
    assert_eq!(a.list("/Docs (2)").unwrap()[0].name, "from-c.txt");
    assert_eq!(a.list("/Docs (3)").unwrap()[0].name, "from-b.txt");
    assert_eq!(a.list("/Docs (2) (2)").unwrap()[0].name, "from-d.txt");
    assert_eq!(a.list("/Team_Ops").unwrap()[0].name, "ops.txt");
}

#[test]
fn read_only_library_refuses_writes_early() {
    let fake = Fake::start();
    fake.add_repo("ro-1", "Shared RO", "r", None, false);
    fake.put_file("ro-1", "/readme.txt", b"hi");
    fake.make_dir("ro-1", "/empty");

    let a = fake.account();
    assert_eq!(a.list("/Shared RO").unwrap().len(), 2);

    let before = fake.calls();
    assert!(a.mkdir("/Shared RO/new").is_err());
    assert!(a.rename("/Shared RO/readme.txt", "/Shared RO/r2.txt").is_err());
    assert!(a.copy("/My Library/a.txt", "/Shared RO/a.txt").is_err());
    assert!(a.remove_file("/Shared RO/readme.txt").is_err());
    assert!(a.remove_dir("/Shared RO/empty").is_err());
    assert!(a.remove("/Shared RO/empty", true).is_err());
    assert!(a.batch_delete("ro-1", "/", &["readme.txt".into()]).is_err());
    assert!(a.upload("/Shared RO/up.txt", &mut Cursor::new(b"x"), 1, &mut |_| true).is_err());
    let calls = fake.calls_since(before);
    assert!(calls.is_empty(), "expected zero server write calls, got {calls:?}");
}

#[test]
fn encrypted_library_unlock_and_transparent_reunlock_after_ttl_expiry() {
    let fake = Fake::start();
    fake.add_repo("enc-1", "Vault", "rw", Some("vault-pw"), false);
    fake.put_file("enc-1", "/secret.txt", b"top-secret");

    let a = fake.account();
    let err = a.list_result("/Vault").unwrap_err();
    assert_eq!(err, ListError::Locked { repo_id: "enc-1".into(), repo_name: "Vault".into() });
    assert!(!a.is_unlocked("enc-1"));

    // Wrong password rejected
    assert!(a.unlock_library("enc-1", "bad-pw").is_err());
    assert!(!a.is_unlocked("enc-1"));

    // Non-encrypted library returns 409 -> Ok, and does NOT store a dummy password
    assert!(a.unlock_library("repo-default-1", "anything").is_ok());
    assert!(!a.is_unlocked("repo-default-1"));

    // Correct password unlocks and caches in memory
    a.unlock_library("enc-1", "vault-pw").unwrap();
    assert!(a.is_unlocked("enc-1"));
    assert_eq!(a.list("/Vault").unwrap()[0].name, "secret.txt");

    // Simulate ~1h server TTL expiry -> transparent re-unlock on 440
    fake.expire_unlock("enc-1");
    let items = a.list("/Vault").unwrap();
    assert_eq!(items[0].name, "secret.txt");
    let mut out = Vec::new();
    fake.expire_unlock("enc-1");
    a.download("/Vault/secret.txt", &mut out, &mut |_| true).unwrap();
    assert_eq!(out, b"top-secret");

    // Simulate server password change -> re-unlock gets 400, evicts cached password, returns Locked
    fake.change_repo_password("enc-1", "rotated-pw");
    let err = a.list_result("/Vault").unwrap_err();
    assert_eq!(err, ListError::Locked { repo_id: "enc-1".into(), repo_name: "Vault".into() });
    assert!(!a.is_unlocked("enc-1"));
}

#[test]
fn mutations_rename_copy_batch_and_safe_remove_dir() {
    let fake = Fake::start();
    fake.add_repo("repo-2", "Archive", "rw", None, false);
    fake.put_file("repo-default-1", "/a.txt", b"alpha");
    fake.put_file("repo-default-1", "/b.txt", b"beta");
    fake.make_dir("repo-default-1", "/Sub");
    fake.put_file("repo-default-1", "/Sub/inside.txt", b"in");

    let a = fake.account();
    a.mkdir("/My Library/NewDir").unwrap();
    assert!(fake.has("repo-default-1", "/NewDir"));
    assert!(a.mkdir("/My Library/NewDir").is_err());

    // `from == to` is a no-op
    a.rename("/My Library/a.txt", "/My Library/a.txt").unwrap();

    // Same-dir rename calls `/dir/` only ONCE (no redundant double read_dir)
    let before = fake.calls();
    a.rename("/My Library/a.txt", "/My Library/a1.txt").unwrap();
    let dir_calls = fake.calls_since(before).iter().filter(|c| c.contains("/dir/")).count();
    assert_eq!(dir_calls, 1, "same-dir rename should read dir only once");
    assert!(!fake.has("repo-default-1", "/a.txt") && fake.has("repo-default-1", "/a1.txt"));

    // File `stat` uses 1 HTTP call once RepoIndex is loaded (no extra GET /api2/repos/)
    let before = fake.calls();
    assert!(a.stat("/My Library/a1.txt").unwrap().is_some());
    assert_eq!(fake.calls_since(before).iter().filter(|c| c.contains("/api2/repos/")).count(), 0);

    // Directory rename & is_inside refusal
    a.mkdir("/My Library/FolderA").unwrap();
    a.rename("/My Library/FolderA", "/My Library/FolderB").unwrap();
    assert!(!fake.has("repo-default-1", "/FolderA") && fake.has("repo-default-1", "/FolderB"));
    assert!(a.rename("/My Library/FolderB", "/My Library/FolderB/child").is_err());
    assert!(a.copy("/My Library/FolderB", "/My Library/FolderB/child").is_err());

    // Cross-dir move with rename
    a.rename("/My Library/a1.txt", "/My Library/NewDir/a2.txt").unwrap();
    assert!(!fake.has("repo-default-1", "/a1.txt") && fake.has("repo-default-1", "/NewDir/a2.txt"));

    // Cross-dir rename via temp name when destination already has a file with `src_name`
    fake.put_file("repo-default-1", "/dup.txt", b"src-dup");
    fake.put_file("repo-default-1", "/NewDir/dup.txt", b"dst-dup");
    a.rename("/My Library/dup.txt", "/My Library/NewDir/renamed-dup.txt").unwrap();
    assert!(!fake.has("repo-default-1", "/dup.txt"));
    assert_eq!(fake.read_file("repo-default-1", "/NewDir/dup.txt").unwrap(), b"dst-dup");
    assert_eq!(fake.read_file("repo-default-1", "/NewDir/renamed-dup.txt").unwrap(), b"src-dup");

    // Same-folder copy with new name returns Ok(false) so caller streams bytes instead of colliding
    assert!(!a.copy("/My Library/b.txt", "/My Library/b-copy.txt").unwrap());

    // Cross-repo copy
    assert!(a.copy("/My Library/NewDir/a2.txt", "/Archive/a2.txt").unwrap());
    assert_eq!(fake.read_file("repo-2", "/a2.txt").unwrap(), b"alpha");

    // Copy collision refused (does NOT create "a2.txt (1)")
    assert!(a.copy("/My Library/NewDir/a2.txt", "/Archive/a2.txt").is_err());
    assert!(!fake.has("repo-2", "/a2.txt (1)"));

    // Batch copy & move into one sync-batch request + 200 OK `failed` partial error mapping
    fake.put_file("repo-default-1", "/m1.txt", b"1");
    fake.put_file("repo-default-1", "/m2.txt", b"2");
    let before = fake.calls();
    let res = a.copy_many(&[
        ("/My Library/m1.txt".into(), "/Archive/m1.txt".into()),
        ("/My Library/missing.txt".into(), "/Archive/missing.txt".into()),
        ("/My Library/m2.txt".into(), "/Archive/m2.txt".into()),
    ]);
    assert!(matches!(res[0], Ok(true)));
    assert!(res[1].is_err(), "missing source in batch copy must fail via 200 OK failed array");
    assert!(matches!(res[2], Ok(true)));
    assert_eq!(fake.calls_since(before).iter().filter(|c| c.contains("sync-batch-copy-item")).count(), 1);

    let before = fake.calls();
    let res = a.move_many(&[
        ("/My Library/m1.txt".into(), "/My Library/NewDir/m1.txt".into()),
        ("/My Library/nope.txt".into(), "/My Library/NewDir/nope.txt".into()),
        ("/My Library/m2.txt".into(), "/My Library/NewDir/m2.txt".into()),
    ]);
    assert!(res[0].is_ok());
    assert!(res[1].is_err(), "missing source in batch move must fail via 200 OK failed array");
    assert!(res[2].is_ok());
    assert_eq!(fake.calls_since(before).iter().filter(|c| c.contains("sync-batch-move-item")).count(), 1);
    assert!(!fake.has("repo-default-1", "/m1.txt") && fake.has("repo-default-1", "/NewDir/m1.txt"));

    // remove_dir refuses non-empty folder without deleting it
    assert!(a.remove_dir("/My Library/Sub").is_err());
    assert!(fake.has("repo-default-1", "/Sub/inside.txt"));
    a.remove_file("/My Library/Sub/inside.txt").unwrap();
    a.remove_dir("/My Library/Sub").unwrap();
    assert!(!fake.has("repo-default-1", "/Sub"));

    // Recursive remove deletes non-empty dir in one call
    a.remove("/My Library/NewDir", true).unwrap();
    assert!(!fake.has("repo-default-1", "/NewDir"));

    // delete_many maps 200 OK `failed` entries per-item
    let res = a.delete_many(&[
        "/Archive/m1.txt".into(),
        "/Archive/does-not-exist.txt".into(),
        "/Archive/m2.txt".into(),
    ]);
    assert!(res[0].is_ok());
    assert!(res[1].is_err(), "missing item in batch delete must fail via 200 OK failed array");
    assert!(res[2].is_ok());
    assert!(!fake.has("repo-2", "/m1.txt") && !fake.has("repo-2", "/m2.txt"));
}

#[test]
fn download_resumes_handles_200_fallback_refreshes_expired_link_and_honors_cancel() {
    let fake = Fake::start();
    let payload: Vec<u8> = (0..600_000).map(|i| (i * 31 % 251) as u8).collect();
    fake.put_file("repo-default-1", "/big.bin", &payload);
    fake.cut_download_at(123_456);

    let a = fake.account();
    let mut out = Vec::new();
    let mut seen = 0u64;
    a.download("/My Library/big.bin", &mut out, &mut |n| {
        seen = n;
        true
    })
    .unwrap();
    assert_eq!(out, payload);
    assert_eq!(seen, payload.len() as u64);
    assert!(!fake.download_saw_auth(), "Authorization header must never be sent to seafhttp/files");
    assert_eq!(fake.download_ranges(), vec!["bytes=123456-"]);

    // 200 OK fallback when a reverse proxy ignores Range
    fake.set_ignore_range(true);
    fake.cut_download_at(100_000);
    let mut out2 = Vec::new();
    a.download("/My Library/big.bin", &mut out2, &mut |_| true).unwrap();
    assert_eq!(out2, payload);
    fake.set_ignore_range(false);

    // Mid-stream expired download link triggers fresh link fetch + Range resume
    fake.set_expire_download_after_first(true);
    fake.cut_download_at(200_000);
    let mut out3 = Vec::new();
    a.download("/My Library/big.bin", &mut out3, &mut |_| true).unwrap();
    assert_eq!(out3, payload);

    // Cancellation stops promptly
    let mut partial = Vec::new();
    let err = a.download("/My Library/big.bin", &mut partial, &mut |_| false).unwrap_err();
    assert_eq!(err, CANCELLED);
    assert!(partial.len() < payload.len());
}

#[test]
fn upload_and_upload_file_support_chunked_reject_short_reads_and_guard_auth_origin() {
    let fake = Fake::start();
    let a = fake.account().with_chunk_size(1024);

    // Single-part upload + overwrite (replace=1)
    a.upload("/My Library/small.txt", &mut Cursor::new(b"v1"), 2, &mut |_| true).unwrap();
    assert_eq!(fake.read_file("repo-default-1", "/small.txt").unwrap(), b"v1");
    a.upload("/My Library/small.txt", &mut Cursor::new(b"v2-longer"), 9, &mut |_| true).unwrap();
    assert_eq!(fake.read_file("repo-default-1", "/small.txt").unwrap(), b"v2-longer");
    assert!(fake.upload_ranges().is_empty());

    // Short read in single-part upload must fail (not silently commit truncated data)
    assert!(a.upload("/My Library/short1.txt", &mut Cursor::new(b"abc"), 10, &mut |_| true).is_err());
    assert!(!fake.has("repo-default-1", "/short1.txt"));

    // Short read in chunked upload must fail (not silently return Ok without final chunk)
    let partial = vec![b'x'; 1500];
    assert!(a.upload("/My Library/short2.bin", &mut Cursor::new(&partial), 3000, &mut |_| true).is_err());
    assert!(!fake.has("repo-default-1", "/short2.bin"));

    // Chunked stream upload (> chunk_size = 1024)
    let before_ranges = fake.upload_ranges().len();
    let data: Vec<u8> = (0..3500).map(|i| (i * 17 % 253) as u8).collect();
    let mut ticks = Vec::new();
    a.upload("/My Library/chunked.bin", &mut Cursor::new(&data), data.len() as u64, &mut |n| {
        ticks.push(n);
        true
    })
    .unwrap();
    assert_eq!(fake.read_file("repo-default-1", "/chunked.bin").unwrap(), data);
    assert_eq!(
        &fake.upload_ranges()[before_ranges..],
        &["bytes 0-1023/3500", "bytes 1024-2047/3500", "bytes 2048-3071/3500", "bytes 3072-3499/3500"]
    );
    assert_eq!(*ticks.last().unwrap(), 3500);

    // Chunked upload_file from disk
    let dir = std::env::temp_dir().join(format!("oe-seafile-up-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("disk.bin");
    std::fs::write(&local, &data).unwrap();
    a.upload_file("/My Library/disk.bin", &local, &mut |_| true).unwrap();
    assert_eq!(fake.read_file("repo-default-1", "/disk.bin").unwrap(), data);
    let _ = std::fs::remove_dir_all(dir);

    // Cross-origin upload_link MUST NOT receive Authorization: Token header
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let other_addr = listener.local_addr().unwrap();
    let saw_auth = Arc::new(Mutex::new(false));
    let saw_auth_srv = saw_auth.clone();
    let handle = std::thread::spawn(move || {
        if let Ok((mut s, _)) = listener.accept() {
            let mut reader = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let t = line.trim();
                if t.is_empty() {
                    break;
                }
                if let Some((k, v)) = t.split_once(':') {
                    if k.eq_ignore_ascii_case("authorization") {
                        *saw_auth_srv.lock().unwrap() = true;
                    }
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if len > 0 {
                let mut drain = vec![0u8; len];
                let _ = reader.read_exact(&mut drain);
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
        }
    });
    fake.set_upload_link_override(Some(format!("http://{other_addr}/seafhttp/upload-api/other")));
    a.upload("/My Library/cross.txt", &mut Cursor::new(b"hi"), 2, &mut |_| true).unwrap();
    handle.join().unwrap();
    assert!(!*saw_auth.lock().unwrap(), "Authorization token must NEVER be sent to a different upload origin");
    fake.set_upload_link_override(None);
}

#[test]
fn retries_on_429_retry_after_and_drf_throttle_and_reads_quota() {
    let fake = Fake::start();
    fake.throttle(1);
    let a = fake.account();
    assert!(!a.list("/").unwrap().is_empty());
    assert_eq!(fake.throttled(), 1);

    fake.throttle_drf(1);
    let q = a.quota().unwrap();
    assert_eq!(fake.throttled(), 2);
    assert_eq!(q.limit(), Some(10 * 1024 * 1024 * 1024));
    assert_eq!(q.free(), Some(10 * 1024 * 1024 * 1024 - 512 * 1024 * 1024));

    // Unlimited self-hosted quota (total <= 0)
    fake.set_quota(1234, -2);
    let q = a.quota().unwrap();
    assert_eq!(q.usage, 1234);
    assert_eq!(q.limit(), None);
    assert_eq!(q.free(), None);
}

#[test]
fn cache_invalidates_on_head_commit_id_change_poll_handles_unrelated_and_cold_start() {
    let fake = Fake::start();
    fake.put_file("repo-default-1", "/Docs/a.txt", b"a");
    fake.put_file("repo-default-1", "/Other/x.txt", b"x");
    let dir = std::env::temp_dir().join(format!("oe-seafile-watch-{}", std::process::id()));
    let file = cache::file_in(&dir, "test-watch");
    {
        let a = fake.account_kept(&file);
        assert_eq!(a.list("/My Library/Docs").unwrap().len(), 1);
        assert_eq!(a.reread("/My Library/Docs").unwrap(), Fresh::Same);

        // Poll while unchanged: O(1) — only GET /api2/repos/, NO /dir/ call!
        let before = fake.calls();
        assert_eq!(a.poll("/My Library/Docs"), Polled::Same);
        let calls = fake.calls_since(before);
        assert_eq!(calls, vec!["GET /api2/repos/"]);

        // Edit in an UNRELATED folder bumps head_commit_id, but /Docs itself is unchanged -> Polled::Same!
        fake.put_file("repo-default-1", "/Other/y.txt", b"y");
        assert_eq!(a.poll("/My Library/Docs"), Polled::Same);

        // Edit in /Docs itself -> Polled::Changed
        fake.put_file("repo-default-1", "/Docs/b.txt", b"b");
        match a.poll("/My Library/Docs") {
            Polled::Changed(items) => assert_eq!(items.len(), 2),
            other => panic!("expected Polled::Changed, got {other:?}"),
        }

        // Transient 429 during poll -> Polled::Wait (not Polled::Failed)
        fake.throttle(1);
        assert!(matches!(a.poll("/My Library/Docs"), Polled::Wait(_)));

        a.lists.save_if_changed();
    }
    // Cold start: reopened account resolves `/My Library/Docs` from sealed disk cache BEFORE `libraries()` runs!
    let a2 = fake.account_kept(&file);
    assert_eq!(a2.cached("/My Library/Docs").unwrap().items.len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

fn temp_dl_file(tag: &str) -> (std::path::PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("oe-seafile-seg-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_file(&path);
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    (path, file)
}

#[test]
fn download_file_segmented_no_auth_fallbacks_refresh_stall_and_cancel() {
    use openexplorer_cloud::segmented::{Config, Split};
    use std::time::{Duration, Instant};

    let fake = Fake::start();
    let payload: Vec<u8> = (0..1_024 * 1024 + 313).map(|i| ((i * 29 + 7) % 251) as u8).collect();
    fake.put_file("repo-default-1", "/seg.bin", &payload);
    let a = fake.account();
    let cfg = Config {
        pieces: 4,
        split: Split { ask: 0.02, after: 0.02, min: 32 * 1024, stall: Duration::from_millis(120) },
        retries: 3,
        cancelled: CANCELLED,
    };

    // 1. Segmented download succeeds without ever sending Authorization to seafhttp.
    let (p, f) = temp_dl_file("ok");
    let mut seen = 0u64;
    a.download_file_with("/My Library/seg.bin", &f, true, 64 * 1024, cfg, &mut |n| {
        seen = n;
        true
    })
    .unwrap();
    drop(f);
    assert_eq!(std::fs::read(&p).unwrap(), payload);
    assert_eq!(seen, payload.len() as u64);
    assert!(!fake.download_saw_auth(), "Authorization must never be sent to seafhttp/files");
    assert_eq!(fake.download_heads(), 1);
    assert!(fake.download_ranges().len() >= 4, "expected parallel range requests, got {:?}", fake.download_ranges());
    let _ = std::fs::remove_file(&p);

    // 2. HTTP 200 ignoring Range falls back seamlessly with exact bytes.
    fake.clear_download_records();
    fake.set_ignore_range(true);
    let (p, f) = temp_dl_file("200");
    a.download_file_with("/My Library/seg.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    drop(f);
    assert_eq!(std::fs::read(&p).unwrap(), payload);
    assert!(!fake.download_saw_auth());
    let _ = std::fs::remove_file(&p);
    fake.set_ignore_range(false);

    // 3. Accept-Ranges: none falls back directly to single-stream download.
    fake.clear_download_records();
    fake.set_no_accept_ranges(true);
    let (p, f) = temp_dl_file("no-ranges");
    a.download_file_with("/My Library/seg.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    drop(f);
    assert_eq!(std::fs::read(&p).unwrap(), payload);
    assert_eq!(fake.download_heads(), 1);
    assert!(fake.download_ranges().is_empty(), "must not send Range when Accept-Ranges: none");
    assert!(!fake.download_saw_auth());
    let _ = std::fs::remove_file(&p);
    fake.set_no_accept_ranges(false);

    // 4. Expired link mid-transfer refreshes once per generation and finishes cleanly.
    fake.clear_download_records();
    fake.set_expire_download_after_first(true);
    let before = fake.calls();
    let (p, f) = temp_dl_file("refresh");
    a.download_file_with("/My Library/seg.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    drop(f);
    assert_eq!(std::fs::read(&p).unwrap(), payload);
    assert!(!fake.download_saw_auth());
    let link_calls = fake.calls_since(before).iter().filter(|c| c.starts_with("GET /api2/repos/") && c.ends_with("/file/")).count();
    assert_eq!(link_calls, 2, "expected initial link + 1 coalesced refresh");
    let _ = std::fs::remove_file(&p);

    // 5. Stalled segment is abandoned and retried promptly to completion.
    fake.clear_download_records();
    fake.stall_first_range(Duration::from_secs(3));
    let started = Instant::now();
    let (p, f) = temp_dl_file("stall");
    a.download_file_with("/My Library/seg.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    let elapsed = started.elapsed();
    drop(f);
    assert_eq!(std::fs::read(&p).unwrap(), payload);
    assert!(elapsed < Duration::from_secs(3), "expected stall recovery faster than 3s, took {elapsed:?}");
    let _ = std::fs::remove_file(&p);

    // 6. Cancellation returns CANCELLED promptly.
    let (p, f) = temp_dl_file("cancel");
    let err = a.download_file_with("/My Library/seg.bin", &f, true, 64 * 1024, cfg, &mut |_| false).unwrap_err();
    drop(f);
    assert_eq!(err, CANCELLED);
    let _ = std::fs::remove_file(&p);

    // 7. Cached file smaller than min_size skips HEAD probe completely (G2).
    let small = vec![0x42u8; 16 * 1024];
    fake.put_file("repo-default-1", "/small.bin", &small);
    let _ = a.list("/My Library").unwrap();
    fake.clear_download_records();
    let (p, f) = temp_dl_file("cached-small");
    a.download_file_with("/My Library/small.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    drop(f);
    assert_eq!(std::fs::read(&p).unwrap(), small);
    assert_eq!(fake.download_heads(), 0, "cached small file must not send HEAD");
    assert!(fake.download_ranges().is_empty());
    let _ = std::fs::remove_file(&p);
}
