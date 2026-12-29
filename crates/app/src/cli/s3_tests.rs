use std::sync::Arc;

use openexplorer_i18n::t;
use openexplorer_remote::Server;
use openexplorer_s3::fake::Fake as S3Fake;

use super::tests::{TempDir, assert_counts, clean_state, run_on};
use super::{EXIT_ERR, EXIT_OK};

#[test]
fn s3_fake_cli_roundtrip_permanent_delete_sync_and_isolation() {
    let fake1 = S3Fake::with_credentials("AKIA1", "SEC1", "us-east-1");
    fake1.add_bucket("second");
    let fake2 = S3Fake::with_credentials("AKIA2", "SEC2", "eu-west-1");
    fake2.put_object("bucket-a", "isolated.txt", b"account-two");

    let key1 = format!("cli-s3-1-{}", std::process::id());
    let key2 = format!("cli-s3-2-{}", std::process::id());
    openexplorer_s3::account::adopt(&key1, Arc::new(fake1.account()));
    openexplorer_s3::account::adopt(&key2, Arc::new(fake2.account()));

    let mut s = clean_state();
    s.servers.list = vec![
        Server::s3(&key1, &fake1.endpoint, "S3One"),
        Server::s3(&key2, &fake2.endpoint, "S3Two").with_s3_preset(openexplorer_s3::Preset::CloudflareR2),
    ];

    // listremotes names both isolated remotes s3-<name> and tags them as S3.
    let (code, out, err) = run_on(&mut s, &["listremotes", "--long"]);
    assert_eq!(code, EXIT_OK, "{err}");
    for expected_name in ["s3-S3One:", "s3-S3Two:"] {
        assert!(
            out.lines().any(|l| {
                let mut cols = l.split_whitespace();
                cols.next() == Some(expected_name) && cols.next() == Some("S3")
            }),
            "missing '{expected_name} S3' in:\n{out}"
        );
    }

    // about is not supported on S3.
    let (code, _, err) = run_on(&mut s, &["about", "s3-S3One:"]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains(t!("cli.about_not_supported")), "{err}");

    // lsf isolates accounts and lists buckets at root.
    let (code, out1, err) = run_on(&mut s, &["lsf", "s3-S3One:"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out1.contains("bucket-a/") && out1.contains("second/"), "{out1}");
    let (code, out2, err) = run_on(&mut s, &["lsf", "s3-S3Two:bucket-a"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out2.contains("isolated.txt"), "{out2}");
    let (code, out1_b, err) = run_on(&mut s, &["lsf", "s3-S3One:bucket-a"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(!out1_b.contains("isolated.txt"), "{out1_b}");

    // mkdir & copy local -> S3 -> local.
    let tmp = TempDir::new("s3");
    let src = tmp.path().join("up");
    let down = tmp.path().join("down");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("alpha.txt"), b"s3 payload").unwrap();
    std::fs::write(src.join("sub/beta.txt"), b"nested s3").unwrap();

    let remote_dir = "s3-S3One:bucket-a/Backup";
    assert_eq!(run_on(&mut s, &["mkdir", remote_dir]).0, EXIT_OK);
    let (code, _, err) = run_on(&mut s, &["copy", &src.display().to_string(), remote_dir, "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_counts(&err, 2, 0, 0);

    let (code, out, err) = run_on(&mut s, &["ls", remote_dir]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("alpha.txt") && out.contains("sub/beta.txt"), "{out}");

    let (code, _, err) = run_on(&mut s, &["copy", remote_dir, &down.display().to_string(), "--transfers", "2"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(std::fs::read(down.join("alpha.txt")).unwrap(), b"s3 payload");
    assert_eq!(std::fs::read(down.join("sub/beta.txt")).unwrap(), b"nested s3");

    // Cross-bucket server-side copy & move between accounts.
    let (code, _, err) = run_on(&mut s, &["copy", remote_dir, "s3-S3One:second/Copy"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(fake1.get_object("second", "Copy/alpha.txt").unwrap(), b"s3 payload");

    let (code, _, err) = run_on(&mut s, &["move", "s3-S3One:second/Copy", "s3-S3Two:bucket-a/FromOne"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(fake2.get_object("bucket-a", "FromOne/alpha.txt").unwrap(), b"s3 payload");
    assert!(fake1.get_object("second", "Copy/alpha.txt").is_none());

    // deletefile refuses without --permanent and changes nothing.
    let (code, _, err) = run_on(&mut s, &["deletefile", "s3-S3One:bucket-a/Backup/alpha.txt"]);
    assert_eq!(code, EXIT_ERR);
    assert!(err.contains("--permanent"), "{err}");
    assert!(fake1.get_object("bucket-a", "Backup/alpha.txt").is_some());

    // deletefile succeeds with --permanent.
    let (code, _, err) = run_on(&mut s, &["deletefile", "s3-S3One:bucket-a/Backup/alpha.txt", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake1.get_object("bucket-a", "Backup/alpha.txt").is_none());

    // sync --dry-run plans changes without modifying remote; sync with --permanent mirrors deletions.
    fake1.put_object("bucket-a", "Backup/stale.txt", b"old");
    let (code, dry_out, err) = run_on(&mut s, &["sync", &src.display().to_string(), remote_dir, "--dry-run", "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(dry_out.contains("alpha.txt") && dry_out.contains("stale.txt"), "{dry_out}");
    assert!(fake1.get_object("bucket-a", "Backup/alpha.txt").is_none());
    assert!(fake1.get_object("bucket-a", "Backup/stale.txt").is_some());

    let (code, _, err) = run_on(&mut s, &["sync", &src.display().to_string(), remote_dir, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(fake1.get_object("bucket-a", "Backup/alpha.txt").unwrap(), b"s3 payload");
    assert!(fake1.get_object("bucket-a", "Backup/stale.txt").is_none());

    // purge refuses without --permanent, succeeds with --permanent.
    assert_eq!(run_on(&mut s, &["purge", remote_dir]).0, EXIT_ERR);
    assert!(fake1.get_object("bucket-a", "Backup/alpha.txt").is_some());
    let (code, _, err) = run_on(&mut s, &["purge", remote_dir, "--permanent"]);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(fake1.list_keys("bucket-a").iter().all(|k| !k.starts_with("Backup/")));
}
