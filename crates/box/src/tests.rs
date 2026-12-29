use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::account::{Account, Area};
use crate::api::{Api, Hosts};
use crate::cache;
use crate::fake::Fake;
use crate::meta::{parse_iso_seconds, parse_user};
use crate::store::{Store, StoredAccount};
use crate::{CANCELLED, ClientConfig, DEFAULT_PORT, oauth};

#[test]
fn client_config_parses_redacts_and_validates() {
    let c = ClientConfig::parse("\u{feff}{\"client_id\":\"cid\",\"client_secret\":\"super-secret\"}").unwrap();
    assert_eq!((c.client_id.as_str(), c.client_secret.as_str(), c.port), ("cid", "super-secret", DEFAULT_PORT));
    assert_eq!(c.redirect(), format!("http://localhost:{DEFAULT_PORT}"));
    let dbg = format!("{c:?}");
    assert!(!dbg.contains("super-secret") && dbg.contains("redacted"), "{dbg}");
    assert!(ClientConfig::parse(r#"{"client_id":"","client_secret":"s"}"#).is_err());
    assert!(ClientConfig::parse(r#"{"client_id":"a b","client_secret":"s"}"#).is_err());
    assert!(ClientConfig::parse(r#"{"client_id":"id","client_secret":"s","port":0}"#).is_err());
}

#[test]
fn iso_timestamps_handle_offsets_and_z() {
    let z = parse_iso_seconds("2026-05-12T15:50:38Z").unwrap();
    let minus7 = parse_iso_seconds("2026-05-12T08:50:38-07:00").unwrap();
    let plus2 = parse_iso_seconds("2026-05-12T17:50:38.123+02:00").unwrap();
    assert_eq!(z, minus7);
    assert_eq!(z, plus2);
    assert_eq!(parse_iso_seconds("invalid"), None);
}

#[test]
fn user_quota_supports_finite_and_unlimited() {
    let finite = parse_user(&serde_json::json!({
        "id": "1", "login": "Ana@Box.com", "name": "Ana", "space_amount": 1000, "space_used": 250, "max_upload_size": 500
    }))
    .unwrap();
    assert_eq!(finite.email, "ana@box.com");
    assert_eq!(finite.quota.total, Some(1000));
    assert_eq!(finite.quota.free(), Some(750));

    let unlimited = parse_user(&serde_json::json!({
        "id": "2", "login": "pro@box.com", "name": "Pro", "space_amount": -1, "space_used": 42
    }))
    .unwrap();
    assert_eq!(unlimited.quota.total, None);
    assert_eq!(unlimited.quota.free(), None);
    assert_eq!(unlimited.quota.used, 42);
}

#[test]
fn store_keeps_each_email_once() {
    let dir = std::env::temp_dir().join(format!("oe-box-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir.join("box-accounts.json"));
    store.add(StoredAccount { email: "Ana@Box.com".into(), name: "Ana".into(), user_id: "1".into(), client_id: "cid".into() }).unwrap();
    store.add(StoredAccount { email: "ana@box.com ".into(), name: "Ana Silva".into(), user_id: "1".into(), client_id: "cid".into() }).unwrap();
    let list = store.accounts();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].name, "Ana Silva");
    store.remove("ANA@box.com").unwrap();
    assert!(store.accounts().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oauth_authorize_url_and_state_validation() {
    use std::io::Write;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let cfg = ClientConfig { client_id: "cid".into(), client_secret: "csec".into(), port };
    let pending = oauth::begin(&cfg).unwrap();
    assert!(pending.url.starts_with("https://account.box.com/api/oauth2/authorize?"));
    let p = pending.port_for_test();
    let state = pending.state_for_test().to_string();
    let t = std::thread::spawn(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", p)).unwrap();
        write!(s, "GET /?code=abc123&state={state} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    });
    assert_eq!(pending.wait_for_code(&|| false).unwrap(), "abc123");
    t.join().unwrap();
    drop(pending);

    let pending2 = oauth::begin(&cfg).unwrap();
    let p2 = pending2.port_for_test();
    let t2 = std::thread::spawn(move || {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", p2)).unwrap();
        write!(s, "GET /?code=abc&state=forged HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    });
    assert!(pending2.wait_for_code(&|| false).is_err());
    t2.join().unwrap();
}

#[test]
fn single_flight_401_refresh_rotates_single_use_token_once() {
    let fake = Fake::start();
    fake.put_file("doc.txt", b"hello");
    fake.force_401(4);
    let saved_count = Arc::new(AtomicUsize::new(0));
    let last_saved = Arc::new(std::sync::Mutex::new(String::new()));
    let (sc, ls) = (Arc::clone(&saved_count), Arc::clone(&last_saved));
    let account = Arc::new(fake.account_with_refresh(Some(Arc::new(move |new_rt| {
        sc.fetch_add(1, Ordering::SeqCst);
        *ls.lock().unwrap() = new_rt.to_string();
    }))));

    let results: Vec<Result<_, String>> = std::thread::scope(|s| {
        (0..4)
            .map(|_| {
                let a = Arc::clone(&account);
                s.spawn(move || a.list("/All Files"))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect()
    });
    assert!(results.iter().all(Result::is_ok), "{results:?}");
    assert_eq!(saved_count.load(Ordering::SeqCst), 1, "single-flight refresh must rotate token once");
    assert_eq!(*last_saved.lock().unwrap(), fake.current_refresh_token());
    assert_ne!(fake.current_refresh_token(), "refresh-1");
}

#[test]
fn paginated_listing_mkdir_rename_move_copy_and_case_conflict() {
    let fake = Fake::start();
    fake.set_page_size(2);
    for i in 0..5 {
        fake.put_file(&format!("Docs/f{i}.txt"), format!("data-{i}").as_bytes());
    }
    let a = fake.account();
    let mut pages = 0usize;
    let mut seen = Vec::new();
    a.list_paged("/All Files/Docs", &mut |page, _| {
        pages += 1;
        seen.extend(page.into_iter().map(|e| e.name));
        true
    })
    .unwrap();
    assert_eq!(pages, 3);
    assert_eq!(seen.len(), 5);

    a.mkdir("/All Files/Archive").unwrap();
    // Case-insensitive conflict.
    assert!(a.mkdir("/All Files/archive").is_err());

    // Rename & move.
    a.rename("/All Files/Docs/f0.txt", "/All Files/Archive/renamed.txt").unwrap();
    assert!(!fake.has("Docs/f0.txt") && fake.has("Archive/renamed.txt"));

    // Server-side copy (file and folder).
    a.copy("/All Files/Archive/renamed.txt", "/All Files/Docs/copied.txt").unwrap();
    assert!(fake.has("Docs/copied.txt") && fake.has("Archive/renamed.txt"));
    a.copy("/All Files/Docs", "/All Files/DocsCopy").unwrap();
    assert!(fake.has("DocsCopy/copied.txt"));
}

#[test]
fn trash_restore_purge_empty_and_non_empty_remove_dir() {
    let fake = Fake::start();
    fake.put_file("BoxDir/inside.txt", b"payload");
    fake.put_file("dup.txt", b"one");
    let a = fake.account();

    // remove_empty_dir must fail on non-empty folder (no recursive=true).
    assert!(a.remove_empty_dir("/All Files/BoxDir").is_err());
    assert!(fake.has("BoxDir/inside.txt"));

    // Move file to trash and back.
    let (id, is_dir, _) = a.trash("/All Files/dup.txt").unwrap();
    assert!(!is_dir && !fake.has("dup.txt"));
    let trash = a.list_trash().unwrap();
    assert_eq!(trash.len(), 1);
    assert_eq!(trash[0].id, id);
    assert!(a.trash_origin("dup.txt").is_some());
    a.restore_id(&id, false).unwrap();
    assert!(fake.has("dup.txt"));

    // Put another item with same name through trash -> disambiguate twins.
    let (id1, _, _) = a.trash("/All Files/dup.txt").unwrap();
    fake.put_file("dup.txt", b"two");
    let (id2, _, _) = a.trash("/All Files/dup.txt").unwrap();
    let trash = a.list_trash().unwrap();
    assert_eq!(trash.len(), 2);
    assert!(trash.iter().any(|t| t.shown_name == "dup.txt"));
    assert!(trash.iter().any(|t| t.shown_name == "dup (2).txt"));
    assert_ne!(id1, id2);

    // Purge one, then empty the rest.
    let (purged, err) = a.bin_purge(&["dup (2).txt".into()]);
    assert!(err.is_none() && purged.len() == 1);
    assert_eq!(a.list_trash().unwrap().len(), 1);
    let emptied = a.bin_empty().unwrap();
    assert_eq!(emptied, 1);
    assert!(a.list_trash().unwrap().is_empty());

    // Recursive trash of folder + purge_active.
    a.trash("/All Files/BoxDir").unwrap();
    assert!(!fake.has("BoxDir"));
    fake.put_file("gone.txt", b"bye");
    a.purge_active("/All Files/gone.txt").unwrap();
    assert!(!fake.has("gone.txt"));
    assert!(a.list_trash().unwrap().iter().all(|t| t.name != "gone.txt"));
}

#[test]
fn direct_upload_version_overwrite_and_chunked_session_with_202_and_abort() {
    let fake = Fake::start();
    fake.set_part_size(16 * 1024);
    let a = fake.account();

    // Direct upload new file + overwrite new version.
    let data1 = b"first box version";
    let e1 = a.upload_with_limit("/All Files/note.txt", &mut Cursor::new(data1), data1.len() as u64, 1024, &mut |_| true).unwrap();
    let data2 = b"second box version!";
    let e2 = a.upload_with_limit("/All Files/note.txt", &mut Cursor::new(data2), data2.len() as u64, 1024, &mut |_| true).unwrap();
    assert_eq!(e1.id, e2.id, "overwrite must upload a new version of the same file id");

    // Local direct upload from disk.
    let dir = std::env::temp_dir().join(format!("oe-box-up-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("disk.bin");
    let big: Vec<u8> = (0..(40 * 1024)).map(|i| (i * 13 % 251) as u8).collect();
    std::fs::write(&local, &big).unwrap();

    // Chunked upload with 202 Accepted commit retry.
    fake.force_commit_202(1);
    let uploaded = a.upload_file_with_limit("/All Files/big.bin", &local, 1024, &mut |_| true).unwrap();
    assert_eq!(uploaded.size, big.len() as u64);

    let mut down = Vec::new();
    a.download("/All Files/big.bin", &mut down, &mut |_| true).unwrap();
    assert_eq!(down, big);

    // Cancelling a chunked upload aborts the session cleanly.
    let aborts_before = fake.aborted_sessions();
    let calls = AtomicUsize::new(0);
    let err = a
        .upload_file_with_limit("/All Files/cancel.bin", &local, 1024, &mut |_| {
            calls.fetch_add(1, Ordering::Relaxed) < 1
        })
        .unwrap_err();
    assert_eq!(err, CANCELLED);
    assert!(fake.aborted_sessions() > aborts_before, "aborted session must be cleaned up");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn download_redirect_202_range_resume_read_range_and_cancel() {
    let fake = Fake::start();
    let payload: Vec<u8> = (0..(64 * 1024)).map(|i| (i * 7 % 253) as u8).collect();
    fake.put_file("video.mp4", &payload);
    fake.force_download_202(1);
    fake.cut_first_download_at(10_000);
    let a = fake.account();

    let mut out = Vec::new();
    a.download("/All Files/video.mp4", &mut out, &mut |_| true).unwrap();
    assert_eq!(out, payload);

    // Quick Preview read_range slices exact bytes and cancels cleanly.
    let slice = a.read_range("/All Files/video.mp4", 1, 1000, 3000, &|| true).unwrap();
    assert_eq!(slice, payload[1000..3000]);
    let slice2 = a.read_range("/All Files/video.mp4", 1, 50_000, 70_000, &|| true).unwrap();
    assert_eq!(slice2, payload[50_000..]);
    let err = a.read_range("/All Files/video.mp4", 1, 0, 100, &|| false).unwrap_err();
    assert_eq!(err, CANCELLED);
}

#[test]
fn retries_429_and_503_with_retry_after_and_supports_links_and_events() {
    let fake = Fake::start();
    fake.put_file("shared.txt", b"hi");
    fake.force_status(429, 1, 1);
    fake.force_status(503, 1, 1);
    let a = fake.account();

    let items = a.list("/All Files").unwrap();
    assert_eq!(items.len(), 1);
    assert!(a.link_of("/All Files/shared.txt").unwrap().is_none());
    let link = a.create_link("/All Files/shared.txt").unwrap();
    assert!(link.starts_with("https://app.box.com/s/"));
    assert_eq!(a.link_of("/All Files/shared.txt").unwrap().as_deref(), Some(link.as_str()));
    a.remove_link("/All Files/shared.txt").unwrap();
    assert!(a.link_of("/All Files/shared.txt").unwrap().is_none());

    // Initial events poll captures stream_position; subsequent mutation shows up in poll.
    let _ = a.poll().unwrap();
    a.mkdir("/All Files/AfterPoll").unwrap();
    let ch = a.poll().unwrap();
    assert!(!ch.is_empty());

    // External move into AfterPoll must invalidate the previous cached parent folder ("0").
    a.list("/All Files").unwrap();
    assert!(a.kept("/All Files").is_some());
    let external = fake.account();
    external.rename("/All Files/shared.txt", "/All Files/AfterPoll/shared.txt").unwrap();
    let ch_move = a.poll().unwrap();
    assert!(ch_move.folders.contains("0"), "expected old parent 0 invalidated: {ch_move:?}");
    assert!(a.kept("/All Files").is_none());

    // Quota roundtrip.
    fake.set_quota(512, -1);
    let q = a.quota().unwrap();
    assert_eq!((q.total, q.used), (None, 512));

    // Confirm `Api` short_waits bounded retry time on `Retry-After: 10`.
    let start = std::time::Instant::now();
    fake.force_status(429, 10, 1);
    let _ = a.list("/All Files").unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn review_hardening_guards() {
    // 1. split_path and split_parent reject `.` and `..` instead of silently redirecting.
    assert_eq!(crate::meta::split_path("/All Files/Docs/file.txt"), Some(vec!["All Files", "Docs", "file.txt"]));
    assert_eq!(crate::meta::split_path("/All Files/Docs/.."), None);
    assert_eq!(crate::meta::split_path("/All Files/./Docs"), None);
    assert_eq!(crate::meta::split_parent("/All Files/Docs/.."), None);

    // 2. Tokens Debug redacts access_token and refresh_token.
    let tok = oauth::Tokens {
        access_token: "super-access-secret".into(),
        expires_in: 3600,
        refresh_token: Some("super-refresh-secret".into()),
        token_type: Some("bearer".into()),
    };
    let dbg = format!("{tok:?}");
    assert!(!dbg.contains("super-access-secret") && !dbg.contains("super-refresh-secret") && dbg.contains("redacted"), "{dbg}");

    // 3. validate_upload_url rejects scheme downgrade, wrong host, wrong port, and userinfo.
    assert!(crate::transfer::validate_upload_url("https://upload.box.com/api/2.0/files/upload_sessions/s1", "https://upload.box.com").is_ok());
    assert!(crate::transfer::validate_upload_url("http://upload.box.com/api/2.0/files/upload_sessions/s1", "https://upload.box.com").is_err());
    assert!(crate::transfer::validate_upload_url("https://evil.example/api/2.0/files/upload_sessions/s1", "https://upload.box.com").is_err());
    assert!(crate::transfer::validate_upload_url("https://upload.box.com:8443/api/2.0/files/upload_sessions/s1", "https://upload.box.com").is_err());
    assert!(crate::transfer::validate_upload_url("https://user:pass@upload.box.com/api/2.0/files/upload_sessions/s1", "https://upload.box.com").is_err());

    // 4. bin_purge resolves against the displayed Trash snapshot (never re-lists and shifts twin IDs).
    let fake = Fake::start();
    fake.put_file("twin.txt", b"first");
    let a = fake.account();
    let (id1, _, _) = a.trash("/All Files/twin.txt").unwrap();
    fake.put_file("twin.txt", b"second");
    let (id2, _, _) = a.trash("/All Files/twin.txt").unwrap();
    let shown = a.list_trash().unwrap();
    assert_eq!(shown.len(), 2);
    let first_shown = shown.iter().find(|t| t.id == id1).unwrap().shown_name.clone();
    // Simulate another client purging id2 externally between Trash listing and clicking Delete forever.
    a.purge_id(&id2, false).unwrap();
    // Now purge `first_shown`: must still target id1 (NOT fail or shift onto a new item).
    let (purged, err) = a.bin_purge(&[first_shown]);
    assert!(err.is_none() && purged.len() == 1);
    assert!(a.list_trash().unwrap().is_empty());

    // 5. Direct upload < 50 MB reports mid-flight progress and stops on cancel.
    fake.put_file("prog.txt", b"old");
    let dir = std::env::temp_dir().join(format!("oe-box-prog-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let local = dir.join("prog.bin");
    let payload = vec![b'x'; 512 * 1024];
    std::fs::write(&local, &payload).unwrap();
    let mut seen = Vec::new();
    let err = a
        .upload_file_with_limit("/All Files/prog.bin", &local, 1024 * 1024, &mut |bytes| {
            seen.push(bytes);
            bytes == 0
        })
        .unwrap_err();
    assert_eq!(err, CANCELLED);
    assert!(seen.len() >= 2, "expected mid-flight progress before cancel: {seen:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sealed_cache_roundtrip_and_area_aliases() {
    assert_eq!(Area::of("All Files"), Some(Area::Files));
    assert_eq!(Area::of("Todos os arquivos"), Some(Area::Files));
    assert_eq!(Area::of("Trash"), Some(Area::Trash));
    assert_eq!(Area::of("Lixeira"), Some(Area::Trash));

    let dir = std::env::temp_dir().join(format!("oe-box-cache-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    cache::set_dir(Some(dir.clone()));
    let api = Api::logged_in(Hosts::all("http://127.0.0.1:1"), "cid", "csec", "rt-1", "at-1", 3600, None);
    let acc = Account::open("ana@box.com".into(), "Ana".into(), "u1".into(), api);
    acc.store_folder_listing("0", vec![crate::meta::Entry {
        id: "f1".into(), name: "Secret.pdf".into(), dir: false, size: 12, modified: Some(1),
        sha1: String::new(), etag: "1".into(), parent_id: "0".into(),
    }]);
    acc.save_cache();
    let file = cache::file_of("ana@box.com").unwrap();
    let raw = std::fs::read(&file).unwrap();
    assert!(!raw.windows(10).any(|w| w == b"Secret.pdf"));
    let snap = cache::read(&file, &cache::Secret::of("u1", "rt-1")).unwrap();
    assert_eq!(snap.folders["0"][0].name, "Secret.pdf");
    assert_eq!(cache::read(&file, &cache::Secret::of("u1", "rt-2")).err(), Some(cache::Refusal::OtherKey));
    cache::set_dir(None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chunked_upload_returns_error_instead_of_deadlocking_when_all_parts_fail() {
    let fake = Fake::start();
    fake.set_part_size(4 * 1024);
    fake.fail_upload_parts(Some(401));
    let a = Arc::new(fake.account());
    let data = vec![b'z'; 4 * 1024 * 16]; // 16 parts (> CHUNK_SENDERS * 2 bounded queue)
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let acc = Arc::clone(&a);
    let handle = std::thread::spawn(move || {
        let res = acc.upload_with_limit("/All Files/big.bin", &mut Cursor::new(data), 4 * 1024 * 16, 1024, &mut |_| true);
        let _ = done_tx.send(res);
    });
    let res = done_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("upload_chunked must not deadlock when all workers fail");
    assert!(res.is_err(), "expected upload error, got {res:?}");
    handle.join().unwrap();
}

#[test]
fn trash_actions_by_id_do_not_shift_onto_refreshed_twin() {
    let fake = Fake::start();
    fake.put_file("dup.txt", b"eleven");
    let a = fake.account();
    let (id1, _, _) = a.trash("/All Files/dup.txt").unwrap();
    fake.put_file("dup.txt", b"twelve");
    let (id2, _, _) = a.trash("/All Files/dup.txt").unwrap();

    // User saw dup.txt = id1, dup (2).txt = id2.
    let shown = a.list_trash().unwrap();
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().any(|t| t.id == id1));
    assert!(shown.iter().any(|t| t.id == id2));

    // Another device restores id1 and Trash refreshes, so id2 shifts to shown name "dup.txt".
    a.restore_id(&id1, false).unwrap();
    let refreshed = a.list_trash().unwrap();
    assert_eq!(refreshed.len(), 1);
    assert_eq!(refreshed[0].id, id2);
    assert_eq!(refreshed[0].shown_name, "dup.txt");

    // Delete forever / Restore carrying the old row's ID (id1) must NOT touch id2.
    let (purged, err) = a.bin_purge_ids(&[(id1.clone(), false)]);
    assert!(purged.is_empty() && err.is_some());
    assert_eq!(a.list_trash().unwrap()[0].id, id2, "id2 must survive purge of id1");

    let (restored, err) = a.bin_restore_ids(&[(id1, false)]);
    assert!(restored.is_empty() && err.is_some());
    assert_eq!(a.list_trash().unwrap()[0].id, id2, "id2 must stay in Trash after restore of id1");
}
