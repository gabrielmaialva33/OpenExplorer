//! An S3-compatible account as a connection the panes, queue, sync and CLI work through.
//!
//! Every call delegates to the shared `openexplorer_s3::Account` (`openexplorer_s3::reach`).
//! `/` lists the account's buckets (or the single configured bucket); copies and renames within
//! the account run server-side.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use openexplorer_s3::Account;

use crate::{CANCELLED, Conn, Item, Progress, Result, Server, onward};

/// The S3 account `server` stands for: its account id is `server.user`.
pub struct S3 {
    account: Arc<Account>,
}

impl S3 {
    pub fn connect(server: &Server) -> Result<S3> {
        Ok(S3 { account: openexplorer_s3::reach(&server.user)? })
    }
}

fn item(i: openexplorer_s3::Item) -> Item {
    let modified = i.modified.filter(|t| *t > 0).map(|t| SystemTime::UNIX_EPOCH + Duration::from_millis(t as u64));
    Item { name: i.name, is_dir: i.is_dir, size: i.size, modified, link: false }
}

fn same_cancel(e: String) -> String {
    if e == openexplorer_s3::CANCELLED { CANCELLED.into() } else { e }
}

impl Conn for S3 {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        Ok(self.account.list(dir)?.into_iter().map(item).collect())
    }

    fn list_pages(&mut self, dir: &str, page: &mut dyn FnMut(Vec<Item>, bool) -> bool) -> Result<()> {
        self.account.list_pages(dir, &mut |items, more| {
            page(items.into_iter().map(item).collect(), more)
        })
    }

    fn stat(&mut self, path: &str) -> Result<Option<Item>> {
        Ok(self.account.stat(path)?.map(item))
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.account.mkdir(path)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.account.rename(from, to)
    }

    fn remove_file(&mut self, path: &str) -> Result<()> {
        self.account.remove_file(path)
    }

    fn remove_dir(&mut self, path: &str) -> Result<()> {
        self.account.remove_dir(path)
    }

    fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
        self.account.remove(path, is_dir)
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        self.account.download(path, out, &mut onward(progress)).map_err(same_cancel)
    }

    fn download_file(&mut self, path: &str, file: &std::fs::File, segmented: bool, progress: Progress) -> Result<()> {
        self.account.download_file(path, file, segmented, &mut onward(progress)).map_err(same_cancel)
    }

    fn read_range(&mut self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        self.account.read_range(path, session, start, end, keep_going).map_err(same_cancel)
    }

    fn upload(&mut self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        self.account.upload(path, src, len, &mut onward(progress)).map_err(same_cancel)
    }

    fn upload_file(&mut self, path: &str, local: &Path, progress: Progress) -> Result<()> {
        self.account.upload_file(path, local, &mut onward(progress)).map_err(same_cancel)
    }

    fn copy(&mut self, from: &str, to: &str) -> Result<bool> {
        self.account.copy(from, to).map(|()| true)
    }

    fn home(&mut self) -> Result<String> {
        Ok("/".into())
    }

    fn is_link(&mut self, _path: &str) -> Result<bool> {
        Ok(false)
    }

    fn alive(&mut self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::S3;
    use crate::{Conn, Protocol, Server, Store};

    #[test]
    fn accounts_show_as_servers_of_their_own_and_stay_out_of_the_list() {
        let id = openexplorer_s3::account_id(openexplorer_s3::Preset::Custom, "https://s3.example.com:9000", "AKIA1", None).unwrap();
        let sv = Server::s3(&id, "https://s3.example.com:9000", "S3 Test");
        assert!(sv.is_s3() && !sv.is_b2() && !sv.is_seafile());
        assert_eq!(sv.protocol, Protocol::S3);
        assert_eq!(sv.host, "s3.example.com");
        assert_eq!(sv.port, 9000);
        assert_eq!(sv.address(), format!("s3://{id}"));
        assert!(sv.supports_stream());
        assert!(!Protocol::ALL.contains(&Protocol::S3));

        let dir = std::env::temp_dir().join(format!("oe-remote-s3-{}", std::process::id()));
        let store = Store::at(dir.join("servers.json"));
        assert!(store.save(sv, None).is_err());
        assert!(store.servers().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn conn_works_end_to_end_against_fake_server() {
        let fake = openexplorer_s3::fake::Fake::start();
        let id = format!("remote-s3-{}", std::process::id());
        openexplorer_s3::account::adopt(&id, std::sync::Arc::new(fake.account()));
        let sv = Server::s3(&id, &fake.endpoint, "S3 Fake");
        let mut c = S3::connect(&sv).unwrap();

        assert_eq!(c.home().unwrap(), "/");
        assert!(c.alive());
        assert_eq!(c.list("/").unwrap()[0].name, "bucket-a");

        c.mkdir("/bucket-a/docs").unwrap();
        c.upload("/bucket-a/docs/a.txt", &mut Cursor::new(b"hello s3"), 8, &mut |_| true).unwrap();
        let st = c.stat("/bucket-a/docs/a.txt").unwrap().unwrap();
        assert!(!st.is_dir && st.size == Some(8));

        let mut down = Vec::new();
        c.download("/bucket-a/docs/a.txt", &mut down, &mut |_| true).unwrap();
        assert_eq!(down, b"hello s3");
        assert_eq!(c.read_range("/bucket-a/docs/a.txt", 1, 2, 5, &|| true).unwrap(), b"llo");

        assert!(c.copy("/bucket-a/docs/a.txt", "/bucket-a/copy.txt").unwrap());
        c.rename("/bucket-a/copy.txt", "/bucket-a/moved.txt").unwrap();
        assert!(c.stat("/bucket-a/moved.txt").unwrap().is_some());

        // Non-empty remove_dir fails; recursive remove deletes folder cleanly.
        assert!(c.remove_dir("/bucket-a/docs").is_err());
        c.remove("/bucket-a/docs", true).unwrap();
        assert!(c.stat("/bucket-a/docs").unwrap().is_none());
    }
}
