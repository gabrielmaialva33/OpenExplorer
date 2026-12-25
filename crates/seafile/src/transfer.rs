//! Seafile file transfers:
//! - Downloads via `GET /api2/repos/{id}/file/?p=...&reuse=1` -> `GET <seafhttp url>` (without
//!   `Authorization`), supporting `Range` resume on dropped connections, prompt cancellation,
//!   and `Retry-After` / backoff retries when progress stalls.
//! - Uploads via `GET /api2/repos/{id}/upload-link/?p=<parent_dir>` -> `POST <url>?ret-json=1`
//!   with `Authorization: Token <token>` (only when scheme, host, and effective port match the
//!   account's server URL), `multipart/form-data` (`parent_dir`, `replace=1`, and `file` with
//!   exact `Content-Disposition: form-data; name="file"; filename="..."` casing).
//!   Files larger than [`CHUNK_SIZE`] (16 MiB) stream sequential chunks with
//!   `Content-Range: bytes <start>-<end>/<total>` so memory stays bounded.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use openexplorer_cloud::segmented;
use openexplorer_i18n::{t, tr};
use url::Url;

use crate::account::{Account, Spot, check_name};
use crate::api::{Fail, encode_param, encode_path_param, failure};
use crate::{CANCELLED, Progress, Result};

/// Default chunk size for sequential `Content-Range` uploads (16 MiB).
pub const CHUNK_SIZE: u64 = 16 * 1024 * 1024;

/// Sentinel returned from `open_range` when the server ignored `Range` and answered `200 OK`.
const NO_RANGE_SENTINEL: &str = "\x00oe-seafile-no-range";

/// Maximum download link refreshes during a single segmented transfer.
const MAX_LINK_REFRESHES: u32 = 2;

static BOUNDARY_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_boundary() -> String {
    let n = BOUNDARY_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("----OpenExplorerSeafileBoundary{n:016x}")
}

fn escape_quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Builds a `multipart/form-data` payload for Seafile's `seafhttp` upload endpoint.
fn build_multipart(boundary: &str, parent_dir: &str, filename: &str, chunk: &[u8]) -> Vec<u8> {
    let safe_name = escape_quoted(filename);
    let mut body = Vec::with_capacity(chunk.len() + 512);
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"parent_dir\"\r\n\r\n{parent_dir}\r\n").as_bytes());
    body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"replace\"\r\n\r\n1\r\n").as_bytes());
    body.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{safe_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n")
            .as_bytes(),
    );
    body.extend_from_slice(chunk);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn ret_json_url(upload_link: &str) -> String {
    if upload_link.contains('?') {
        format!("{upload_link}&ret-json=1")
    } else {
        format!("{upload_link}?ret-json=1")
    }
}

/// Validates that `target_url` is an `http`/`https` URL and checks whether its origin
/// (scheme, host, and effective port) matches `base_url`.
fn validate_and_same_origin(base_url: &str, target_url: &str) -> Result<bool> {
    let base = Url::parse(base_url).map_err(|_| t!("seafile.invalid_server_address").to_string())?;
    let target = Url::parse(target_url).map_err(|_| t!("seafile.unexpected_answer").to_string())?;
    if !matches!(target.scheme(), "http" | "https") || target.host_str().is_none_or(|h| h.is_empty()) {
        return Err(t!("seafile.unexpected_answer").into());
    }
    Ok(target.scheme() == base.scheme()
        && target.host_str() == base.host_str()
        && target.port_or_known_default() == base.port_or_known_default())
}

fn parse_content_range_total(header: &str) -> Option<u64> {
    let (_, total) = header.rsplit_once('/')?;
    total.trim().parse().ok()
}

fn fetch_download_link_raw(
    agent: &ureq::Agent,
    base_url: &str,
    auth: &str,
    endpoint: &str,
    repo_name: &str,
    name: &str,
    stall: Duration,
) -> Result<String> {
    let url = if endpoint.starts_with('/') { format!("{base_url}{endpoint}") } else { format!("{base_url}/{endpoint}") };
    let mut resp = agent
        .get(&url)
        .header("Authorization", auth)
        .header("Accept", "application/json")
        .config()
        .timeout_recv_response(Some(stall.saturating_mul(3)))
        .timeout_per_read(Some(stall))
        .build()
        .call()
        .map_err(|e| Fail::Network(e.to_string()).text())?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let fail = failure(&mut resp);
        return Err(match fail {
            Fail::Locked => tr!("seafile.library_is_locked", name = repo_name),
            Fail::Status { status: 404, .. } => tr!("seafile.name_is_no_longer_on", name),
            other => other.text(),
        });
    }
    let body = resp.body_mut().read_to_string().map_err(|e| Fail::Network(e.to_string()).text())?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|_| t!("seafile.unexpected_answer").to_string())?;
    let dl_url = v.as_str().map(str::to_string).ok_or_else(|| t!("seafile.unexpected_answer").to_string())?;
    let _ = validate_and_same_origin(base_url, &dl_url)?;
    Ok(dl_url)
}

fn safe_net_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => "invalid address".into(),
        other => Fail::Network(other.to_string()).text(),
    }
}

struct LinkState {
    generation: u64,
    url: String,
    refreshes: u32,
    in_flight: bool,
    cancelled: bool,
    fatal: Option<String>,
}

impl Account {
    fn fetch_download_link(&self, repo: &crate::account::Library, inner: &str) -> Result<String> {
        let endpoint = format!("/api2/repos/{}/file/?p={}&reuse=1", encode_param(&repo.id), encode_path_param(inner));
        let v = self.with_repo(repo, || self.api.get_json(&endpoint, true)).map_err(|f| Self::map_repo_fail(repo, f))?;
        let url = v.as_str().map(str::to_string).ok_or_else(|| t!("seafile.unexpected_answer").to_string())?;
        let _ = validate_and_same_origin(self.api.base_url(), &url)?;
        Ok(url)
    }

    fn fetch_upload_link(&self, repo: &crate::account::Library, parent_dir: &str) -> Result<(String, bool)> {
        let endpoint = format!("/api2/repos/{}/upload-link/?p={}", encode_param(&repo.id), encode_path_param(parent_dir));
        let v = self.with_repo(repo, || self.api.get_json(&endpoint, true)).map_err(|f| Self::map_repo_fail(repo, f))?;
        let raw = v.as_str().map(str::to_string).ok_or_else(|| t!("seafile.unexpected_answer").to_string())?;
        let post_url = ret_json_url(&raw);
        let same_origin = validate_and_same_origin(self.api.base_url(), &post_url)?;
        Ok((post_url, same_origin))
    }

    /// Downloads the file at `path` into `out`, resuming dropped connections via `Range`.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let spot = Spot::of(path).ok_or_else(|| t!("seafile.not_a_file").to_string())?;
        let (_, name) = spot.split_parent().ok_or_else(|| t!("seafile.not_a_file").to_string())?;
        let repo = self.resolve_repo(&spot.lib)?;
        let url = self.fetch_download_link(&repo, &spot.inner)?;
        self.download_from_url(&repo, &spot.inner, &name, url, out, progress)
    }

    /// Downloads the file at `path` into `file`, using parallel range segments for large files
    /// when `segmented` is true and the server supports byte ranges.
    pub fn download_file(&self, path: &str, file: &std::fs::File, segmented: bool, progress: Progress) -> Result<()> {
        self.download_file_with(path, file, segmented, segmented::SEGMENT_MIN, segmented::Config::default_with(CANCELLED), progress)
    }

    pub(crate) fn download_file_with(
        &self,
        path: &str,
        file: &std::fs::File,
        segmented: bool,
        min_size: u64,
        cfg: segmented::Config,
        progress: Progress,
    ) -> Result<()> {
        if !segmented {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        let spot = Spot::of(path).ok_or_else(|| t!("seafile.not_a_file").to_string())?;
        let (parent_inner, name) = spot.split_parent().ok_or_else(|| t!("seafile.not_a_file").to_string())?;
        let repo = self.resolve_repo(&spot.lib)?;
        let url = self.fetch_download_link(&repo, &spot.inner)?;

        // G2: skip HEAD when a cached listing already shows this file is smaller than min_size.
        if let Some(listing) = self.lists.get(&repo.id, &parent_inner)
            && listing.items.iter().any(|it| !it.is_dir && it.name == name && it.size.is_some_and(|sz| sz < min_size))
        {
            let mut out = file;
            return self.download_from_url(&repo, &spot.inner, &name, url, &mut out, progress);
        }

        // Probe with HEAD (never send `Authorization` to `seafhttp/files/...`).
        let probe_size = match self.api.agent.head(&url).header("Accept-Encoding", "identity").call() {
            Ok(resp) if resp.status().as_u16() == 200 => {
                let no_ranges = resp
                    .headers()
                    .get("accept-ranges")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
                let len = resp
                    .headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok());
                if no_ranges { None } else { len.filter(|&sz| sz >= min_size) }
            }
            _ => None,
        };
        let Some(size) = probe_size else {
            let mut out = file;
            return self.download_from_url(&repo, &spot.inner, &name, url, &mut out, progress);
        };

        let link = Arc::new((
            Mutex::new(LinkState { generation: 0, url, refreshes: 0, in_flight: false, cancelled: false, fatal: None }),
            Condvar::new(),
        ));
        let pause_until = Arc::new(AtomicU64::new(0));
        let agent = self.api.agent.clone();
        let base_url = self.api.base_url().to_string();
        let auth_header = self.api.auth_header();
        let endpoint = format!("/api2/repos/{}/file/?p={}&reuse=1", encode_param(&repo.id), encode_path_param(&spot.inner));
        let repo_name = repo.display_name.clone();
        let dl_name = name.clone();
        let link_cb = Arc::clone(&link);
        let pause_cb = Arc::clone(&pause_until);

        let open_range: Arc<dyn Fn(u64, u64, Duration) -> segmented::RangeOpen + Send + Sync> = Arc::new(move |from, until, stall| {
            let (my_gen, cur_url) = {
                let st = link_cb.0.lock().unwrap_or_else(|e| e.into_inner());
                if st.cancelled {
                    return segmented::RangeOpen::Fatal(CANCELLED.into());
                }
                if let Some(err) = &st.fatal {
                    return segmented::RangeOpen::Fatal(err.clone());
                }
                (st.generation, st.url.clone())
            };
            // Never send `Authorization` header to `seafhttp/files/...` download links.
            let resp = agent
                .get(&cur_url)
                .header("Accept-Encoding", "identity")
                .header("Range", &format!("bytes={from}-{}", until - 1))
                .config()
                .timeout_recv_response(Some(stall.saturating_mul(3)))
                .timeout_per_read(Some(stall))
                .build()
                .call();
            match resp {
                Err(e) => segmented::RangeOpen::Retry { reason: safe_net_error(&e), wait: None },
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    match status {
                        206 => {
                            let cr = resp.headers().get("content-range").and_then(|v| v.to_str().ok());
                            if !segmented::content_range_matches_start(cr, from) {
                                return segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
                            }
                            segmented::RangeOpen::Stream(Box::new(resp.into_body().into_reader()))
                        }
                        200 => segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into()),
                        400 | 401 | 403 | 404 => {
                            // L3: never hold the mutex across blocking HTTP link refresh.
                            let mut st = link_cb.0.lock().unwrap_or_else(|e| e.into_inner());
                            if st.cancelled {
                                return segmented::RangeOpen::Fatal(CANCELLED.into());
                            }
                            if let Some(err) = &st.fatal {
                                return segmented::RangeOpen::Fatal(err.clone());
                            }
                            if st.generation != my_gen {
                                return segmented::RangeOpen::Retry {
                                    reason: format!("HTTP {status}"),
                                    wait: Some(Duration::ZERO),
                                };
                            }
                            if st.in_flight {
                                let deadline = std::time::Instant::now() + stall.max(Duration::from_millis(200));
                                while st.in_flight && !st.cancelled && st.fatal.is_none() && st.generation == my_gen {
                                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                                    if left.is_zero() {
                                        return segmented::RangeOpen::Retry {
                                            reason: format!("HTTP {status}"),
                                            wait: Some(Duration::from_millis(100)),
                                        };
                                    }
                                    let (guard, _) = link_cb.1.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner());
                                    st = guard;
                                }
                                if st.cancelled {
                                    return segmented::RangeOpen::Fatal(CANCELLED.into());
                                }
                                if let Some(err) = &st.fatal {
                                    return segmented::RangeOpen::Fatal(err.clone());
                                }
                                return segmented::RangeOpen::Retry {
                                    reason: format!("HTTP {status}"),
                                    wait: Some(Duration::ZERO),
                                };
                            }
                            if st.refreshes >= MAX_LINK_REFRESHES {
                                drop(st);
                                let fail = failure(&mut resp);
                                let err = match fail.status() {
                                    404 => tr!("seafile.name_is_no_longer_on", name = dl_name),
                                    _ => tr!("seafile.the_download_of_name_stopped", name = dl_name, text = fail.text()),
                                };
                                let mut st = link_cb.0.lock().unwrap_or_else(|e| e.into_inner());
                                st.fatal = Some(err.clone());
                                link_cb.1.notify_all();
                                return segmented::RangeOpen::Fatal(err);
                            }
                            st.in_flight = true;
                            drop(st);
                            let fresh = fetch_download_link_raw(&agent, &base_url, &auth_header, &endpoint, &repo_name, &dl_name, stall);
                            let mut st = link_cb.0.lock().unwrap_or_else(|e| e.into_inner());
                            st.in_flight = false;
                            let out = match fresh {
                                Ok(fresh_url) => {
                                    st.generation += 1;
                                    st.url = fresh_url;
                                    st.refreshes += 1;
                                    segmented::RangeOpen::Retry {
                                        reason: format!("HTTP {status}"),
                                        wait: Some(Duration::ZERO),
                                    }
                                }
                                Err(err) => {
                                    st.fatal = Some(err.clone());
                                    segmented::RangeOpen::Fatal(err)
                                }
                            };
                            link_cb.1.notify_all();
                            out
                        }
                        429 | 503 => {
                            let fail = failure(&mut resp);
                            let secs = fail.retry_after().unwrap_or(crate::api::PAUSE);
                            let until_ts = crate::cache::now().saturating_add(secs);
                            pause_cb.fetch_max(until_ts, Ordering::Relaxed);
                            let wait = fail.retry_after().map(|s| Duration::from_secs(s).min(Duration::from_secs(120)));
                            segmented::RangeOpen::Retry { reason: fail.text(), wait }
                        }
                        _ => {
                            let fail = failure(&mut resp);
                            if fail.transient() {
                                let wait = fail.retry_after().map(|s| Duration::from_secs(s).min(Duration::from_secs(120)));
                                segmented::RangeOpen::Retry { reason: fail.text(), wait }
                            } else {
                                segmented::RangeOpen::Fatal(tr!("seafile.the_download_of_name_stopped", name = dl_name, text = fail.text()))
                            }
                        }
                    }
                }
            }
        });

        let log_name = name.clone();
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |msg| {
            crate::api::log(&format!("Seafile {log_name}: {msg}"));
        });
        let res = segmented::download_file(
            file,
            size,
            cfg,
            open_range,
            |done| {
                let keep = progress(done);
                if !keep {
                    let mut st = link.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.cancelled = true;
                    link.1.notify_all();
                }
                keep
            },
            log,
        );
        {
            let mut st = link.0.lock().unwrap_or_else(|e| e.into_inner());
            st.cancelled = true;
            link.1.notify_all();
        }
        let until_ts = pause_until.load(Ordering::Relaxed);
        let now = crate::cache::now();
        if until_ts > now {
            self.api.note_pause(until_ts - now);
        }
        match res {
            Ok(()) => Ok(()),
            Err(e) if e == NO_RANGE_SENTINEL => {
                file.set_len(0).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let mut out = file;
                out.seek(SeekFrom::Start(0)).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let cur_url = link.0.lock().unwrap_or_else(|e| e.into_inner()).url.clone();
                self.download_from_url(&repo, &spot.inner, &name, cur_url, &mut out, progress)
            }
            Err(e) => Err(e),
        }
    }

    fn download_from_url(
        &self,
        repo: &crate::account::Library,
        inner: &str,
        name: &str,
        mut url: String,
        out: &mut dyn Write,
        progress: Progress,
    ) -> Result<()> {
        let mut done = 0u64;
        let mut total: Option<u64> = None;
        let mut refreshed_link = false;
        let mut no_progress_tries = 0u32;
        let mut delay = self.api.backoff;
        let mut buf = vec![0u8; 256 * 1024];

        loop {
            let prev_done = done;
            // Never send `Authorization` header to `seafhttp/files/...` download links.
            let mut req = self.api.agent.get(&url);
            if done > 0 {
                req = req.header("Range", &format!("bytes={done}-"));
            }
            let why = match req.call() {
                Err(e) => Fail::Network(e.to_string()),
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if status != 200 && status != 206 {
                        failure(&mut resp)
                    } else {
                        let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
                        if total.is_none() {
                            total = if status == 206 {
                                header("content-range").and_then(|h| parse_content_range_total(&h)).or_else(|| {
                                    header("content-length").and_then(|l| l.parse::<u64>().ok()).map(|rem| done + rem)
                                })
                            } else {
                                header("content-length").and_then(|l| l.parse().ok())
                            };
                        }
                        // If a server ignored Range and sent 200 from byte 0, skip already written bytes.
                        let mut skip = if status == 200 { done } else { 0 };
                        let mut body = resp.body_mut().as_reader();
                        let ended = loop {
                            if total.is_some_and(|t| done >= t) {
                                break None;
                            }
                            match body.read(&mut buf) {
                                Ok(0) => {
                                    break if total.is_none() && skip == 0 {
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
                                        if !progress(done) {
                                            return Err(CANCELLED.into());
                                        }
                                        continue;
                                    }
                                    out.write_all(chunk).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                                    done += chunk.len() as u64;
                                    if !progress(done) {
                                        return Err(CANCELLED.into());
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                                Err(e) => break Some(Fail::Network(e.to_string())),
                            }
                        };
                        match ended {
                            None => return Ok(()),
                            Some(f) => f,
                        }
                    }
                }
            };

            if done > prev_done {
                no_progress_tries = 0;
                delay = self.api.backoff;
            }
            if why.busy() {
                self.api.note_pause(why.retry_after().unwrap_or(crate::api::PAUSE));
            }
            // If a download link expired mid-transfer, fetch a fresh reuse=1 link once and resume.
            if done > 0 && !refreshed_link && matches!(why.status(), 400 | 401 | 403 | 404) {
                refreshed_link = true;
                url = self.fetch_download_link(repo, inner)?;
                continue;
            }
            if why.transient() && no_progress_tries + 1 < self.api.attempts {
                no_progress_tries += 1;
                let wait = match why.retry_after() {
                    Some(s) => Duration::from_secs(s).min(Duration::from_secs(120)),
                    None => delay,
                };
                crate::api::log(&format!("Seafile download de {name} parou em {done} bytes: {} — retomando", why.text()));
                std::thread::sleep(wait);
                delay = (delay * 2).min(Duration::from_secs(32));
                continue;
            }
            return Err(match why.status() {
                404 => tr!("seafile.name_is_no_longer_on", name),
                _ => tr!("seafile.the_download_of_name_stopped", name, text = why.text()),
            });
        }
    }

    /// Sends one multipart upload part (single-part or chunked), retrying on transient errors.
    /// `Authorization: Token` is attached ONLY when `same_origin` is true.
    fn send_part(
        &self,
        post_url: &str,
        same_origin: bool,
        parent_dir: &str,
        filename: &str,
        content_range: Option<&str>,
        mut next_chunk: impl FnMut() -> Result<Vec<u8>>,
    ) -> Result<()> {
        let auth = same_origin.then(|| self.api.auth_header());
        let mut delay = self.api.backoff;
        let max_tries = self.api.attempts.max(1);
        for attempt in 0..max_tries {
            let chunk = next_chunk()?;
            let boundary = next_boundary();
            let payload = build_multipart(&boundary, parent_dir, filename, &chunk);
            drop(chunk);
            let mut req = self
                .api
                .agent
                .post(post_url)
                .header("Accept", "application/json")
                .header("Content-Type", &format!("multipart/form-data; boundary={boundary}"));
            if let Some(a) = &auth {
                req = req.header("Authorization", a);
            }
            if let Some(cr) = content_range {
                req = req.header("Content-Range", cr);
            }
            let why = match req.send(&payload) {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if (200..300).contains(&status) {
                        return Ok(());
                    }
                    failure(&mut resp)
                }
                Err(e) => Fail::Network(e.to_string()),
            };
            if why.busy() {
                self.api.note_pause(why.retry_after().unwrap_or(crate::api::PAUSE));
            }
            if why.transient() && attempt + 1 < max_tries {
                let wait = match why.retry_after() {
                    Some(s) => Duration::from_secs(s).min(Duration::from_secs(120)),
                    None => delay,
                };
                std::thread::sleep(wait);
                delay = (delay * 2).min(Duration::from_secs(32));
                continue;
            }
            return Err(tr!("seafile.the_upload_of_name_stopped", name = filename, text = why.text()));
        }
        unreachable!("max_tries >= 1")
    }

    /// Uploads a stream of exact `len` bytes to `path`. Never buffers more than `chunk_size` in RAM
    /// and refuses short reads so truncated files are never silently committed or reported `Ok`.
    pub fn upload(&self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        let spot = Spot::of(path).ok_or_else(|| t!("seafile.only_inside_a_library").to_string())?;
        let (parent_dir, name) = spot.split_parent().ok_or_else(|| t!("seafile.only_inside_a_library").to_string())?;
        check_name(&name)?;
        let repo = self.resolve_repo(&spot.lib)?;
        Self::ensure_writable(&repo)?;
        let (post_url, same_origin) = self.fetch_upload_link(&repo, &parent_dir)?;

        if len <= self.chunk_size {
            let want = len as usize;
            let mut buf = vec![0u8; want];
            let got = openexplorer_cloud::fill(src, &mut buf).map_err(|e| tr!("common.couldnt_read_the_file_error", error = e))?;
            if got != want {
                return Err(tr!("seafile.the_upload_of_name_stopped", name, text = t!("common.the_connection_ended_early")));
            }
            if !progress(0) {
                return Err(CANCELLED.into());
            }
            self.send_part(&post_url, same_origin, &parent_dir, &name, None, || Ok(buf.clone()))?;
            if !progress(len) {
                return Err(CANCELLED.into());
            }
        } else {
            let chunk_cap = self.chunk_size as usize;
            let mut buf = vec![0u8; chunk_cap];
            let mut offset = 0u64;
            while offset < len {
                if !progress(offset) {
                    return Err(CANCELLED.into());
                }
                let want = ((len - offset).min(self.chunk_size)) as usize;
                let got = openexplorer_cloud::fill(src, &mut buf[..want]).map_err(|e| tr!("common.couldnt_read_the_file_error", error = e))?;
                if got != want {
                    return Err(tr!("seafile.the_upload_of_name_stopped", name, text = t!("common.the_connection_ended_early")));
                }
                let end = offset + want as u64 - 1;
                let cr = format!("bytes {offset}-{end}/{len}");
                let slice = &buf[..want];
                self.send_part(&post_url, same_origin, &parent_dir, &name, Some(&cr), || Ok(slice.to_vec()))?;
                offset += want as u64;
                if !progress(offset) {
                    return Err(CANCELLED.into());
                }
            }
        }

        self.changed(&repo.id, &parent_dir, None);
        Ok(())
    }

    /// Uploads a local file from disk, reading each chunk directly from disk so retries re-read
    /// from disk and large files never sit in memory.
    pub fn upload_file(&self, path: &str, local: &Path, progress: Progress) -> Result<()> {
        let spot = Spot::of(path).ok_or_else(|| t!("seafile.only_inside_a_library").to_string())?;
        let (parent_dir, name) = spot.split_parent().ok_or_else(|| t!("seafile.only_inside_a_library").to_string())?;
        check_name(&name)?;
        let repo = self.resolve_repo(&spot.lib)?;
        Self::ensure_writable(&repo)?;

        let mut file = std::fs::File::open(local).map_err(|e| tr!("common.couldnt_open_local_error", local = local.display(), error = e))?;
        let len = file.metadata().map_err(|e| tr!("common.couldnt_read_local_error", local = local.display(), error = e))?.len();
        let (post_url, same_origin) = self.fetch_upload_link(&repo, &parent_dir)?;

        let read_exact_at = |f: &mut std::fs::File, offset: u64, want: usize| -> Result<Vec<u8>> {
            f.seek(SeekFrom::Start(offset)).map_err(|e| tr!("common.couldnt_read_local_error", local = local.display(), error = e))?;
            let mut buf = vec![0u8; want];
            let got = openexplorer_cloud::fill(f, &mut buf).map_err(|e| tr!("common.couldnt_read_local_error", local = local.display(), error = e))?;
            if got != want {
                return Err(tr!("common.couldnt_read_local_error", local = local.display(), error = t!("common.the_connection_ended_early")));
            }
            Ok(buf)
        };

        if len <= self.chunk_size {
            if !progress(0) {
                return Err(CANCELLED.into());
            }
            self.send_part(&post_url, same_origin, &parent_dir, &name, None, || read_exact_at(&mut file, 0, len as usize))?;
            if !progress(len) {
                return Err(CANCELLED.into());
            }
        } else {
            let mut offset = 0u64;
            while offset < len {
                if !progress(offset) {
                    return Err(CANCELLED.into());
                }
                let want = ((len - offset).min(self.chunk_size)) as usize;
                let end = offset + want as u64 - 1;
                let cr = format!("bytes {offset}-{end}/{len}");
                self.send_part(&post_url, same_origin, &parent_dir, &name, Some(&cr), || read_exact_at(&mut file, offset, want))?;
                offset += want as u64;
                if !progress(offset) {
                    return Err(CANCELLED.into());
                }
            }
        }

        self.changed(&repo.id, &parent_dir, None);
        Ok(())
    }
}
