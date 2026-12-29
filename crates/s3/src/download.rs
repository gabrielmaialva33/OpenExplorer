//! Downloads for S3 objects: single-stream resumable `GET` with `If-Match` ETag pinning,
//! work-stealing parallel segmented downloads via `openexplorer_cloud::segmented`, and
//! `read_range` streaming for Quick Preview media playback.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::Duration;

use md5::{Digest, Md5};
use openexplorer_cloud::segmented::{self, RangeOpen};
use openexplorer_i18n::{t, tr};

use crate::account::{Account, Spot, StreamPin};
use crate::api::{Fail, failure_from_response, header_str, wait_cancelable};
use crate::{CANCELLED, Progress, Result};

const NO_RANGE_SENTINEL: &str = "\x00oe-s3-no-range";
const STREAM_CHUNK: usize = 64 * 1024;
const SINGLE_CHUNK: usize = 256 * 1024;
const MAX_BACKOFF: Duration = Duration::from_secs(32);

/// Extracts a lowercase 32-hex MD5 from a single-part ETag; returns `None` for multipart ETags
/// containing `"-N"` or opaque provider ETags.
pub fn single_part_md5(etag: &str) -> Option<String> {
    let stripped = etag.trim().trim_matches('"').trim();
    if stripped.len() == 32 && stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(stripped.to_ascii_lowercase())
    } else {
        None
    }
}

/// Parses the total object size from `Content-Range: bytes start-end/total`.
fn content_range_total(header: &str) -> Option<u64> {
    let total = header.rsplit('/').next()?.trim();
    if total == "*" { None } else { total.parse::<u64>().ok() }
}

impl Account {
    /// Streams `path` into `out`, resuming dropped connections with `Range` and pinning `If-Match`
    /// to the first response's ETag. Verifies MD5 when the ETag is a single-part 32-hex digest.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("s3.on_s3_files_go_inside").into()),
        };
        let name = s.parent().1.to_string();
        let mut done = 0u64;
        let mut total: Option<u64> = None;
        let mut etag: Option<String> = None;
        let mut md5_expected: Option<String> = None;
        let mut hasher = Md5::new();
        let mut redirected = false;
        let mut tries = 0u32;
        let mut delay = self.api.backoff;
        let mut buf = vec![0u8; SINGLE_CHUNK];

        loop {
            if !progress(done) {
                return Err(CANCELLED.into());
            }
            let before = done;
            let range_hdr;
            let etag_hdr;
            let mut extra: Vec<(&str, &str)> = vec![("Accept-Encoding", "identity")];
            if done > 0 {
                range_hdr = format!("bytes={done}-");
                extra.push(("Range", &range_hdr));
                if let Some(et) = &etag {
                    etag_hdr = et.clone();
                    extra.push(("If-Match", &etag_hdr));
                }
            }
            let (sent_region, sent_ep) = self.api.target_region_and_endpoint(Some(&s.bucket));
            let fail = match self.api.send_once("GET", Some(&s.bucket), Some(&s.key), &[], &extra, None, None) {
                Err(f) => f,
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if status != 200 && status != 206 {
                        failure_from_response(&mut resp)
                    } else {
                        validate_download_headers(&resp, status, done, &name, &mut etag, &mut md5_expected, &mut total)?;
                        // If the server ignored Range and returned 200 from byte 0, skip delivered bytes.
                        let mut skip = if status == 200 { done } else { 0 };
                        let mut body = resp.body_mut().as_reader();
                        let ended = loop {
                            if total.is_some_and(|t| done >= t) {
                                break None;
                            }
                            match body.read(&mut buf) {
                                Ok(0) => {
                                    break if total.is_none() {
                                        None
                                    } else {
                                        Some(Fail::Network(t!("common.the_connection_ended_early").into()))
                                    };
                                }
                                Ok(n) => {
                                    let cut = skip.min(n as u64) as usize;
                                    skip -= cut as u64;
                                    let chunk = &buf[cut..n];
                                    if chunk.is_empty() {
                                        continue;
                                    }
                                    hasher.update(chunk);
                                    out.write_all(chunk).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                                    done += chunk.len() as u64;
                                    if !progress(done) {
                                        return Err(CANCELLED.into());
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(e) => break Some(Fail::Network(e.to_string())),
                            }
                        };
                        match ended {
                            None => break,
                            Some(f) => f,
                        }
                    }
                }
            };
            if fail.status() == 412 {
                return Err(tr!("s3.object_changed_during_download", name));
            }
            if fail.status() == 404 {
                return Err(tr!("s3.name_is_no_longer_on", name));
            }
            if !redirected
                && let Some(new_region) = fail.redirect_region()
                && self.api.apply_redirect(&s.bucket, &sent_region, &sent_ep, new_region)
            {
                redirected = true;
                continue;
            }
            if fail.rate_limited() {
                self.api.note_rate_limit(fail.retry_after());
            }
            if done > before {
                tries = 0;
                delay = self.api.backoff;
                continue;
            }
            if fail.transient() && tries + 1 < self.api.attempts {
                tries += 1;
                let wait = fail.retry_after().unwrap_or(delay);
                if !wait_cancelable(wait, || !progress(done)) {
                    return Err(CANCELLED.into());
                }
                delay = (delay * 2).min(MAX_BACKOFF);
                continue;
            }
            return Err(fail.text());
        }

        if let Some(want) = md5_expected
            && hex::encode(hasher.finalize()) != want
        {
            return Err(tr!("s3.name_corrupted_md5", name));
        }
        Ok(())
    }

    /// Writes `path` into `file` using parallel work-stealing segments when `segmented` is true
    /// and the object is at least [`segmented::SEGMENT_MIN`] bytes.
    pub fn download_file(&self, path: &str, file: &File, segmented: bool, progress: Progress) -> Result<()> {
        self.download_file_with(
            path,
            file,
            segmented,
            segmented::SEGMENT_MIN,
            segmented::Config::default_with(CANCELLED),
            progress,
        )
    }

    pub(crate) fn download_file_with(
        &self,
        path: &str,
        file: &File,
        segmented: bool,
        min_size: u64,
        cfg: segmented::Config,
        progress: Progress,
    ) -> Result<()> {
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("s3.on_s3_files_go_inside").into()),
        };
        if !segmented {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        // Skip HEAD when a cached listing already shows this object is smaller than min_size.
        let (parent_spot, leaf_name) = s.parent();
        if let Some(listing) = self.lists.get(&parent_spot.bucket, &parent_spot.prefix())
            && listing.items.iter().any(|it| !it.is_dir && it.name == leaf_name && it.size.is_some_and(|sz| sz < min_size))
        {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        let name = leaf_name.to_string();
        let progress_cell = std::cell::RefCell::new(progress);
        let (size, etag, kms) = match self.head_for_download(&s, &|| !progress_cell.borrow_mut()(0))? {
            Some(info) => info,
            None => {
                let mut out = file;
                return self.download(path, &mut out, &mut *progress_cell.borrow_mut());
            }
        };
        if size < min_size {
            let mut out = file;
            return self.download(path, &mut out, &mut *progress_cell.borrow_mut());
        }
        let expected_md5 = if kms { None } else { etag.as_deref().and_then(single_part_md5) };
        let api = Arc::clone(&self.api);
        let bucket = s.bucket.clone();
        let key = s.key.clone();
        let name_clone = name.clone();
        let etag_clone = etag.clone();
        let open_range: Arc<dyn Fn(u64, u64, Duration) -> RangeOpen + Send + Sync> =
            Arc::new(move |from, until, stall| {
                open_s3_range(&api, &bucket, &key, &name_clone, size, etag_clone.as_deref(), from, until, stall)
            });
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(crate::api::log);
        let res = {
            let mut prog = progress_cell.borrow_mut();
            segmented::download_file(file, size, cfg, open_range, &mut **prog, log)
        };
        match res {
            Ok(()) => {}
            Err(e) if e == NO_RANGE_SENTINEL => {
                file.set_len(0).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let mut out = file;
                out.seek(SeekFrom::Start(0)).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                return self.download(path, &mut out, &mut *progress_cell.borrow_mut());
            }
            Err(e) => return Err(e),
        }
        if let Some(want) = expected_md5 {
            let mut hasher = Md5::new();
            segmented::read_file_chunks(file, |chunk| {
                hasher.update(chunk);
                if !progress_cell.borrow_mut()(size) {
                    return Err(CANCELLED.into());
                }
                Ok(())
            })?;
            if hex::encode(hasher.finalize()) != want {
                return Err(tr!("s3.name_corrupted_md5", name));
            }
        }
        Ok(())
    }

    fn head_for_download(&self, s: &Spot, stop: &dyn Fn() -> bool) -> Result<Option<(u64, Option<String>, bool)>> {
        let resp = match self.api.request("HEAD", Some(&s.bucket), Some(&s.key), &[], &[], None, true, stop) {
            Ok(r) => r,
            Err(Fail::Cancelled) => return Err(CANCELLED.into()),
            Err(f) if f.status() == 404 => return Err(tr!("s3.name_is_no_longer_on", name = s.parent().1)),
            Err(_) => return Ok(None),
        };
        let Some(size) = header_str(&resp, "content-length").and_then(|v| v.parse::<u64>().ok()) else {
            return Ok(None);
        };
        Ok(Some((size, header_str(&resp, "etag"), is_kms_encrypted(&resp))))
    }

    /// Reads bytes `[start, end)` (clamped at EOF) for Quick Preview video streaming, pinned to
    /// the object's ETag for `session`, cancelling with [`CANCELLED`] when `keep_going` turns false.
    pub fn read_range(&self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("s3.on_s3_files_go_inside").into()),
        };
        let pin_key = format!("{}/{}", s.bucket, s.key);
        let name = s.parent().1.to_string();
        let mut delay = self.api.backoff;
        let mut redirected = false;
        let mut tries = 0u32;

        loop {
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let cached = self
                .stream_pins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&pin_key)
                .filter(|p| p.session == session)
                .cloned();
            let (pinned_etag, known_total) = match cached {
                Some(ref p) => (p.etag.clone(), p.total),
                None => (None, None),
            };
            let clamped_end = known_total.map_or(end, |t| end.min(t));
            if start >= clamped_end {
                return Ok(Vec::new());
            }
            let want = usize::try_from(clamped_end - start).map_err(|_| t!("s3.unexpected_answer").to_string())?;
            let range_hdr = format!("bytes={start}-{}", clamped_end - 1);
            let mut extra = vec![("Accept-Encoding", "identity"), ("Range", range_hdr.as_str())];
            if let Some(et) = &pinned_etag {
                extra.push(("If-Match", et.as_str()));
            }
            let (sent_region, sent_ep) = self.api.target_region_and_endpoint(Some(&s.bucket));
            let fail = match self.api.send_once("GET", Some(&s.bucket), Some(&s.key), &[], &extra, None, None) {
                Err(f) => f,
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if status == 206 {
                        let cr = header_str(&resp, "content-range");
                        if !segmented::content_range_matches_start(cr.as_deref(), start) {
                            self.stream_pins.lock().unwrap_or_else(|e| e.into_inner()).remove(&pin_key);
                            return Err(t!("s3.unexpected_answer").into());
                        }
                    }
                    if status == 206
                        || (status == 200
                            && start == 0
                            && header_str(&resp, "content-length")
                                .and_then(|v| v.parse::<u64>().ok())
                                .is_some_and(|l| l <= clamped_end))
                    {
                        let resp_etag = header_str(&resp, "etag");
                        if let (Some(want_et), Some(got_et)) = (&pinned_etag, &resp_etag)
                            && got_et != want_et
                        {
                            self.stream_pins.lock().unwrap_or_else(|e| e.into_inner()).remove(&pin_key);
                            return Err(tr!("s3.object_changed_during_download", name));
                        }
                        let etag = pinned_etag.clone().or(resp_etag);
                        let total = known_total.or_else(|| {
                            header_str(&resp, "content-range")
                                .and_then(|cr| content_range_total(&cr))
                                .or_else(|| if status == 200 { header_str(&resp, "content-length").and_then(|v| v.parse().ok()) } else { None })
                        });
                        if cached.is_none() && (etag.is_some() || total.is_some()) {
                            let mut pins = self.stream_pins.lock().unwrap_or_else(|e| e.into_inner());
                            if pins.len() >= 8 {
                                pins.retain(|_, v| v.session == session);
                            }
                            pins.insert(pin_key.clone(), StreamPin { session, etag, total });
                        }
                        let expected = total.map_or(want, |t| t.saturating_sub(start).min(want as u64) as usize);
                        if expected == 0 {
                            return Ok(Vec::new());
                        }
                        return read_range_bytes(resp.into_body().into_reader(), expected, keep_going);
                    }
                    if status == 416 && known_total.is_some_and(|t| start >= t) {
                        return Ok(Vec::new());
                    }
                    failure_from_response(&mut resp)
                }
            };
            if fail.status() == 412 {
                self.stream_pins.lock().unwrap_or_else(|e| e.into_inner()).remove(&pin_key);
                return Err(tr!("s3.object_changed_during_download", name));
            }
            if fail.status() == 404 {
                self.stream_pins.lock().unwrap_or_else(|e| e.into_inner()).remove(&pin_key);
                return Err(tr!("s3.name_is_no_longer_on", name));
            }
            if !redirected
                && let Some(new_region) = fail.redirect_region()
                && self.api.apply_redirect(&s.bucket, &sent_region, &sent_ep, new_region)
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
                if !wait_cancelable(wait, || !keep_going()) {
                    return Err(CANCELLED.into());
                }
                delay = (delay * 2).min(MAX_BACKOFF);
                continue;
            }
            return Err(fail.text());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn open_s3_range(
    api: &crate::api::Api,
    bucket: &str,
    key: &str,
    name: &str,
    size: u64,
    etag: Option<&str>,
    from: u64,
    until: u64,
    stall: Duration,
) -> RangeOpen {
    let range_hdr = format!("bytes={from}-{}", until - 1);
    let mut extra = vec![("Accept-Encoding", "identity"), ("Range", range_hdr.as_str())];
    if let Some(et) = etag {
        extra.push(("If-Match", et));
    }
    let mut redirected = false;
    loop {
        let (sent_region, sent_ep) = api.target_region_and_endpoint(Some(bucket));
        let mut resp = match api.send_once("GET", Some(bucket), Some(key), &[], &extra, None, Some(stall)) {
            Ok(r) => r,
            Err(f) => return RangeOpen::Retry { reason: f.text(), wait: None },
        };
        let status = resp.status().as_u16();
        if status == 206 {
            let cr = resp.headers().get("content-range").and_then(|v| v.to_str().ok());
            if !segmented::content_range_matches_start(cr, from) {
                return RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
            }
            let resp_etag = header_str(&resp, "etag");
            if let (Some(want_et), Some(got_et)) = (etag, resp_etag.as_deref())
                && got_et != want_et
            {
                return RangeOpen::Fatal(tr!("s3.object_changed_during_download", name));
            }
            if let Some(got_total) = cr.and_then(content_range_total)
                && got_total != size
            {
                return RangeOpen::Fatal(tr!("s3.object_changed_during_download", name));
            }
            return RangeOpen::Stream(Box::new(resp.into_body().into_reader()));
        }
        if status == 200 {
            if from == 0 && until == size {
                let resp_etag = header_str(&resp, "etag");
                if let (Some(want_et), Some(got_et)) = (etag, resp_etag.as_deref())
                    && got_et != want_et
                {
                    return RangeOpen::Fatal(tr!("s3.object_changed_during_download", name));
                }
                if let Some(got_len) = header_str(&resp, "content-length").and_then(|v| v.parse::<u64>().ok())
                    && got_len != size
                {
                    return RangeOpen::Fatal(tr!("s3.object_changed_during_download", name));
                }
                return RangeOpen::Stream(Box::new(resp.into_body().into_reader()));
            }
            return RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
        }
        let fail = failure_from_response(&mut resp);
        if !redirected
            && let Some(new_region) = fail.redirect_region()
            && api.apply_redirect(bucket, &sent_region, &sent_ep, new_region)
        {
            redirected = true;
            continue;
        }
        if fail.status() == 412 {
            return RangeOpen::Fatal(tr!("s3.object_changed_during_download", name));
        }
        if fail.status() == 404 {
            return RangeOpen::Fatal(tr!("s3.name_is_no_longer_on", name));
        }
        if fail.rate_limited() {
            api.note_rate_limit(fail.retry_after());
        }
        if fail.transient() {
            return RangeOpen::Retry { reason: fail.text(), wait: fail.retry_after() };
        }
        return RangeOpen::Fatal(fail.text());
    }
}

/// Validates resume `ETag` and `Content-Range` invariants and records metadata on the first reply.
fn validate_download_headers(
    resp: &ureq::http::Response<ureq::Body>,
    status: u16,
    done: u64,
    name: &str,
    etag: &mut Option<String>,
    md5_expected: &mut Option<String>,
    total: &mut Option<u64>,
) -> Result<()> {
    let resp_etag = header_str(resp, "etag");
    let resp_total = if status == 206 {
        header_str(resp, "content-range").and_then(|cr| content_range_total(&cr))
    } else {
        header_str(resp, "content-length").and_then(|l| l.parse().ok())
    };
    if done > 0 {
        if let Some(want_et) = etag.as_ref()
            && resp_etag.as_deref() != Some(want_et.as_str())
        {
            return Err(tr!("s3.object_changed_during_download", name));
        }
        if let (Some(want), Some(got)) = (*total, resp_total)
            && got != want
        {
            return Err(tr!("s3.object_changed_during_download", name));
        }
    }
    if status == 206 {
        let cr = header_str(resp, "content-range");
        if !segmented::content_range_matches_start(cr.as_deref(), done) {
            return Err(tr!("s3.object_changed_during_download", name));
        }
    }
    if etag.is_none()
        && let Some(et) = resp_etag
    {
        if !is_kms_encrypted(resp) {
            *md5_expected = single_part_md5(&et);
        }
        *etag = Some(et);
    }
    if total.is_none() {
        *total = resp_total;
    }
    Ok(())
}

/// SSE-KMS objects return a 32-hex single-part ETag that is not the plaintext MD5.
fn is_kms_encrypted(resp: &ureq::http::Response<ureq::Body>) -> bool {
    header_str(resp, "x-amz-server-side-encryption").is_some_and(|v| {
        v.eq_ignore_ascii_case("aws:kms") || v.eq_ignore_ascii_case("aws:kms:dsse")
    })
}

fn read_range_bytes(mut body: impl Read, want: usize, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(want.min(STREAM_CHUNK));
    let mut buf = [0u8; STREAM_CHUNK];
    while out.len() < want {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        let max_read = buf.len().min(want - out.len());
        match body.read(&mut buf[..max_read]) {
            Ok(0) => return Err(t!("common.the_connection_ended_early").into()),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_resp(headers: &[(&str, &str)]) -> ureq::http::Response<ureq::Body> {
        let mut builder = ureq::http::Response::builder().status(206);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        builder.body(ureq::Body::builder().data(Vec::<u8>::new())).unwrap()
    }

    #[test]
    fn validate_download_headers_checks_resume_etag_range_and_kms() {
        let md5_etag = "\"d41d8cd98f00b204e9800998ecf8427e\"";

        // KMS-encrypted object keeps ETag for If-Match but skips MD5 expectation.
        let mut etag = None;
        let mut md5 = None;
        let mut total = None;
        let kms_resp = fake_resp(&[
            ("etag", md5_etag),
            ("content-range", "bytes 0-3/4"),
            ("x-amz-server-side-encryption", "aws:kms"),
        ]);
        validate_download_headers(&kms_resp, 206, 0, "k.bin", &mut etag, &mut md5, &mut total).unwrap();
        assert_eq!(etag.as_deref(), Some(md5_etag));
        assert!(md5.is_none());
        assert_eq!(total, Some(4));

        // Resume rejects mismatched ETag and mismatched Content-Range start.
        let changed = fake_resp(&[("etag", "\"other\""), ("content-range", "bytes 10-19/20")]);
        assert!(validate_download_headers(&changed, 206, 10, "k.bin", &mut etag, &mut md5, &mut total).is_err());

        let bad_range = fake_resp(&[("etag", md5_etag), ("content-range", "bytes 5-19/20")]);
        assert!(validate_download_headers(&bad_range, 206, 10, "k.bin", &mut etag, &mut md5, &mut total).is_err());

        // Resume rejects missing ETag and changed total length.
        let missing_etag = fake_resp(&[("content-range", "bytes 2-3/4")]);
        assert!(validate_download_headers(&missing_etag, 206, 2, "k.bin", &mut etag, &mut md5, &mut total).is_err());

        let changed_total = fake_resp(&[("etag", md5_etag), ("content-range", "bytes 2-9/10")]);
        assert!(validate_download_headers(&changed_total, 206, 2, "k.bin", &mut etag, &mut md5, &mut total).is_err());
    }
}
