//! A connected Seafile account: its libraries, folders, encrypted-library in-memory unlock
//! passwords, sealed listing cache, and file/folder operations.
//!
//! One `Account` per account id is open at a time, shared by every pane and transfer (see
//! [`reach`]).
//!
//! Paths are `/<library>/<path>`:
//! - `/` lists the account's libraries (with deterministic disambiguation when two libraries
//!   share the same name);
//! - `/<library>` is the root `/` inside that library;
//! - `/<library>/a/b` is `/a/b` inside that library.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use openexplorer_i18n::{t, tr};
use serde_json::{Value, json};

use crate::api::{Api, Fail, Refused, encode_param, encode_path_param, error_text, parse_error_body};
use crate::cache::{self, Listing, Listings, Secret};
use crate::store::{self, Credentials, StoredAccount, account_id, display_name, normal_username, normalize_url};
use crate::watch::{self, Budget, Polled};
use crate::{Result, transfer};

/// Maximum items sent in one Seafile batch move/copy/delete request.
pub const BATCH_MAX: usize = 500;

/// An item in a Seafile listing (either a library at `/` or a file/folder inside a library).
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    /// Seconds since 1970.
    pub modified: Option<i64>,
    /// Library UUID at `/`, or dirent SHA-1 inside a library.
    pub id: Option<String>,
    /// True for encrypted libraries listed at `/`.
    pub encrypted: bool,
    /// True for read-only libraries or read-only items (`permission == "r"`).
    pub read_only: bool,
}

/// Metadata of a Seafile library returned by `GET /api2/repos/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    pub id: String,
    /// Raw library name on Seafile (may collide across owned/shared libraries).
    pub name: String,
    /// Unique name shown at `/` (`name`, or `name (2)` when disambiguated by `id`).
    pub display_name: String,
    pub encrypted: bool,
    pub read_only: bool,
    pub head_commit_id: String,
    pub size: u64,
    pub modified: Option<i64>,
}

impl Library {
    fn to_item(&self) -> Item {
        Item {
            name: self.display_name.clone(),
            is_dir: true,
            size: None,
            modified: self.modified,
            id: Some(self.id.clone()),
            encrypted: self.encrypted,
            read_only: self.read_only,
        }
    }
}

/// Storage quota from `GET /api2/account/info/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quota {
    pub usage: u64,
    /// Total quota in bytes; `<= 0` (e.g. `-2`) means unlimited on self-hosted servers.
    pub total: i64,
}

impl Quota {
    /// Total space limit in bytes, or `None` when unlimited (`total <= 0`).
    pub fn limit(&self) -> Option<u64> {
        (self.total > 0).then_some(self.total as u64)
    }

    /// Free bytes remaining, or `None` when unlimited.
    pub fn free(&self) -> Option<u64> {
        self.limit().map(|t| t.saturating_sub(self.usage))
    }
}

/// Result of re-reading a folder against its cached listing.
#[derive(Clone, Debug, PartialEq)]
pub enum Fresh {
    Same,
    Changed(Vec<Item>),
}

/// Structured listing error so the app can prompt for an encrypted library's password on `440`/`441`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListError {
    Locked { repo_id: String, repo_name: String },
    Failed(String),
}

impl ListError {
    pub fn text(&self) -> String {
        match self {
            ListError::Locked { repo_name, .. } => tr!("seafile.library_is_locked", name = repo_name),
            ListError::Failed(e) => e.clone(),
        }
    }
}

impl std::fmt::Display for ListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

impl From<ListError> for String {
    fn from(e: ListError) -> String {
        e.text()
    }
}

/// Parsed path inside a Seafile account: library display name + inner path starting with `/`
/// (`"/"` at the library root, `"/a/b"` inside). `None` represents `/` (the list of libraries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spot {
    pub lib: String,
    /// `"/"` at library top, else `"/a/b"` (no trailing slash).
    pub inner: String,
}

impl Spot {
    pub fn of(path: &str) -> Option<Spot> {
        let mut segs = path.split('/').filter(|s| !s.is_empty());
        let lib = segs.next()?.to_string();
        let rest: Vec<&str> = segs.collect();
        let inner = if rest.is_empty() { "/".to_string() } else { format!("/{}", rest.join("/")) };
        Some(Spot { lib, inner })
    }

    pub fn is_lib_root(&self) -> bool {
        self.inner == "/"
    }

    /// Returns `(parent_dir, name)` for a non-root inner path (`"/a/b"` -> `("/a", "b")`,
    /// `"/a"` -> `("/", "a")`).
    pub fn split_parent(&self) -> Option<(String, String)> {
        if self.is_lib_root() {
            return None;
        }
        let trimmed = self.inner.trim_end_matches('/');
        match trimmed.rsplit_once('/') {
            Some(("", name)) => Some(("/".to_string(), name.to_string())),
            Some((dir, name)) => Some((dir.to_string(), name.to_string())),
            None => None,
        }
    }
}

/// Validates a file or folder name before sending it to Seafile.
pub fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name == "." || name == ".." {
        return Err(t!("common.that_name_cant_be_used").into());
    }
    if name.contains('/') {
        return Err(t!("common.the_name_cant_have").into());
    }
    if name.chars().any(|c| (c as u32) < 32 || c == '\u{7f}') {
        return Err(t!("seafile.name_cant_have_control").into());
    }
    Ok(())
}

#[derive(Default)]
struct RepoIndex {
    loaded: bool,
    by_id: HashMap<String, Library>,
    by_name: HashMap<String, String>,
    commits: HashMap<String, String>,
}

impl RepoIndex {
    fn update(&mut self, libs: Vec<Library>) -> Vec<String> {
        let mut invalidated = Vec::new();
        let new_ids: HashSet<String> = libs.iter().map(|l| l.id.clone()).collect();
        for old_id in self.commits.keys() {
            if !new_ids.contains(old_id) {
                invalidated.push(old_id.clone());
            }
        }
        for l in &libs {
            if let Some(old_commit) = self.commits.get(&l.id)
                && !old_commit.is_empty()
                && !l.head_commit_id.is_empty()
                && old_commit != &l.head_commit_id
            {
                invalidated.push(l.id.clone());
            }
        }
        self.by_id.clear();
        self.by_name.clear();
        self.commits.clear();
        for l in libs {
            self.by_name.insert(l.display_name.clone(), l.id.clone());
            if !l.head_commit_id.is_empty() {
                self.commits.insert(l.id.clone(), l.head_commit_id.clone());
            }
            self.by_id.insert(l.id.clone(), l);
        }
        self.loaded = true;
        invalidated
    }

    fn by_display(&self, name: &str) -> Option<Library> {
        let id = self.by_name.get(name)?;
        self.by_id.get(id).cloned()
    }

    fn by_id(&self, id: &str) -> Option<Library> {
        self.by_id.get(id).cloned()
    }
}

pub struct Account {
    pub id: String,
    pub url: String,
    pub username: String,
    pub api: Api,
    pub(crate) lists: Arc<Listings>,
    repos: Mutex<RepoIndex>,
    /// In-memory only: `repo_id -> library password`. Never persisted to disk, keyring or logs.
    passwords: Mutex<HashMap<String, String>>,
    budget: Mutex<Budget>,
    changes: AtomicU64,
    pub(crate) chunk_size: u64,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account").field("id", &self.id).field("url", &self.url).field("username", &self.username).finish_non_exhaustive()
    }
}

impl Account {
    pub fn new(id: String, url: String, username: String, api: Api, cache_file: Option<PathBuf>) -> Account {
        let file = cache_file.map(|p| (p, Secret::of(&id, api.token())));
        let lists = Listings::open(file);
        Account {
            id,
            url,
            username,
            api,
            lists,
            repos: Mutex::new(RepoIndex::default()),
            passwords: Mutex::new(HashMap::new()),
            budget: Mutex::new(Budget::default()),
            changes: AtomicU64::new(0),
            chunk_size: transfer::CHUNK_SIZE,
        }
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn with_chunk_size(mut self, chunk_size: u64) -> Self {
        self.chunk_size = chunk_size.max(1);
        self
    }

    // -----------------------------------------------------------------------------------------
    // Encrypted library password management (in-memory only)

    /// Unlocks an encrypted library via `POST /api2/repos/{repo_id}/` (`password=...`).
    /// On success (`200` or `409`), caches the password in memory only so ~1h server TTL expiry
    /// re-unlocks transparently on `440`/`441`.
    pub fn unlock_library(&self, repo_id: &str, password: &str) -> Result<()> {
        let path = format!("/api2/repos/{}/", encode_param(repo_id));
        let (status, body) = self.api.post_form_raw(&path, &[("password", password)]).map_err(String::from)?;
        match status {
            200 => {
                self.passwords.lock().unwrap_or_else(|e| e.into_inner()).insert(repo_id.to_string(), password.to_string());
                Ok(())
            }
            409 => Ok(()),
            400 => Err(t!("seafile.wrong_library_password").into()),
            _ => Err(error_text(status, &parse_error_body(&body))),
        }
    }

    /// Whether a password is currently cached in memory for `repo_id`.
    pub fn is_unlocked(&self, repo_id: &str) -> bool {
        self.passwords.lock().unwrap_or_else(|e| e.into_inner()).contains_key(repo_id)
    }

    /// Runs `op` against `repo`. On HTTP `440`/`441`, if a password is cached in memory for
    /// `repo.id`, transparently re-unlocks once and retries `op`; if re-unlock fails with `400`,
    /// evicts the stale cached password and returns `Fail::Locked`.
    pub(crate) fn with_repo<T>(&self, repo: &Library, op: impl Fn() -> std::result::Result<T, Fail>) -> std::result::Result<T, Fail> {
        match op() {
            Ok(v) => Ok(v),
            Err(Fail::Locked) => {
                let cached_pw = self.passwords.lock().unwrap_or_else(|e| e.into_inner()).get(&repo.id).cloned();
                let Some(pw) = cached_pw else {
                    return Err(Fail::Locked);
                };
                let unlock_path = format!("/api2/repos/{}/", encode_param(&repo.id));
                let (status, body) = self.api.post_form_raw(&unlock_path, &[("password", &pw)])?;
                match status {
                    200 | 409 => op(),
                    400 => {
                        self.passwords.lock().unwrap_or_else(|e| e.into_inner()).remove(&repo.id);
                        Err(Fail::Locked)
                    }
                    _ => Err(Fail::Status { status, message: parse_error_body(&body), retry_after: None }),
                }
            }
            Err(other) => Err(other),
        }
    }

    pub(crate) fn map_repo_fail(repo: &Library, f: Fail) -> String {
        match f {
            Fail::Locked => tr!("seafile.library_is_locked", name = repo.display_name),
            other => other.text(),
        }
    }

    pub(crate) fn ensure_writable(repo: &Library) -> Result<()> {
        if repo.read_only {
            return Err(tr!("seafile.library_is_read_only", name = repo.display_name));
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Libraries (`GET /api2/repos/`)

    fn parse_repos(v: &Value) -> Result<Vec<Library>> {
        let arr = v.as_array().ok_or_else(|| t!("seafile.unexpected_answer").to_string())?;
        // Deduplicate by `id`, preferring `"rw"` over `"r"` if the same repo appears twice.
        let mut order: Vec<String> = Vec::new();
        let mut raw: HashMap<String, Library> = HashMap::new();
        for entry in arr {
            if entry.get("virtual").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            let Some(id) = entry.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let Some(name) = entry.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let perm = entry.get("permission").and_then(Value::as_str).unwrap_or("rw");
            let read_only = perm == "r";
            let encrypted = entry.get("encrypted").and_then(Value::as_bool).unwrap_or(false);
            let head_commit_id = entry.get("head_commit_id").and_then(Value::as_str).unwrap_or("").to_string();
            let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
            let modified = entry.get("mtime").and_then(Value::as_i64).filter(|t| *t > 0);
            let safe_display = name.replace('/', "_");
            let lib = Library {
                id: id.to_string(),
                name: name.to_string(),
                display_name: safe_display,
                encrypted,
                read_only,
                head_commit_id,
                size,
                modified,
            };
            match raw.get_mut(id) {
                Some(existing) => {
                    if existing.read_only && !lib.read_only {
                        *existing = lib;
                    }
                }
                None => {
                    order.push(id.to_string());
                    raw.insert(id.to_string(), lib);
                }
            }
        }
        let mut libs: Vec<Library> = order.into_iter().filter_map(|id| raw.remove(&id)).collect();
        disambiguate_names(&mut libs);
        Ok(libs)
    }

    fn refresh_repos(&self, patient: bool) -> std::result::Result<Vec<Library>, Fail> {
        let v = self.api.get_json("/api2/repos/", patient)?;
        let libs = Self::parse_repos(&v).map_err(Fail::Other)?;
        let invalidated = {
            let mut idx = self.repos.lock().unwrap_or_else(|e| e.into_inner());
            idx.update(libs.clone())
        };
        for repo_id in invalidated {
            self.lists.forget_repo(&repo_id);
        }
        let items: Vec<Item> = libs.iter().map(Library::to_item).collect();
        self.lists.put("", "", items, cache::now(), String::new());
        Ok(libs)
    }

    /// Lists all non-virtual libraries (fresh from Seafile).
    pub fn libraries(&self) -> Result<Vec<Library>> {
        self.refresh_repos(true).map_err(String::from)
    }

    /// Resolves a library display name to its [`Library`], fetching `/api2/repos/` if needed.
    pub(crate) fn resolve_repo(&self, lib_name: &str) -> Result<Library> {
        self.resolve_repo_opt(lib_name)?.ok_or_else(|| tr!("seafile.library_not_found", name = lib_name))
    }

    fn resolve_repo_opt(&self, lib_name: &str) -> Result<Option<Library>> {
        {
            let idx = self.repos.lock().unwrap_or_else(|e| e.into_inner());
            if idx.loaded
                && let Some(lib) = idx.by_display(lib_name)
            {
                return Ok(Some(lib));
            }
        }
        self.refresh_repos(true).map_err(String::from)?;
        Ok(self.repos.lock().unwrap_or_else(|e| e.into_inner()).by_display(lib_name))
    }

    /// Returns the [`Library`] containing `path`, or `None` for `/`.
    pub fn library_for_path(&self, path: &str) -> Result<Option<Library>> {
        let Some(spot) = Spot::of(path) else { return Ok(None) };
        self.resolve_repo(&spot.lib).map(Some)
    }

    /// Returns a library by its UUID from the loaded index, refreshing once if absent.
    pub fn library_by_id(&self, repo_id: &str) -> Result<Option<Library>> {
        {
            let idx = self.repos.lock().unwrap_or_else(|e| e.into_inner());
            if idx.loaded
                && let Some(lib) = idx.by_id(repo_id)
            {
                return Ok(Some(lib));
            }
        }
        self.refresh_repos(true).map_err(String::from)?;
        Ok(self.repos.lock().unwrap_or_else(|e| e.into_inner()).by_id(repo_id))
    }

    // -----------------------------------------------------------------------------------------
    // Listings, cache & watch

    /// Cached listing for `path`, if available in memory or loaded from disk.
    pub fn cached(&self, path: &str) -> Option<Arc<Listing>> {
        let Some(spot) = Spot::of(path) else {
            return self.lists.get("", "");
        };
        let repo_id = self
            .repos
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .by_display(&spot.lib)
            .map(|l| l.id)
            .or_else(|| {
                // On cold start before `refresh_repos()` runs, resolve from the sealed root cache.
                self.lists.get("", "")?.items.iter().find(|i| i.name == spot.lib).and_then(|i| i.id.clone())
            })?;
        self.lists.get(&repo_id, &spot.inner)
    }

    fn read_dir(&self, repo: &Library, dir_path: &str, patient: bool) -> std::result::Result<(Vec<Item>, String), Fail> {
        let endpoint = format!("/api/v2.1/repos/{}/dir/?p={}", encode_param(&repo.id), encode_path_param(dir_path));
        let v = self.with_repo(repo, || self.api.get_json(&endpoint, patient))?;
        let dir_id = v.get("dir_id").and_then(Value::as_str).unwrap_or("").to_string();
        let dirents = v.get("dirent_list").and_then(Value::as_array).ok_or_else(|| Fail::Other(t!("seafile.unexpected_answer").into()))?;
        let mut items = Vec::with_capacity(dirents.len());
        for d in dirents {
            let Some(name) = d.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let kind = d.get("type").and_then(Value::as_str).unwrap_or("file");
            let is_dir = kind == "dir";
            let size = (!is_dir).then(|| d.get("size").and_then(Value::as_u64).unwrap_or(0));
            let modified = d.get("mtime").and_then(Value::as_i64).filter(|t| *t > 0);
            let id = d.get("id").and_then(Value::as_str).map(str::to_string);
            let perm = d.get("permission").and_then(Value::as_str).unwrap_or(if repo.read_only { "r" } else { "rw" });
            items.push(Item {
                name: name.to_string(),
                is_dir,
                size,
                modified,
                id,
                encrypted: false,
                read_only: repo.read_only || perm == "r",
            });
        }
        Ok((items, dir_id))
    }

    fn cache_tag(repo: &Library, dir_id: &str) -> String {
        format!("{}|{dir_id}", repo.head_commit_id)
    }

    fn tag_commit(tag: &str) -> &str {
        tag.split('|').next().unwrap_or("")
    }

    fn read_path(&self, path: &str, patient: bool) -> std::result::Result<(Vec<Item>, bool), ListError> {
        let Some(spot) = Spot::of(path) else {
            let kept = self.lists.get("", "");
            let libs = self.refresh_repos(patient).map_err(|f| ListError::Failed(f.text()))?;
            let items: Vec<Item> = libs.iter().map(Library::to_item).collect();
            let same = kept.is_some_and(|k| k.items == items);
            return Ok((items, same));
        };
        let repo = self.resolve_repo(&spot.lib).map_err(ListError::Failed)?;
        let kept = self.lists.get(&repo.id, &spot.inner);
        let changes = self.changes.load(Ordering::SeqCst);
        let fetched = cache::now();
        let (items, dir_id) = match self.read_dir(&repo, &spot.inner, patient) {
            Ok(v) => v,
            Err(Fail::Locked) => return Err(ListError::Locked { repo_id: repo.id, repo_name: repo.display_name }),
            Err(f) => return Err(ListError::Failed(f.text())),
        };
        let same = kept.as_ref().is_some_and(|k| k.items == items);
        if self.changes.load(Ordering::SeqCst) == changes {
            let tag = Self::cache_tag(&repo, &dir_id);
            if same && kept.as_ref().is_some_and(|k| k.tag == tag) {
                self.lists.touch(&repo.id, &spot.inner, fetched);
            } else {
                self.lists.put(&repo.id, &spot.inner, items.clone(), fetched, tag);
            }
        }
        Ok((items, same))
    }

    /// Lists `path` freshly, returning a structured [`ListError`] (`Locked` vs `Failed`).
    pub fn list_result(&self, path: &str) -> std::result::Result<Vec<Item>, ListError> {
        self.read_path(path, true).map(|(items, _)| items)
    }

    /// Lists `path` freshly, flattening [`ListError`] into a localized error string.
    pub fn list(&self, path: &str) -> Result<Vec<Item>> {
        self.list_result(path).map_err(String::from)
    }

    /// Re-reads `path` against its cached listing.
    pub fn reread(&self, path: &str) -> std::result::Result<Fresh, ListError> {
        self.read_path(path, true).map(|(items, same)| if same { Fresh::Same } else { Fresh::Changed(items) })
    }

    /// Background poll for `path`: uses `head_commit_id` from `GET /api2/repos/` for O(1)
    /// change detection before deciding whether to re-read the directory.
    pub fn poll(&self, path: &str) -> Polled {
        let now = cache::now();
        if let Some(wait) = self.api.paused(now) {
            return Polled::Wait(wait);
        }
        if let Err(hold) = self.budget.lock().unwrap_or_else(|e| e.into_inner()).take(now, 1) {
            return hold;
        }
        // Capture the previous listing before `refresh_repos` drops invalidated repo entries,
        // so an edit in an unrelated folder of the same library still returns `Polled::Same`.
        let kept = self.cached(path);
        let Some(spot) = Spot::of(path) else {
            return match self.refresh_repos(false) {
                Ok(libs) => {
                    let items: Vec<Item> = libs.iter().map(Library::to_item).collect();
                    if kept.is_some_and(|k| k.items == items) { Polled::Same } else { Polled::Changed(items) }
                }
                Err(f) if f.transient() => Polled::Wait(self.api.paused(cache::now()).unwrap_or(watch::EVERY.as_secs())),
                Err(f) => Polled::Failed(f.text()),
            };
        };
        let libs = match self.refresh_repos(false) {
            Ok(l) => l,
            Err(f) if f.transient() => return Polled::Wait(self.api.paused(cache::now()).unwrap_or(watch::EVERY.as_secs())),
            Err(f) => return Polled::Failed(f.text()),
        };
        let Some(repo) = libs.into_iter().find(|l| l.display_name == spot.lib) else {
            return Polled::Failed(tr!("seafile.library_not_found", name = spot.lib));
        };
        // O(1) fast path: if we already have a cached listing whose stored `head_commit_id`
        // matches the library's current `head_commit_id`, nothing in this library changed!
        if !repo.head_commit_id.is_empty()
            && let Some(ref k) = kept
            && Self::tag_commit(&k.tag) == repo.head_commit_id
        {
            return Polled::Same;
        }
        let changes = self.changes.load(Ordering::SeqCst);
        let fetched = cache::now();
        match self.read_dir(&repo, &spot.inner, false) {
            Ok((items, dir_id)) => {
                let same = kept.as_ref().is_some_and(|k| k.items == items);
                if self.changes.load(Ordering::SeqCst) == changes {
                    let tag = Self::cache_tag(&repo, &dir_id);
                    self.lists.put(&repo.id, &spot.inner, items.clone(), fetched, tag);
                }
                if same { Polled::Same } else { Polled::Changed(items) }
            }
            Err(Fail::Locked) => Polled::Same,
            Err(f) if f.transient() => Polled::Wait(self.api.paused(cache::now()).unwrap_or(watch::EVERY.as_secs())),
            Err(f) => Polled::Failed(f.text()),
        }
    }

    pub fn stat(&self, path: &str) -> Result<Option<Item>> {
        let Some(spot) = Spot::of(path) else {
            return Ok(Some(Item { name: "/".into(), is_dir: true, size: None, modified: None, id: None, encrypted: false, read_only: false }));
        };
        if spot.is_lib_root() {
            let libs = self.refresh_repos(true).map_err(String::from)?;
            return Ok(libs.into_iter().find(|l| l.display_name == spot.lib).map(|r| r.to_item()));
        }
        let Some(repo) = self.resolve_repo_opt(&spot.lib)? else {
            return Ok(None);
        };
        let Some((parent_dir, name)) = spot.split_parent() else { return Ok(None) };
        let (entries, _) = match self.read_dir(&repo, &parent_dir, true) {
            Ok(v) => v,
            Err(Fail::Status { status: 404, .. }) => return Ok(None),
            Err(f) => return Err(Self::map_repo_fail(&repo, f)),
        };
        Ok(entries.into_iter().find(|i| i.name == name))
    }

    /// Invalidates cached listings touched by a mutation in `repo_id` at `dir_path` (and optionally
    /// everything under `under_dir`).
    pub(crate) fn changed(&self, repo_id: &str, parent_dir: &str, under_dir: Option<&str>) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        self.lists.forget(repo_id, parent_dir);
        if let Some(sub) = under_dir {
            self.lists.forget_under(repo_id, sub);
        }
        // Clear cached commit id for this repo so the next poll refreshes accurately.
        self.repos.lock().unwrap_or_else(|e| e.into_inner()).commits.remove(repo_id);
    }

    pub fn forget(&self, path: &str) {
        let Some(spot) = Spot::of(path) else {
            self.lists.forget("", "");
            return;
        };
        if let Some(lib) = self.repos.lock().unwrap_or_else(|e| e.into_inner()).by_display(&spot.lib) {
            self.lists.forget(&lib.id, &spot.inner);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Mutations

    fn require_inner(&self, path: &str) -> Result<(Library, Spot, String, String)> {
        let spot = Spot::of(path).ok_or_else(|| t!("seafile.only_inside_a_library").to_string())?;
        let (parent_dir, name) = spot.split_parent().ok_or_else(|| t!("seafile.only_inside_a_library").to_string())?;
        check_name(&name)?;
        let repo = self.resolve_repo(&spot.lib)?;
        Ok((repo, spot, parent_dir, name))
    }

    /// Creates a new folder at `path`. Refuses read-only libraries and existing names.
    pub fn mkdir(&self, path: &str) -> Result<()> {
        let (repo, spot, parent_dir, name) = self.require_inner(path)?;
        Self::ensure_writable(&repo)?;
        // Check if an item with that name already exists in parent_dir.
        if let Ok((entries, _)) = self.read_dir(&repo, &parent_dir, true)
            && entries.iter().any(|i| i.name == name)
        {
            return Err(tr!("seafile.already_exists_name", name));
        }
        let endpoint = format!("/api2/repos/{}/dir/?p={}", encode_param(&repo.id), encode_path_param(&spot.inner));
        self.with_repo(&repo, || self.api.post_form(&endpoint, &[("operation", "mkdir")], true)).map_err(|f| Self::map_repo_fail(&repo, f))?;
        self.changed(&repo.id, &parent_dir, None);
        Ok(())
    }

    fn rename_in_place(&self, repo: &Library, inner: &str, is_dir: bool, new_name: &str) -> Result<()> {
        let kind = if is_dir { "dir" } else { "file" };
        let endpoint = format!("/api2/repos/{}/{kind}/?p={}", encode_param(&repo.id), encode_path_param(inner));
        self.with_repo(repo, || self.api.post_form(&endpoint, &[("operation", "rename"), ("newname", new_name)], true)).map_err(|f| Self::map_repo_fail(repo, f))?;
        Ok(())
    }

    fn parse_batch_failures(v: &Value) -> Result<HashMap<String, String>> {
        let mut failed = HashMap::new();
        if let Some(arr) = v.get("failed").and_then(Value::as_array) {
            for item in arr {
                let name = item
                    .get("obj_name")
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let msg = item
                    .get("error_msg")
                    .or_else(|| item.get("error"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| t!("seafile.unexpected_answer").into());
                if !name.is_empty() {
                    failed.insert(name, msg);
                } else {
                    return Err(msg);
                }
            }
        }
        if failed.is_empty() && v.get("success").and_then(Value::as_bool) == Some(false) {
            let msg = v
                .get("error_msg")
                .or_else(|| v.get("detail"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| t!("seafile.unexpected_answer").into());
            return Err(msg);
        }
        Ok(failed)
    }

    fn sync_batch_relocate(
        &self,
        moving: bool,
        src_repo: &Library,
        src_parent: &str,
        dirents: &[String],
        dst_repo: &Library,
        dst_parent: &str,
    ) -> Result<HashMap<String, String>> {
        let endpoint = if moving { "/api/v2.1/repos/sync-batch-move-item/" } else { "/api/v2.1/repos/sync-batch-copy-item/" };
        let body = json!({
            "src_repo_id": src_repo.id,
            "src_parent_dir": src_parent,
            "src_dirents": dirents,
            "dst_repo_id": dst_repo.id,
            "dst_parent_dir": dst_parent,
        });
        // Run nested `with_repo` for both src and dst so encrypted cross-repo ops transparently re-unlock!
        let v = self.with_repo(src_repo, || self.with_repo(dst_repo, || self.api.post_json(endpoint, &body, true))).map_err(|f| match f {
            Fail::Locked => {
                let name = if src_repo.encrypted && !self.is_unlocked(&src_repo.id) {
                    &src_repo.display_name
                } else if dst_repo.encrypted && !self.is_unlocked(&dst_repo.id) {
                    &dst_repo.display_name
                } else if src_repo.encrypted {
                    &src_repo.display_name
                } else {
                    &dst_repo.display_name
                };
                tr!("seafile.library_is_locked", name)
            }
            other => other.text(),
        })?;
        Self::parse_batch_failures(&v)
    }

    fn sync_single_relocate(&self, moving: bool, src_repo: &Library, src_parent: &str, name: &str, dst_repo: &Library, dst_parent: &str) -> Result<()> {
        let failed = self.sync_batch_relocate(moving, src_repo, src_parent, &[name.to_string()], dst_repo, dst_parent)?;
        if let Some((_, msg)) = failed.into_iter().next() {
            return Err(msg);
        }
        Ok(())
    }

    fn is_inside(src_repo: &Library, src_inner: &str, dst_repo: &Library, dst_inner: &str) -> bool {
        if src_repo.id != dst_repo.id {
            return false;
        }
        let prefix = format!("{}/", src_inner.trim_end_matches('/'));
        dst_inner == src_inner || dst_inner.starts_with(&prefix)
    }

    /// Renames or moves `from` to `to` (same dir, cross dir, or cross library).
    /// Fails if `to` already exists (never silently auto-renames to `name (1)`).
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (src_repo, src_spot, src_parent, src_name) = self.require_inner(from)?;
        let (dst_repo, dst_spot, dst_parent, dst_name) = self.require_inner(to)?;
        Self::ensure_writable(&src_repo)?;
        Self::ensure_writable(&dst_repo)?;
        if src_repo.id == dst_repo.id && src_spot.inner == dst_spot.inner {
            return Ok(());
        }
        let same_dir = src_repo.id == dst_repo.id && src_parent == dst_parent;
        let (src_entries, _) = self.read_dir(&src_repo, &src_parent, true).map_err(|f| Self::map_repo_fail(&src_repo, f))?;
        let src_item = src_entries.iter().find(|i| i.name == src_name).cloned().ok_or_else(|| tr!("seafile.name_is_no_longer_on", name = src_name))?;
        if src_item.is_dir && Self::is_inside(&src_repo, &src_spot.inner, &dst_repo, &dst_spot.inner) {
            return Err(tr!("common.cant_move_the_folder_name", name = src_name));
        }
        let dst_entries = if same_dir {
            src_entries
        } else {
            self.read_dir(&dst_repo, &dst_parent, true).map_err(|f| Self::map_repo_fail(&dst_repo, f))?.0
        };
        if dst_entries.iter().any(|i| i.name == dst_name) {
            return Err(tr!("seafile.already_exists_name", name = dst_name));
        }
        if same_dir {
            self.rename_in_place(&src_repo, &src_spot.inner, src_item.is_dir, &dst_name)?;
        } else if src_name == dst_name {
            self.sync_single_relocate(true, &src_repo, &src_parent, &src_name, &dst_repo, &dst_parent)?;
        } else if !dst_entries.iter().any(|i| i.name == src_name) {
            // Move keeping name, then rename in destination.
            self.sync_single_relocate(true, &src_repo, &src_parent, &src_name, &dst_repo, &dst_parent)?;
            let moved_inner = join_inner(&dst_parent, &src_name);
            if let Err(e) = self.rename_in_place(&dst_repo, &moved_inner, src_item.is_dir, &dst_name) {
                self.changed(&src_repo.id, &src_parent, src_item.is_dir.then_some(src_spot.inner.as_str()));
                self.changed(&dst_repo.id, &dst_parent, src_item.is_dir.then_some(moved_inner.as_str()));
                return Err(e);
            }
        } else {
            // Rare: dst_parent already holds another item with `src_name`; move via a temporary name.
            let temp = format!(".oe-move-{}-{}", cache::now(), self.changes.fetch_add(1, Ordering::Relaxed));
            self.rename_in_place(&src_repo, &src_spot.inner, src_item.is_dir, &temp)?;
            let moved = self.sync_single_relocate(true, &src_repo, &src_parent, &temp, &dst_repo, &dst_parent);
            if let Err(e) = moved {
                let _ = self.rename_in_place(&src_repo, &join_inner(&src_parent, &temp), src_item.is_dir, &src_name);
                self.changed(&src_repo.id, &src_parent, src_item.is_dir.then_some(src_spot.inner.as_str()));
                return Err(e);
            }
            let moved_inner = join_inner(&dst_parent, &temp);
            if let Err(e) = self.rename_in_place(&dst_repo, &moved_inner, src_item.is_dir, &dst_name) {
                self.changed(&src_repo.id, &src_parent, src_item.is_dir.then_some(src_spot.inner.as_str()));
                self.changed(&dst_repo.id, &dst_parent, src_item.is_dir.then_some(moved_inner.as_str()));
                return Err(e);
            }
        }
        self.changed(&src_repo.id, &src_parent, src_item.is_dir.then_some(src_spot.inner.as_str()));
        self.changed(&dst_repo.id, &dst_parent, src_item.is_dir.then_some(dst_spot.inner.as_str()));
        Ok(())
    }

    /// Server-side copy of `from` to `to` (same repo or cross-repo).
    /// Returns `Ok(true)` when copied on Seafile's side, `Ok(false)` when Seafile's copy API
    /// cannot rename-on-copy without colliding in the destination folder (so the caller falls
    /// back to streaming bytes). Always fails if `to` already exists.
    pub fn copy(&self, from: &str, to: &str) -> Result<bool> {
        let (src_repo, src_spot, src_parent, src_name) = self.require_inner(from)?;
        let (dst_repo, dst_spot, dst_parent, dst_name) = self.require_inner(to)?;
        Self::ensure_writable(&dst_repo)?;
        let same_dir = src_repo.id == dst_repo.id && src_parent == dst_parent;
        let (src_entries, _) = self.read_dir(&src_repo, &src_parent, true).map_err(|f| Self::map_repo_fail(&src_repo, f))?;
        let src_item = src_entries.iter().find(|i| i.name == src_name).cloned().ok_or_else(|| tr!("seafile.name_is_no_longer_on", name = src_name))?;
        if src_item.is_dir && Self::is_inside(&src_repo, &src_spot.inner, &dst_repo, &dst_spot.inner) {
            return Err(tr!("common.cant_copy_the_folder_name", name = src_name));
        }
        let dst_entries = if same_dir {
            src_entries
        } else {
            self.read_dir(&dst_repo, &dst_parent, true).map_err(|f| Self::map_repo_fail(&dst_repo, f))?.0
        };
        if dst_entries.iter().any(|i| i.name == dst_name) {
            return Err(tr!("seafile.already_exists_name", name = dst_name));
        }
        if src_name == dst_name {
            self.sync_single_relocate(false, &src_repo, &src_parent, &src_name, &dst_repo, &dst_parent)?;
        } else if !dst_entries.iter().any(|i| i.name == src_name) {
            self.sync_single_relocate(false, &src_repo, &src_parent, &src_name, &dst_repo, &dst_parent)?;
            let copied_inner = join_inner(&dst_parent, &src_name);
            if let Err(e) = self.rename_in_place(&dst_repo, &copied_inner, src_item.is_dir, &dst_name) {
                self.changed(&dst_repo.id, &dst_parent, src_item.is_dir.then_some(copied_inner.as_str()));
                return Err(e);
            }
        } else {
            // Same folder duplicate or destination already has `src_name`: avoid Seafile's
            // implicit `name (1)` auto-rename by letting `Conn` copy cleanly.
            return Ok(false);
        }
        self.changed(&dst_repo.id, &dst_parent, src_item.is_dir.then_some(dst_spot.inner.as_str()));
        Ok(true)
    }

    /// Batch moves: groups same-name moves sharing `(src_repo, src_parent, dst_repo, dst_parent)`
    /// into `sync-batch-move-item` requests; runs remaining renames via `rename`.
    pub fn move_many(&self, moves: &[(String, String)]) -> Vec<Result<()>> {
        self.relocate_many(moves, true).into_iter().map(|r| r.map(|_| ())).collect()
    }

    /// Batch copies: groups same-name copies sharing `(src_repo, src_parent, dst_repo, dst_parent)`
    /// into `sync-batch-copy-item` requests; falls back to `copy` for renamed targets.
    pub fn copy_many(&self, copies: &[(String, String)]) -> Vec<Result<bool>> {
        self.relocate_many(copies, false)
    }

    fn relocate_many(&self, pairs: &[(String, String)], moving: bool) -> Vec<Result<bool>> {
        let mut results: Vec<Option<Result<bool>>> = (0..pairs.len()).map(|_| None).collect();
        // Group key: (src_lib, src_parent, dst_lib, dst_parent)
        type GroupKey = (String, String, String, String);
        let mut groups: HashMap<GroupKey, Vec<(usize, String)>> = HashMap::new();
        let mut singles: Vec<usize> = Vec::new();

        for (i, (from, to)) in pairs.iter().enumerate() {
            let (Some(s), Some(d)) = (Spot::of(from), Spot::of(to)) else {
                singles.push(i);
                continue;
            };
            let (Some((sp, sn)), Some((dp, dn))) = (s.split_parent(), d.split_parent()) else {
                singles.push(i);
                continue;
            };
            if sn == dn && (s.lib != d.lib || sp != dp) && check_name(&sn).is_ok() {
                groups.entry((s.lib, sp, d.lib, dp)).or_default().push((i, sn));
            } else {
                singles.push(i);
            }
        }

        for ((src_lib, src_parent, dst_lib, dst_parent), entries) in groups {
            if entries.len() == 1 {
                singles.push(entries[0].0);
                continue;
            }
            let src_repo = match self.resolve_repo(&src_lib) {
                Ok(r) => r,
                Err(e) => {
                    for (i, _) in entries {
                        results[i] = Some(Err(e.clone()));
                    }
                    continue;
                }
            };
            let dst_repo = match self.resolve_repo(&dst_lib) {
                Ok(r) => r,
                Err(e) => {
                    for (i, _) in entries {
                        results[i] = Some(Err(e.clone()));
                    }
                    continue;
                }
            };
            if moving && let Err(e) = Self::ensure_writable(&src_repo) {
                for (i, _) in entries {
                    results[i] = Some(Err(e.clone()));
                }
                continue;
            }
            if let Err(e) = Self::ensure_writable(&dst_repo) {
                for (i, _) in entries {
                    results[i] = Some(Err(e.clone()));
                }
                continue;
            }
            let dst_existing: HashSet<String> = match self.read_dir(&dst_repo, &dst_parent, true) {
                Ok((items, _)) => items.into_iter().map(|it| it.name).collect(),
                Err(f) => {
                    let e = Self::map_repo_fail(&dst_repo, f);
                    for (i, _) in entries {
                        results[i] = Some(Err(e.clone()));
                    }
                    continue;
                }
            };
            let mut ready: Vec<(usize, String)> = Vec::new();
            let mut seen_names: HashSet<String> = HashSet::new();
            for (i, name) in entries {
                if dst_existing.contains(&name) || !seen_names.insert(name.clone()) {
                    results[i] = Some(Err(tr!("seafile.already_exists_name", name)));
                } else if Self::is_inside(&src_repo, &join_inner(&src_parent, &name), &dst_repo, &join_inner(&dst_parent, &name)) {
                    let e = if moving {
                        tr!("common.cant_move_the_folder_name", name)
                    } else {
                        tr!("common.cant_copy_the_folder_name", name)
                    };
                    results[i] = Some(Err(e));
                } else {
                    ready.push((i, name));
                }
            }
            for chunk in ready.chunks(BATCH_MAX) {
                let names: Vec<String> = chunk.iter().map(|(_, n)| n.clone()).collect();
                match self.sync_batch_relocate(moving, &src_repo, &src_parent, &names, &dst_repo, &dst_parent) {
                    Ok(failed) => {
                        for (i, name) in chunk {
                            results[*i] = Some(match failed.get(name) {
                                Some(msg) => Err(msg.clone()),
                                None => Ok(true),
                            });
                        }
                    }
                    Err(e) => {
                        for (i, _) in chunk {
                            results[*i] = Some(Err(e.clone()));
                        }
                    }
                }
            }
            if moving {
                self.changed(&src_repo.id, &src_parent, Some(&src_parent));
            }
            self.changed(&dst_repo.id, &dst_parent, Some(&dst_parent));
        }

        // Run remaining singles sequentially so renamed moves/copies targeting the same folder
        // never race on destination checks or intermediate names.
        for i in singles {
            let (from, to) = &pairs[i];
            results[i] = Some(if moving { self.rename(from, to).map(|()| true) } else { self.copy(from, to) });
        }

        results.into_iter().map(|r| r.expect("every pair handled")).collect()
    }

    /// Removes a single file (`DELETE /api2/repos/{id}/file/?p=...`).
    pub fn remove_file(&self, path: &str) -> Result<()> {
        let (repo, spot, parent_dir, _) = self.require_inner(path)?;
        Self::ensure_writable(&repo)?;
        let endpoint = format!("/api2/repos/{}/file/?p={}", encode_param(&repo.id), encode_path_param(&spot.inner));
        self.with_repo(&repo, || self.api.delete(&endpoint, true)).map_err(|f| Self::map_repo_fail(&repo, f))?;
        self.changed(&repo.id, &parent_dir, None);
        Ok(())
    }

    /// Removes an EMPTY directory only: Seafile's `DELETE /api2/repos/{id}/dir/` is recursive,
    /// so we fetch a fresh listing first and refuse if anything is inside.
    pub fn remove_dir(&self, path: &str) -> Result<()> {
        let (repo, spot, parent_dir, name) = self.require_inner(path)?;
        Self::ensure_writable(&repo)?;
        let (entries, _) = self.read_dir(&repo, &spot.inner, true).map_err(|f| Self::map_repo_fail(&repo, f))?;
        if !entries.is_empty() {
            return Err(tr!("seafile.folder_is_not_empty", name));
        }
        let endpoint = format!("/api2/repos/{}/dir/?p={}", encode_param(&repo.id), encode_path_param(&spot.inner));
        self.with_repo(&repo, || self.api.delete(&endpoint, true)).map_err(|f| Self::map_repo_fail(&repo, f))?;
        self.changed(&repo.id, &parent_dir, Some(&spot.inner));
        Ok(())
    }

    /// Removes a file or a directory recursively in one call.
    pub fn remove(&self, path: &str, is_dir: bool) -> Result<()> {
        let (repo, spot, parent_dir, _) = self.require_inner(path)?;
        Self::ensure_writable(&repo)?;
        let kind = if is_dir { "dir" } else { "file" };
        let endpoint = format!("/api2/repos/{}/{kind}/?p={}", encode_param(&repo.id), encode_path_param(&spot.inner));
        self.with_repo(&repo, || self.api.delete(&endpoint, true)).map_err(|f| Self::map_repo_fail(&repo, f))?;
        self.changed(&repo.id, &parent_dir, is_dir.then_some(spot.inner.as_str()));
        Ok(())
    }

    fn batch_delete_map(&self, repo: &Library, parent_dir: &str, dirents: &[String]) -> Result<HashMap<String, String>> {
        if dirents.is_empty() {
            return Ok(HashMap::new());
        }
        Self::ensure_writable(repo)?;
        let mut all_failed = HashMap::new();
        for chunk in dirents.chunks(BATCH_MAX) {
            let body = json!({
                "repo_id": repo.id,
                "parent_dir": parent_dir,
                "dirents": chunk,
            });
            let v = self
                .with_repo(repo, || self.api.delete_json("/api/v2.1/repos/batch-delete-item/", &body, true))
                .map_err(|f| Self::map_repo_fail(repo, f))?;
            all_failed.extend(Self::parse_batch_failures(&v)?);
        }
        self.changed(&repo.id, parent_dir, Some(parent_dir));
        Ok(all_failed)
    }

    /// Deletes multiple items in the same `(repo_id, parent_dir)` in one call via
    /// `DELETE /api/v2.1/repos/batch-delete-item/`.
    pub fn batch_delete(&self, repo_id: &str, parent_dir: &str, dirents: &[String]) -> Result<()> {
        if dirents.is_empty() {
            return Ok(());
        }
        let repo = self.library_by_id(repo_id)?.ok_or_else(|| tr!("seafile.library_not_found", name = repo_id))?;
        let failed = self.batch_delete_map(&repo, parent_dir, dirents)?;
        if let Some((_, msg)) = failed.into_iter().next() {
            return Err(msg);
        }
        Ok(())
    }

    /// Deletes many paths, batching items that share the same `(library, parent_dir)`.
    pub fn delete_many(&self, paths: &[String]) -> Vec<Result<()>> {
        let mut results: Vec<Option<Result<()>>> = (0..paths.len()).map(|_| None).collect();
        let mut groups: HashMap<(String, String), Vec<(usize, String)>> = HashMap::new();
        for (i, path) in paths.iter().enumerate() {
            match Spot::of(path).and_then(|s| s.split_parent().map(|(p, n)| (s.lib, p, n))) {
                Some((lib, parent, name)) => groups.entry((lib, parent)).or_default().push((i, name)),
                None => results[i] = Some(Err(t!("seafile.only_inside_a_library").into())),
            }
        }
        for ((lib, parent), entries) in groups {
            let repo = match self.resolve_repo(&lib) {
                Ok(r) => r,
                Err(e) => {
                    for (i, _) in entries {
                        results[i] = Some(Err(e.clone()));
                    }
                    continue;
                }
            };
            let names: Vec<String> = entries.iter().map(|(_, n)| n.clone()).collect();
            match self.batch_delete_map(&repo, &parent, &names) {
                Ok(failed) => {
                    for (i, name) in entries {
                        results[i] = Some(match failed.get(&name) {
                            Some(msg) => Err(msg.clone()),
                            None => Ok(()),
                        });
                    }
                }
                Err(e) => {
                    for (i, _) in entries {
                        results[i] = Some(Err(e.clone()));
                    }
                }
            }
        }
        results.into_iter().map(|r| r.expect("every path handled")).collect()
    }

    // -----------------------------------------------------------------------------------------
    // Quota (`GET /api2/account/info/`)

    pub fn quota(&self) -> Result<Quota> {
        let v = self.api.get_json("/api2/account/info/", true).map_err(String::from)?;
        let usage = v.get("usage").and_then(Value::as_u64).unwrap_or(0);
        let total = v.get("total").and_then(Value::as_i64).unwrap_or(0);
        Ok(Quota { usage, total })
    }
}

pub(crate) fn join_inner(parent: &str, name: &str) -> String {
    if parent == "/" { format!("/{name}") } else { format!("{}/{name}", parent.trim_end_matches('/')) }
}

/// Assigns deterministic, collision-free `display_name`s when multiple libraries share the same
/// sanitized name, ordered by `id` ascending (`Name`, `Name (2)`, `Name (3)`...).
fn disambiguate_names(libs: &mut [Library]) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut used: HashSet<String> = HashSet::new();
    for l in libs.iter() {
        *counts.entry(l.display_name.clone()).or_default() += 1;
        used.insert(l.display_name.clone());
    }
    let mut dup_names: Vec<String> = counts.into_iter().filter(|(_, c)| *c > 1).map(|(n, _)| n).collect();
    dup_names.sort();
    for dup in dup_names {
        let mut indices: Vec<usize> = libs.iter().enumerate().filter(|(_, l)| l.display_name == dup).map(|(i, _)| i).collect();
        indices.sort_by(|&a, &b| libs[a].id.cmp(&libs[b].id));
        for (pos, idx) in indices.into_iter().enumerate() {
            if pos == 0 {
                libs[idx].display_name = dup.clone();
            } else {
                let mut n = 2usize;
                loop {
                    let candidate = format!("{dup} ({n})");
                    if used.insert(candidate.clone()) {
                        libs[idx].display_name = candidate;
                        break;
                    }
                    n += 1;
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Open accounts registry

static OPEN: LazyLock<Mutex<HashMap<String, Arc<Account>>>> = LazyLock::new(Mutex::default);

/// Returns the already-open account for `id`, if any.
pub fn cached(id: &str) -> Option<Arc<Account>> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).get(id.trim()).cloned()
}

/// Returns the account for `id`: already open, or opened from the OS credential store.
pub fn reach(id: &str) -> Result<Arc<Account>> {
    let id = id.trim();
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(a) = open.get(id) {
        return Ok(a.clone());
    }
    let creds = store::credentials(id)?;
    let api = Api::new(&creds.url, &creds.token)?;
    let account = Arc::new(Account::new(id.to_string(), creds.url, creds.username, api, cache::file_of(id)));
    open.insert(id.to_string(), account.clone());
    Ok(account)
}

/// Registers an in-memory/fake account under `id` for tests (matching `openexplorer_dropbox::account::adopt`).
#[cfg(any(test, feature = "fake"))]
pub fn adopt(id: &str, account: Arc<Account>) {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(id.trim().to_string(), account);
}

/// Authenticates against `url` with `username`, `password`, and optional 2FA `code`, stores the
/// token in the OS credential store, and registers the open [`Account`].
pub fn connect(url: &str, username: &str, password: &str, code: Option<&str>) -> std::result::Result<(StoredAccount, Arc<Account>), Refused> {
    let norm_url = normalize_url(url).map_err(Refused::Failed)?;
    let norm_user = normal_username(username);
    let id = account_id(&norm_url, &norm_user).map_err(Refused::Failed)?;
    let token = crate::api::login(&norm_url, username.trim(), password, code)?;
    let api = Api::new(&norm_url, &token).map_err(Refused::Failed)?;
    let creds = Credentials { url: norm_url.clone(), username: norm_user.clone(), token };
    store::set_credentials(&id, &creds).map_err(Refused::Failed)?;
    let account = Arc::new(Account::new(id.clone(), norm_url.clone(), norm_user.clone(), api, cache::file_of(&id)));
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), account.clone());
    let stored = StoredAccount {
        id,
        url: norm_url.clone(),
        username: norm_user.clone(),
        name: display_name(&norm_url, &norm_user),
    };
    Ok((stored, account))
}

/// Forgets account `id`: drops it from memory, deletes its sealed cache file, and removes its
/// token from the OS credential store.
pub fn disconnect(id: &str) {
    let id = id.trim();
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    match open {
        Some(a) => {
            a.passwords.lock().unwrap_or_else(|e| e.into_inner()).clear();
            a.lists.forget_all();
        }
        None => {
            if let Some(f) = cache::file_of(id) {
                cache::forget_file(&f);
            }
        }
    }
    store::forget_credentials(id);
}

/// Flushes dirty sealed listing caches of all open accounts (called on app exit).
pub fn save_caches() {
    let open: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    for a in open {
        a.lists.save_if_changed();
    }
}
