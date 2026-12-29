//! Sealed on-disk listing cache for S3 accounts (`openexplorer_cloud::sealed`).
//!
//! Files live under the directory configured by [`set_dir`] (`%LOCALAPPDATA%\OpenExplorer\s3`),
//! encrypted with AES-256-GCM under a key derived from `(account_id, secret_key)`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use openexplorer_cloud::sealed::{self, OnClear, Store};
use openexplorer_cloud::varint::{Reader, put_bytes, put_len, put_signed};

pub use openexplorer_cloud::sealed::Refusal;

use crate::account::Item;

/// Maximum age of a cached listing on disk.
pub const KEEP: Duration = Duration::from_secs(30 * 24 * 3600);
/// Maximum items retained in memory per account.
pub const MOST_ITEMS: usize = 400_000;
const SAVE_DELAY: Duration = Duration::from_secs(3);
pub const FORMAT: u32 = 1;

static STORE: Store = Store::new(b"OES3LST\0", FORMAT, "lists", OnClear::Forget(forget_open));
static OPEN: Mutex<Vec<Weak<Listings>>> = Mutex::new(Vec::new());

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub items: Vec<Item>,
    pub fetched: u64,
}

#[derive(Clone)]
pub struct Secret(sealed::Secret);

impl Secret {
    pub fn of(account_id: &str, secret_key: &str) -> Secret {
        Secret(sealed::Secret::derive(
            "OpenExplorer S3 listing cache",
            account_id.as_bytes(),
            secret_key.as_bytes(),
        ))
    }
}

pub fn set_dir(dir: Option<PathBuf>) {
    STORE.set_dir(dir);
}

pub fn dir() -> Option<PathBuf> {
    STORE.dir()
}

pub fn file_of(account_id: &str) -> Option<PathBuf> {
    dir().map(|d| STORE.file_in(&d, account_id.trim()))
}

pub fn clear_with<R>(clear: impl FnOnce(&Path) -> R) -> Option<R> {
    STORE.clear_with(clear)
}

pub fn forget_file(file: &Path) {
    STORE.forget_file(file);
}

fn forget_open() {
    let list: Vec<Arc<Listings>> = OPEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for cache in list {
        cache.clear_memory();
    }
}

/// `(bucket, prefix)`: `("", "")` for the bucket list, `(bucket, "")` for bucket root.
pub type Key = (String, String);

#[derive(Default)]
struct State {
    entries: HashMap<Key, Arc<Listing>>,
    item_count: usize,
    dirty: bool,
}

pub struct Listings {
    state: Mutex<State>,
    file: Option<(PathBuf, Secret)>,
    saving: AtomicBool,
    dropped: AtomicBool,
}

impl Listings {
    pub fn open(file: Option<(PathBuf, Secret)>) -> Arc<Listings> {
        let mut st = State::default();
        if let Some((path, secret)) = &file {
            match load_from_disk(path, secret) {
                Ok(map) => {
                    let cutoff = now().saturating_sub(KEEP.as_secs());
                    for (k, listing) in map {
                        if listing.fetched >= cutoff {
                            st.item_count += listing.items.len();
                            st.entries.insert(k, Arc::new(listing));
                        } else {
                            st.dirty = true;
                        }
                    }
                }
                Err(Refusal::Missing) => {}
                Err(why) => {
                    crate::api::log(&format!("S3 cache descartado: {why:?}"));
                    forget_file(path);
                }
            }
        }
        let cache = Arc::new(Listings {
            state: Mutex::new(st),
            file,
            saving: AtomicBool::new(false),
            dropped: AtomicBool::new(false),
        });
        let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|w| w.strong_count() > 0);
        open.push(Arc::downgrade(&cache));
        cache
    }

    pub fn get(&self, bucket: &str, prefix: &str) -> Option<Arc<Listing>> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .get(&(bucket.to_string(), prefix.to_string()))
            .cloned()
    }

    pub fn put(self: &Arc<Self>, bucket: &str, prefix: &str, items: Vec<Item>, fetched: u64) {
        let listing = Arc::new(Listing { items, fetched });
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.item_count += listing.items.len();
            if let Some(prev) = st.entries.insert((bucket.to_string(), prefix.to_string()), listing.clone()) {
                st.item_count = st.item_count.saturating_sub(prev.items.len());
            }
            while st.item_count > MOST_ITEMS && st.entries.len() > 1 {
                let oldest = st
                    .entries
                    .iter()
                    .filter(|(_, v)| !Arc::ptr_eq(v, &listing))
                    .min_by_key(|(_, v)| v.fetched)
                    .map(|(k, _)| k.clone());
                let Some(k) = oldest else { break };
                if let Some(gone) = st.entries.remove(&k) {
                    st.item_count = st.item_count.saturating_sub(gone.items.len());
                }
            }
            st.dirty = true;
        }
        self.schedule_save();
    }

    pub fn touch(&self, bucket: &str, prefix: &str, fetched: u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let key = (bucket.to_string(), prefix.to_string());
        let items = st
            .entries
            .get(&key)
            .filter(|prev| fetched.saturating_sub(prev.fetched) >= 3600)
            .map(|prev| prev.items.clone());
        if let Some(items) = items {
            st.entries.insert(key, Arc::new(Listing { items, fetched }));
        }
    }

    fn evict(self: &Arc<Self>, predicate: impl Fn(&Key) -> bool) {
        let removed = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let doomed: Vec<Key> = st.entries.keys().filter(|k| predicate(k)).cloned().collect();
            for k in &doomed {
                if let Some(v) = st.entries.remove(k) {
                    st.item_count = st.item_count.saturating_sub(v.items.len());
                }
            }
            if !doomed.is_empty() {
                st.dirty = true;
            }
            !doomed.is_empty()
        };
        if removed {
            self.schedule_save();
        }
    }

    pub fn forget(self: &Arc<Self>, bucket: &str, prefix: &str) {
        self.evict(|(b, p)| b == bucket && p == prefix);
    }

    pub fn forget_under(self: &Arc<Self>, bucket: &str, prefix: &str) {
        self.evict(|(b, p)| b == bucket && p.starts_with(prefix));
    }

    fn clear_memory(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.entries.clear();
        st.item_count = 0;
        st.dirty = false;
    }

    pub fn forget_all(&self) {
        self.dropped.store(true, Ordering::SeqCst);
        self.clear_memory();
        if let Some((path, _)) = &self.file {
            forget_file(path);
        }
    }

    fn schedule_save(self: &Arc<Self>) {
        if self.file.is_none() || self.saving.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(SAVE_DELAY);
            me.saving.store(false, Ordering::SeqCst);
            me.save_if_changed();
        });
    }

    pub fn save_if_changed(&self) {
        let Some((path, secret)) = &self.file else { return };
        if self.dropped.load(Ordering::SeqCst) {
            return;
        }
        let mark = STORE.mark();
        let body = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.dirty {
                return;
            }
            st.dirty = false;
            encode(&st.entries)
        };
        let sealed = STORE.seal(&secret.0, body);
        if let Err(e) = STORE.write_unless(path, &sealed, &self.dropped, mark) {
            crate::api::log(&format!("S3 cache save error: {e}"));
            self.state.lock().unwrap_or_else(|e| e.into_inner()).dirty = true;
        }
    }
}

const FLAG_DIR: u8 = 1;
const FLAG_SIZE: u8 = 2;
const FLAG_MOD: u8 = 4;

fn encode(entries: &HashMap<Key, Arc<Listing>>) -> Vec<u8> {
    let mut out = Vec::with_capacity(sealed::HEADER + entries.len() * 64 + sealed::TAG);
    out.resize(sealed::HEADER, 0);
    put_len(&mut out, entries.len() as u64);
    for ((bucket, prefix), listing) in entries {
        put_bytes(&mut out, bucket.as_bytes());
        put_bytes(&mut out, prefix.as_bytes());
        put_len(&mut out, listing.fetched);
        put_len(&mut out, listing.items.len() as u64);
        for item in &listing.items {
            let mut flags = 0u8;
            if item.is_dir {
                flags |= FLAG_DIR;
            }
            if item.size.is_some() {
                flags |= FLAG_SIZE;
            }
            if item.modified.is_some() {
                flags |= FLAG_MOD;
            }
            out.push(flags);
            put_bytes(&mut out, item.name.as_bytes());
            if let Some(sz) = item.size {
                put_len(&mut out, sz);
            }
            if let Some(m) = item.modified {
                put_signed(&mut out, m);
            }
        }
    }
    out
}

fn decode(body: &[u8]) -> Result<HashMap<Key, Listing>, Refusal> {
    let mut r = Reader::new(body);
    let count = r.count(4)?;
    let mut out = HashMap::with_capacity(count);
    for _ in 0..count {
        let bucket = r.text()?.to_string();
        let prefix = r.text()?.to_string();
        let fetched = r.unsigned()?;
        let n = r.count(2)?;
        let mut items = Vec::with_capacity(n);
        for _ in 0..n {
            let flags = r.byte()?;
            if flags & !(FLAG_DIR | FLAG_SIZE | FLAG_MOD) != 0 {
                return Err(Refusal::Malformed);
            }
            let name = r.text()?.to_string();
            let size = if flags & FLAG_SIZE != 0 { Some(r.unsigned()?) } else { None };
            let modified = if flags & FLAG_MOD != 0 { Some(r.signed()?) } else { None };
            items.push(Item { name, is_dir: flags & FLAG_DIR != 0, size, modified });
        }
        if out.insert((bucket, prefix), Listing { items, fetched }).is_some() {
            return Err(Refusal::Malformed);
        }
    }
    if !r.done() {
        return Err(Refusal::Malformed);
    }
    Ok(out)
}

fn load_from_disk(path: &Path, secret: &Secret) -> Result<HashMap<Key, Listing>, Refusal> {
    let (data, range) = STORE.read(path, &secret.0)?;
    decode(&data[range])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_cache_roundtrips_and_rejects_tampering() {
        let dir = std::env::temp_dir().join(format!("oe-s3-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = STORE.file_in(&dir, "acc-1");
        let secret = Secret::of("acc-1", "secret-key");
        let items = vec![Item { name: "açaí.jpg".into(), is_dir: false, size: Some(99), modified: Some(1_700_000_000_000) }];
        let map = HashMap::from([(("photos".into(), "2025/".into()), Arc::new(Listing { items: items.clone(), fetched: now() }))]);
        let sealed = STORE.seal(&secret.0, encode(&map));
        STORE.write_unless(&path, &sealed, &AtomicBool::new(false), STORE.mark()).unwrap();

        let loaded = load_from_disk(&path, &secret).unwrap();
        assert_eq!(loaded[&("photos".into(), "2025/".into())].items, items);
        assert!(load_from_disk(&path, &Secret::of("acc-1", "wrong")).is_err());

        let mut bad = sealed;
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert_eq!(STORE.open(&secret.0, &mut bad).err(), Some(Refusal::Tampered));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
