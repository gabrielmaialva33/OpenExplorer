//! Single-request `PUT` uploads for small objects and parallel multipart uploads for large
//! objects, with a global memory budget, immediate cancellation, and `AbortMultipartUpload`
//! cleanup on any failure or cancel.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use openexplorer_i18n::{t, tr};

use crate::account::{Account, Spot, check_name};
use crate::api::{Fail, header_str, read_body_string, wait_cancelable};
use crate::sigv4;
use crate::xml::{self, CopyXmlError};
use crate::{CANCELLED, Progress, Result};

/// Objects up to this size upload in a single `PUT`.
pub const MULTIPART_THRESHOLD: u64 = 16 * 1024 * 1024;
/// Default multipart upload part size.
pub const PART_SIZE: u64 = 16 * 1024 * 1024;
/// S3 maximum parts per multipart upload.
pub const MAX_PARTS: u64 = 10_000;
/// Default concurrent part uploads per file.
pub const PARTS_AT_ONCE: usize = 4;
/// Soft global cap for part buffers held across all concurrent uploads.
pub const MEMORY_BUDGET: u64 = 256 * 1024 * 1024;
const FEED_CHUNK: usize = 256 * 1024;
const MAX_BACKOFF: Duration = Duration::from_secs(32);

/// Computes a safe part size that fits within [`MAX_PARTS`].
pub fn part_size_for(len: u64, configured: u64) -> u64 {
    configured.max(len.div_ceil(MAX_PARTS)).max(1)
}

struct Budget {
    used: Mutex<u64>,
    freed: Condvar,
}

static MEMORY: Budget = Budget { used: Mutex::new(0), freed: Condvar::new() };

struct Held(u64);

/// Reserves `bytes` from the global upload buffer budget. Allows a single part larger than
/// [`MEMORY_BUDGET`] (e.g. a 5 TiB object's scaled part) to proceed when nothing else is held,
/// preventing deadlock.
fn hold(bytes: u64) -> Held {
    let mut used = MEMORY.used.lock().unwrap_or_else(|e| e.into_inner());
    while *used > 0 && *used + bytes > MEMORY_BUDGET {
        used = MEMORY.freed.wait(used).unwrap_or_else(|e| e.into_inner());
    }
    *used += bytes;
    Held(bytes)
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut used = MEMORY.used.lock().unwrap_or_else(|e| e.into_inner());
        *used = used.saturating_sub(self.0);
        MEMORY.freed.notify_all();
    }
}

struct Sending<'a> {
    data: &'a [u8],
    at: usize,
    on_bytes: &'a mut dyn FnMut(u64) -> bool,
    stopped: bool,
}

impl Read for Sending<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.data.len() - self.at).min(FEED_CHUNK);
        if n == 0 {
            return Ok(0);
        }
        buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        if !(self.on_bytes)(self.at as u64) {
            self.stopped = true;
            return Err(std::io::Error::other(CANCELLED));
        }
        Ok(n)
    }
}

fn read_exact_cancelable(src: &mut dyn Read, buf: &mut [u8], mut on_check: impl FnMut() -> bool) -> Result<()> {
    let mut off = 0usize;
    while off < buf.len() {
        if !on_check() {
            return Err(CANCELLED.into());
        }
        let end = (off + FEED_CHUNK).min(buf.len());
        match src.read(&mut buf[off..end]) {
            Ok(0) => return Err(tr!("s3.couldnt_read_what_was_to", error = t!("common.the_connection_ended_early"))),
            Ok(n) => off += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(tr!("s3.couldnt_read_what_was_to", error = e)),
        }
    }
    Ok(())
}

impl Account {
    /// Uploads `len` bytes from `src` to `path` (single `PUT` or parallel multipart).
    pub fn upload(&self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("s3.on_s3_files_go_inside").into()),
        };
        check_name(s.parent().1)?;
        let res = if len <= self.multipart_threshold {
            self.upload_single(&s, src, len, progress)
        } else {
            let part = part_size_for(len, self.part_size);
            self.upload_multipart(&s, src, len, part, progress)
        };
        if res.is_ok() {
            self.changed(&s, false);
        }
        res
    }

    /// Uploads local file `local` to `path`.
    pub fn upload_file(&self, path: &str, local: &Path, progress: Progress) -> Result<()> {
        let mut file = std::fs::File::open(local)
            .map_err(|e| tr!("common.couldnt_open_local_error", local = local.display(), error = e))?;
        let len = file
            .metadata()
            .map_err(|e| tr!("common.couldnt_read_local_error", local = local.display(), error = e))?
            .len();
        let mut reader = std::io::BufReader::with_capacity(1 << 20, &mut file);
        self.upload(path, &mut reader, len, progress)
    }

    fn upload_single(&self, s: &Spot, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        let _held = hold(len);
        let mut data = vec![0u8; usize::try_from(len).map_err(|_| t!("s3.unexpected_answer").to_string())?];
        read_exact_cancelable(src, &mut data, || progress(0))?;
        let payload_hash = sigv4::sha256_hex(&data);
        let content_len = data.len().to_string();
        let mut delay = self.api.backoff;
        let mut redirected = false;
        let mut tries = 0u32;

        loop {
            let target = self.api.build_target(Some(&s.bucket), Some(&s.key), &[])?;
            let signed = self.api.sign_target("PUT", &target, &[], &[], &payload_hash);
            let mut body = Sending { data: &data, at: 0, on_bytes: &mut *progress, stopped: false };
            let call = self
                .api
                .agent
                .put(&target.url)
                .header("Host", &target.host)
                .header("x-amz-date", &signed.amz_date)
                .header("x-amz-content-sha256", &signed.content_sha256)
                .header("Authorization", &signed.authorization)
                .header("Content-Length", &content_len)
                .send(ureq::SendBody::from_reader(&mut body));
            if body.stopped {
                return Err(CANCELLED.into());
            }
            let fail = match call {
                Ok(resp) if (200..300).contains(&resp.status().as_u16()) => return Ok(()),
                Ok(mut resp) => crate::api::failure_from_response(&mut resp),
                Err(e) => Fail::Network(e.to_string()),
            };
            if !redirected
                && let Some(new_region) = fail.redirect_region()
                && self.api.apply_redirect(&s.bucket, &target.region, &target.base_endpoint, new_region)
            {
                redirected = true;
                continue;
            }
            if fail.rate_limited() {
                self.api.note_rate_limit(fail.retry_after());
            }
            if fail.transient() && tries + 1 < self.api.attempts {
                tries += 1;
                let wait = fail.retry_after().unwrap_or(delay);
                if !wait_cancelable(wait, || !progress(0)) {
                    return Err(CANCELLED.into());
                }
                delay = (delay * 2).min(MAX_BACKOFF);
                continue;
            }
            return Err(fail.text());
        }
    }

    pub(crate) fn initiate_multipart(&self, bucket: &str, key: &str, stop: &dyn Fn() -> bool) -> Result<String> {
        let mut resp = self
            .api
            .request("POST", Some(bucket), Some(key), &[("uploads", "")], &[], Some(&[]), true, stop)
            .map_err(String::from)?;
        let body = read_body_string(&mut resp).map_err(String::from)?;
        xml::parse_initiate_multipart(&body).map_err(|parse_err| {
            xml::parse_error(&body)
                .map_or(parse_err, |e| crate::api::format_s3_error(200, &e.code, &e.message))
        })
    }

    pub(crate) fn abort_multipart(&self, bucket: &str, key: &str, upload_id: &str) {
        let _ = self.api.send_once(
            "DELETE",
            Some(bucket),
            Some(key),
            &[("uploadId", upload_id)],
            &[],
            None,
            None,
        );
    }

    pub(crate) fn complete_multipart(&self, bucket: &str, key: &str, upload_id: &str, parts: &[(u32, &str)], stop: &dyn Fn() -> bool) -> Result<String> {
        let body = xml::build_complete_multipart(parts);
        let text = self
            .api
            .request_xml_checked("POST", bucket, key, &[("uploadId", upload_id)], &[("Content-Type", "application/xml")], Some(&body), stop)
            .map_err(String::from)?;
        match xml::parse_complete_multipart(&text) {
            Ok(etag) => Ok(etag),
            Err(CopyXmlError::S3(e)) => Err(crate::api::format_s3_error(200, &e.code, &e.message)),
            Err(CopyXmlError::Parse) => Err(t!("s3.unexpected_answer").into()),
        }
    }

    fn send_part(
        &self,
        s: &Spot,
        upload_id: &str,
        part_num: u32,
        data: &[u8],
        sent: &AtomicU64,
        stop: &AtomicBool,
    ) -> Result<String> {
        let payload_hash = sigv4::sha256_hex(data);
        let content_len = data.len().to_string();
        let part_str = part_num.to_string();
        let query = [("partNumber", part_str.as_str()), ("uploadId", upload_id)];
        let mut delay = self.api.backoff;
        let mut redirected = false;
        let mut tries = 0u32;

        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(CANCELLED.into());
            }
            let target = self.api.build_target(Some(&s.bucket), Some(&s.key), &query)?;
            let signed = self.api.sign_target("PUT", &target, &query, &[], &payload_hash);
            let mut counted = 0u64;
            let mut report = |at: u64| {
                sent.fetch_add(at - counted, Ordering::Relaxed);
                counted = at;
                !stop.load(Ordering::Relaxed)
            };
            let mut body = Sending { data, at: 0, on_bytes: &mut report, stopped: false };
            let call = self
                .api
                .agent
                .put(&target.url)
                .header("Host", &target.host)
                .header("x-amz-date", &signed.amz_date)
                .header("x-amz-content-sha256", &signed.content_sha256)
                .header("Authorization", &signed.authorization)
                .header("Content-Length", &content_len)
                .send(ureq::SendBody::from_reader(&mut body));
            if body.stopped || stop.load(Ordering::Relaxed) {
                sent.fetch_sub(counted, Ordering::Relaxed);
                return Err(CANCELLED.into());
            }
            let fail = match call {
                Ok(resp) if (200..300).contains(&resp.status().as_u16()) => {
                    return header_str(&resp, "etag")
                        .ok_or_else(|| t!("s3.unexpected_answer").to_string());
                }
                Ok(mut resp) => crate::api::failure_from_response(&mut resp),
                Err(e) => Fail::Network(e.to_string()),
            };
            sent.fetch_sub(counted, Ordering::Relaxed);
            if !redirected
                && let Some(new_region) = fail.redirect_region()
                && self.api.apply_redirect(&s.bucket, &target.region, &target.base_endpoint, new_region)
            {
                redirected = true;
                continue;
            }
            if fail.rate_limited() {
                self.api.note_rate_limit(fail.retry_after());
            }
            if fail.transient() && tries + 1 < self.api.attempts {
                tries += 1;
                let wait = fail.retry_after().unwrap_or(delay);
                if !wait_cancelable(wait, || stop.load(Ordering::Relaxed)) {
                    return Err(CANCELLED.into());
                }
                delay = (delay * 2).min(MAX_BACKOFF);
                continue;
            }
            return Err(fail.text());
        }
    }

    fn upload_multipart(&self, s: &Spot, src: &mut dyn Read, len: u64, part_size: u64, progress: Progress) -> Result<()> {
        let count = len.div_ceil(part_size);
        let progress = std::cell::RefCell::new(progress);
        let upload_id = self.initiate_multipart(&s.bucket, &s.key, &|| !progress.borrow_mut()(0))?;
        let sent = AtomicU64::new(0);
        let stop = AtomicBool::new(false);
        let failed: Mutex<Option<String>> = Mutex::new(None);
        let etags: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::with_capacity(count as usize));
        let (tx, rx) = std::sync::mpsc::sync_channel::<(u32, Vec<u8>, Held)>(1);
        let rx = Mutex::new(rx);
        let workers = self.parallel.max(1).min(count as usize);

        let record_err = |err: String| {
            stop.store(true, Ordering::SeqCst);
            failed.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(err);
        };

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(workers);
            for _ in 0..workers {
                let rx_ref = &rx;
                let stop_ref = &stop;
                let sent_ref = &sent;
                let etags_ref = &etags;
                let record_ref = &record_err;
                let upload_id_ref = &upload_id;
                handles.push(scope.spawn(move || loop {
                    // Always drop the mutex guard before sending over the network.
                    let job = { rx_ref.lock().unwrap_or_else(|e| e.into_inner()).recv() };
                    let Ok((part_num, data, _held)) = job else { return };
                    if stop_ref.load(Ordering::Relaxed) {
                        continue;
                    }
                    match self.send_part(s, upload_id_ref, part_num, &data, sent_ref, stop_ref) {
                        Ok(etag) => etags_ref.lock().unwrap_or_else(|e| e.into_inner()).push((part_num, etag)),
                        Err(e) => record_ref(e),
                    }
                }));
            }

            let mut remaining = len;
            for idx in 0..count {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if !progress.borrow_mut()(sent.load(Ordering::Relaxed)) {
                    record_err(CANCELLED.into());
                    break;
                }
                let take = remaining.min(part_size);
                let held = hold(take);
                let mut buf = vec![0u8; usize::try_from(take).unwrap_or(0)];
                if let Err(e) = read_exact_cancelable(src, &mut buf, || {
                    if stop.load(Ordering::Relaxed) {
                        return false;
                    }
                    progress.borrow_mut()(sent.load(Ordering::Relaxed))
                }) {
                    record_err(e);
                    break;
                }
                remaining -= take;
                let mut pending = ((idx + 1) as u32, buf, held);
                loop {
                    match tx.try_send(pending) {
                        Ok(()) => break,
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => {
                            stop.store(true, Ordering::SeqCst);
                            break;
                        }
                        Err(std::sync::mpsc::TrySendError::Full(back)) => {
                            pending = back;
                            if stop.load(Ordering::Relaxed) || handles.iter().all(|h| h.is_finished()) {
                                break;
                            }
                            if !progress.borrow_mut()(sent.load(Ordering::Relaxed)) {
                                record_err(CANCELLED.into());
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(40));
                        }
                    }
                }
            }
            drop(tx);

            while !handles.iter().all(|h| h.is_finished()) {
                if !progress.borrow_mut()(sent.load(Ordering::Relaxed)) {
                    record_err(CANCELLED.into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            for h in handles {
                if h.join().is_err() {
                    record_err(t!("s3.unexpected_answer").into());
                }
            }
        });

        if let Some(err) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
            self.abort_multipart(&s.bucket, &s.key, &upload_id);
            return Err(err);
        }
        if !progress.borrow_mut()(len) {
            self.abort_multipart(&s.bucket, &s.key, &upload_id);
            return Err(CANCELLED.into());
        }
        let mut parts = etags.into_inner().unwrap_or_else(|e| e.into_inner());
        if parts.len() != count as usize {
            self.abort_multipart(&s.bucket, &s.key, &upload_id);
            return Err(t!("s3.unexpected_answer").into());
        }
        parts.sort_by_key(|(num, _)| *num);
        let refs: Vec<(u32, &str)> = parts.iter().map(|(n, e)| (*n, e.as_str())).collect();
        if let Err(e) = self.complete_multipart(&s.bucket, &s.key, &upload_id, &refs, &|| !progress.borrow_mut()(len)) {
            self.abort_multipart(&s.bucket, &s.key, &upload_id);
            return Err(e);
        }
        Ok(())
    }
}
