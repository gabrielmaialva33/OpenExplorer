//! Downloading a file by name; a connection that drops midway is picked up where it stopped with
//! a `Range` request by the version's id (`X-Bz-File-Id` of the first answer), so a file replaced
//! meanwhile can't splice two versions. The bytes are checked against the SHA-1 B2 keeps (small
//! files; a large file has none, unless its upload noted `large_file_sha1`).

use std::io::{Read, Write};
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use sha1::Digest;

use crate::account::{Account, Spot, StreamId};
use crate::api::{Fail, V, encode, failure, hex};
use crate::{CANCELLED, Progress, Result};

impl Account {
    /// The file at `path` into `out`.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("b2.thats_a_bucket_not_a").into()),
        };
        let name = s.parent().1.to_string();
        let mut done = 0u64;
        let mut file_id: Option<String> = None;
        let mut total: Option<u64> = None;
        let mut expected: Option<String> = None;
        let mut hasher = sha1::Sha1::new();
        let mut renewed = 0;
        let mut tries = 0;
        let mut delay = self.api.backoff;
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let auth = self.api.auth()?;
            let url = match &file_id {
                Some(id) => format!("{}/{V}/b2_download_file_by_id?fileId={}", auth.download_url, encode(id)),
                None => format!("{}/file/{}/{}", auth.download_url, encode(&s.bucket), encode(&s.key)),
            };
            let mut req = self.api.agent.get(&url).header("Authorization", &auth.token);
            if done > 0 {
                req = req.header("Range", &format!("bytes={done}-"));
            }
            if let Some(m) = &self.api.test_mode {
                req = req.header("X-Bz-Test-Mode", m);
            }
            let why = match req.call() {
                Err(e) => Fail::Network(e.to_string()),
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if status != 200 && status != 206 {
                        failure(&mut resp)
                    } else {
                        let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
                        if file_id.is_none() {
                            file_id = header("X-Bz-File-Id");
                            total = header("Content-Length").and_then(|l| l.parse().ok());
                            let sha1 = header("X-Bz-Content-Sha1").filter(|s| s != "none").or_else(|| header("X-Bz-Info-large_file_sha1"));
                            expected = sha1.map(|s| s.trim_start_matches("unverified:").to_ascii_lowercase());
                        }
                        // A server that ignored the range sends the file from its start.
                        let mut skip = if status == 200 { done } else { 0 };
                        let mut body = resp.body_mut().as_reader();
                        let ended = loop {
                            if total.is_some_and(|t| done >= t) {
                                break None;
                            }
                            match body.read(&mut buf) {
                                Ok(0) => break if total.is_none() { None } else { Some(Fail::Network(t!("common.the_connection_ended_early").into())) },
                                Ok(n) => {
                                    let cut = (skip.min(n as u64)) as usize;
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
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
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
            if why.expired() && renewed < 2 {
                renewed += 1;
                self.api.renew(auth.generation)?;
                continue;
            }
            if why.transient() && tries + 1 < self.api.attempts {
                tries += 1;
                crate::api::log(&format!("B2 download de {name} parou em {done} bytes: {} — retomando", why.text()));
                std::thread::sleep(match &why {
                    Fail::Status { retry_after: Some(s), .. } => Duration::from_secs(*s).min(Duration::from_secs(120)),
                    _ => delay,
                });
                delay = (delay * 2).min(Duration::from_secs(32));
                continue;
            }
            return Err(match why.status() {
                404 => tr!("b2.name_is_no_longer_on", name),
                _ => tr!("b2.the_download_of_name_stopped", name, text = why.text()),
            });
        }
        if let Some(want) = expected
            && hex(&hasher.finalize()) != want
        {
            return Err(tr!("b2.name_arrived_corrupted_its_sha", name));
        }
        Ok(())
    }

    /// Reads bytes `[start, end)` of `path`, pinned to `X-Bz-File-Id` for `session` and renewing
    /// an expired token once on 401. Stops with [`CANCELLED`] when `keep_going` turns false.
    pub fn read_range(&self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("b2.thats_a_bucket_not_a").into()),
        };
        let key = format!("{}/{}", s.bucket, s.key);
        let name = s.parent().1.to_string();
        for renewed in [false, true] {
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let cached = self.stream_ids.lock().unwrap_or_else(|e| e.into_inner()).get(&key).filter(|c| c.session == session).cloned();
            let (file_id, known_total) = match cached {
                Some(c) => (Some(c.id), c.total),
                None => (None, None),
            };
            let end = known_total.map_or(end, |t| end.min(t));
            if start >= end {
                return Ok(Vec::new());
            }
            let want = usize::try_from(end - start).map_err(|_| tr!("b2.the_download_of_name_stopped", name, text = "range too large"))?;
            let auth = self.api.auth()?;
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let url = match &file_id {
                Some(id) => format!("{}/{V}/b2_download_file_by_id?fileId={}", auth.download_url, encode(id)),
                None => format!("{}/file/{}/{}", auth.download_url, encode(&s.bucket), encode(&s.key)),
            };
            let mut req = self
                .api
                .agent
                .get(&url)
                .header("Authorization", &auth.token)
                .header("Accept-Encoding", "identity")
                .header("Range", &format!("bytes={start}-{}", end - 1));
            if let Some(m) = &self.api.test_mode {
                req = req.header("X-Bz-Test-Mode", m);
            }
            let mut resp = match req.call() {
                Ok(r) => r,
                Err(e) => return Err(tr!("b2.the_download_of_name_stopped", name, text = Fail::Network(e.to_string()).text())),
            };
            let status = resp.status().as_u16();
            if status == 206 || (status == 200 && start == 0 && resp.headers().get("Content-Length").and_then(|v| v.to_str().ok()).and_then(|l| l.parse::<u64>().ok()).is_some_and(|l| l <= end)) {
                let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
                let total = known_total.or_else(|| {
                    header("Content-Range")
                        .and_then(|cr| cr.rsplit('/').next()?.parse::<u64>().ok())
                        .or_else(|| if status == 200 { header("Content-Length").and_then(|l| l.parse().ok()) } else { None })
                });
                if file_id.is_none()
                    && let Some(id) = header("X-Bz-File-Id")
                {
                    let mut map = self.stream_ids.lock().unwrap_or_else(|e| e.into_inner());
                    if map.len() >= 8 {
                        map.retain(|_, v| v.session == session);
                    }
                    map.insert(key.clone(), StreamId { session, id, total });
                }
                let expected = total.map_or(want, |t| t.saturating_sub(start).min(want as u64) as usize);
                if expected == 0 {
                    return Ok(Vec::new());
                }
                return read_exact_range(resp.into_body().into_reader(), expected, &name, keep_going);
            }
            if status == 200 {
                return Err(tr!("b2.the_download_of_name_stopped", name, text = "HTTP 200"));
            }
            if status == 416 && known_total.is_some_and(|t| start >= t) {
                return Ok(Vec::new());
            }
            let why = failure(&mut resp);
            if why.expired() && !renewed {
                self.api.renew(auth.generation)?;
                continue;
            }
            if why.status() == 404 {
                self.stream_ids.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                return Err(tr!("b2.name_is_no_longer_on", name));
            }
            return Err(tr!("b2.the_download_of_name_stopped", name, text = why.text()));
        }
        Err(tr!("b2.the_download_of_name_stopped", name, text = t!("b2.the_b2_authorization_expired_and")))
    }
}

/// Reads `want` bytes from `body` in chunks, stopping with [`CANCELLED`] when `keep_going` turns false.
fn read_exact_range(mut body: impl Read, want: usize, name: &str, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(want.min(64 << 10));
    let mut buf = [0u8; 64 << 10];
    while out.len() < want {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        let take = buf.len().min(want - out.len());
        match body.read(&mut buf[..take]) {
            Ok(0) => return Err(tr!("b2.the_download_of_name_stopped", name, text = t!("common.the_connection_ended_early"))),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(tr!("b2.the_download_of_name_stopped", name, text = e.to_string())),
        }
    }
    Ok(out)
}
