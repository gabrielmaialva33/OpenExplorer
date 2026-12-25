//! A Seafile account as a connection the panes, the queue and the copies between servers work
//! through: every call goes to the shared account (see `openexplorer_seafile::reach`), so the
//! pool's "connections" to it cost no login of their own.
//!
//! `/` lists the account's libraries; copies and moves within the account happen on Seafile's
//! side (including across libraries and in batches).

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use openexplorer_seafile::Account;

use crate::{CANCELLED, Conn, Item, Progress, Result, Server, onward};

/// The Seafile account `server` stands for: its account id is `server.user`.
pub struct Seafile {
    account: Arc<Account>,
}

impl Seafile {
    pub fn connect(server: &Server) -> Result<Seafile> {
        Ok(Seafile { account: openexplorer_seafile::reach(&server.user)? })
    }
}

fn item(i: openexplorer_seafile::Item) -> Item {
    let modified = i.modified.filter(|t| *t > 0).map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs(t as u64));
    Item { name: i.name, is_dir: i.is_dir, size: i.size, modified, link: false }
}

fn same_cancel(e: String) -> String {
    if e == openexplorer_seafile::CANCELLED { CANCELLED.into() } else { e }
}

impl Conn for Seafile {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        Ok(self.account.list(dir)?.into_iter().map(item).collect())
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

    /// Only while the folder is empty (Seafile's DELETE is recursive, so `Account::remove_dir`
    /// checks a fresh listing first).
    fn remove_dir(&mut self, path: &str) -> Result<()> {
        self.account.remove_dir(path)
    }

    /// Removes a file or a whole folder recursively in one call.
    fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
        self.account.remove(path, is_dir)
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        self.account.download(path, out, &mut onward(progress)).map_err(same_cancel)
    }

    fn download_file(&mut self, path: &str, file: &std::fs::File, segmented: bool, progress: Progress) -> Result<()> {
        self.account.download_file(path, file, segmented, &mut onward(progress)).map_err(same_cancel)
    }

    fn upload(&mut self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        self.account.upload(path, src, len, &mut onward(progress)).map_err(same_cancel)
    }

    fn upload_file(&mut self, path: &str, local: &Path, progress: Progress) -> Result<()> {
        self.account.upload_file(path, local, &mut onward(progress)).map_err(same_cancel)
    }

    fn copy(&mut self, from: &str, to: &str) -> Result<bool> {
        self.account.copy(from, to)
    }

    fn copy_many(&mut self, copies: &[(String, String)]) -> Vec<Result<bool>> {
        self.account.copy_many(copies)
    }

    fn rename_many(&mut self, moves: &[(String, String)]) -> Vec<Result<()>> {
        self.account.move_many(moves)
    }

    fn batches(&self) -> (usize, u64) {
        (openexplorer_seafile::BATCH_MAX, 0)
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

    use super::Seafile;
    use crate::{Conn, Protocol, Server, Store};

    #[test]
    fn accounts_show_as_servers_of_their_own_and_stay_out_of_the_list() {
        let id = openexplorer_seafile::account_id("https://cloud.seafile.com:8443", "ana@exemplo.com").unwrap();
        let sv = Server::seafile(&id, "https://cloud.seafile.com:8443", "ana@exemplo.com (cloud.seafile.com)");
        assert!(sv.is_seafile() && !sv.is_mega());
        assert_eq!(sv.protocol, Protocol::Seafile);
        assert_eq!(sv.host, "cloud.seafile.com");
        assert_eq!(sv.port, 8443);
        assert_eq!(sv.address(), format!("seafile://{id}"));
        assert!(!Protocol::ALL.contains(&Protocol::Seafile));

        let dir = std::env::temp_dir().join(format!("oe-remote-seafile-{}", std::process::id()));
        let store = Store::at(dir.join("servers.json"));
        assert!(store.save(sv, None).is_err());
        assert!(store.servers().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn conn_works_end_to_end_against_fake_server() {
        let fake = openexplorer_seafile::fake::Fake::start();
        let id = format!("remote-seafile-{}", std::process::id());
        let account = std::sync::Arc::new(fake.account());
        openexplorer_seafile::account::adopt(&id, account);
        let sv = Server::seafile(&id, &fake.base, "Seafile Test");
        let mut c = Seafile::connect(&sv).unwrap();

        assert_eq!(c.home().unwrap(), "/");
        assert!(c.alive());
        assert_eq!(c.batches(), (openexplorer_seafile::BATCH_MAX, 0));
        assert_eq!(c.list("/").unwrap()[0].name, "My Library");

        c.mkdir("/My Library/Docs").unwrap();
        c.upload("/My Library/Docs/a.txt", &mut Cursor::new(b"hello"), 5, &mut |_| true).unwrap();
        let st = c.stat("/My Library/Docs/a.txt").unwrap().unwrap();
        assert!(!st.is_dir && st.size == Some(5));

        let mut downloaded = Vec::new();
        c.download("/My Library/Docs/a.txt", &mut downloaded, &mut |_| true).unwrap();
        assert_eq!(downloaded, b"hello");

        assert!(c.copy("/My Library/Docs/a.txt", "/My Library/a.txt").unwrap());
        c.rename("/My Library/a.txt", "/My Library/b.txt").unwrap();
        assert!(c.stat("/My Library/b.txt").unwrap().is_some());

        // Non-empty remove_dir fails; recursive remove succeeds
        assert!(c.remove_dir("/My Library/Docs").is_err());
        c.remove("/My Library/Docs", true).unwrap();
        assert!(c.stat("/My Library/Docs").unwrap().is_none());
    }
}
