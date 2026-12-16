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
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use url::Url;

use crate::account::{Account, Spot, check_name};
use crate::api::{Fail, encode_param, encode_path_param, failure};
use crate::{CANCELLED, Progress, Result};

/// Default chunk size for sequential `Content-Range` uploads (16 MiB).
pub const CHUNK_SIZE: u64 = 16 * 1024 * 1024;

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
        let mut url = self.fetch_download_link(&repo, &spot.inner)?;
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
                url = self.fetch_download_link(&repo, &spot.inner)?;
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
