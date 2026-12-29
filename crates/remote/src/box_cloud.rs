//! A Box account as a connection the panes, the queue, and server-to-server transfers work
//! through: every call delegates to the shared account handle (`openexplorer_box::reach`).

use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use openexplorer_box::{Account, Entry};

use crate::{CANCELLED, Conn, Item, Progress, Result, Server, onward};

/// Named `BoxConn` to avoid shadowing `std::boxed::Box`.
pub struct BoxConn {
    account: Arc<Account>,
}

impl BoxConn {
    pub fn connect(server: &Server) -> Result<BoxConn> {
        Ok(BoxConn { account: openexplorer_box::reach(&server.user)? })
    }
}

fn item(e: Entry) -> Item {
    let modified = e.modified.filter(|t| *t > 0).map(|t| SystemTime::UNIX_EPOCH + Duration::from_secs(t as u64));
    Item { name: e.name, is_dir: e.dir, size: (!e.dir).then_some(e.size), modified, link: false }
}

fn same_cancel(e: String) -> String {
    if e == openexplorer_box::CANCELLED { CANCELLED.into() } else { e }
}

impl Conn for BoxConn {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        Ok(self.account.list(dir)?.into_iter().map(item).collect())
    }

    fn list_pages(&mut self, dir: &str, page: &mut dyn FnMut(Vec<Item>, bool) -> bool) -> Result<()> {
        self.account.list_paged(dir, &mut |entries, more| page(entries.into_iter().map(item).collect(), more))
    }

    fn stat(&mut self, path: &str) -> Result<Option<Item>> {
        Ok(self.account.stat(path)?.map(item))
    }

    fn stat_now(&mut self, path: &str) -> Result<Option<Item>> {
        Ok(self.account.stat_now(path)?.map(item))
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        self.account.mkdir(path).map(|_| ())
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.account.rename(from, to).map(|_| ())
    }

    fn remove_file(&mut self, path: &str) -> Result<()> {
        self.account.trash(path).map(|_| ())
    }

    /// Removes a folder only when empty (no `recursive=true`).
    fn remove_dir(&mut self, path: &str) -> Result<()> {
        self.account.remove_empty_dir(path)
    }

    /// Moves a file or whole folder to Box Trash in one call.
    fn remove(&mut self, path: &str, _is_dir: bool) -> Result<()> {
        self.account.trash(path).map(|_| ())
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
        self.account.upload(path, src, len, &mut onward(progress)).map(|_| ()).map_err(same_cancel)
    }

    fn upload_file(&mut self, path: &str, local: &Path, progress: Progress) -> Result<()> {
        self.account.upload_file(path, local, &mut onward(progress)).map(|_| ()).map_err(same_cancel)
    }

    fn home(&mut self) -> Result<String> {
        Ok("/".into())
    }

    fn is_link(&mut self, _path: &str) -> Result<bool> {
        Ok(false)
    }

    /// Server-side copy within the same Box account.
    fn copy(&mut self, from: &str, to: &str) -> Result<bool> {
        self.account.copy(from, to).map(|_| true)
    }

    fn alive(&mut self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::BoxConn;
    use crate::{Conn, Protocol, Server, Store};

    #[test]
    fn box_accounts_stay_out_of_servers_json() {
        let sv = Server::box_cloud("ana@box.com");
        assert!(sv.is_box() && !sv.is_dropbox());
        assert_eq!((sv.id.as_str(), sv.protocol, sv.host.as_str()), ("box:ana@box.com", Protocol::Box, "api.box.com"));
        assert_eq!(sv.address(), "box://ana@box.com");
        assert!(sv.supports_stream());
        assert!(!Protocol::ALL.contains(&Protocol::Box));
        let dir = std::env::temp_dir().join(format!("oe-remote-box-{}", std::process::id()));
        let store = Store::at(dir.join("servers.json"));
        assert!(store.save(sv, None).is_err());
        assert!(store.servers().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_is_server_side_remove_dir_checks_emptiness_and_read_range_streams() {
        let fake = openexplorer_box::fake::Fake::start();
        let email = format!("box-conn-{}@box.com", std::process::id());
        fake.put_file("Docs/clip.mp4", b"0123456789abcdef");
        openexplorer_box::account::adopt(&email, std::sync::Arc::new(fake.account()));
        let mut c = BoxConn::connect(&Server::box_cloud(&email)).unwrap();

        assert!(c.copy("/All Files/Docs/clip.mp4", "/All Files/Docs/clip2.mp4").unwrap());
        assert!(fake.has("Docs/clip2.mp4"));
        assert!(c.remove_dir("/All Files/Docs").is_err(), "non-empty folder must not be deleted");
        assert_eq!(c.read_range("/All Files/Docs/clip.mp4", 1, 4, 10, &|| true).unwrap(), b"456789");
        c.remove("/All Files/Docs", true).unwrap();
        assert!(!fake.has("Docs"));
    }
}
