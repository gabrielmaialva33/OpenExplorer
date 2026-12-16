//! Folder listings kept between openings and between runs, sealed on disk with AES-256-GCM
//! via `openexplorer_cloud::sealed` under a key derived from the account's token.
//!
//! Each listing carries a `tag` (`dir_id` for directories inside a library, or empty for root)
//! alongside the repo's `head_commit_id` tracked by [`crate::account::Account`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use openexplorer_cloud::sealed::{self, OnClear, Store};
use openexplorer_cloud::varint::{Reader, put_bytes, put_len, put_signed};

pub use openexplorer_cloud::sealed::Refusal;

use crate::account::Item;

/// How long a listing stays on disk at all.
pub const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// The items an account keeps in memory at most, over all its listings.
pub const MOST_ITEMS: usize = 400_000;
/// How long after a change the file is written.
const SAVE_AFTER: Duration = Duration::from_secs(3);

/// Bumped when the body's shape changes.
pub const FORMAT: u32 = 1;
const HEADER: usize = sealed::HEADER;
const TAG: usize = sealed::TAG;

static STORE: Store = Store::new(b"OESFLST\0", FORMAT, "lists", OnClear::Forget(forget_memory));

/// Seconds since 1970.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A folder's items as Seafile listed them, when, and its `dir_id` / `head_commit_id` tag.
#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub items: Vec<Item>,
    pub fetched: u64,
    pub tag: String,
}

impl Listing {
    pub fn age(&self) -> Duration {
        Duration::from_secs(now().saturating_sub(self.fetched))
    }
}

/// What seals and opens one account's file.
#[derive(Clone)]
pub struct Secret(sealed::Secret);

impl Secret {
    pub fn of(account_id: &str, token: &str) -> Secret {
        Secret(sealed::Secret::derive("OpenExplorer Seafile listing cache", account_id.as_bytes(), token.as_bytes()))
    }
}

static OPEN: Mutex<Vec<Weak<Listings>>> = Mutex::new(Vec::new());

/// The folder the listings are kept in; `None` keeps none (the default, and tests').
pub fn set_dir(dir: Option<PathBuf>) {
    STORE.set_dir(dir);
}

pub fn dir() -> Option<PathBuf> {
    STORE.dir()
}

pub fn file_in(dir: &Path, account_id: &str) -> PathBuf {
    STORE.file_in(dir, account_id.trim())
}

pub fn file_of(account_id: &str) -> Option<PathBuf> {
    dir().map(|d| file_in(&d, account_id))
}

pub fn clear_with<R>(clear: impl FnOnce(&Path) -> R) -> Option<R> {
    STORE.clear_with(clear)
}

pub fn clear_in<R>(dir: &Path, clear: impl FnOnce(&Path) -> R) -> R {
    STORE.clear_in(dir, clear)
}

fn forget_memory() {
    let open: Vec<Arc<Listings>> = OPEN.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for l in open {
        l.clear_memory();
    }
}

pub fn forget_file(file: &Path) {
    STORE.forget_file(file);
}

/// `(repo_id, dir_path)`: `("", "")` for the root library list, `(repo_id, "/")` for a library's
/// top, `(repo_id, "/a/b")` for a nested folder.
pub type Key = (String, String);

#[derive(Default)]
struct Inner {
    map: HashMap<Key, Arc<Listing>>,
    items: usize,
    dirty: bool,
}

/// One account's listings, in memory and in its sealed file.
pub struct Listings {
    inner: Mutex<Inner>,
    file: Option<(PathBuf, Secret)>,
    saving: AtomicBool,
    forgotten: AtomicBool,
}

impl Listings {
    pub fn open(file: Option<(PathBuf, Secret)>) -> Arc<Listings> {
        let mut inner = Inner::default();
        if let Some((path, secret)) = &file {
            match read(path, secret) {
                Ok(map) => {
                    let old = now().saturating_sub(KEEP.as_secs());
                    for (k, l) in map {
                        if l.fetched >= old {
                            inner.items += l.items.len();
                            inner.map.insert(k, Arc::new(l));
                        } else {
                            inner.dirty = true;
                        }
                    }
                    crate::api::log(&format!("Seafile cache: {} listagens lidas do disco", inner.map.len()));
                }
                Err(Refusal::Missing) => {}
                Err(why) => {
                    crate::api::log(&format!("Seafile cache: {why:?}, descartado"));
                    forget_file(path);
                }
            }
        }
        let l = Arc::new(Listings { inner: Mutex::new(inner), file, saving: AtomicBool::new(false), forgotten: AtomicBool::new(false) });
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|w| w.strong_count() > 0);
        open.push(Arc::downgrade(&l));
        l
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, repo_id: &str, dir_path: &str) -> Option<Arc<Listing>> {
        self.lock().map.get(&(repo_id.to_string(), dir_path.to_string())).cloned()
    }

    pub fn len(&self) -> usize {
        self.lock().map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn put(self: &Arc<Self>, repo_id: &str, dir_path: &str, items: Vec<Item>, fetched: u64, tag: String) -> Arc<Listing> {
        let listing = Arc::new(Listing { items, fetched, tag });
        {
            let mut inner = self.lock();
            inner.items += listing.items.len();
            if let Some(old) = inner.map.insert((repo_id.to_string(), dir_path.to_string()), listing.clone()) {
                inner.items -= old.items.len();
            }
            while inner.items > MOST_ITEMS && inner.map.len() > 1 {
                let Some(oldest) = inner.map.iter().filter(|(_, l)| !Arc::ptr_eq(l, &listing)).min_by_key(|(_, l)| l.fetched).map(|(k, _)| k.clone()) else { break };
                let gone = inner.map.remove(&oldest).expect("a listing just found");
                inner.items -= gone.items.len();
            }
            inner.dirty = true;
        }
        self.save_soon();
        listing
    }

    pub fn touch(&self, repo_id: &str, dir_path: &str, fetched: u64) {
        let mut inner = self.lock();
        let key = (repo_id.to_string(), dir_path.to_string());
        if let Some(old) = inner.map.get(&key)
            && fetched.saturating_sub(old.fetched) >= 3600
        {
            let moved = Arc::new(Listing { items: old.items.clone(), fetched, tag: old.tag.clone() });
            inner.map.insert(key, moved);
        }
    }

    fn drop_where(self: &Arc<Self>, drop: impl Fn(&Key) -> bool) {
        let gone = {
            let mut inner = self.lock();
            let keys: Vec<Key> = inner.map.keys().filter(|k| drop(k)).cloned().collect();
            for k in &keys {
                let l = inner.map.remove(k).expect("a key just listed");
                inner.items -= l.items.len();
            }
            inner.dirty |= !keys.is_empty();
            !keys.is_empty()
        };
        if gone {
            self.save_soon();
        }
    }

    pub fn forget(self: &Arc<Self>, repo_id: &str, dir_path: &str) {
        self.drop_where(|(r, p)| r == repo_id && p == dir_path);
    }

    pub fn forget_under(self: &Arc<Self>, repo_id: &str, dir_path: &str) {
        let prefix = if dir_path == "/" { "/".to_string() } else { format!("{}/", dir_path.trim_end_matches('/')) };
        self.drop_where(|(r, p)| r == repo_id && (p == dir_path || p.starts_with(&prefix)));
    }

    pub fn forget_repo(self: &Arc<Self>, repo_id: &str) {
        self.drop_where(|(r, _)| r == repo_id);
    }

    fn clear_memory(&self) {
        let mut inner = self.lock();
        inner.map.clear();
        inner.items = 0;
        inner.dirty = false;
    }

    pub fn forget_all(&self) {
        self.forgotten.store(true, Ordering::SeqCst);
        self.clear_memory();
        if let Some((file, _)) = &self.file {
            forget_file(file);
        }
    }

    fn save_soon(self: &Arc<Self>) {
        if self.file.is_none() || self.saving.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            std::thread::sleep(SAVE_AFTER);
            me.saving.store(false, Ordering::SeqCst);
            me.save_if_changed();
        });
    }

    pub fn save_if_changed(&self) {
        let Some((file, secret)) = &self.file else { return };
        if self.forgotten.load(Ordering::SeqCst) {
            return;
        }
        let mark = STORE.mark();
        let body = {
            let mut inner = self.lock();
            if !inner.dirty {
                return;
            }
            inner.dirty = false;
            encode(&inner.map)
        };
        let sealed = seal(secret, body);
        if let Err(e) = STORE.write_unless(file, &sealed, &self.forgotten, mark) {
            crate::api::log(&format!("Seafile cache: não consegui gravar as listagens: {e}"));
            self.lock().dirty = true;
        }
    }
}

const IS_DIR: u8 = 1;
const HAS_SIZE: u8 = 2;
const HAS_MODIFIED: u8 = 4;
const HAS_ID: u8 = 8;
const IS_ENCRYPTED: u8 = 16;
const IS_READ_ONLY: u8 = 32;

pub fn encode(map: &HashMap<Key, Arc<Listing>>) -> Vec<u8> {
    let items: usize = map.values().map(|l| l.items.len()).sum();
    let mut out = Vec::with_capacity(HEADER + items * 48 + TAG);
    out.resize(HEADER, 0);
    put_len(&mut out, map.len() as u64);
    for ((repo, dir_path), l) in map {
        put_bytes(&mut out, repo.as_bytes());
        put_bytes(&mut out, dir_path.as_bytes());
        put_len(&mut out, l.fetched);
        put_bytes(&mut out, l.tag.as_bytes());
        put_len(&mut out, l.items.len() as u64);
        for it in &l.items {
            let flag = |on: bool, f: u8| if on { f } else { 0 };
            out.push(
                flag(it.is_dir, IS_DIR)
                    | flag(it.size.is_some(), HAS_SIZE)
                    | flag(it.modified.is_some(), HAS_MODIFIED)
                    | flag(it.id.is_some(), HAS_ID)
                    | flag(it.encrypted, IS_ENCRYPTED)
                    | flag(it.read_only, IS_READ_ONLY),
            );
            put_bytes(&mut out, it.name.as_bytes());
            if let Some(s) = it.size {
                put_len(&mut out, s);
            }
            if let Some(m) = it.modified {
                put_signed(&mut out, m);
            }
            if let Some(id) = &it.id {
                put_bytes(&mut out, id.as_bytes());
            }
        }
    }
    out
}

pub fn decode(body: &[u8]) -> Result<HashMap<Key, Listing>, Refusal> {
    let mut r = Reader::new(body);
    let count = r.count(4)?;
    let mut map = HashMap::with_capacity(count);
    for _ in 0..count {
        let key = (r.text()?.to_string(), r.text()?.to_string());
        let fetched = r.unsigned()?;
        let tag = r.text()?.to_string();
        let n = r.count(2)?;
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            let flags = r.byte()?;
            if flags & !(IS_DIR | HAS_SIZE | HAS_MODIFIED | HAS_ID | IS_ENCRYPTED | IS_READ_ONLY) != 0 {
                return Err(Refusal::Malformed);
            }
            let name = r.text()?.to_string();
            let size = if flags & HAS_SIZE != 0 { Some(r.unsigned()?) } else { None };
            let modified = if flags & HAS_MODIFIED != 0 { Some(r.signed()?) } else { None };
            let id = if flags & HAS_ID != 0 { Some(r.text()?.to_string()) } else { None };
            items.push(Item {
                name,
                is_dir: flags & IS_DIR != 0,
                size,
                modified,
                id,
                encrypted: flags & IS_ENCRYPTED != 0,
                read_only: flags & IS_READ_ONLY != 0,
            });
        }
        if map.insert(key, Listing { items, fetched, tag }).is_some() {
            return Err(Refusal::Malformed);
        }
    }
    if !r.done() {
        return Err(Refusal::Malformed);
    }
    Ok(map)
}

pub fn seal(secret: &Secret, file: Vec<u8>) -> Vec<u8> {
    STORE.seal(&secret.0, file)
}

pub fn open(secret: &Secret, file: &mut [u8]) -> Result<std::ops::Range<usize>, Refusal> {
    STORE.open(&secret.0, file)
}

pub fn read(file: &Path, secret: &Secret) -> Result<HashMap<Key, Listing>, Refusal> {
    let (data, body) = STORE.read(file, &secret.0)?;
    decode(&data[body])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listings_roundtrip_sealed_on_disk() {
        let dir = std::env::temp_dir().join(format!("oe-seafile-cache-{}", std::process::id()));
        let file = file_in(&dir, "ana@ex.com@cloud.seafile.com");
        let secret = Secret::of("ana@ex.com@cloud.seafile.com", "tok123");
        let l = Listings::open(Some((file.clone(), secret.clone())));
        l.put(
            "repo-1",
            "/Docs",
            vec![Item { name: "relatório.pdf".into(), is_dir: false, size: Some(42), modified: Some(1_700_000_000), id: Some("abc".into()), encrypted: false, read_only: false }],
            now(),
            "dir-sha1".into(),
        );
        l.save_if_changed();
        let raw = std::fs::read(&file).unwrap();
        assert!(!raw.windows(4).any(|w| w == b"Docs"));
        let back = read(&file, &secret).unwrap();
        assert_eq!(back[&("repo-1".into(), "/Docs".into())].tag, "dir-sha1");
        assert_eq!(back[&("repo-1".into(), "/Docs".into())].items[0].name, "relatório.pdf");
        assert!(read(&file, &Secret::of("ana@ex.com@cloud.seafile.com", "other-tok")).is_err());
        l.forget_all();
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
