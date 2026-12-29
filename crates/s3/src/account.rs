//! High-level S3 account operations: buckets, paginated delimiter listings, fast flat walk,
//! stat, mkdir, batch delete (`POST ?delete` with `501` fallback), server-side copy
//! (`CopyObject` + parallel `UploadPartCopy`), safe rename (copy whole before delete),
//! sealed listing cache, and global account registry.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use base64::Engine;
use md5::{Digest, Md5};
use openexplorer_i18n::{t, tn, tr};

use crate::api::{Api, Fail, header_str, read_body_string};
use crate::cache::{self, Listing, Listings, Secret};
use crate::preset::Preset;
use crate::sigv4;
use crate::store::{self, Credentials, StoredAccount};
use crate::upload;
use crate::watch::{self, Budget, Polled};
use crate::xml::{self, CopyXmlError, ObjectEntry};
use crate::{Result, preset};

/// Maximum keys per `ListObjectsV2` page and `POST ?delete` batch.
pub const PAGE_SIZE: usize = 1000;
/// Objects below this size copy with a single `CopyObject` call; larger ones use `UploadPartCopy`.
pub const COPY_SINGLE_LIMIT: u64 = 5_000_000_000;
/// Parallelism for batch folder copy/delete fallback and `UploadPartCopy`.
pub const AT_ONCE: usize = 8;
/// Folders prefetched at most after listing a directory.
pub const AHEAD: usize = 24;

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    /// Unix epoch milliseconds.
    pub modified: Option<i64>,
}

impl Item {
    pub fn dir(name: &str) -> Item {
        Item { name: name.to_string(), is_dir: true, size: None, modified: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bucket {
    pub name: String,
    pub created: Option<i64>,
}

impl Bucket {
    fn to_item(&self) -> Item {
        Item { name: self.name.clone(), is_dir: true, size: None, modified: self.created }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Fresh {
    Same,
    Changed(Vec<Item>),
}

/// Parsed S3 path `/bucket/a/b`. `None` denotes `/` (bucket list).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot {
    pub bucket: String,
    /// Object key without leading slash (`""` at bucket root).
    pub key: String,
}

impl Spot {
    pub fn of(path: &str) -> Option<Spot> {
        let mut segs = path.split('/').filter(|s| !s.is_empty());
        let bucket = segs.next()?.to_string();
        Some(Spot { bucket, key: segs.collect::<Vec<_>>().join("/") })
    }

    /// Folder prefix: `""` at bucket root, otherwise `"{key}/"`.
    pub fn prefix(&self) -> String {
        if self.key.is_empty() { String::new() } else { format!("{}/", self.key) }
    }

    /// Parent spot and leaf name.
    pub fn parent(&self) -> (Spot, &str) {
        match self.key.rsplit_once('/') {
            Some((dir, name)) => (Spot { bucket: self.bucket.clone(), key: dir.to_string() }, name),
            None => (Spot { bucket: self.bucket.clone(), key: String::new() }, &self.key),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Found {
    File { size: u64 },
    Dir,
}

#[derive(Clone)]
pub(crate) struct StreamPin {
    pub session: u64,
    pub etag: Option<String>,
    pub total: Option<u64>,
}

/// Rejects names that cannot safely be addressed as single folder/file segments.
pub fn check_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name == "." || name == ".." {
        return Err(t!("common.that_name_cant_be_used").into());
    }
    if name.contains('/') {
        return Err(t!("common.the_name_cant_have").into());
    }
    if name.chars().any(|c| (c as u32) < 32 || c == '\u{7f}') {
        return Err(t!("s3.name_cant_have_control").into());
    }
    Ok(())
}

fn leaf_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

pub struct Account {
    pub id: String,
    pub preset: Preset,
    pub endpoint: String,
    pub configured_bucket: Option<String>,
    pub(crate) api: Arc<Api>,
    pub(crate) lists: Arc<Listings>,
    buckets: Mutex<Vec<Bucket>>,
    changes: AtomicU64,
    budget: Mutex<Budget>,
    pub(crate) stream_pins: Mutex<HashMap<String, StreamPin>>,
    pub(crate) multipart_threshold: u64,
    pub(crate) part_size: u64,
    pub(crate) copy_single_limit: u64,
    pub(crate) parallel: usize,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("id", &self.id)
            .field("preset", &self.preset)
            .field("endpoint", &self.endpoint)
            .field("configured_bucket", &self.configured_bucket)
            .finish_non_exhaustive()
    }
}

impl Account {
    pub fn new(id: String, api: Api, configured_bucket: Option<String>, cache_file: Option<PathBuf>) -> Account {
        let secret = Secret::of(&id, api.secret_key());
        let lists = Listings::open(cache_file.map(|p| (p, secret)));
        let buckets = configured_bucket
            .as_deref()
            .filter(|b| !b.is_empty())
            .map(|b| vec![Bucket { name: b.to_string(), created: None }])
            .or_else(|| {
                lists.get("", "").map(|l| {
                    l.items
                        .iter()
                        .map(|i| Bucket { name: i.name.clone(), created: i.modified })
                        .collect()
                })
            })
            .unwrap_or_default();
        Account {
            id,
            preset: api.preset,
            endpoint: api.endpoint.clone(),
            configured_bucket: configured_bucket.filter(|b| !b.trim().is_empty()),
            api: Arc::new(api),
            lists,
            buckets: Mutex::new(buckets),
            changes: AtomicU64::new(0),
            budget: Mutex::new(Budget::default()),
            stream_pins: Mutex::new(HashMap::new()),
            multipart_threshold: upload::MULTIPART_THRESHOLD,
            part_size: upload::PART_SIZE,
            copy_single_limit: COPY_SINGLE_LIMIT,
            parallel: upload::PARTS_AT_ONCE,
        }
    }

    pub fn api(&self) -> &Api {
        &self.api
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn with_thresholds(mut self, multipart_threshold: u64, part_size: u64, copy_single_limit: u64) -> Self {
        self.multipart_threshold = multipart_threshold;
        self.part_size = part_size.max(1);
        self.copy_single_limit = copy_single_limit;
        self
    }

    // -----------------------------------------------------------------------------------------
    // Buckets

    pub fn buckets_fresh(&self) -> Result<Vec<Bucket>> {
        if let Some(b) = &self.configured_bucket {
            let list = vec![Bucket { name: b.clone(), created: None }];
            self.lists.put("", "", list.iter().map(Bucket::to_item).collect(), cache::now());
            *self.buckets.lock().unwrap_or_else(|e| e.into_inner()) = list.clone();
            return Ok(list);
        }
        let mut resp = self
            .api
            .request("GET", None, None, &[], &[], None, true, &|| false)
            .map_err(String::from)?;
        let body = read_body_string(&mut resp).map_err(String::from)?;
        let parsed = xml::parse_list_buckets(&body).map_err(|parse_err| {
            xml::parse_error(&body)
                .map_or(parse_err, |e| crate::api::format_s3_error(200, &e.code, &e.message))
        })?;
        let mut list: Vec<Bucket> = parsed
            .into_iter()
            .map(|b| Bucket { name: b.name, created: b.created })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        self.lists.put("", "", list.iter().map(Bucket::to_item).collect(), cache::now());
        *self.buckets.lock().unwrap_or_else(|e| e.into_inner()) = list.clone();
        Ok(list)
    }

    pub fn known_buckets(&self) -> Vec<Bucket> {
        self.buckets.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn verify_bucket(&self, bucket: &str) -> Result<bool> {
        if let Some(cfg) = &self.configured_bucket {
            return Ok(cfg == bucket);
        }
        match self.api.request("HEAD", Some(bucket), None, &[], &[], None, true, &|| false) {
            Ok(_) => Ok(true),
            Err(Fail::Status { status: 404, .. }) => Ok(false),
            Err(e) => Err(e.text()),
        }
    }

    // -----------------------------------------------------------------------------------------
    // Listings, pages, cache & polling

    pub fn cached(&self, path: &str) -> Option<Arc<Listing>> {
        match Spot::of(path) {
            None => self.lists.get("", ""),
            Some(s) => self.lists.get(&s.bucket, &s.prefix()),
        }
    }

    pub fn list(&self, path: &str) -> Result<Vec<Item>> {
        self.read_dir(path, true, true, &|| true).map(|(items, _)| items).map_err(String::from)
    }

    pub fn list_fresh(&self, path: &str) -> Result<Vec<Item>> {
        self.list(path)
    }

    pub fn reread(&self, path: &str) -> Result<Fresh> {
        self.reread_while(path, &|| true)
    }

    pub fn reread_while(&self, path: &str, alive: &dyn Fn() -> bool) -> Result<Fresh> {
        self.read_dir(path, true, false, alive)
            .map(|(items, same)| if same { Fresh::Same } else { Fresh::Changed(items) })
            .map_err(String::from)
    }

    /// Streams listing pages via `on_page(items, has_more)`. Stopping early leaves the cache
    /// untouched so partial pages never masquerade as a full folder listing.
    pub fn list_pages(&self, path: &str, on_page: &mut dyn FnMut(Vec<Item>, bool) -> bool) -> Result<()> {
        let Some(s) = Spot::of(path) else {
            let items: Vec<Item> = self.buckets_fresh()?.iter().map(Bucket::to_item).collect();
            let _ = on_page(items, false);
            return Ok(());
        };
        let prefix = s.prefix();
        let changes_before = self.changes.load(Ordering::SeqCst);
        let fetched = cache::now();
        let mut all = Vec::new();
        let mut token: Option<String> = None;

        loop {
            let page = self.fetch_list_page(&s.bucket, &prefix, Some("/"), token.as_deref(), PAGE_SIZE, true).map_err(String::from)?;
            let items = page_to_items(&page, &prefix);
            let more = page.is_truncated && page.next_continuation_token.is_some();
            all.extend(items.iter().cloned());
            if !on_page(items, more) {
                return Ok(());
            }
            if !more {
                break;
            }
            token = page.next_continuation_token;
        }
        if self.changes.load(Ordering::SeqCst) == changes_before {
            self.lists.put(&s.bucket, &prefix, all, fetched);
        }
        Ok(())
    }

    /// Flat un-delimited `ListObjectsV2` walk for fast bucket-wide search.
    pub fn walk(&self, path: &str, on_page: &mut dyn FnMut(Vec<(String, Item)>) -> bool) -> Result<()> {
        let s = Spot::of(path).ok_or_else(|| t!("s3.search_inside_a_bucket").to_string())?;
        let prefix = s.prefix();
        let mut token: Option<String> = None;
        loop {
            let page = self.fetch_list_page(&s.bucket, &prefix, None, token.as_deref(), PAGE_SIZE, true).map_err(String::from)?;
            let items: Vec<(String, Item)> = page
                .contents
                .into_iter()
                .filter_map(|obj| {
                    let rel = obj.key.strip_prefix(&prefix)?;
                    if rel.is_empty() || rel.ends_with('/') || !is_safe_rel(rel) {
                        return None;
                    }
                    let name = rel.rsplit('/').next().unwrap_or(rel).to_string();
                    Some((rel.to_string(), Item { name, is_dir: false, size: Some(obj.size), modified: obj.modified }))
                })
                .collect();
            if !on_page(items) {
                return Ok(());
            }
            if page.is_truncated && let Some(next) = page.next_continuation_token {
                token = Some(next);
            } else {
                return Ok(());
            }
        }
    }

    pub fn prefetch(&self, path: &str) {
        let Some(kept) = self.cached(path) else { return };
        let base = path.trim_end_matches('/');
        let dirs: Vec<String> = kept
            .items
            .iter()
            .filter(|i| i.is_dir)
            .map(|i| format!("{base}/{}", i.name))
            .filter(|d| self.cached(d).is_none())
            .take(AHEAD)
            .collect();
        openexplorer_cloud::each(&dirs, AT_ONCE, |d| {
            let _ = self.read_dir(d, false, false, &|| true);
        });
    }

    pub fn poll(&self, path: &str) -> Polled {
        let now = cache::now();
        if Spot::of(path).is_none() {
            return Polled::Same;
        }
        if let Some(wait) = self.api.paused(now) {
            return Polled::Wait(wait);
        }
        let cost = self.cached(path).map_or(1, |l| l.items.len().div_ceil(PAGE_SIZE).max(1) as u32);
        if let Err(wait) = self.budget.lock().unwrap_or_else(|e| e.into_inner()).take(now, cost) {
            return wait;
        }
        match self.read_dir(path, false, false, &|| true) {
            Ok((_, true)) => Polled::Same,
            Ok((items, false)) => Polled::Changed(items),
            Err(f) if f.rate_limited() => Polled::Wait(self.api.paused(cache::now()).unwrap_or(watch::EVERY.as_secs())),
            Err(f) => Polled::Failed(f.text()),
        }
    }

    fn read_dir(&self, path: &str, patient: bool, strict: bool, alive: &dyn Fn() -> bool) -> std::result::Result<(Vec<Item>, bool), Fail> {
        let Some(s) = Spot::of(path) else {
            let kept = self.lists.get("", "");
            let items: Vec<Item> = self.buckets_fresh().map_err(Fail::Network)?.iter().map(Bucket::to_item).collect();
            let same = kept.is_some_and(|k| k.items == items);
            return Ok((items, same));
        };
        let prefix = s.prefix();
        let kept = self.lists.get(&s.bucket, &prefix);
        let changes_before = self.changes.load(Ordering::SeqCst);
        let fetched = cache::now();
        let mut items = Vec::new();
        let mut token: Option<String> = None;

        loop {
            if !alive() {
                return Err(Fail::Cancelled);
            }
            let page = self.fetch_list_page(&s.bucket, &prefix, Some("/"), token.as_deref(), PAGE_SIZE, patient)?;
            if strict && let Some(bad) = first_unrepresentable_key(&page, &prefix) {
                return Err(Fail::Network(tr!("s3.folder_has_unsupported_key", key = bad)));
            }
            items.extend(page_to_items(&page, &prefix));
            if page.is_truncated && let Some(next) = page.next_continuation_token {
                token = Some(next);
            } else {
                break;
            }
        }
        let same = kept.as_ref().is_some_and(|k| k.items == items);
        if self.changes.load(Ordering::SeqCst) == changes_before {
            if same {
                self.lists.touch(&s.bucket, &prefix, fetched);
            } else {
                self.lists.put(&s.bucket, &prefix, items.clone(), fetched);
            }
        }
        Ok((items, same))
    }

    pub(crate) fn fetch_list_page(
        &self,
        bucket: &str,
        prefix: &str,
        delimiter: Option<&str>,
        continuation_token: Option<&str>,
        max_keys: usize,
        patient: bool,
    ) -> std::result::Result<xml::ListPage, Fail> {
        let max_str = max_keys.to_string();
        let mut query = vec![("encoding-type", "url"), ("list-type", "2"), ("max-keys", max_str.as_str())];
        if !prefix.is_empty() {
            query.push(("prefix", prefix));
        }
        if let Some(d) = delimiter {
            query.push(("delimiter", d));
        }
        if let Some(tok) = continuation_token {
            query.push(("continuation-token", tok));
        }
        let mut resp = self.api.request("GET", Some(bucket), None, &query, &[], None, patient, &|| false)?;
        let body = read_body_string(&mut resp)?;
        xml::parse_list_objects_v2(&body).map_err(|parse_err| match xml::parse_error(&body) {
            Some(e) => Fail::Status { status: 200, code: e.code, message: e.message, region: e.region, retry_after: None },
            None => Fail::Network(parse_err),
        })
    }

    fn objects_under(&self, bucket: &str, prefix: &str) -> Result<Vec<ObjectEntry>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .fetch_list_page(bucket, prefix, None, token.as_deref(), PAGE_SIZE, true)
                .map_err(String::from)?;
            out.extend(page.contents.into_iter().filter(|o| o.key.starts_with(prefix)));
            if page.is_truncated && let Some(next) = page.next_continuation_token {
                token = Some(next);
            } else {
                return Ok(out);
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Stat, mkdir, delete

    pub fn stat(&self, path: &str) -> Result<Option<Item>> {
        let Some(s) = Spot::of(path) else {
            return Ok(Some(Item::dir("")));
        };
        if s.key.is_empty() {
            return Ok(self.verify_bucket(&s.bucket)?.then(|| Item::dir(&s.bucket)));
        }
        let name = s.parent().1;
        match self.api.request("HEAD", Some(&s.bucket), Some(&s.key), &[], &[], None, true, &|| false) {
            Ok(resp) => {
                let size = header_str(&resp, "content-length").and_then(|v| v.parse().ok());
                let modified = header_str(&resp, "last-modified")
                    .and_then(|v| chrono::DateTime::parse_from_rfc2822(v.trim()).ok())
                    .map(|dt| dt.timestamp_millis());
                return Ok(Some(Item { name: name.to_string(), is_dir: false, size, modified }));
            }
            Err(Fail::Status { status: 404, .. }) => {}
            Err(e) => return Err(e.text()),
        }
        let prefix = s.prefix();
        let page = self.fetch_list_page(&s.bucket, &prefix, Some("/"), None, 1, true).map_err(String::from)?;
        if !page.contents.is_empty() || !page.common_prefixes.is_empty() {
            Ok(Some(Item::dir(name)))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn lookup(&self, s: &Spot) -> Result<Option<Found>> {
        match self.api.request("HEAD", Some(&s.bucket), Some(&s.key), &[], &[], None, true, &|| false) {
            Ok(resp) => {
                let size = header_str(&resp, "content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                return Ok(Some(Found::File { size }));
            }
            Err(Fail::Status { status: 404, .. }) => {}
            Err(e) => return Err(e.text()),
        }
        let prefix = s.prefix();
        let page = self.fetch_list_page(&s.bucket, &prefix, Some("/"), None, 1, true).map_err(String::from)?;
        if !page.contents.is_empty() || !page.common_prefixes.is_empty() {
            Ok(Some(Found::Dir))
        } else {
            Ok(None)
        }
    }

    fn spot_for_change(path: &str) -> Result<Spot> {
        match Spot::of(path) {
            Some(s) if !s.key.is_empty() => {
                if s.key.split('/').any(|seg| seg == "..") {
                    return Err(t!("common.that_name_cant_be_used").into());
                }
                check_name(s.parent().1)?;
                Ok(s)
            }
            Some(_) => Err(t!("s3.buckets_cannot_be_modified").into()),
            None => Err(t!("s3.s3_top_only_lists_buckets").into()),
        }
    }

    pub(crate) fn changed(&self, s: &Spot, tree: bool) {
        self.changes.fetch_add(1, Ordering::SeqCst);
        let parent = s.parent().0.prefix();
        self.lists.forget(&s.bucket, "");
        for (idx, _) in parent.match_indices('/') {
            self.lists.forget(&s.bucket, &parent[..=idx]);
        }
        if tree {
            self.lists.forget_under(&s.bucket, &s.prefix());
        }
    }

    pub fn mkdir(&self, path: &str) -> Result<()> {
        let s = Self::spot_for_change(path)?;
        if self.stat(path)?.is_some() {
            return Err(tr!("s3.name_already_exists_in_that", name = s.parent().1));
        }
        let marker = s.prefix();
        self.api
            .request("PUT", Some(&s.bucket), Some(&marker), &[], &[], Some(&[]), true, &|| false)
            .map_err(String::from)?;
        self.changed(&s, true);
        Ok(())
    }

    pub fn remove_file(&self, path: &str) -> Result<()> {
        let s = Self::spot_for_change(path)?;
        match self.api.request("DELETE", Some(&s.bucket), Some(&s.key), &[], &[], None, true, &|| false) {
            Ok(_) | Err(Fail::Status { status: 404, .. }) => {}
            Err(e) => return Err(e.text()),
        }
        self.changed(&s, false);
        Ok(())
    }

    /// Removes a folder only when empty (no keys under `{key}/` except a 0-byte `{key}/` marker).
    pub fn remove_dir(&self, path: &str) -> Result<()> {
        let s = Self::spot_for_change(path)?;
        let prefix = s.prefix();
        let page = self.fetch_list_page(&s.bucket, &prefix, None, None, 2, true).map_err(String::from)?;
        if page.contents.iter().any(|o| o.key != prefix || o.size > 0) {
            return Err(tr!("s3.folder_not_empty_name", name = s.parent().1));
        }
        if page.contents.iter().any(|o| o.key == prefix) {
            match self.api.request("DELETE", Some(&s.bucket), Some(&prefix), &[], &[], None, true, &|| false) {
                Ok(_) | Err(Fail::Status { status: 404, .. }) => {}
                Err(e) => return Err(e.text()),
            }
        }
        self.changed(&s, true);
        Ok(())
    }

    /// Removes a file, or a folder and every key strictly under `{key}/` (never touching sibling
    /// prefixes like `foobar` when deleting `foo`). Uses `POST ?delete` batches of 1,000 with
    /// `Content-MD5`, falling back to parallel single `DELETE` on `501 NotImplemented`.
    pub fn remove(&self, path: &str, is_dir: bool) -> Result<()> {
        if !is_dir {
            return self.remove_file(path);
        }
        let s = Self::spot_for_change(path)?;
        let prefix = s.prefix();
        let keys: Vec<String> = self.objects_under(&s.bucket, &prefix)?.into_iter().map(|o| o.key).collect();
        let res = self.delete_keys(&s.bucket, &keys);
        self.changed(&s, true);
        res
    }

    pub(crate) fn delete_keys(&self, bucket: &str, keys: &[String]) -> Result<()> {
        self.delete_keys_count(bucket, keys).map_err(|(_, e)| e)
    }

    pub(crate) fn delete_keys_count(&self, bucket: &str, keys: &[String]) -> std::result::Result<(), (usize, String)> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut batch_supported = true;
        let mut deleted = 0usize;
        for chunk in keys.chunks(PAGE_SIZE) {
            let left = keys.len().saturating_sub(deleted);
            if batch_supported {
                let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
                let body = xml::build_delete_objects(&refs);
                let md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&body));
                match self.api.request(
                    "POST",
                    Some(bucket),
                    None,
                    &[("delete", "")],
                    &[("Content-Type", "application/xml"), ("Content-MD5", &md5)],
                    Some(&body),
                    true,
                    &|| false,
                ) {
                    Ok(mut resp) => {
                        let text = read_body_string(&mut resp).map_err(|e| (left, e.text()))?;
                        let errs = xml::parse_delete_objects(&text).map_err(|parse_err| {
                            let msg = xml::parse_error(&text)
                                .map_or(parse_err, |e| crate::api::format_s3_error(200, &e.code, &e.message));
                            (left, msg)
                        })?;
                        if let Some(first) = errs.first() {
                            let failed_left = errs.len() + keys.len().saturating_sub(deleted + chunk.len());
                            return Err((failed_left, crate::api::format_s3_error(200, &first.code, &first.message)));
                        }
                        deleted += chunk.len();
                        continue;
                    }
                    Err(Fail::Status { status: 501, .. }) => {
                        batch_supported = false;
                    }
                    Err(e) => return Err((left, e.text())),
                }
            }
            let results = openexplorer_cloud::each(chunk, AT_ONCE, |key| {
                match self.api.request("DELETE", Some(bucket), Some(key), &[], &[], None, true, &|| false) {
                    Ok(_) | Err(Fail::Status { status: 404, .. }) => Ok(()),
                    Err(e) => Err(e.text()),
                }
            });
            let ok_in_chunk = results.iter().filter(|r| r.is_ok()).count();
            if let Some(err) = results.into_iter().find_map(Result::err) {
                return Err((keys.len().saturating_sub(deleted + ok_in_chunk), err));
            }
            deleted += chunk.len();
        }
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Server-side copy & rename

    fn source_and_target(&self, from: &str, to: &str) -> Result<(Spot, Spot, Found)> {
        let src = Self::spot_for_change(from)?;
        let dst = Self::spot_for_change(to)?;
        let found = self.lookup(&src)?.ok_or_else(|| tr!("s3.name_is_no_longer_on", name = leaf_name(from)))?;
        if matches!(found, Found::Dir) && src.bucket == dst.bucket && (dst.key == src.key || dst.key.starts_with(&src.prefix())) {
            return Err(tr!("s3.cant_copy_the_folder_name", name = leaf_name(from)));
        }
        if self.lookup(&dst)?.is_some() {
            return Err(tr!("s3.name_already_exists_in_that", name = dst.parent().1));
        }
        Ok((src, dst, found))
    }

    fn copy_object(&self, src_bucket: &str, src_key: &str, size: u64, dst_bucket: &str, dst_key: &str) -> Result<()> {
        let copy_source = format!("/{}{}", sigv4::encode_segment(src_bucket), sigv4::encode_path(src_key));
        if size < self.copy_single_limit {
            let text = self
                .api
                .request_xml_checked(
                    "PUT",
                    dst_bucket,
                    dst_key,
                    &[],
                    &[("x-amz-copy-source", &copy_source), ("x-amz-metadata-directive", "COPY")],
                    Some(&[]),
                    &|| false,
                )
                .map_err(String::from)?;
            return match xml::parse_copy_etag(&text) {
                Ok(_) => Ok(()),
                Err(CopyXmlError::S3(e)) => Err(crate::api::format_s3_error(200, &e.code, &e.message)),
                Err(CopyXmlError::Parse) => Err(t!("s3.unexpected_answer").into()),
            };
        }
        self.copy_object_multipart(&copy_source, size, dst_bucket, dst_key)
    }

    fn copy_object_multipart(&self, copy_source: &str, size: u64, dst_bucket: &str, dst_key: &str) -> Result<()> {
        let part = upload::part_size_for(size, self.part_size);
        let ranges: Vec<(u32, u64, u64)> = (0..size.div_ceil(part))
            .map(|i| ((i + 1) as u32, i * part, ((i + 1) * part).min(size) - 1))
            .collect();
        let upload_id = self.initiate_multipart(dst_bucket, dst_key, &|| false)?;
        let results = openexplorer_cloud::each_until(
            &ranges,
            self.parallel.max(1),
            |&(num, start, end)| {
                let num_s = num.to_string();
                let range_s = format!("bytes={start}-{end}");
                let text = self
                    .api
                    .request_xml_checked(
                        "PUT",
                        dst_bucket,
                        dst_key,
                        &[("partNumber", &num_s), ("uploadId", &upload_id)],
                        &[("x-amz-copy-source", copy_source), ("x-amz-copy-source-range", &range_s)],
                        Some(&[]),
                        &|| false,
                    )
                    .map_err(String::from)?;
                match xml::parse_copy_etag(&text) {
                    Ok(etag) => Ok((num, etag)),
                    Err(CopyXmlError::S3(e)) => Err(crate::api::format_s3_error(200, &e.code, &e.message)),
                    Err(CopyXmlError::Parse) => Err(t!("s3.unexpected_answer").into()),
                }
            },
            Result::is_err,
        );
        let mut parts = Vec::with_capacity(ranges.len());
        for res in results.into_iter().flatten() {
            match res {
                Ok(p) => parts.push(p),
                Err(e) => {
                    self.abort_multipart(dst_bucket, dst_key, &upload_id);
                    return Err(e);
                }
            }
        }
        parts.sort_by_key(|(n, _)| *n);
        let refs: Vec<(u32, &str)> = parts.iter().map(|(n, e)| (*n, e.as_str())).collect();
        if let Err(e) = self.complete_multipart(dst_bucket, dst_key, &upload_id, &refs, &|| false) {
            self.abort_multipart(dst_bucket, dst_key, &upload_id);
            return Err(e);
        }
        Ok(())
    }

    /// Copies all objects under `src` to `dst`. On partial failure rolls back ONLY destination
    /// keys created by this call (never pre-existing objects).
    fn copy_spot(&self, src: &Spot, dst: &Spot, found: Found) -> Result<Vec<String>> {
        let is_dir = matches!(found, Found::Dir);
        let src_prefix = src.prefix();
        let dst_prefix = dst.prefix();
        let plan: Vec<(String, u64, String)> = match found {
            Found::File { size } => vec![(src.key.clone(), size, dst.key.clone())],
            Found::Dir => self
                .objects_under(&src.bucket, &src_prefix)?
                .into_iter()
                .filter_map(|o| {
                    let rel = o.key.strip_prefix(&src_prefix)?;
                    Some((o.key.clone(), o.size, format!("{dst_prefix}{rel}")))
                })
                .collect(),
        };
        let results = openexplorer_cloud::each_until(
            &plan,
            AT_ONCE,
            |(sk, sz, dk)| self.copy_object(&src.bucket, sk, *sz, &dst.bucket, dk).map(|()| (sk.clone(), dk.clone())),
            Result::is_err,
        );
        let mut created_dst = Vec::new();
        let mut copied_src = Vec::new();
        let mut first_err = None;
        for r in results.into_iter().flatten() {
            match r {
                Ok((sk, dk)) => {
                    copied_src.push(sk);
                    created_dst.push(dk);
                }
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        self.changed(dst, is_dir);
        if let Some(err) = first_err {
            if let Err(rollback_err) = self.delete_keys(&dst.bucket, &created_dst) {
                return Err(tr!("s3.copy_failed_rollback_error", error = err, name = leaf_name(&dst.key), problem = rollback_err));
            }
            return Err(err);
        }
        Ok(copied_src)
    }

    pub fn copy(&self, from: &str, to: &str) -> Result<()> {
        let (src, dst, found) = self.source_and_target(from, to)?;
        self.copy_spot(&src, &dst, found).map(|_| ())
    }

    /// Renames or moves within the account: copies whole first, and ONLY after the copy succeeds
    /// removes the source objects.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (src, dst, found) = self.source_and_target(from, to)?;
        let is_dir = matches!(found, Found::Dir);
        let copied_src = self.copy_spot(&src, &dst, found)?;
        let del = self.delete_keys_count(&src.bucket, &copied_src);
        self.changed(&src, is_dir);
        del.map_err(|(left, error)| {
            tn!(
                "s3.rename_partial_error",
                left,
                to = leaf_name(to),
                left = left,
                from = leaf_name(from),
                error = error,
            )
        })
    }
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty() && seg != "." && seg != ".." && !seg.chars().any(|c| (c as u32) < 32 || c == '\u{7f}')
}

fn is_safe_rel(rel: &str) -> bool {
    rel.split('/').all(is_safe_segment)
}

fn first_unrepresentable_key(page: &xml::ListPage, prefix: &str) -> Option<String> {
    for cp in &page.common_prefixes {
        let Some(rest) = cp.strip_prefix(prefix) else { continue };
        let name = rest.trim_end_matches('/');
        if name.contains('/') || !is_safe_segment(name) {
            return Some(cp.clone());
        }
    }
    for obj in &page.contents {
        if obj.key == prefix {
            if obj.size > 0 {
                return Some(obj.key.clone());
            }
            continue;
        }
        let Some(rest) = obj.key.strip_prefix(prefix) else { continue };
        if rest.contains('/') || !is_safe_segment(rest) {
            return Some(obj.key.clone());
        }
    }
    None
}

fn page_to_items(page: &xml::ListPage, prefix: &str) -> Vec<Item> {
    let mut out = Vec::with_capacity(page.common_prefixes.len() + page.contents.len());
    for cp in &page.common_prefixes {
        let Some(rest) = cp.strip_prefix(prefix) else { continue };
        let name = rest.trim_end_matches('/');
        if !name.contains('/') && is_safe_segment(name) {
            out.push(Item::dir(name));
        }
    }
    for obj in &page.contents {
        if obj.key == prefix {
            continue;
        }
        let Some(rest) = obj.key.strip_prefix(prefix) else { continue };
        if !rest.contains('/') && is_safe_segment(rest) {
            out.push(Item { name: rest.to_string(), is_dir: false, size: Some(obj.size), modified: obj.modified });
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Global registry

static OPEN: LazyLock<Mutex<HashMap<String, Arc<Account>>>> = LazyLock::new(Mutex::default);

pub fn cached(id: &str) -> Option<Arc<Account>> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).get(id.trim()).cloned()
}

#[cfg(any(test, feature = "fake"))]
pub fn adopt(id: &str, account: Arc<Account>) {
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(id.trim().to_string(), account);
}

pub fn reach(id: &str) -> Result<Arc<Account>> {
    let id = id.trim();
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(a) = open.get(id) {
        return Ok(a.clone());
    }
    let creds = store::credentials(id)?;
    let api = Api::new(creds.preset, &creds.endpoint, &creds.region, &creds.access_key, &creds.secret_key, creds.path_style);
    let account = Arc::new(Account::new(id.to_string(), api, creds.bucket, cache::file_of(id)));
    open.insert(id.to_string(), account.clone());
    Ok(account)
}

/// Validates S3 credentials against the endpoint (via `ListBuckets`, or `ListObjectsV2` when
/// scoped to a single bucket), stores secrets in the OS keyring, and registers the account.
pub fn connect(creds: Credentials, custom_name: Option<&str>) -> Result<(StoredAccount, Arc<Account>)> {
    let endpoint = creds.preset.resolve_endpoint(&creds.endpoint, &creds.region)?;
    let region = if creds.region.trim().is_empty() {
        creds.preset.default_region().to_string()
    } else {
        creds.region.trim().to_string()
    };
    if !preset::is_valid_region(&region) {
        return Err(t!("s3.invalid_region").into());
    }
    let access_key = store::check_key_text(&creds.access_key, t!("s3.enter_the_access_key"))?;
    let secret_key = store::check_key_text(&creds.secret_key, t!("s3.enter_the_secret_key"))?;
    let bucket = creds.bucket.as_deref().map(str::trim).filter(|b| !b.is_empty()).map(str::to_string);
    if let Some(b) = &bucket
        && !crate::api::is_valid_bucket(b)
    {
        return Err(t!("common.that_name_cant_be_used").into());
    }
    let id = store::account_id(creds.preset, &endpoint, &access_key, bucket.as_deref())?;
    let name = match custom_name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => store::sanitize_name(n),
        None => store::display_name(creds.preset, &endpoint, &access_key, bucket.as_deref()),
    };

    let api = Api::new(creds.preset, &endpoint, &region, &access_key, &secret_key, creds.path_style);
    let account = Arc::new(Account::new(id.clone(), api, bucket.clone(), cache::file_of(&id)));
    if let Some(b) = &bucket {
        account.fetch_list_page(b, "", Some("/"), None, 1, true).map_err(String::from)?;
    } else {
        account.buckets_fresh()?;
    }

    let normalized_creds = Credentials {
        preset: creds.preset,
        endpoint: endpoint.clone(),
        region: region.clone(),
        access_key: access_key.clone(),
        secret_key,
        bucket: bucket.clone(),
        path_style: creds.path_style,
    };
    store::set_credentials(&id, &normalized_creds)?;
    OPEN.lock().unwrap_or_else(|e| e.into_inner()).insert(id.clone(), account.clone());
    Ok((
        StoredAccount {
            id,
            preset: creds.preset,
            endpoint,
            region,
            access_key,
            bucket,
            path_style: creds.path_style,
            name,
        },
        account,
    ))
}

pub fn disconnect(id: &str) {
    let id = id.trim();
    let open = OPEN.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    match open {
        Some(a) => a.lists.forget_all(),
        None => {
            if let Some(f) = cache::file_of(id) {
                cache::forget_file(&f);
            }
        }
    }
    store::forget_credentials(id);
}

pub fn save_caches() {
    let open: Vec<Arc<Account>> = OPEN.lock().unwrap_or_else(|e| e.into_inner()).values().cloned().collect();
    for a in open {
        a.lists.save_if_changed();
    }
}
