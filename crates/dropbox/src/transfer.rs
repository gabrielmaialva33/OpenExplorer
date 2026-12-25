//! Downloads and uploads.
//!
//! - A download names the file's revision once it knows it, so a connection dropped midway is
//!   asked again with `Range` from the bytes already written, of the same version: two versions
//!   are never spliced. What arrived is checked against the file's `content_hash`. A big file
//!   (from [`SEGMENT_MIN`], when the caller asks for it) comes in [`SEGMENTS`] parallel `Range`
//!   requests of that revision into one preallocated file, each resuming on its own: in one
//!   stream, 500 MiB took 7.8 to 10.8 s.
//! - A file on this computer up to [`ONE_REQUEST`] goes in one request (`files/upload`), read
//!   from the disk again for each try, its hash computed meanwhile: a session's opening and
//!   commit cost about a second more (100 MiB: 4.7 s against 5.5 s). Bytes from elsewhere up to
//!   8 MiB go in one request too, from memory; above, in a concurrent upload session, in blocks of 8 MiB (a multiple of the 4 MiB Dropbox asks for),
//!   [`SENDERS`] at once, the one that ends the file last and closing the session. Block by
//!   block, 100 MiB took 9.8 s. Every request is held in memory, so one Dropbox answers with 429
//!   (`too_many_write_operations`, frequent with several uploads into one account) is waited
//!   out and sent again, as is a block whose connection dropped.
//!   The `content_hash` Dropbox computes is checked against the one computed here. (Files up to
//!   150 MiB once went in one streamed request, which a 429 midway lost for good.)
//! - Many small files go together (see [`crate::batch`]).
//! - [`Account::same_content`] tells, from a kept listing known current and without a request, a
//!   file already on Dropbox with the same bytes, so it isn't sent again.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use openexplorer_cloud::segmented;
use openexplorer_i18n::{t, tn, tr};
use serde_json::{Value, json};

use crate::account::{Account, StreamRev};
use crate::api::{Body, Fail};
use crate::content::Hasher;
use crate::meta::{Change, Entry, api_path, entry, last};
use crate::{CANCELLED, Result};

/// An upload session's block, and the largest file sent in one request.
pub const BLOCK: usize = 8 << 20;
/// Tries of a download from where it stopped, or of one block.
const TRIES: u32 = 5;
/// Blocks of one file sent at once.
const SENDERS: usize = 6;
/// A concurrent session's block: a multiple of the 4 MiB Dropbox asks for.
const PIECE: usize = 8 << 20;
/// A file on this computer up to this goes in one request, the most Dropbox takes that way.
pub const ONE_REQUEST: u64 = 150 << 20;
/// Files from this size come in parallel segments, when asked to.
pub const SEGMENT_MIN: u64 = segmented::SEGMENT_MIN;
/// How many segments a big file comes in.
pub const SEGMENTS: usize = segmented::SEGMENTS;
/// Maximum temporary CDN link refreshes during one segmented download.
const MAX_LINK_REFRESHES: u32 = 2;
/// Internal sentinel returned when the CDN link ignores `Range` or shifts `Content-Range`.
const NO_RANGE_SENTINEL: &str = "\x00oe-dropbox-no-range";

struct TempLinkState {
    epoch: u64,
    url: String,
    stale_epoch: Option<u64>,
    refreshes: u32,
    fatal: Option<String>,
    cancelled: bool,
    done: bool,
}

fn wait_for_temp_link_refresh(state: &(Mutex<TempLinkState>, Condvar), saw_epoch: u64, status: u16, stall: Duration) -> segmented::RangeOpen {
    let mut st = state.0.lock().unwrap_or_else(PoisonError::into_inner);
    if st.cancelled {
        return segmented::RangeOpen::Fatal(CANCELLED.into());
    }
    if let Some(err) = &st.fatal {
        return segmented::RangeOpen::Fatal(err.clone());
    }
    if st.epoch != saw_epoch {
        return segmented::RangeOpen::Retry { reason: format!("HTTP {status}"), wait: Some(Duration::ZERO) };
    }
    if st.refreshes >= MAX_LINK_REFRESHES {
        let err = tr!("dropbox.dropbox_answered_with_http_error", status = status);
        st.fatal = Some(err.clone());
        state.1.notify_all();
        return segmented::RangeOpen::Fatal(err);
    }
    if st.stale_epoch.is_none() {
        st.stale_epoch = Some(saw_epoch);
        state.1.notify_all();
    }
    let deadline = Instant::now() + stall.saturating_mul(2).max(Duration::from_millis(500));
    loop {
        if st.cancelled {
            return segmented::RangeOpen::Fatal(CANCELLED.into());
        }
        if let Some(err) = &st.fatal {
            return segmented::RangeOpen::Fatal(err.clone());
        }
        if st.epoch != saw_epoch || st.done {
            return segmented::RangeOpen::Retry { reason: format!("HTTP {status}"), wait: Some(Duration::ZERO) };
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return segmented::RangeOpen::Retry { reason: format!("HTTP {status}"), wait: Some(Duration::from_millis(100)) };
        }
        let (guard, _) = state.1.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner);
        st = guard;
    }
}

fn safe_cdn_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => "invalid address".into(),
        other => other.to_string(),
    }
}

fn is_http_or_https(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

fn resolve_redirect_url(current: &str, location: &str) -> Option<String> {
    let base = url::Url::parse(current).ok()?;
    let next = base.join(location).ok()?;
    if !matches!(next.scheme(), "http" | "https") {
        return None;
    }
    if base.scheme() == "https" && next.scheme() != "https" {
        return None;
    }
    Some(next.into())
}

/// Called with the bytes moved so far; `false` stops the transfer with [`CANCELLED`].
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

/// Fills `buf` from `src` as far as it goes: how much it read.
fn fill(src: &mut dyn Read, buf: &mut [u8]) -> Result<usize> {
    openexplorer_cloud::fill(src, buf).map_err(|e| tr!("dropbox.couldnt_read_the_file_to", error = e))
}

/// The offset an `incorrect_offset` error says Dropbox holds. A struct member of a union sits
/// beside its tag (`{".tag": "incorrect_offset", "correct_offset": 8}`, Stone's JSON rules); the
/// nested form is read too.
pub(crate) fn correct_offset(error: &Value) -> Option<u64> {
    if error.get(".tag").and_then(Value::as_str) != Some("incorrect_offset") {
        return None;
    }
    error.get("correct_offset").or_else(|| error.pointer("/incorrect_offset/correct_offset")).and_then(Value::as_u64)
}

/// Whether metadata `m` is of a file of `len` bytes whose content hash is `hash`.
pub(crate) fn holds(m: &Value, len: u64, hash: &str) -> bool {
    entry(m).is_some_and(|e| !e.dir && e.size == len && e.hash == hash)
}

impl Account {
    /// Writes the file at `path` into `file` (opened read+write for `content_hash` verification):
    /// with `segmented`, a file from [`SEGMENT_MIN`] downloads in parallel segments from a
    /// temporary CDN link (`files/get_temporary_link`, no `Authorization` header on range GETs).
    pub fn download_file(&self, path: &str, file: &std::fs::File, segmented: bool, progress: Progress) -> Result<()> {
        if segmented {
            // Skip `files/get_temporary_link` completely when the cached listing shows a small file.
            if let Some(Some(e)) = self.known(path)
                && !e.dir
                && e.size < SEGMENT_MIN
            {
                let mut out = file;
                return self.download(path, &mut out, progress);
            }
            return self.download_via_temp_link(path, file, SEGMENT_MIN, segmented::Config::default_with(CANCELLED), progress);
        }
        let mut out = file;
        self.download(path, &mut out, progress)
    }

    pub(crate) fn download_via_temp_link(
        &self,
        path: &str,
        file: &std::fs::File,
        min_size: u64,
        cfg: segmented::Config,
        progress: Progress,
    ) -> Result<()> {
        let answer = match self.api.rpc("files/get_temporary_link", &json!({"path": api_path(path)})) {
            Ok(v) => v,
            Err(Fail::Route { summary, .. }) if summary.contains("not_found") => {
                return Err(format!("“{}”: {}", last(&api_path(path)), Fail::Route { summary, error: Value::Null }.text()));
            }
            Err(_) => {
                let mut out = file;
                return self.download(path, &mut out, progress);
            }
        };
        let initial_url = answer.get("link").and_then(Value::as_str).unwrap_or("").to_string();
        let Some(meta) = answer.get("metadata").and_then(entry) else {
            let mut out = file;
            return self.download(path, &mut out, progress);
        };
        if meta.dir || meta.size < min_size || initial_url.is_empty() || meta.rev.is_empty() || !is_http_or_https(&initial_url) {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        let size = meta.size;
        let pinned_rev = meta.rev.clone();
        let link_state = Arc::new((
            Mutex::new(TempLinkState {
                epoch: 0,
                url: initial_url,
                stale_epoch: None,
                refreshes: 0,
                fatal: None,
                cancelled: false,
                done: false,
            }),
            Condvar::new(),
        ));
        let open_state = Arc::clone(&link_state);
        let agent = crate::api::cdn_agent();
        let open_range: Arc<dyn Fn(u64, u64, Duration) -> segmented::RangeOpen + Send + Sync> = Arc::new(move |from, until, stall| {
            let (saw_epoch, mut url) = {
                let st = open_state.0.lock().unwrap_or_else(PoisonError::into_inner);
                if st.cancelled {
                    return segmented::RangeOpen::Fatal(CANCELLED.into());
                }
                if let Some(err) = &st.fatal {
                    return segmented::RangeOpen::Fatal(err.clone());
                }
                (st.epoch, st.url.clone())
            };
            for _ in 0..4 {
                // Direct temporary CDN link: never send an Authorization header.
                let req = agent
                    .get(&url)
                    .header("Accept-Encoding", "identity")
                    .header("Range", format!("bytes={from}-{}", until - 1))
                    .config()
                    .timeout_recv_response(Some(stall.saturating_mul(3)))
                    .timeout_per_read(Some(stall))
                    .build();
                let resp = match req.call() {
                    Ok(r) => r,
                    Err(e) => return segmented::RangeOpen::Retry { reason: safe_cdn_error(&e), wait: None },
                };
                let status = resp.status().as_u16();
                if matches!(status, 301 | 302 | 307 | 308)
                    && let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok())
                    && let Some(next) = resolve_redirect_url(&url, loc)
                {
                    url = next;
                    continue;
                }
                return match status {
                    206 => {
                        let cr = resp.headers().get("content-range").and_then(|v| v.to_str().ok());
                        if !segmented::content_range_matches_start(cr, from) {
                            return segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
                        }
                        segmented::RangeOpen::Stream(Box::new(resp.into_body().into_reader()))
                    }
                    200 => segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into()),
                    401 | 403 | 404 | 410 => wait_for_temp_link_refresh(&open_state, saw_epoch, status, stall),
                    429 | 503 => {
                        let wait = resp
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|v| v.trim().parse::<u64>().ok())
                            .map(|s| Duration::from_secs(s.max(1)).min(Duration::from_secs(60)));
                        segmented::RangeOpen::Retry { reason: format!("HTTP {status}"), wait }
                    }
                    s if s >= 500 => segmented::RangeOpen::Retry { reason: format!("HTTP {s}"), wait: None },
                    s => segmented::RangeOpen::Fatal(tr!("dropbox.dropbox_answered_with_http_error", status = s)),
                };
            }
            segmented::RangeOpen::Fatal(t!("dropbox.dropbox_didnt_send_only_the").into())
        });
        let refresh_state = Arc::clone(&link_state);
        let api_path_owned = api_path(path);
        let refresh_name = meta.name.clone();
        let res = std::thread::scope(|scope| {
            // Single-flight temporary link refresher off the coordinator progress/cancel loop.
            scope.spawn(move || loop {
                {
                    let mut st = refresh_state.0.lock().unwrap_or_else(PoisonError::into_inner);
                    loop {
                        if st.done || st.cancelled || st.fatal.is_some() {
                            return;
                        }
                        if st.stale_epoch == Some(st.epoch) {
                            break;
                        }
                        st = refresh_state.1.wait(st).unwrap_or_else(PoisonError::into_inner);
                    }
                }
                let refreshed = self.api.rpc("files/get_temporary_link", &json!({"path": api_path_owned}));
                let mut st = refresh_state.0.lock().unwrap_or_else(PoisonError::into_inner);
                st.stale_epoch = None;
                match refreshed {
                    Ok(v) => {
                        let new_url = v.get("link").and_then(Value::as_str).map(str::to_string);
                        let new_meta = v.get("metadata").and_then(entry);
                        match (new_url, new_meta) {
                            (Some(u), Some(m)) if !u.is_empty() && m.rev == pinned_rev && is_http_or_https(&u) => {
                                st.url = u;
                                st.epoch += 1;
                                st.refreshes += 1;
                            }
                            (Some(_), Some(_)) => {
                                st.fatal = Some(tr!("dropbox.the_file_name_arrived_different", name = refresh_name));
                            }
                            _ => {
                                st.fatal = Some(t!("dropbox.dropbox_didnt_send_only_the").into());
                            }
                        }
                    }
                    Err(f) => {
                        st.fatal = Some(f.text());
                    }
                }
                refresh_state.1.notify_all();
            });
            let res = segmented::download_file(
                file,
                size,
                cfg,
                open_range,
                |bytes| {
                    let already_cancelled = link_state.0.lock().unwrap_or_else(PoisonError::into_inner).cancelled;
                    if already_cancelled {
                        return false;
                    }
                    if !progress(bytes) {
                        let mut st = link_state.0.lock().unwrap_or_else(PoisonError::into_inner);
                        st.cancelled = true;
                        link_state.1.notify_all();
                        return false;
                    }
                    link_state.0.lock().unwrap_or_else(PoisonError::into_inner).fatal.is_none()
                },
                Arc::new(|line| crate::api::log(&format!("Dropbox download: {line}"))),
            );
            {
                let mut st = link_state.0.lock().unwrap_or_else(PoisonError::into_inner);
                st.done = true;
                link_state.1.notify_all();
            }
            res
        });
        match res {
            Ok(()) => {}
            Err(e) if e == NO_RANGE_SENTINEL => {
                file.set_len(0).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let mut out = file;
                out.seek(SeekFrom::Start(0)).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                return self.download(path, &mut out, progress);
            }
            Err(e) => {
                let st = link_state.0.lock().unwrap_or_else(PoisonError::into_inner);
                if st.cancelled {
                    return Err(CANCELLED.into());
                }
                return Err(st.fatal.clone().unwrap_or(e));
            }
        }
        if !meta.hash.is_empty() {
            let stop = std::sync::atomic::AtomicBool::new(false);
            let hash = crate::content::of_file_parallel(file, size, &stop, || progress(size))?;
            if hash != meta.hash {
                return Err(tr!("dropbox.the_file_name_arrived_different", name = meta.name));
            }
        }
        Ok(())
    }

    /// Writes the file at `path` into `out`.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let mut done = 0u64;
        let mut hash = Hasher::default();
        // Once known: which version, how big, its hash.
        let mut pinned: Option<(String, u64, String)> = None;
        let mut tries = 0;
        loop {
            let target = match &pinned {
                Some((rev, ..)) => format!("rev:{rev}"),
                None => api_path(path),
            };
            let (meta, resp) = match self.api.download("files/download", &json!({"path": target}), done) {
                Ok(r) => r,
                Err(f) => {
                    let retry = matches!(f, Fail::Other(_) | Fail::Lost(_)) && tries + 1 < TRIES && done > 0;
                    if !retry {
                        return Err(match f {
                            Fail::Route { .. } => format!("“{}”: {}", last(&api_path(path)), f.text()),
                            f => f.text(),
                        });
                    }
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(500 << tries));
                    continue;
                }
            };
            if pinned.is_none() {
                let rev = meta.get("rev").and_then(Value::as_str).unwrap_or("").to_string();
                let size = meta.get("size").and_then(Value::as_u64).unwrap_or(0);
                let sum = meta.get("content_hash").and_then(Value::as_str).unwrap_or("").to_string();
                pinned = Some((rev, size, sum));
            }
            // A server that ignored the Range would send it all again.
            if done > 0 && resp.status().as_u16() != 206 {
                return Err(t!("dropbox.dropbox_didnt_resume_the_download").into());
            }
            let mut body = resp.into_body().into_reader();
            let mut buf = vec![0u8; 256 << 10];
            let failed = loop {
                match body.read(&mut buf) {
                    Ok(0) => break None,
                    Ok(n) => {
                        out.write_all(&buf[..n]).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                        hash.update(&buf[..n]);
                        done += n as u64;
                        if !progress(done) {
                            return Err(CANCELLED.into());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => break Some(e),
                }
            };
            let (_, size, sum) = pinned.as_ref().expect("pinned above");
            match failed {
                _ if done == *size || failed.is_none() && *size == 0 => {
                    let got = std::mem::take(&mut hash).finish();
                    if !sum.is_empty() && got != *sum {
                        return Err(tr!("dropbox.the_file_name_arrived_different_from_whats", name = last(&api_path(path))));
                    }
                    return Ok(());
                }
                None if done > *size => return Err(t!("dropbox.dropbox_sent_more_bytes_than").into()),
                // Cut short: from where it stopped.
                _ if tries + 1 < TRIES => {
                    tries += 1;
                    crate::api::log(&format!("Dropbox download de {path}: parou em {done} bytes, retomando"));
                    std::thread::sleep(Duration::from_millis(500 << tries));
                }
                Some(e) => return Err(tr!("dropbox.the_download_stopped_error", error = e)),
                None => return Err(t!("dropbox.the_download_stopped_before_its").into()),
            }
        }
    }

    /// Reads bytes `[start, end)` of `path`, pinned to its `rev` for `session` so updates never
    /// splice two versions. Stops with [`CANCELLED`] when `keep_going` turns false.
    pub fn read_range(&self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let api_target = api_path(path);
        let key = api_target.to_lowercase();
        let cached = self.stream_revs.lock().unwrap_or_else(PoisonError::into_inner).get(&key).filter(|c| c.session == session).cloned();
        let end = cached.as_ref().map_or(end, |c| end.min(c.size));
        if start >= end {
            return Ok(Vec::new());
        }
        let target = match &cached {
            Some(c) if !c.rev.is_empty() => format!("rev:{}", c.rev),
            _ => api_target.clone(),
        };
        let (meta, resp) = self.api.download_range("files/download", &json!({"path": target}), start, end, keep_going).map_err(|f| match f {
            Fail::Route { .. } => {
                self.stream_revs.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
                format!("“{}”: {}", last(&api_target), f.text())
            }
            f => f.text(),
        })?;
        let actual_size = meta.get("size").and_then(Value::as_u64).or_else(|| cached.as_ref().map(|c| c.size));
        if cached.is_none()
            && let Some(pinned_rev) = meta.get("rev").and_then(Value::as_str).filter(|r| !r.is_empty())
            && let Some(pinned_size) = actual_size
        {
            let mut map = self.stream_revs.lock().unwrap_or_else(PoisonError::into_inner);
            if map.len() >= 8 {
                map.retain(|_, v| v.session == session);
            }
            map.insert(key, StreamRev { session, rev: pinned_rev.to_string(), size: pinned_size });
        }
        let effective_end = actual_size.map_or(end, |s| end.min(s));
        if start >= effective_end {
            return Ok(Vec::new());
        }
        let want = usize::try_from(effective_end - start).map_err(|_| t!("dropbox.the_download_stopped_before_its").to_string())?;
        let status = resp.status().as_u16();
        if status != 206 && !(status == 200 && start == 0 && actual_size.is_some_and(|s| s <= end)) {
            return Err(t!("dropbox.dropbox_didnt_send_only_the").into());
        }
        let mut body = resp.into_body().into_reader();
        let mut out = Vec::with_capacity(want.min(64 << 10));
        let mut buf = [0u8; 64 << 10];
        while out.len() < want {
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let take = buf.len().min(want - out.len());
            match body.read(&mut buf[..take]) {
                Ok(0) => return Err(t!("common.the_connection_ended_early").into()),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(tr!("dropbox.the_download_stopped_error", error = e)),
            }
        }
        Ok(out)
    }

    /// Creates or replaces the file at `path` with the `len` bytes of `src`.
    /// Sends the file `local` on this computer to `path`: up to [`ONE_REQUEST`] in one request,
    /// above as [`Account::upload`] does.
    pub fn upload_file(&self, path: &str, local: &Path, progress: Progress) -> Result<Entry> {
        let file = std::fs::File::open(local).map_err(|e| tr!("common.couldnt_open_local_error", local = local.display(), error = e))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len > ONE_REQUEST {
            return self.upload(path, &mut &file, len, progress);
        }
        let commit = json!({"path": api_path(path), "mode": "overwrite", "autorename": false, "mute": true, "strict_conflict": false});
        // The hash stops when the request fails or is cancelled, so Cancelar doesn't wait for it.
        let failed = std::sync::atomic::AtomicBool::new(false);
        let (sent, hash) = std::thread::scope(|scope| {
            let hashing = scope.spawn(|| crate::content::of_file(local, &|| failed.load(Ordering::Relaxed)));
            let mut told = |n: usize| progress(n as u64);
            let sent = self.api.upload("files/upload", &commit, &mut Body::File(&file, len, Some(&mut told)));
            failed.store(sent.is_err(), Ordering::Relaxed);
            (sent, hashing.join())
        });
        let v = sent.map_err(|f| if matches!(&f, Fail::Other(e) if e == CANCELLED) { CANCELLED.to_string() } else { format!("“{}”: {}", last(&api_path(path)), f.text()) })?;
        let e = entry(&v).ok_or(t!("dropbox.dropbox_answered_without_the_files"))?;
        if e.size != len {
            return Err(tn!("dropbox.file_changed_while_sent", len, sent = e.size));
        }
        if let Ok(Ok(here)) = hash
            && !e.hash.is_empty()
            && e.hash != here
        {
            return Err(tr!("dropbox.the_file_name_reached_dropbox", name = e.name));
        }
        self.note(&[Change::Is(e.clone())]);
        Ok(e)
    }

    pub fn upload(&self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<Entry> {
        self.upload_limited(path, src, len, BLOCK as u64, progress)
    }

    /// [`Account::upload`] with files over `simple_max` bytes (at most [`BLOCK`]) sent in an
    /// upload session (the real-account tests send a small file that way).
    pub fn upload_limited(&self, path: &str, src: &mut dyn Read, len: u64, simple_max: u64, progress: Progress) -> Result<Entry> {
        let commit = json!({"path": api_path(path), "mode": "overwrite", "autorename": false, "mute": true, "strict_conflict": false});
        let mut hash = Hasher::default();
        let named = |f: Fail| if matches!(&f, Fail::Other(e) if e == CANCELLED) { CANCELLED.to_string() } else { format!("“{}”: {}", last(&api_path(path)), f.text()) };
        let v = if len <= (BLOCK as u64).min(simple_max) {
            // Small enough to hold: sent again if Dropbox asks to wait (several uploads writing
            // to one account at once get `too_many_write_operations`).
            let mut data = vec![0u8; len as usize];
            let got = fill(src, &mut data)?;
            if got != data.len() || src.read(&mut [0u8; 1]).map_err(|e| e.to_string())? != 0 {
                return Err(tn!("dropbox.file_changed_while_sent", len, sent = got));
            }
            hash.update(&data);
            let mut told = |n: usize| progress(n as u64);
            self.api.upload("files/upload", &commit, &mut Body::Bytes(&data, Some(&mut told))).map_err(named)?
        } else {
            self.upload_session(src, len, &commit, &mut hash, progress)?
        };
        let e = entry(&v).ok_or(t!("dropbox.dropbox_answered_without_the_files"))?;
        let sent = hash.finish();
        if !e.hash.is_empty() && e.hash != sent {
            return Err(tr!("dropbox.the_file_name_reached_dropbox", name = e.name));
        }
        self.note(&[Change::Is(e.clone())]);
        Ok(e)
    }

    /// Sends `len` bytes of `src` in blocks, [`SENDERS`] at once, and commits them as `commit`
    /// says. The block that ends the file goes last, closing the session.
    fn upload_session(&self, src: &mut dyn Read, len: u64, commit: &Value, hash: &mut Hasher, progress: Progress) -> Result<Value> {
        let started = self.api.upload("files/upload_session/start", &json!({"close": false, "session_type": "concurrent"}), &mut Body::Bytes(&[], None));
        let id = match started {
            Err(Fail::Other(e)) if e == CANCELLED => return Err(CANCELLED.into()),
            Err(f) => return Err(f.text()),
            Ok(v) => v.get("session_id").and_then(Value::as_str).ok_or(t!("dropbox.dropbox_didnt_open_the_upload"))?.to_string(),
        };
        let failed: Mutex<Option<String>> = Mutex::new(None);
        let fail = |e: String| {
            failed.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert(e);
        };
        let stopped = || failed.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        let sent = AtomicU64::new(0);
        let send = |offset: u64, data: &[u8], close: bool| {
            match self.append(&id, offset, data, close, &|| !stopped()) {
                Ok(()) => {
                    sent.fetch_add(data.len() as u64, Ordering::Relaxed);
                }
                Err(e) => fail(e),
            }
        };
        let (tx, rx) = sync_channel::<(u64, Vec<u8>)>(2);
        let rx = Mutex::new(rx);
        let mut offset = 0u64;
        // The block that ends the file, sent once the others arrived.
        let mut last: Option<(u64, Vec<u8>)> = None;
        std::thread::scope(|scope| {
            let senders: Vec<_> = (0..SENDERS)
                .map(|_| {
                    scope.spawn(|| {
                        loop {
                            // Its own statement, so the lock goes before the block is sent: held
                            // through a `while let`, it let one sender work at a time.
                            let Ok((at, block)) = rx.lock().unwrap_or_else(PoisonError::into_inner).recv() else { break };
                            if !stopped() {
                                send(at, &block, false);
                            }
                        }
                    })
                })
                .collect();
            loop {
                let mut block = vec![0u8; PIECE];
                let n = match fill(src, &mut block) {
                    Ok(n) => n,
                    Err(e) => {
                        fail(e);
                        break;
                    }
                };
                block.truncate(n);
                hash.update(&block);
                let at = offset;
                offset += n as u64;
                if offset >= len || n < PIECE {
                    last = Some((at, block));
                    break;
                }
                if tx.send((at, block)).is_err() || stopped() {
                    break;
                }
                if !progress(sent.load(Ordering::Relaxed)) {
                    fail(CANCELLED.into());
                    break;
                }
            }
            drop(tx);
            while !senders.iter().all(|s| s.is_finished()) {
                if !progress(sent.load(Ordering::Relaxed)) {
                    fail(CANCELLED.into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        if let Some((at, block)) = last.filter(|_| !stopped()) {
            send(at, &block, true);
        }
        if let Some(e) = failed.into_inner().unwrap_or_else(PoisonError::into_inner) {
            return Err(e);
        }
        if offset != len {
            return Err(tn!("dropbox.file_changed_while_sent", len, sent = offset));
        }
        if !progress(len) {
            return Err(CANCELLED.into());
        }
        self.finish(&id, offset, commit, &hash.clone().finish()).map_err(String::from)
    }

    /// One block of a concurrent session at `offset`, sent again when the connection drops
    /// (Dropbox's 429s are waited out below). Stops when `go` turns false.
    fn append(&self, id: &str, offset: u64, data: &[u8], close: bool, go: &dyn Fn() -> bool) -> Result<()> {
        let mut tries = 0;
        loop {
            let mut told = |_: usize| go();
            let result = self.api.upload("files/upload_session/append_v2", &json!({"cursor": {"session_id": id, "offset": offset}, "close": close}), &mut Body::Bytes(data, Some(&mut told)));
            match result {
                Ok(_) => return Ok(()),
                Err(Fail::Other(e)) if e == CANCELLED => return Err(CANCELLED.into()),
                // Sent again after an answer that never came: Dropbox may hold it already, and
                // says so its way. The content hash checked at the end tells if it doesn't.
                Err(Fail::Route { .. }) if tries > 0 => return Ok(()),
                Err(Fail::Lost(e) | Fail::Other(e)) if tries + 1 < TRIES => {
                    tries += 1;
                    crate::api::log(&format!("Dropbox envio: bloco em {offset} falhou ({e}), de novo"));
                    std::thread::sleep(Duration::from_millis(500 << tries));
                }
                Err(f) => return Err(f.text()),
            }
        }
    }

    /// Commits upload session `id`, `len` bytes long, as `commit` says. Its answer lost, the
    /// commit is done when the file at the commit's path has these bytes (`len` and `hash`, the
    /// content hash); else the session, not taken yet, is committed again.
    pub(crate) fn finish(&self, id: &str, len: u64, commit: &Value, hash: &str) -> std::result::Result<Value, Fail> {
        let path = commit.get("path").and_then(Value::as_str).unwrap_or("").to_string();
        let arg = json!({"cursor": {"session_id": id, "offset": len}, "commit": commit});
        self.write(
            "upload_session/finish",
            || self.api.upload("files/upload_session/finish", &arg, &mut Body::Bytes(&[], None)),
            || Ok(self.metadata(&path)?.filter(|m| holds(m, len, hash))),
        )
    }

    /// Whether the file at `path` on Dropbox has the same bytes as `local` (same size, same
    /// `content_hash`): then it needn't be sent. Answered from the kept listing of its folder
    /// alone, and only while that's known current (a watcher waiting, the log just read): no
    /// request, ever. A file sent into a new folder or under a free name (the panes' usual case)
    /// would only pay a `get_metadata` to hear "not there"; the case it saves, a file sent again
    /// over the same bytes, is one the pane showing that folder has just listed. Reads `local`
    /// only when the sizes agree.
    pub fn same_content(&self, path: &str, local: &Path, stop: &dyn Fn() -> bool) -> Result<bool> {
        let Some(Some(there)) = self.known(path) else { return Ok(false) };
        let len = std::fs::metadata(local).map(|m| m.len()).unwrap_or(u64::MAX);
        if there.dir || there.size != len || there.hash.is_empty() {
            return Ok(false);
        }
        let here = crate::content::of_file(local, stop).map_err(|e| if e.kind() == std::io::ErrorKind::Interrupted { CANCELLED.to_string() } else { tr!("common.couldnt_read_local_error", local = local.display(), error = e) })?;
        Ok(here == there.hash)
    }

}

#[cfg(test)]
mod tests {
    use crate::fake::Fake;

    fn bytes(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 % 253) as u8).collect()
    }

    #[test]
    fn a_small_file_goes_in_one_request_and_comes_back_whole() {
        let fake = Fake::start();
        let a = fake.account();
        let data = bytes(300_000);
        let mut seen = 0;
        let e = a.upload("/ação/😀.bin", &mut &data[..], data.len() as u64, &mut |n| {
            seen = n;
            true
        }).unwrap();
        assert_eq!((e.size, seen), (300_000, 300_000));
        assert_eq!(fake.content("/ação/😀.bin"), data);
        let mut out = Vec::new();
        a.download("/ação/😀.bin", &mut out, &mut |_| true).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn a_big_file_goes_in_blocks_through_dropped_connections() {
        let fake = Fake::start();
        let a = fake.account();
        // Three blocks, the session checked on its own.
        let data = bytes(2 * super::BLOCK + 1234);
        fake.drop_next_append();
        let mut hash = crate::content::Hasher::default();
        let commit = serde_json::json!({"path": "/grande.bin", "mode": "overwrite", "autorename": false});
        let v = a.upload_session(&mut &data[..], data.len() as u64, &commit, &mut hash, &mut |_| true).unwrap();
        assert_eq!(v["size"], data.len() as u64);
        assert_eq!(fake.content("/grande.bin"), data);
        assert_eq!(v["content_hash"].as_str().unwrap(), hash.finish());
    }

    #[test]
    fn a_big_file_comes_in_segments_of_one_revision_that_each_resume() {
        let fake = Fake::start();
        let data = bytes(3 * crate::content::BLOCK + 3);
        fake.put_file("/grande.iso", &data);
        let a = fake.account();
        fake.cut_next_download(100_000);
        let dir = std::env::temp_dir().join(format!("oe-dropbox-split-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("grande.iso");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&local).unwrap();
        let cfg = super::segmented::Config { pieces: 4, ..super::segmented::Config::default_with(crate::CANCELLED) };
        let mut last = 0;
        a.download_via_temp_link("/grande.iso", &file, 64 * 1024, cfg, &mut |n| {
            assert!(n >= last, "the sum never goes back");
            last = n;
            true
        })
        .unwrap();
        drop(file);
        assert_eq!(std::fs::read(&local).unwrap(), data);
        assert!(!fake.temp_dl_saw_auth(), "Authorization must never be sent to temporary CDN link");
        let spans = fake.range_spans();
        assert!(spans.len() >= 5 && spans.iter().all(|(target, _, _)| target.starts_with("temp:")), "four segments and one resumed, of one revision: {spans:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stalled_segment_is_taken_over_by_another_worker() {
        let fake = Fake::start();
        let data = bytes(4 << 20);
        fake.put_file("/stalled.bin", &data);
        let a = fake.account();
        fake.stall_next_download(std::time::Duration::from_secs(2));
        let dir = std::env::temp_dir().join(format!("oe-dropbox-stall-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("stalled.bin");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&local).unwrap();
        let cfg = super::segmented::Config {
            pieces: 2,
            split: super::segmented::Split {
                ask: 0.05,
                after: 0.05,
                min: 64 << 10,
                stall: std::time::Duration::from_millis(300),
            },
            retries: 3,
            cancelled: crate::CANCELLED,
        };
        let started = std::time::Instant::now();
        a.download_via_temp_link("/stalled.bin", &file, 64 << 10, cfg, &mut |_| true).unwrap();
        let elapsed = started.elapsed();
        drop(file);
        assert_eq!(std::fs::read(&local).unwrap(), data);
        assert!(elapsed < std::time::Duration::from_millis(1800), "stalled segment should have been taken over before 2s stall ended (took {elapsed:?})");
        let spans = fake.range_spans();
        assert!(spans.len() >= 3, "expected a takeover request in addition to the two initial ranges: {spans:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_corrupt_segmented_download_is_rejected_by_content_hash() {
        let fake = Fake::start();
        let data = bytes(2 << 20);
        fake.put_file("/corrupt.bin", &data);
        let a = fake.account();
        let e = a.stat("/corrupt.bin").unwrap().unwrap();
        fake.corrupt_next_download();
        let dir = std::env::temp_dir().join(format!("oe-dropbox-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("corrupt.bin");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&local).unwrap();
        let cfg = super::segmented::Config { pieces: 2, ..super::segmented::Config::default_with(crate::CANCELLED) };
        let err = a.download_via_temp_link("/corrupt.bin", &file, 64 << 10, cfg, &mut |_| true).unwrap_err();
        let expected = openexplorer_i18n::tr!("dropbox.the_file_name_arrived_different", name = e.name);
        assert_eq!(err, expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancelling_stops_a_segmented_download() {
        let fake = Fake::start();
        let data = bytes(2 << 20);
        fake.put_file("/cancel-seg.bin", &data);
        let a = fake.account();
        fake.stall_next_download(std::time::Duration::from_secs(2));
        let dir = std::env::temp_dir().join(format!("oe-dropbox-cancel-seg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("cancel-seg.bin");
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&local).unwrap();
        let cfg = super::segmented::Config { pieces: 2, ..super::segmented::Config::default_with(crate::CANCELLED) };
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let err = a
            .download_via_temp_link("/cancel-seg.bin", &file, 64 << 10, cfg, &mut |_| calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 1)
            .unwrap_err();
        assert_eq!(err, crate::CANCELLED);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_on_disk_goes_in_one_request_read_again_after_a_drop() {
        let fake = Fake::start();
        let a = fake.account();
        let dir = std::env::temp_dir().join(format!("oe-dropbox-one-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("medio.bin");
        let data = bytes(3 * super::BLOCK + 5);
        std::fs::write(&local, &data).unwrap();
        let before = fake.calls();
        let mut last = 0;
        let e = a
            .upload_file("/medio.bin", &local, &mut |n| {
                last = n;
                true
            })
            .unwrap();
        assert_eq!((e.size, last), (data.len() as u64, data.len() as u64));
        assert_eq!(fake.content("/medio.bin"), data);
        assert_eq!(fake.calls_since(&before), ["files/upload"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_download_cut_midway_resumes_from_the_same_revision() {
        let fake = Fake::start();
        let data = bytes(1_000_000);
        fake.put_file("/video.mp4", &data);
        fake.cut_next_download(400_000);
        let a = fake.account();
        let mut out = Vec::new();
        a.download("/video.mp4", &mut out, &mut |_| true).unwrap();
        assert_eq!(out, data);
        let ranges = fake.ranges();
        assert_eq!(ranges.len(), 2);
        assert!(ranges[1].0.starts_with("rev:") && ranges[1].1 == 400_000, "{ranges:?}");
    }

    #[test]
    fn a_file_with_the_same_bytes_is_told_apart_from_a_changed_one() {
        let fake = Fake::start();
        let dir = std::env::temp_dir().join(format!("oe-dropbox-same-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("x.bin");
        let data = bytes(5 << 20);
        std::fs::write(&local, &data).unwrap();
        fake.put_file("/x.bin", &data);
        let a = fake.account();
        a.list("/").unwrap();
        a.catch_up().unwrap();
        let before = fake.calls();
        assert!(a.same_content("/x.bin", &local, &|| false).unwrap());
        assert!(fake.calls_since(&before).is_empty(), "answered from the kept listing");
        let mut other = data.clone();
        other[10] ^= 1;
        fake.put_file("/x.bin", &other);
        a.catch_up().unwrap();
        assert!(!a.same_content("/x.bin", &local, &|| false).unwrap());
        assert!(!a.same_content("/nada.bin", &local, &|| false).unwrap());
        // Not known current: sent, without asking first.
        fake.put_file("/x.bin", &data);
        a.forget_fresh();
        let before = fake.calls();
        assert!(!a.same_content("/x.bin", &local, &|| false).unwrap());
        assert!(fake.calls_since(&before).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_commit_whose_answer_was_lost_is_checked_by_its_bytes() {
        let fake = Fake::start();
        let a = fake.account();
        let data = bytes(super::BLOCK + 10);
        // Committed, the answer lost: the file there has these bytes, so it's done.
        fake.lose_answer("files/upload_session/finish");
        let before = fake.calls();
        let e = a.upload("/um.bin", &mut &data[..], data.len() as u64, &mut |_| true).unwrap();
        assert_eq!(e.size, data.len() as u64);
        assert_eq!(fake.count_since(&before, "files/upload_session/finish"), 1);
        assert_eq!(fake.content("/um.bin"), data);
        // Over a file that was there: the old bytes don't count as committed.
        fake.put_file("/dois.bin", b"antigo");
        fake.drop_before("files/upload_session/finish");
        let before = fake.calls();
        a.upload("/dois.bin", &mut &data[..], data.len() as u64, &mut |_| true).unwrap();
        assert_eq!(fake.count_since(&before, "files/upload_session/finish"), 2);
        assert_eq!(fake.content("/dois.bin"), data);
    }

    #[test]
    fn cancelling_stops_an_upload() {
        let fake = Fake::start();
        let a = fake.account();
        let data = bytes(1_000_000);
        let err = a.upload("/c.bin", &mut &data[..], data.len() as u64, &mut |n| n < 300_000).unwrap_err();
        assert_eq!(err, crate::CANCELLED);
        assert!(!fake.has("/c.bin"));
        let big = bytes(super::BLOCK + 10);
        let err = a.upload_limited("/d.bin", &mut &big[..], big.len() as u64, 0, &mut |n| n < 1_000_000).unwrap_err();
        assert_eq!(err, crate::CANCELLED);
        assert!(!fake.has("/d.bin"));
    }

    #[test]
    fn a_file_over_a_block_survives_a_429_midway() {
        // Between 8 and 150 MiB: once one streamed request, which a 429 lost for good; now
        // blocks held in memory, the block Dropbox asked to wait for sent again.
        let fake = Fake::start();
        let a = fake.account();
        let data = bytes(2 * super::BLOCK + 77);
        fake.throttle_route("files/upload_session/append_v2");
        let mut last = 0;
        let e = a.upload("/medio.bin", &mut &data[..], data.len() as u64, &mut |n| {
            last = n;
            true
        }).unwrap();
        assert_eq!((e.size, last), (data.len() as u64, data.len() as u64));
        assert_eq!(fake.content("/medio.bin"), data);
        assert_eq!(fake.throttled(), 1);
    }

    #[test]
    fn uploads_wait_as_long_as_dropbox_asks_and_go_again() {
        let fake = Fake::start();
        let a = fake.account();
        a.list("/").unwrap();
        let small = bytes(50_000);
        fake.throttle(2);
        a.upload("/pequeno.bin", &mut &small[..], small.len() as u64, &mut |_| true).unwrap();
        assert_eq!(fake.content("/pequeno.bin"), small);
        let big = bytes(super::BLOCK + 10);
        fake.throttle(1);
        a.upload_limited("/grande.bin", &mut &big[..], big.len() as u64, 0, &mut |_| true).unwrap();
        assert_eq!(fake.content("/grande.bin"), big);
        assert_eq!(fake.throttled(), 3);
    }

    #[test]
    fn read_range_pins_revision_and_uses_closed_range() {
        let fake = Fake::start();
        let data_v1 = bytes(200_000);
        fake.put_file("/clip.mp4", &data_v1);
        let a = fake.account();
        assert_eq!(a.read_range("/clip.mp4", 1, 1000, 5000, &|| true).unwrap(), &data_v1[1000..5000]);

        // Overwriting the file with new bytes creates a new revision; session 1 stays pinned to rev v1.
        let data_v2 = vec![0xAAu8; 200_000];
        fake.put_file("/clip.mp4", &data_v2);
        assert_eq!(a.read_range("/clip.mp4", 1, 5000, 9000, &|| true).unwrap(), &data_v1[5000..9000]);

        // Opening a new preview stream (session 2) resolves the overwritten v2 revision and pins it.
        assert_eq!(a.read_range("/clip.mp4", 2, 1000, 5000, &|| true).unwrap(), &data_v2[1000..5000]);
        assert_eq!(a.read_range("/clip.mp4", 2, 5000, 9000, &|| true).unwrap(), &data_v2[5000..9000]);

        let spans = fake.range_spans();
        assert_eq!(spans.len(), 4);
        assert!(spans[0].0 == "/clip.mp4" && spans[0].1 == 1000 && spans[0].2 == Some(4999), "{spans:?}");
        assert!(spans[1].0.starts_with("rev:") && spans[1].1 == 5000 && spans[1].2 == Some(8999), "{spans:?}");
        assert!(spans[2].0 == "/clip.mp4" && spans[2].1 == 1000 && spans[2].2 == Some(4999), "{spans:?}");
        assert!(spans[3].0.starts_with("rev:") && spans[3].0 != spans[1].0 && spans[3].1 == 5000 && spans[3].2 == Some(8999), "{spans:?}");

        assert_eq!(a.read_range("/clip.mp4", 2, 0, 100, &|| false).unwrap_err(), crate::CANCELLED);
    }

    #[test]
    fn temp_link_segmented_download_no_auth_fallback_refresh_and_hash() {
        use crate::CANCELLED;
        use openexplorer_cloud::segmented;
        use std::time::Duration;
        let fake = Fake::start();
        let data = bytes(1_024 * 1024 + 517);
        fake.put_file("/big-cdn.bin", &data);
        let a = fake.account();
        let cfg = segmented::Config {
            pieces: 4,
            split: segmented::Split { ask: 0.02, after: 0.02, min: 32 * 1024, stall: Duration::from_millis(200) },
            retries: 3,
            cancelled: CANCELLED,
        };
        let open_rw = |tag: &str| {
            let p = std::env::temp_dir().join(format!("oe-dbx-cdn-{tag}-{}.bin", std::process::id()));
            let _ = std::fs::remove_file(&p);
            let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&p).unwrap();
            (p, f)
        };

        // 1. Segmented temp-link download succeeds with zero Authorization sent to CDN.
        fake.clear_temp_dl_stats();
        let (p, f) = open_rw("ok");
        a.download_via_temp_link("/big-cdn.bin", &f, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), data);
        assert!(!fake.temp_dl_saw_auth(), "Authorization must never be sent to temporary CDN link");
        assert!(fake.temp_dl_hits() >= 4, "expected parallel range hits, got {}", fake.temp_dl_hits());
        let _ = std::fs::remove_file(&p);

        // 2. HTTP 200 ignoring Range falls back cleanly to single-stream download.
        fake.clear_temp_dl_stats();
        fake.set_temp_dl_ignore_range(true);
        let (p, f) = open_rw("200");
        a.download_via_temp_link("/big-cdn.bin", &f, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), data);
        assert!(!fake.temp_dl_saw_auth());
        let _ = std::fs::remove_file(&p);
        fake.set_temp_dl_ignore_range(false);

        // 3. Expired link (403) refreshes once via RPC and completes.
        fake.clear_temp_dl_stats();
        fake.set_temp_dl_expire_first(true);
        let (p, f) = open_rw("refresh");
        a.download_via_temp_link("/big-cdn.bin", &f, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), data);
        assert!(!fake.temp_dl_saw_auth());
        let _ = std::fs::remove_file(&p);

        // 4. Corrupt bytes are rejected by parallel content_hash.
        fake.clear_temp_dl_stats();
        fake.corrupt_next_download();
        let (p, f) = open_rw("corrupt");
        let err = a.download_via_temp_link("/big-cdn.bin", &f, 64 * 1024, cfg, &mut |_| true).unwrap_err();
        drop(f);
        assert!(err.contains("big-cdn.bin"), "expected mismatch error, got {err}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn resolve_redirect_url_blocks_downgrade_and_non_http_schemes() {
        assert_eq!(
            super::resolve_redirect_url("https://cdn.example.com/a", "https://cdn2.example.com/b").as_deref(),
            Some("https://cdn2.example.com/b")
        );
        assert_eq!(
            super::resolve_redirect_url("https://cdn.example.com/dir/a", "../b").as_deref(),
            Some("https://cdn.example.com/b")
        );
        assert_eq!(super::resolve_redirect_url("https://cdn.example.com/a", "http://cdn.example.com/b"), None);
        assert_eq!(super::resolve_redirect_url("https://cdn.example.com/a", "file:///etc/passwd"), None);
        assert_eq!(super::resolve_redirect_url("http://127.0.0.1:8080/a", "http://127.0.0.1:8080/b").as_deref(), Some("http://127.0.0.1:8080/b"));
        assert!(!super::is_http_or_https("file:///etc/passwd"));
    }
}
