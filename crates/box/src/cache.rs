//! Sealed on-disk cache of Box folder listings and the events `stream_position`, keyed by
//! normalized account e-mail via `openexplorer_cloud::sealed`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use openexplorer_cloud::sealed::{self, OnClear, Store};
use serde::{Deserialize, Serialize};

pub use openexplorer_cloud::sealed::Refusal;

use crate::meta::Entry;

/// Bumped when the serialized body shape changes.
pub const FORMAT: u32 = 1;

/// Maximum number of cached folders kept per account.
pub const MAX_FOLDERS: usize = 2000;

static STORE: Store = Store::new(b"OEBXLST\0", FORMAT, "lists", OnClear::Forget(crate::account::forget_kept));

/// Serializable snapshot of an account's cached folders and events stream position.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub folders: HashMap<String, Vec<Entry>>,
    pub stream_position: Option<String>,
}

/// Derives the sealing secret for one Box account from its user id and refresh token.
#[derive(Clone)]
pub struct Secret(sealed::Secret);

impl Secret {
    pub fn of(user_id: &str, refresh_token: &str) -> Secret {
        Secret(sealed::Secret::derive("OpenExplorer Box listing cache", user_id.as_bytes(), refresh_token.as_bytes()))
    }
}

pub fn set_dir(dir: Option<PathBuf>) {
    STORE.set_dir(dir);
}

pub fn dir() -> Option<PathBuf> {
    STORE.dir()
}

pub fn file_in(dir: &Path, email: &str) -> PathBuf {
    STORE.file_in(dir, &crate::store::normal_email(email))
}

pub fn file_of(email: &str) -> Option<PathBuf> {
    dir().map(|d| file_in(&d, email))
}

pub fn mark() -> u64 {
    STORE.mark()
}

pub fn cleared_since(mark: u64, file: &Path) -> bool {
    STORE.cleared_since(mark, file)
}

pub fn clear_with<R>(clear: impl FnOnce(&Path) -> R) -> Option<R> {
    STORE.clear_with(clear)
}

pub fn forget_file(file: &Path) {
    STORE.forget_file(file);
}

pub fn write_unless(file: &Path, secret: &Secret, snapshot: &Snapshot, forgotten: &AtomicBool, mark: u64) -> std::io::Result<bool> {
    let body = serde_json::to_vec(snapshot).map_err(std::io::Error::other)?;
    let sealed = STORE.seal_copy(&secret.0, &body);
    STORE.write_unless(file, &sealed, forgotten, mark)
}

pub fn read(file: &Path, secret: &Secret) -> Result<Snapshot, Refusal> {
    let (data, body) = STORE.read(file, &secret.0)?;
    serde_json::from_slice(&data[body]).map_err(|_| Refusal::Malformed)
}
