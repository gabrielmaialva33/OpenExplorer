//! Box downloads (`302` redirect to pre-signed URL without `Authorization`, resumable `Range`,
//! SHA-1 verification, `read_range` for Quick Preview video streaming) and uploads (direct
//! `multipart/form-data` with `attributes` BEFORE `file` under 50 MB; concurrent chunked upload
//! sessions with per-part and full-file SHA-1 `Digest` and `202 Retry-After` commit >= 50 MB).

use std::cell::RefCell;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use openexplorer_i18n::{t, tr};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::account::{Account, StreamEntry, conflict_item};
use crate::api::{Body, DownloadTarget, Fail, pause_unless};
use crate::meta::{Entry, parse_entry};
use crate::{CANCELLED, Result};

/// Files strictly smaller than 50 MB use direct multipart upload; >= 50 MB use chunked sessions.
pub const DIRECT_MAX: u64 = 50 * 1000 * 1000;
/// Upper bound on server-supplied chunked upload `part_size` to prevent OOM allocations.
const MAX_PART_SIZE: u64 = 64 << 20;
/// Concurrent chunk upload workers per session.
const CHUNK_SENDERS: usize = 4;
/// Maximum resume attempts on mid-stream download drops.
const DOWNLOAD_TRIES: u32 = 5;
/// Re-resolve cached pre-signed download URLs older than 10 minutes.
const URL_MAX_AGE: Duration = Duration::from_secs(600);

pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

fn digest_header(sha1_bytes: &[u8]) -> String {
    format!("sha={}", base64::engine::general_purpose::STANDARD.encode(sha1_bytes))
}

fn uploaded_entry(v: &Value) -> Option<Entry> {
    v.get("entries")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(parse_entry)
        .or_else(|| parse_entry(v))
}

fn content_range_starts_at(header: Option<&str>, expected: u64) -> bool {
    let Some(h) = header else { return false };
    let Some(rest) = h.trim().strip_prefix("bytes ") else { return false };
    let Some((start_str, _)) = rest.split_once('-') else { return false };
    start_str.trim().parse::<u64>().ok() == Some(expected)
}

fn retry_after_header(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    resp.headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

fn escape_disp(name: &str) -> String {
    name.replace(['\\', '"', '\r', '\n'], "_")
}

fn multipart_framing(boundary: &str, name: &str, parent_id: Option<&str>) -> (Vec<u8>, Vec<u8>) {
    let attrs = match parent_id {
        Some(pid) => json!({ "name": name, "parent": { "id": pid } }),
        None => json!({ "name": name }),
    };
    let head = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"attributes\"\r\n\
         Content-Type: application/json\r\n\r\n\
         {attrs}\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n",
        escape_disp(name)
    );
    let tail = format!("\r\n--{boundary}--\r\n");
    (head.into_bytes(), tail.into_bytes())
}

fn hash_file(file: &std::fs::File, len: u64) -> Result<([u8; 20], String)> {
    let mut hasher = Sha1::new();
    let mut buf = vec![0u8; 256 << 10];
    let mut at = 0u64;
    while at < len {
        let want = ((len - at) as usize).min(buf.len());
        let n = read_at_pos(file, &mut buf[..want], at).map_err(|e| tr!("common.couldnt_read_local_error", local = "file", error = e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        at += n as u64;
    }
    let raw: [u8; 20] = hasher.finalize().into();
    Ok((raw, hex::encode(raw)))
}

#[cfg(windows)]
fn read_at_pos(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, offset)
}

#[cfg(unix)]
fn read_at_pos(file: &std::fs::File, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, offset)
}

struct FileSliceReader<'a> {
    file: &'a std::fs::File,
    len: u64,
    at: u64,
}

impl Read for FileSliceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let want = ((self.len - self.at) as usize).min(buf.len()).min(256 << 10);
        if want == 0 {
            return Ok(0);
        }
        let n = read_at_pos(self.file, &mut buf[..want], self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

struct ChainedMultipart<'a, R: Read> {
    head: Cursor<Vec<u8>>,
    file: R,
    tail: Cursor<Vec<u8>>,
    _life: std::marker::PhantomData<&'a ()>,
}

impl<R: Read> Read for ChainedMultipart<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.head.read(buf)?;
        if n > 0 {
            return Ok(n);
        }
        let n = self.file.read(buf)?;
        if n > 0 {
            return Ok(n);
        }
        self.tail.read(buf)
    }
}

struct ProgressReader<'a, 'p, R: Read> {
    inner: R,
    sent: u64,
    total: u64,
    cancelled: &'a AtomicBool,
    progress: &'a RefCell<&'p mut dyn FnMut(u64) -> bool>,
}

impl<R: Read> Read for ProgressReader<'_, '_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(std::io::Error::other(CANCELLED));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.sent = (self.sent + n as u64).min(self.total);
            if !(self.progress.borrow_mut())(self.sent) {
                self.cancelled.store(true, Ordering::Relaxed);
                return Err(std::io::Error::other(CANCELLED));
            }
        }
        Ok(n)
    }
}

/// Ensures a server-supplied upload session endpoint matches `upload_host` (scheme, host, port)
/// before sending `Authorization: Bearer`.
pub(crate) fn validate_upload_url(raw: &str, upload_host: &str) -> Result<()> {
    let base = url::Url::parse(upload_host).map_err(|_| t!("box.unexpected_answer_short").to_string())?;
    let target = url::Url::parse(raw).map_err(|_| t!("box.unexpected_answer_short").to_string())?;
    let scheme_ok = matches!(target.scheme(), "http" | "https")
        && (base.scheme() != "https" || target.scheme() == "https")
        && target.scheme() == base.scheme();
    let host_ok = target.host_str().is_some() && target.host_str() == base.host_str();
    let port_ok = target.port_or_known_default() == base.port_or_known_default();
    let auth_ok = target.username().is_empty() && target.password().is_none();
    if scheme_ok && host_ok && port_ok && auth_ok {
        Ok(())
    } else {
        Err(t!("box.unexpected_answer_short").into())
    }
}

struct ChunkTask {
    offset: u64,
    data: Vec<u8>,
    sha1_raw: [u8; 20],
    sha1_hex: String,
}

impl Account {
    /// Downloads `path` into `file`. Box downloads run as a single resumable stream until an
    /// alternating A/B benchmark demonstrates a win from parallel segments.
    pub fn download_file(&self, path: &str, file: &std::fs::File, _segmented: bool, progress: Progress) -> Result<()> {
        let mut out = file;
        self.download(path, &mut out, progress)
    }

    /// Streams `path` into `out`, resuming dropped connections with `Range` and verifying SHA-1.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let (mut parent_id, mut meta) = self.resolve_item(path)?;
        if meta.dir {
            return Err(t!("box.is_a_folder").into());
        }
        let done = std::cell::Cell::new(0u64);
        let mut hasher = Sha1::new();
        let mut url: Option<String> = None;
        let mut tries = 0u32;
        let mut refreshed_meta = false;
        let cancelled = AtomicBool::new(false);
        let progress_cell = RefCell::new(progress);
        let keep_going = || {
            if cancelled.load(Ordering::Relaxed) {
                return false;
            }
            if !(progress_cell.borrow_mut())(done.get()) {
                cancelled.store(true, Ordering::Relaxed);
                return false;
            }
            true
        };
        loop {
            let cur_done = done.get();
            let resp_res = match &url {
                Some(u) => {
                    let range = (cur_done > 0).then_some((cur_done, None));
                    self.api.cdn_get(u, range, &keep_going).inspect_err(|f| {
                        if matches!(f, Fail::Other(e) if e == CANCELLED) {
                            cancelled.store(true, Ordering::Relaxed);
                        }
                    })
                }
                None => match self.api.resolve_download_url(&meta.id, &keep_going) {
                    Ok(DownloadTarget::Redirect(u)) => {
                        let range = (cur_done > 0).then_some((cur_done, None));
                        url = Some(u.clone());
                        self.api.cdn_get(&u, range, &keep_going)
                    }
                    Ok(DownloadTarget::Direct(r)) => {
                        if cur_done > 0 {
                            return Err(t!("box.download_didnt_resume").into());
                        }
                        Ok(r)
                    }
                    Err(f) => Err(f),
                },
            };
            let mut resp = match resp_res {
                Ok(r) => r,
                Err(Fail::Other(e)) if e == CANCELLED => return Err(CANCELLED.into()),
                Err(Fail::Status { status: 404, .. }) if !refreshed_meta && cur_done == 0 => {
                    refreshed_meta = true;
                    self.invalidate_folder(&parent_id);
                    let (pid, fresh) = self.resolve_item_fresh(path)?;
                    if fresh.dir {
                        return Err(t!("box.is_a_folder").into());
                    }
                    parent_id = pid;
                    meta = fresh;
                    url = None;
                    continue;
                }
                Err(Fail::Lost(_)) if tries + 1 < DOWNLOAD_TRIES => {
                    tries += 1;
                    url = None;
                    if !pause_unless(Duration::from_millis(250 << tries), Some(&keep_going)) {
                        return Err(CANCELLED.into());
                    }
                    continue;
                }
                Err(f) => return Err(f.text()),
            };
            let status = resp.status().as_u16();
            if matches!(status, 401 | 403 | 404 | 410) && tries + 1 < DOWNLOAD_TRIES {
                tries += 1;
                url = None;
                continue;
            }
            if cur_done > 0 && status != 206 {
                return Err(t!("box.download_didnt_resume").into());
            }
            if status == 206 && cur_done > 0 && !content_range_starts_at(resp.headers().get("Content-Range").and_then(|v| v.to_str().ok()), cur_done) {
                return Err(t!("box.download_didnt_resume").into());
            }
            if !(200..300).contains(&status) {
                return Err(tr!("box.http_error", status));
            }
            let mut body = resp.body_mut().as_reader();
            let mut buf = vec![0u8; 256 << 10];
            let err = loop {
                match body.read(&mut buf) {
                    Ok(0) => break None,
                    Ok(n) => {
                        out.write_all(&buf[..n]).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                        hasher.update(&buf[..n]);
                        let next_done = done.get() + n as u64;
                        done.set(next_done);
                        if !(progress_cell.borrow_mut())(next_done) {
                            cancelled.store(true, Ordering::Relaxed);
                            return Err(CANCELLED.into());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => break Some(e),
                }
            };
            let finished = done.get();
            if finished == meta.size {
                let got_hex = hex::encode(hasher.finalize());
                if !meta.sha1.is_empty() && got_hex != meta.sha1 {
                    self.invalidate_folder(&parent_id);
                    return Err(tr!("box.checksum_mismatch", name = meta.name));
                }
                return Ok(());
            }
            if finished > meta.size {
                self.invalidate_folder(&parent_id);
                return Err(t!("box.unexpected_size").into());
            }
            if tries + 1 < DOWNLOAD_TRIES {
                tries += 1;
                if !pause_unless(Duration::from_millis(250 << tries), Some(&keep_going)) {
                    return Err(CANCELLED.into());
                }
                continue;
            }
            return match err {
                Some(e) => Err(tr!("box.download_stopped", error = e)),
                None => Err(t!("box.download_incomplete").into()),
            };
        }
    }

    /// Reads bytes `[start, end)` of `path` via its pre-signed download URL (without sending
    /// `Authorization`). Caches the resolved URL per `(path, session)` for smooth video seeking.
    pub fn read_range(&self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let key = path.trim_end_matches('/').to_lowercase();
        let cached = self
            .stream_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .filter(|e| e.session == session && e.url_at.elapsed() < URL_MAX_AGE)
            .cloned();
        let mut entry = match cached {
            Some(e) => e,
            None => self.open_stream_entry(path, &key, session, keep_going)?,
        };
        let mut refreshed = false;
        loop {
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let effective_end = if entry.size > 0 { end.min(entry.size) } else { end };
            if start >= effective_end {
                return Ok(Vec::new());
            }
            let mut resp = self.api.cdn_get(&entry.url, Some((start, Some(effective_end))), keep_going).map_err(String::from)?;
            let status = resp.status().as_u16();
            if matches!(status, 401 | 403 | 404 | 410) && !refreshed {
                refreshed = true;
                entry = self.open_stream_entry(path, &key, session, keep_going)?;
                continue;
            }
            if status != 206 && !(status == 200 && start == 0 && entry.size > 0 && entry.size <= effective_end) {
                return Err(t!("box.range_not_supported").into());
            }
            if status == 206 && !content_range_starts_at(resp.headers().get("Content-Range").and_then(|v| v.to_str().ok()), start) {
                return Err(t!("box.range_not_supported").into());
            }
            let want = usize::try_from(effective_end - start).map_err(|_| t!("box.download_incomplete").to_string())?;
            let mut reader = resp.body_mut().as_reader();
            let mut out = Vec::with_capacity(want.min(64 << 10));
            let mut buf = [0u8; 64 << 10];
            while out.len() < want {
                if !keep_going() {
                    return Err(CANCELLED.into());
                }
                let take = buf.len().min(want - out.len());
                match reader.read(&mut buf[..take]) {
                    Ok(0) => return Err(t!("common.the_connection_ended_early").into()),
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(tr!("box.download_stopped", error = e)),
                }
            }
            return Ok(out);
        }
    }

    fn open_stream_entry(&self, path: &str, key: &str, session: u64, keep_going: &dyn Fn() -> bool) -> Result<StreamEntry> {
        let (_, meta) = self.resolve_item(path)?;
        if meta.dir {
            return Err(t!("box.is_a_folder").into());
        }
        let target = self.api.resolve_download_url(&meta.id, keep_going).map_err(String::from)?;
        let url = match target {
            DownloadTarget::Redirect(u) => u,
            DownloadTarget::Direct(_) => return Err(t!("box.range_not_supported").into()),
        };
        let entry = StreamEntry {
            session,
            size: meta.size,
            url,
            url_at: Instant::now(),
        };
        let mut cache = self.stream_cache.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= 8 {
            cache.retain(|_, v| v.session == session);
        }
        cache.insert(key.to_string(), entry.clone());
        Ok(entry)
    }

    /// Uploads local file `local` to Box path `path`.
    pub fn upload_file(&self, path: &str, local: &Path, progress: Progress) -> Result<Entry> {
        self.upload_file_with_limit(path, local, DIRECT_MAX, progress)
    }

    pub fn upload_file_with_limit(&self, path: &str, local: &Path, direct_max: u64, progress: Progress) -> Result<Entry> {
        let file = std::fs::File::open(local).map_err(|e| tr!("common.couldnt_open_local_error", local = local.display(), error = e))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let (parent_id, name) = self.ensure_parent(path)?;
        let existing = self.find_child_fresh(&parent_id, &name)?;
        if let Some(ex) = &existing
            && ex.dir
        {
            return Err(t!("box.name_in_use").into());
        }
        let existing_id = existing.map(|e| e.id);
        if len >= direct_max {
            let mut reader = &file;
            let e = self.upload_chunked(&parent_id, existing_id.as_deref(), &name, &mut reader, len, progress)?;
            return Ok(e);
        }
        let (_, expected_sha1) = hash_file(&file, len)?;
        if !progress(0) {
            return Err(CANCELLED.into());
        }
        let cancelled = AtomicBool::new(false);
        let keep_going = || !cancelled.load(Ordering::Relaxed);
        let progress_cell = RefCell::new(progress);
        let mut target_id = existing_id;
        let entry = loop {
            let (url, pid_attr) = match &target_id {
                Some(fid) => (format!("{}/api/2.0/files/{fid}/content", self.api.hosts.upload), None),
                None => (format!("{}/api/2.0/files/content", self.api.hosts.upload), Some(parent_id.as_str())),
            };
            let boundary = format!("----oe-box-{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
            let (head, tail) = multipart_framing(&boundary, &name, pid_attr);
            let total_len = head.len() as u64 + len + tail.len() as u64;
            let ct = format!("multipart/form-data; boundary={boundary}");
            let file_ref = &file;
            let cancelled_ref = &cancelled;
            let progress_ref = &progress_cell;
            let make_reader = Box::new(move || {
                Ok(Box::new(ChainedMultipart {
                    head: Cursor::new(head.clone()),
                    file: ProgressReader {
                        inner: FileSliceReader { file: file_ref, len, at: 0 },
                        sent: 0,
                        total: len,
                        cancelled: cancelled_ref,
                        progress: progress_ref,
                    },
                    tail: Cursor::new(tail.clone()),
                    _life: std::marker::PhantomData,
                }) as Box<dyn Read + '_>)
            });
            let mut body = Body::Reader(make_reader, total_len, ct);
            match self.api.upload_body(&url, &mut body, &[], Some(&keep_going)) {
                Ok(v) => break uploaded_entry(&v).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?,
                Err(_) if cancelled.load(Ordering::Relaxed) => return Err(CANCELLED.into()),
                Err(f) if f.is_code("item_name_in_use") && target_id.is_none() => match conflict_item(&f) {
                    Some((cid, false)) => target_id = Some(cid),
                    _ => return Err(f.text()),
                },
                Err(f) => return Err(f.text()),
            }
        };
        if !entry.sha1.is_empty() && entry.sha1 != expected_sha1 {
            return Err(tr!("box.checksum_mismatch", name = entry.name));
        }
        self.note_entry(&parent_id, entry.clone());
        Ok(entry)
    }

    /// Uploads `len` bytes from `src` to Box path `path`.
    pub fn upload(&self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<Entry> {
        self.upload_with_limit(path, src, len, DIRECT_MAX, progress)
    }

    pub fn upload_with_limit(&self, path: &str, src: &mut dyn Read, len: u64, direct_max: u64, progress: Progress) -> Result<Entry> {
        let (parent_id, name) = self.ensure_parent(path)?;
        let existing = self.find_child_fresh(&parent_id, &name)?;
        if let Some(ex) = &existing
            && ex.dir
        {
            return Err(t!("box.name_in_use").into());
        }
        let existing_id = existing.map(|e| e.id);
        if len >= direct_max {
            return self.upload_chunked(&parent_id, existing_id.as_deref(), &name, src, len, progress);
        }
        if !progress(0) {
            return Err(CANCELLED.into());
        }
        let mut data = Vec::with_capacity(len as usize);
        src.read_to_end(&mut data).map_err(|e| tr!("box.read_upload_failed", error = e))?;
        let data_len = data.len() as u64;
        let expected_sha1 = hex::encode(Sha1::digest(&data));
        let cancelled = AtomicBool::new(false);
        let keep_going = || !cancelled.load(Ordering::Relaxed);
        let progress_cell = RefCell::new(progress);
        let mut target_id = existing_id;
        let entry = loop {
            let (url, pid_attr) = match &target_id {
                Some(fid) => (format!("{}/api/2.0/files/{fid}/content", self.api.hosts.upload), None),
                None => (format!("{}/api/2.0/files/content", self.api.hosts.upload), Some(parent_id.as_str())),
            };
            let boundary = format!("----oe-box-{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
            let (head, tail) = multipart_framing(&boundary, &name, pid_attr);
            let total_len = head.len() as u64 + data_len + tail.len() as u64;
            let ct = format!("multipart/form-data; boundary={boundary}");
            let data_slice = data.as_slice();
            let cancelled_ref = &cancelled;
            let progress_ref = &progress_cell;
            let make_reader = Box::new(move || {
                Ok(Box::new(ChainedMultipart {
                    head: Cursor::new(head.clone()),
                    file: ProgressReader {
                        inner: Cursor::new(data_slice),
                        sent: 0,
                        total: data_len,
                        cancelled: cancelled_ref,
                        progress: progress_ref,
                    },
                    tail: Cursor::new(tail.clone()),
                    _life: std::marker::PhantomData,
                }) as Box<dyn Read + '_>)
            });
            let mut body = Body::Reader(make_reader, total_len, ct);
            match self.api.upload_body(&url, &mut body, &[], Some(&keep_going)) {
                Ok(v) => break uploaded_entry(&v).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?,
                Err(_) if cancelled.load(Ordering::Relaxed) => return Err(CANCELLED.into()),
                Err(f) if f.is_code("item_name_in_use") && target_id.is_none() => match conflict_item(&f) {
                    Some((cid, false)) => target_id = Some(cid),
                    _ => return Err(f.text()),
                },
                Err(f) => return Err(f.text()),
            }
        };
        if !entry.sha1.is_empty() && entry.sha1 != expected_sha1 {
            return Err(tr!("box.checksum_mismatch", name = entry.name));
        }
        self.note_entry(&parent_id, entry.clone());
        Ok(entry)
    }

    fn create_upload_session(&self, parent_id: &str, existing_id: Option<&str>, name: &str, len: u64) -> Result<(u64, String, String, String)> {
        let mut target_id = existing_id.map(str::to_string);
        let session = loop {
            let (url, body) = match &target_id {
                Some(fid) => (
                    format!("{}/api/2.0/files/{fid}/upload_sessions", self.api.hosts.upload),
                    json!({ "file_size": len, "file_name": name }),
                ),
                None => (
                    format!("{}/api/2.0/files/upload_sessions", self.api.hosts.upload),
                    json!({ "folder_id": parent_id, "file_size": len, "file_name": name }),
                ),
            };
            match self.api.post_json_abs(&url, &body, &[], None) {
                Ok(resp) => break self.api.read_json(resp).map_err(String::from)?,
                Err(f) if f.is_code("item_name_in_use") && target_id.is_none() => match conflict_item(&f) {
                    Some((cid, false)) => target_id = Some(cid),
                    _ => return Err(f.text()),
                },
                Err(f) => return Err(f.text()),
            }
        };
        let part_size = session
            .get("part_size")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0 && n <= MAX_PART_SIZE)
            .ok_or_else(|| t!("box.unexpected_answer_short").to_string())?;
        let upload_part = session.pointer("/session_endpoints/upload_part").and_then(Value::as_str).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?.to_string();
        let commit = session.pointer("/session_endpoints/commit").and_then(Value::as_str).ok_or_else(|| t!("box.unexpected_answer_short").to_string())?.to_string();
        let abort = session.pointer("/session_endpoints/abort").and_then(Value::as_str).unwrap_or("").to_string();
        validate_upload_url(&upload_part, &self.api.hosts.upload)?;
        validate_upload_url(&commit, &self.api.hosts.upload)?;
        let safe_abort = if !abort.is_empty() && validate_upload_url(&abort, &self.api.hosts.upload).is_ok() {
            abort
        } else {
            String::new()
        };
        Ok((part_size, upload_part, commit, safe_abort))
    }

    fn upload_chunked(&self, parent_id: &str, existing_id: Option<&str>, name: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<Entry> {
        let (part_size, upload_part_url, commit_url, abort_url) = self.create_upload_session(parent_id, existing_id, name, len)?;
        let chunk_len = usize::try_from(part_size).unwrap_or(8 << 20);
        let (tx, rx) = sync_channel::<ChunkTask>(CHUNK_SENDERS);
        let rx = Arc::new(Mutex::new(rx));
        let stop = Arc::new(AtomicBool::new(false));
        let sent_bytes = Arc::new(AtomicU64::new(0));
        let first_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let uploaded_parts: Arc<Mutex<Vec<(u64, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let mut full_hasher = Sha1::new();

        let read_res = std::thread::scope(|scope| {
            let mut workers = Vec::with_capacity(CHUNK_SENDERS);
            for _ in 0..CHUNK_SENDERS {
                let (rx, stop, sent_bytes, first_err, uploaded_parts) = (
                    Arc::clone(&rx),
                    Arc::clone(&stop),
                    Arc::clone(&sent_bytes),
                    Arc::clone(&first_err),
                    Arc::clone(&uploaded_parts),
                );
                let url = upload_part_url.clone();
                workers.push(scope.spawn(move || loop {
                    let next = {
                        let guard = rx.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.recv()
                    };
                    let Ok(task) = next else { break };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let end = task.offset + task.data.len() as u64 - 1;
                    let content_range = format!("bytes {}-{end}/{len}", task.offset);
                    let digest = digest_header(&task.sha1_raw);
                    let keep = || !stop.load(Ordering::Relaxed);
                    match self.api.put_part(&url, &task.data, &[("Content-Range", &content_range), ("Digest", &digest)], &keep) {
                        Ok(resp) => {
                            let part = resp.get("part").cloned().unwrap_or_else(|| {
                                json!({ "offset": task.offset, "size": task.data.len(), "sha1": task.sha1_hex })
                            });
                            uploaded_parts.lock().unwrap_or_else(PoisonError::into_inner).push((task.offset, part));
                            sent_bytes.fetch_add(task.data.len() as u64, Ordering::Relaxed);
                        }
                        Err(f) => {
                            stop.store(true, Ordering::Relaxed);
                            first_err.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| f.text());
                            break;
                        }
                    }
                }));
            }
            // Drop the caller's handle so `tx.send` unblocks immediately if all workers exit early on error.
            drop(rx);

            let mut offset = 0u64;
            let mut read_err: Option<String> = None;
            while offset < len && !stop.load(Ordering::Relaxed) {
                let want = ((len - offset) as usize).min(chunk_len);
                let mut buf = vec![0u8; want];
                match openexplorer_cloud::fill(src, &mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.truncate(n);
                        full_hasher.update(&buf);
                        let sha1_raw: [u8; 20] = Sha1::digest(&buf).into();
                        let sha1_hex = hex::encode(sha1_raw);
                        if tx.send(ChunkTask { offset, data: buf, sha1_raw, sha1_hex }).is_err() {
                            break;
                        }
                        offset += n as u64;
                        if !progress(sent_bytes.load(Ordering::Relaxed)) {
                            stop.store(true, Ordering::Relaxed);
                            read_err = Some(CANCELLED.into());
                            break;
                        }
                    }
                    Err(e) => {
                        stop.store(true, Ordering::Relaxed);
                        read_err = Some(tr!("box.read_upload_failed", error = e));
                        break;
                    }
                }
            }
            drop(tx);
            // Poll progress and cancel while remaining workers finish uploading their buffered parts.
            for w in workers {
                while !w.is_finished() {
                    if !stop.load(Ordering::Relaxed) && !progress(sent_bytes.load(Ordering::Relaxed)) {
                        stop.store(true, Ordering::Relaxed);
                        read_err.get_or_insert_with(|| CANCELLED.into());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if w.join().is_err() {
                    stop.store(true, Ordering::Relaxed);
                    read_err.get_or_insert_with(|| t!("box.unexpected_answer_short").to_string());
                }
            }
            read_err
        });

        if let Some(err) = read_res.or_else(|| first_err.lock().unwrap_or_else(PoisonError::into_inner).take()) {
            if !abort_url.is_empty() {
                self.api.delete_abs_best_effort(&abort_url);
            }
            return Err(err);
        }
        if !progress(sent_bytes.load(Ordering::Relaxed)) {
            if !abort_url.is_empty() {
                self.api.delete_abs_best_effort(&abort_url);
            }
            return Err(CANCELLED.into());
        }

        let full_raw: [u8; 20] = full_hasher.finalize().into();
        let full_hex = hex::encode(full_raw);
        let full_digest = digest_header(&full_raw);
        let mut parts = uploaded_parts.lock().unwrap_or_else(PoisonError::into_inner).clone();
        parts.sort_by_key(|(off, _)| *off);
        let commit_body = json!({ "parts": parts.into_iter().map(|(_, p)| p).collect::<Vec<_>>() });
        let progress_cell = RefCell::new(progress);
        let keep_commit = || {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            if !(progress_cell.borrow_mut())(sent_bytes.load(Ordering::Relaxed)) {
                stop.store(true, Ordering::Relaxed);
                return false;
            }
            true
        };
        let entry = self.commit_session(&commit_url, &commit_body, &full_digest, &abort_url, &keep_commit)?;
        if !entry.sha1.is_empty() && entry.sha1 != full_hex {
            return Err(tr!("box.checksum_mismatch", name = entry.name));
        }
        let _ = (progress_cell.borrow_mut())(len);
        self.note_entry(parent_id, entry.clone());
        Ok(entry)
    }

    fn commit_session(&self, commit_url: &str, body: &Value, digest: &str, abort_url: &str, keep_going: &dyn Fn() -> bool) -> Result<Entry> {
        let mut waits = 0u32;
        loop {
            match self.api.post_json_abs(commit_url, body, &[("Digest", digest)], Some(keep_going)) {
                Ok(resp) if resp.status().as_u16() == 202 && waits < 8 => {
                    waits += 1;
                    let wait_secs = retry_after_header(&resp).unwrap_or(1).max(1);
                    if !pause_unless(Duration::from_secs(wait_secs).min(Duration::from_secs(10)), Some(keep_going)) {
                        if !abort_url.is_empty() {
                            self.api.delete_abs_best_effort(abort_url);
                        }
                        return Err(CANCELLED.into());
                    }
                }
                Ok(resp) if resp.status().as_u16() == 202 => {
                    if !abort_url.is_empty() {
                        self.api.delete_abs_best_effort(abort_url);
                    }
                    return Err(t!("box.upload_not_ready").into());
                }
                Ok(resp) => {
                    let v = self.api.read_json(resp).map_err(String::from)?;
                    return uploaded_entry(&v).ok_or_else(|| t!("box.unexpected_answer_short").to_string());
                }
                Err(f) => {
                    if !abort_url.is_empty() {
                        self.api.delete_abs_best_effort(abort_url);
                    }
                    return Err(f.text());
                }
            }
        }
    }
}
