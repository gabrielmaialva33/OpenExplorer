//! Integration tests for `openexplorer-s3` against the in-process fake S3 server.

use std::fs::OpenOptions;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use openexplorer_cloud::segmented::{Config, Split};

use crate::account::{Fresh, check_name};
use crate::api::Api;
use crate::fake::Fake;
use crate::preset::Preset;
use crate::upload::part_size_for;
use crate::CANCELLED;

fn pattern(len: usize) -> Vec<u8> {
    (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

fn temp_file(tag: &str) -> (PathBuf, std::fs::File) {
    let path = std::env::temp_dir().join(format!("oe-s3-test-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_file(&path);
    let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    (path, file)
}

#[test]
fn buckets_list_and_single_bucket_mode_skip_list_buckets() {
    let fake = Fake::start();
    fake.add_bucket("photos");
    fake.put_object("photos", "cat.jpg", b"meow");
    let acc = fake.account();
    let root = acc.list("/").unwrap();
    assert_eq!(root.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["bucket-a", "photos"]);
    assert_eq!(fake.sig_failures(), 0);

    // Single-bucket scoped key succeeds even when ListBuckets returns 403.
    fake.with_faults(|f| f.forbid_list_buckets = true);
    let scoped = fake.account_for_bucket("photos");
    let root_scoped = scoped.list("/").unwrap();
    assert_eq!(root_scoped.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["photos"]);
    let inside = scoped.list("/photos").unwrap();
    assert_eq!(inside.len(), 1);
    assert_eq!(inside[0].name, "cat.jpg");
    assert!(scoped.stat("/bucket-a").unwrap().is_none());
}

#[test]
fn paginated_listing_decodes_special_keys_and_preserves_continuation_token() {
    let fake = Fake::start();
    fake.with_faults(|f| f.max_page_size = 2);
    let names = [
        "dir/a b.txt",
        "dir/c+d.txt",
        "dir/e%20f.txt",
        "dir/g&h.txt",
        "dir/açaí.txt",
        "dir/sub/nested.txt",
    ];
    for n in names {
        fake.put_object("bucket-a", n, b"ok");
    }
    let acc = fake.account();
    let mut pages = 0usize;
    let mut got = Vec::new();
    acc.list_pages("/bucket-a/dir", &mut |items, _more| {
        pages += 1;
        got.extend(items.into_iter().map(|i| (i.name, i.is_dir)));
        true
    })
    .unwrap();
    assert!(pages >= 3, "expected multiple pages, got {pages}");
    got.sort();
    assert_eq!(
        got,
        vec![
            ("a b.txt".into(), false),
            ("açaí.txt".into(), false),
            ("c+d.txt".into(), false),
            ("e%20f.txt".into(), false),
            ("g&h.txt".into(), false),
            ("sub".into(), true),
        ]
    );
    // Cached reread returns Same when unchanged.
    assert_eq!(acc.reread("/bucket-a/dir").unwrap(), Fresh::Same);
    assert_eq!(fake.sig_failures(), 0);
}

#[test]
fn flat_walk_finds_nested_files_across_pages() {
    let fake = Fake::start();
    fake.with_faults(|f| f.max_page_size = 2);
    fake.put_object("bucket-a", "d/", b"");
    fake.put_object("bucket-a", "d/one.txt", b"1");
    fake.put_object("bucket-a", "d/sub/two.txt", b"22");
    fake.put_object("bucket-a", "d/sub/deep/three.txt", b"333");
    let acc = fake.account();
    let mut found = Vec::new();
    acc.walk("/bucket-a/d", &mut |items| {
        found.extend(items.into_iter().map(|(rel, it)| (rel, it.size)));
        true
    })
    .unwrap();
    found.sort();
    assert_eq!(
        found,
        vec![
            ("one.txt".into(), Some(1)),
            ("sub/deep/three.txt".into(), Some(3)),
            ("sub/two.txt".into(), Some(2)),
        ]
    );
}

#[test]
fn mkdir_stat_and_remove_guard_siblings_and_non_empty_folders() {
    let fake = Fake::start();
    let acc = fake.account();

    assert!(check_name("").is_err());
    assert!(check_name("a/b").is_err());
    assert!(check_name("..").is_err());
    assert!(acc.mkdir("/").is_err());
    assert!(acc.mkdir("/bucket-a").is_err());

    // Create folder, confirm stat, refuse duplicate mkdir.
    acc.mkdir("/bucket-a/foo").unwrap();
    assert!(acc.stat("/bucket-a/foo").unwrap().is_some_and(|i| i.is_dir));
    assert!(acc.mkdir("/bucket-a/foo").is_err());

    // Put files under foo/ AND sibling foobar (must NEVER be touched when deleting foo/).
    fake.put_object("bucket-a", "foo/a.txt", b"inside-foo");
    fake.put_object("bucket-a", "foo/sub/b.txt", b"nested-foo");
    fake.put_object("bucket-a", "foobar", b"sibling-file");
    fake.put_object("bucket-a", "foobar/c.txt", b"sibling-folder");

    // Non-empty remove_dir refuses.
    assert!(acc.remove_dir("/bucket-a/foo").is_err());
    assert!(fake.get_object("bucket-a", "foo/a.txt").is_some());

    // Recursive remove uses batch POST ?delete with valid Content-MD5 and spares foobar*.
    acc.remove("/bucket-a/foo", true).unwrap();
    assert!(fake.batch_delete_calls() >= 1);
    assert_eq!(fake.md5_failures(), 0);
    assert!(fake.get_object("bucket-a", "foo/a.txt").is_none());
    assert!(fake.get_object("bucket-a", "foo/sub/b.txt").is_none());
    assert!(fake.get_object("bucket-a", "foobar").is_some());
    assert!(fake.get_object("bucket-a", "foobar/c.txt").is_some());

    // 501 NotImplemented batch delete falls back cleanly to single DELETE.
    fake.with_faults(|f| f.disable_batch_delete = true);
    acc.remove("/bucket-a/foobar", true).unwrap();
    assert!(fake.get_object("bucket-a", "foobar/c.txt").is_none());
    // File named `foobar` (no trailing slash) is still untouched!
    assert!(fake.get_object("bucket-a", "foobar").is_some());

    // Same-name file `dup` and folder `dup/` coexist; mkdir rejects colliding with existing file.
    fake.put_object("bucket-a", "dup", b"file");
    assert!(acc.mkdir("/bucket-a/dup").is_err());
}

#[test]
fn upload_small_parallel_multipart_cancel_abort_and_huge_part_scaling() {
    // Huge file scaling above 256 MiB memory budget must never deadlock.
    assert!(part_size_for(5 * 1024 * 1024 * 1024 * 1024, 16 * 1024 * 1024) > 256 * 1024 * 1024);

    let fake = Fake::start();
    let acc = fake.account().with_thresholds(128 * 1024, 64 * 1024, 5_000_000_000);

    // Small single-PUT upload.
    let small = pattern(32 * 1024);
    acc.upload("/bucket-a/small.bin", &mut Cursor::new(&small), small.len() as u64, &mut |_| true).unwrap();
    assert_eq!(fake.get_object("bucket-a", "small.bin").unwrap(), small);

    // Large parallel multipart upload with HTTP 200 XML <Error> retry on complete.
    let big = pattern(300 * 1024 + 17);
    fake.with_faults(|f| f.complete_200_error_once = true);
    acc.upload("/bucket-a/big.bin", &mut Cursor::new(&big), big.len() as u64, &mut |_| true).unwrap();
    assert_eq!(fake.get_object("bucket-a", "big.bin").unwrap(), big);
    assert_eq!(fake.active_uploads(), 0);

    // Cancelled multipart upload must abort cleanly leaving zero active uploads.
    let calls = AtomicUsize::new(0);
    let err = acc
        .upload("/bucket-a/cancel.bin", &mut Cursor::new(&big), big.len() as u64, &mut |_| {
            calls.fetch_add(1, Ordering::Relaxed) < 2
        })
        .unwrap_err();
    assert_eq!(err, CANCELLED);
    assert_eq!(fake.aborted_uploads(), 1);
    assert_eq!(fake.active_uploads(), 0);
    assert!(fake.get_object("bucket-a", "cancel.bin").is_none());
}

#[test]
fn download_resume_md5_check_segmented_and_stream_range() {
    let fake = Fake::start();
    let data = pattern(1024 * 1024 + 93);
    fake.put_object("bucket-a", "media.bin", &data);
    let acc = fake.account();

    // Single-stream download resumes after mid-body connection cut.
    fake.with_faults(|f| f.cut_download_at = Some(200 * 1024));
    let mut out = Vec::new();
    acc.download("/bucket-a/media.bin", &mut out, &mut |_| true).unwrap();
    assert_eq!(out, data);

    // Corrupted single-part MD5 ETag is rejected.
    fake.with_faults(|f| f.corrupt_etag_on_get = true);
    let mut bad = Vec::new();
    assert!(acc.download("/bucket-a/media.bin", &mut bad, &mut |_| true).is_err());
    fake.with_faults(|f| f.corrupt_etag_on_get = false);

    // Segmented parallel download recovers from stalled first segment.
    fake.with_faults(|f| f.stall_first_range = Some(Duration::from_millis(800)));
    let (path, file) = temp_file("seg");
    let cfg = Config {
        pieces: 4,
        split: Split { ask: 0.02, after: 0.02, min: 32 * 1024, stall: Duration::from_millis(120) },
        retries: 3,
        cancelled: CANCELLED,
    };
    let started = Instant::now();
    acc.download_file_with("/bucket-a/media.bin", &file, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    assert!(started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
    assert_eq!(std::fs::read(&path).unwrap(), data);
    drop(file);
    let _ = std::fs::remove_file(&path);

    // Server ignoring Range falls back cleanly to single-stream download.
    fake.with_faults(|f| {
        f.stall_first_range = None;
        f.ignore_range = true;
    });
    let (path2, file2) = temp_file("norange");
    acc.download_file_with("/bucket-a/media.bin", &file2, true, 64 * 1024, cfg, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(&path2).unwrap(), data);
    drop(file2);
    let _ = std::fs::remove_file(&path2);
    fake.with_faults(|f| f.ignore_range = false);

    // read_range streams bytes, pins ETag per session, rejects 412 when object changes, and cancels.
    let slice = acc.read_range("/bucket-a/media.bin", 7, 100, 356, &|| true).unwrap();
    assert_eq!(slice, &data[100..356]);
    assert_eq!(acc.read_range("/bucket-a/media.bin", 7, 10, 20, &|| false), Err(CANCELLED.into()));
    // Replace object mid-session -> If-Match returns 412.
    fake.put_object("bucket-a", "media.bin", b"replaced");
    assert!(acc.read_range("/bucket-a/media.bin", 7, 0, 8, &|| true).is_err());
    // New session reads the new object cleanly.
    assert_eq!(acc.read_range("/bucket-a/media.bin", 8, 0, 100, &|| true).unwrap(), b"replaced");
    // Proxy returning 206 with mismatched ETag errors and evicts the pin for the session.
    fake.with_faults(|f| f.corrupt_etag_on_get = true);
    let err = acc.read_range("/bucket-a/media.bin", 8, 0, 8, &|| true).unwrap_err();
    assert_eq!(err, openexplorer_i18n::tr!("s3.object_changed_during_download", name = "media.bin"));
    fake.with_faults(|f| f.corrupt_etag_on_get = false);
    fake.put_object("bucket-a", "media.bin", b"replaced2");
    assert_eq!(acc.read_range("/bucket-a/media.bin", 8, 0, 9, &|| true).unwrap(), b"replaced2");
}

#[test]
fn copy_multipart_copy_rollback_and_safe_rename() {
    let fake = Fake::start();
    fake.add_bucket("bucket-b");
    let big = pattern(256 * 1024);
    fake.put_object("bucket-a", "src/a.txt", b"alpha");
    fake.put_object("bucket-a", "src/b.txt", b"beta");
    fake.put_object("bucket-a", "big.bin", &big);

    // Use low copy_single_limit to exercise UploadPartCopy.
    let acc = fake.account().with_thresholds(128 * 1024, 64 * 1024, 100 * 1024);

    // Single CopyObject retries HTTP 200 XML <Error>.
    fake.with_faults(|f| f.copy_200_error_once = true);
    acc.copy("/bucket-a/src/a.txt", "/bucket-b/copied.txt").unwrap();
    assert_eq!(fake.get_object("bucket-b", "copied.txt").unwrap(), b"alpha");

    // Multipart UploadPartCopy across buckets.
    acc.copy("/bucket-a/big.bin", "/bucket-b/big-copy.bin").unwrap();
    assert!(fake.copy_part_calls() >= 4);
    assert_eq!(fake.get_object("bucket-b", "big-copy.bin").unwrap(), big);

    // Partial folder copy failure rolls back created files and keeps source intact.
    fake.with_faults(|f| f.fail_copy_on_substring = Some("b.txt".into()));
    assert!(acc.copy("/bucket-a/src", "/bucket-b/dst").is_err());
    assert!(fake.get_object("bucket-b", "dst/a.txt").is_none());
    assert!(fake.get_object("bucket-b", "dst/b.txt").is_none());
    assert!(fake.get_object("bucket-a", "src/a.txt").is_some());
    assert!(fake.get_object("bucket-a", "src/b.txt").is_some());

    // Rename refuses to delete source when copy fails.
    assert!(acc.rename("/bucket-a/src", "/bucket-b/moved").is_err());
    assert!(fake.get_object("bucket-a", "src/a.txt").is_some());
    assert!(fake.get_object("bucket-a", "src/b.txt").is_some());

    // Rename succeeds once copy succeeds and deletes source.
    fake.with_faults(|f| f.fail_copy_on_substring = None);
    acc.rename("/bucket-a/src", "/bucket-b/moved").unwrap();
    assert_eq!(fake.get_object("bucket-b", "moved/a.txt").unwrap(), b"alpha");
    assert_eq!(fake.get_object("bucket-b", "moved/b.txt").unwrap(), b"beta");
    assert!(fake.get_object("bucket-a", "src/a.txt").is_none());
    assert!(fake.get_object("bucket-a", "src/b.txt").is_none());
}

#[test]
fn retries_429_503_and_ignores_untrusted_region_redirect_host() {
    let fake = Fake::start();
    fake.put_object("bucket-a", "r.txt", b"retried");
    let acc = fake.account();
    fake.with_faults(|f| {
        f.throttle_429 = 1;
        f.throttle_503 = 1;
    });
    let mut buf = Vec::new();
    acc.download("/bucket-a/r.txt", &mut buf, &mut |_| true).unwrap();
    assert_eq!(buf, b"retried");

    // 301 region redirect on Custom preset never rewrites the host away from the configured endpoint.
    let api = Api::new(Preset::Custom, &fake.endpoint, "us-east-1", &fake.access_key, &fake.secret_key, true);
    assert!(api.apply_redirect("bucket-a", "us-east-1", &fake.endpoint, "ap-southeast-1"));
    let target = api.build_target(Some("bucket-a"), Some("r.txt"), &[]).unwrap();
    assert!(target.url.starts_with(&fake.endpoint), "{}", target.url);
}

#[test]
fn delete_keys_count_and_stat_propagates_non_404_error() {
    let fake = Fake::start();
    fake.put_object("bucket-a", "d/ok.txt", b"ok");
    fake.put_object("bucket-a", "d/fail.txt", b"fail");
    let acc = fake.account();
    fake.with_faults(|f| f.delete_error_on_key = Some("d/fail.txt".into()));
    let keys = vec!["d/ok.txt".to_string(), "d/fail.txt".to_string()];
    let (left, _) = acc.delete_keys_count("bucket-a", &keys).unwrap_err();
    assert_eq!(left, 1);

    // 403 on HEAD bucket must surface as Err rather than Ok(None).
    let bad_api = Api::new(Preset::Custom, &fake.endpoint, &fake.region, "WRONG", "WRONG", true);
    let bad_acc = crate::account::Account::new("bad".into(), bad_api, None, None);
    assert!(bad_acc.stat("/bucket-a").is_err());
}

#[test]
fn strict_listing_rejects_unrepresentable_keys_and_non_empty_folder_markers() {
    let fake = Fake::start();
    fake.put_object("bucket-a", "p/ok.txt", b"ok");
    fake.put_object("bucket-a", "p//other.txt", b"hidden");
    let acc = fake.account();

    // Strict listing (used by cut/copy/move/sync) fails so `remove` never deletes unseen keys.
    let err = acc.list("/bucket-a/p").unwrap_err();
    assert!(err.contains("p//"), "expected unsupported key error, got: {err}");

    // Paged UI browsing still yields representable items.
    let mut browsed = Vec::new();
    acc.list_pages("/bucket-a/p", &mut |items, _| {
        browsed.extend(items.into_iter().map(|i| i.name));
        true
    })
    .unwrap();
    assert_eq!(browsed, vec!["ok.txt"]);

    // Non-empty trailing-slash object `q/sub/` must fail strict listing and refuse remove_dir.
    fake.put_object("bucket-a", "q/ok.txt", b"ok");
    fake.put_object("bucket-a", "q/sub/", b"secret data");
    let err = acc.list("/bucket-a/q/sub").unwrap_err();
    assert!(err.contains("q/sub/"), "expected non-empty marker error, got: {err}");
    assert!(acc.remove_dir("/bucket-a/q/sub").is_err(), "non-empty folder marker must not be deleted");
    assert_eq!(fake.get_object("bucket-a", "q/sub/").as_deref(), Some(b"secret data".as_slice()));

    // A normal 0-byte folder marker still lists cleanly.
    fake.put_object("bucket-a", "r/sub/", b"");
    fake.put_object("bucket-a", "r/sub/a.txt", b"hi");
    let items = acc.list("/bucket-a/r/sub").unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "a.txt");
}
