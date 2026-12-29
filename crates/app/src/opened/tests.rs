use std::io::{Read, Write};
use std::time::Duration;

use openexplorer_remote::{Protocol, Server};

use super::*;
use crate::model::Space;
use crate::servers::real::MemConn;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("oe-opened-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
        let _ = std::fs::remove_file(note_of(&self.0.join("copy")));
    }
}

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + secs)
}

fn stamp(size: u64, secs: u64) -> Stamp {
    Stamp { size: Some(size), modified: Some(at(secs)) }
}

fn write(path: &Path, text: &str, secs: u64) {
    std::fs::write(path, text).unwrap();
    std::fs::File::options().write(true).open(path).unwrap().set_modified(at(secs)).unwrap();
}

/// A copy as a download leaves it.
fn downloaded(copy: &Path, text: &str, secs: u64) {
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    write(copy, text, secs);
    keep_note(copy, Stamp::of_file(copy).unwrap(), stamp(text.len() as u64, secs));
}

fn file(id: &str, size: u64, secs: u64) -> Entry {
    Entry { id: id.into(), name: "notes.oe-test".into(), is_dir: false, size: Some(size), modified: Some(at(secs)), target: None, mime: None, md5: None, starred: false, drive_origin: None }
}

fn nas() -> Location {
    let server = Server { id: "opened-test".into(), name: "NAS".into(), protocol: Protocol::Dav, brand: None, host: "127.0.0.1".into(), port: 1, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
    Location::Server { server: Box::new(server), path: vec!["Docs".into()], find: None }
}

#[test]
fn only_an_edited_copy_counts_as_edited() {
    let dir = Folder::new("find");
    let copy = dir.0.join("notes.txt");
    assert_eq!(find(&copy, &stamp(3, 0)), Found::Outdated, "no copy yet");

    downloaded(&copy, "one", 0);
    assert_eq!(find(&copy, &stamp(3, 0)), Found::Current);
    assert_eq!(find(&copy, &stamp(5, 60)), Found::Outdated, "only the original changed");

    write(&copy, "two", 30);
    assert_eq!(find(&copy, &stamp(3, 0)), Found::Edited { original_changed: false }, "as long as before");
    assert_eq!(find(&copy, &stamp(5, 60)), Found::Edited { original_changed: true });
    assert_eq!(find(&copy, &Stamp { size: Some(3), modified: None }), Found::Edited { original_changed: false }, "a server that gives no dates");
}

#[test]
fn the_note_leaves_the_copys_folder_alone() {
    let dir = Folder::new("alone");
    let copy = dir.0.join("notes.txt");
    downloaded(&copy, "one", 0);
    let names: Vec<_> = std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["notes.txt"]);
}

#[test]
fn a_copy_from_before_the_notes_is_edited_only_if_newer() {
    let dir = Folder::new("no-note");
    let copy = dir.0.join("notes.txt");
    write(&copy, "edited", 30);
    assert_eq!(find(&copy, &stamp(3, 0)), Found::Edited { original_changed: false });
    assert_eq!(find(&copy, &stamp(3, 60)), Found::Outdated);

    downloaded(&dir.0.join("old name.txt"), "one", 0);
    assert_eq!(find(&copy, &stamp(3, 60)), Found::Outdated, "another name's note says nothing of this one");
}

/// Opening the file again used to delete the edited copy without a word.
#[test]
fn opening_again_asks_and_keeps_the_edited_copy() {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    ("opened-test", "/Docs/notes.oe-test").hash(&mut h);
    let id = format!("opened-test-{}", std::process::id());
    let drive = Location::Drive { email: "nobody@example.com".into(), space: Space::MyDrive, path: Vec::new() };
    for (loc, item, dir) in [(nas(), file("notes.oe-test", 3, 0), format!("{:016x}", h.finish())), (drive, file(&id, 3, 0), id.clone())] {
        let dir = Folder(std::env::temp_dir().join("OpenExplorer-abrir").join(dir));
        let copy = dir.0.join("notes.oe-test");
        downloaded(&copy, "one", 0);
        write(&copy, "my edit", 30);

        let mut s = State::placeholder();
        actions::open_file_in(&mut s, 0, &loc, &item);
        assert!(matches!(&s.dialog, Some(Dialog::Edited(e)) if e.copy == copy && !e.original_changed), "{loc:?}");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "my edit");
        assert!(s.transfers.is_empty());

        answer(&mut s, Choice::Download);
        assert!(s.dialog.is_none() && !copy.exists());
        assert_eq!(s.transfers.len(), 1, "it downloads again");
    }
}

#[test]
fn an_uploaded_copy_replaces_the_original_and_is_no_longer_edited() {
    let dir = Folder::new("send");
    let copy = dir.0.join("notes.txt");
    downloaded(&copy, "one", 0);
    write(&copy, "my edit", 30);
    let mut c = MemConn::new(false);
    c.files.insert("/notes.txt".into(), b"one".to_vec());

    send_back(&mut c, "/notes.txt", &copy, &stamp(3, 0), &Progress::new(None)).unwrap();
    assert_eq!(c.files["/notes.txt"], b"my edit");
    assert_eq!(find(&copy, &stamp(7, 90)), Found::Outdated);

    write(&copy, "another edit", 120);
    assert_eq!(find(&copy, &stamp(7, 90)), Found::Edited { original_changed: false });
}

#[test]
fn an_original_that_changed_meanwhile_is_not_replaced() {
    let dir = Folder::new("meanwhile");
    let copy = dir.0.join("notes.txt");
    downloaded(&copy, "one", 0);
    write(&copy, "my edit", 30);
    let mut c = MemConn::new(false);
    c.files.insert("/notes.txt".into(), b"someone else's".to_vec());

    let refused = send_back(&mut c, "/notes.txt", &copy, &stamp(3, 0), &Progress::new(None));
    assert_eq!(refused, Err(t!("opened.the_original_changed_meanwhile").into()));
    assert_eq!(c.files["/notes.txt"], b"someone else's");
    assert_eq!(find(&copy, &stamp(3, 0)), Found::Edited { original_changed: false });
}

/// Dropbox answers from a listing it keeps while that's known current.
#[test]
fn an_original_changed_since_its_folder_was_listed_is_not_replaced() {
    let dir = Folder::new("kept");
    let copy = dir.0.join("notes.txt");
    downloaded(&copy, "one", 0);
    write(&copy, "my edit", 30);
    let fake = openexplorer_dropbox::fake::Fake::start();
    let email = format!("opened-{}@example.com", std::process::id());
    let account = std::sync::Arc::new(fake.account());
    openexplorer_dropbox::account::adopt(&email, account.clone());
    let mut c = openexplorer_remote::connect(&Server::dropbox(&email), None).unwrap();
    fake.put_file("/notes.txt", b"one");
    c.list("/").unwrap();
    account.catch_up().unwrap();
    let seen = Stamp::of_item(&c.stat("/notes.txt").unwrap().unwrap());

    fake.put_file("/notes.txt", b"someone else's");
    let refused = send_back(&mut *c, "/notes.txt", &copy, &seen, &Progress::new(None));
    assert_eq!(refused, Err(t!("opened.the_original_changed_meanwhile").into()));
    assert_eq!(fake.content("/notes.txt"), b"someone else's");
}

#[test]
fn an_uploaded_copy_becomes_a_new_version_on_drive() {
    let dir = Folder::new("version");
    let copy = dir.0.join("notes.txt");
    downloaded(&copy, "one", 0);
    write(&copy, "my edit", 30);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let drive = Drive::for_test_server(format!("http://{}", listener.local_addr().unwrap()));
    let fake = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (mut seen, mut buf) = (Vec::new(), [0; 4096]);
        while !String::from_utf8_lossy(&seen).contains("my edit") {
            let n = sock.read(&mut buf).unwrap();
            assert!(n > 0, "the request ended early");
            seen.extend_from_slice(&buf[..n]);
        }
        let body = r#"{"id":"abc","name":"notes.txt","mimeType":"text/plain","size":"7","modifiedTime":"2023-11-14T22:13:50.000Z"}"#;
        write!(sock, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        String::from_utf8_lossy(&seen).lines().next().unwrap().to_string()
    });
    send_version(&drive, "abc", &copy, &Progress::new(None)).unwrap();
    let request = fake.join().unwrap();
    assert!(request.starts_with("PATCH ") && request.contains("/abc"), "{request}");
    assert_eq!(find(&copy, &stamp(7, 30)), Found::Current);
    assert_eq!(find(&copy, &stamp(9, 90)), Found::Outdated);
}
