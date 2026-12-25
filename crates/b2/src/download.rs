//! Downloading a file by name; a connection that drops midway is picked up where it stopped with
//! a `Range` request by the version's id (`X-Bz-File-Id` of the first answer), so a file replaced
//! meanwhile can't splice two versions. The bytes are checked against the SHA-1 B2 keeps (small
//! files; a large file has none, unless its upload noted `large_file_sha1`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use openexplorer_cloud::segmented::{self, RangeOpen};
use openexplorer_i18n::{t, tr};
use sha1::Digest;

use crate::account::{Account, Spot, StreamId};
use crate::api::{Auth, Fail, V, encode, failure, hex};
use crate::{CANCELLED, Progress, Result};

const NO_RANGE_SENTINEL: &str = "\x00oe-b2-no-range";

struct RenewState {
    auth: Arc<Auth>,
    pending_seen: Option<u64>,
    renewed: usize,
    fatal: Option<String>,
    done: bool,
    cancelled: bool,
}

enum HeadOutcome {
    Info { auth: Arc<Auth>, file_id: String, size: u64, expected: Option<String> },
    Fallback,
}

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

    /// Writes the file at `path` into `file` (opened read+write for SHA-1 verification), fetching
    /// files of at least [`segmented::SEGMENT_MIN`] bytes in parallel segments when `segmented` is
    /// true. Falls back to [`Account::download`] when `segmented` is false, smaller, or `HEAD`
    /// lacks the file id or length.
    pub fn download_file(&self, path: &str, file: &File, segmented: bool, progress: Progress) -> Result<()> {
        self.download_file_with(path, file, segmented, segmented::SEGMENT_MIN, segmented::Config::default_with(CANCELLED), progress)
    }

    pub(crate) fn download_file_with(&self, path: &str, file: &File, segmented: bool, min_size: u64, cfg: segmented::Config, progress: Progress) -> Result<()> {
        let s = match Spot::of(path) {
            Some(s) if !s.key.is_empty() => s,
            _ => return Err(t!("b2.thats_a_bucket_not_a").into()),
        };
        if !segmented {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        // G1: skip HEAD when a cached listing already shows this file is smaller than min_size.
        let (parent_spot, leaf_name) = s.parent();
        if let Some(listing) = self.lists.get(&parent_spot.bucket, &parent_spot.prefix())
            && listing.items.iter().any(|it| !it.is_dir && it.name == leaf_name && it.size.is_some_and(|sz| sz < min_size))
        {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        let name = leaf_name.to_string();
        let (auth, file_id, size, expected) = match self.head_file(&s, &name)? {
            HeadOutcome::Info { auth, file_id, size, expected } => (auth, file_id, size, expected),
            HeadOutcome::Fallback => {
                let mut out = file;
                return self.download(path, &mut out, progress);
            }
        };
        if size < min_size {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        let renew_state = Arc::new((
            Mutex::new(RenewState { auth, pending_seen: None, renewed: 0, fatal: None, done: false, cancelled: false }),
            Condvar::new(),
        ));
        let open_range: Arc<dyn Fn(u64, u64, Duration) -> RangeOpen + Send + Sync> = {
            let ctx = Arc::new(RangeCtx {
                agent: self.api.agent.clone(),
                test_mode: self.api.test_mode.clone(),
                renew: Arc::clone(&renew_state),
                file_id,
                name: name.clone(),
                size,
            });
            Arc::new(move |from, until, stall| open_b2_range(&ctx, from, until, stall))
        };
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(crate::api::log);
        let renew_for_thread = Arc::clone(&renew_state);
        let name_for_thread = name.clone();
        let res = std::thread::scope(|scope| {
            // Single-flight renewer off the coordinator progress/cancel loop.
            scope.spawn(move || loop {
                let seen = {
                    let mut st = renew_for_thread.0.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if st.done || st.cancelled {
                            return;
                        }
                        if let Some(seen) = st.pending_seen {
                            if st.auth.generation > seen {
                                st.pending_seen = None;
                                renew_for_thread.1.notify_all();
                                continue;
                            }
                            break seen;
                        }
                        st = renew_for_thread.1.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                };
                if let Some(cur) = self.api.known_auth()
                    && cur.generation > seen
                {
                    let mut st = renew_for_thread.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.auth = cur;
                    st.pending_seen = None;
                    renew_for_thread.1.notify_all();
                    continue;
                }
                let out = self.api.renew(seen).map_err(|f| f.text());
                let mut st = renew_for_thread.0.lock().unwrap_or_else(|e| e.into_inner());
                st.pending_seen = None;
                match out {
                    Ok(next) => {
                        st.auth = next;
                        st.renewed += 1;
                    }
                    Err(err) => {
                        st.fatal = Some(tr!("b2.the_download_of_name_stopped", name = &name_for_thread, text = err));
                    }
                }
                renew_for_thread.1.notify_all();
            });
            let mut cancelled = false;
            let res = segmented::download_file(
                file,
                size,
                cfg,
                open_range,
                |bytes| {
                    if !cancelled && !progress(bytes) {
                        cancelled = true;
                        let mut st = renew_state.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.cancelled = true;
                        renew_state.1.notify_all();
                    }
                    !cancelled
                },
                log,
            );
            {
                let mut st = renew_state.0.lock().unwrap_or_else(|e| e.into_inner());
                st.done = true;
                renew_state.1.notify_all();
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
            Err(e) => return Err(e),
        }
        if let Some(want) = expected {
            let mut hasher = sha1::Sha1::new();
            segmented::read_file_chunks(file, |chunk| {
                hasher.update(chunk);
                if !progress(size) {
                    return Err(CANCELLED.into());
                }
                Ok(())
            })?;
            if hex(&hasher.finalize()) != want {
                return Err(tr!("b2.name_arrived_corrupted_its_sha", name));
            }
        }
        Ok(())
    }

    fn head_file(&self, s: &Spot, name: &str) -> Result<HeadOutcome> {
        let mut renewed = false;
        loop {
            let Ok(auth) = self.api.auth() else {
                return Ok(HeadOutcome::Fallback);
            };
            let url = format!("{}/file/{}/{}", auth.download_url, encode(&s.bucket), encode(&s.key));
            let mut req = self.api.agent.head(&url).header("Authorization", &auth.token);
            if let Some(m) = &self.api.test_mode {
                req = req.header("X-Bz-Test-Mode", m);
            }
            let Ok(resp) = req.call() else {
                return Ok(HeadOutcome::Fallback);
            };
            let status = resp.status().as_u16();
            // HEAD responses carry no body, so check 401 directly instead of parsing a JSON code.
            if status == 401 && !renewed {
                renewed = true;
                self.api.renew(auth.generation)?;
                continue;
            }
            if status == 404 {
                return Err(tr!("b2.name_is_no_longer_on", name));
            }
            if status != 200 {
                return Ok(HeadOutcome::Fallback);
            }
            let header = |k: &str| resp.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
            let Some(file_id) = header("X-Bz-File-Id").filter(|id| !id.is_empty()) else {
                return Ok(HeadOutcome::Fallback);
            };
            let Some(size) = header("Content-Length").and_then(|l| l.parse::<u64>().ok()) else {
                return Ok(HeadOutcome::Fallback);
            };
            let sha1 = header("X-Bz-Content-Sha1")
                .filter(|v| v != "none" && !v.is_empty())
                .or_else(|| header("X-Bz-Info-large_file_sha1").filter(|v| !v.is_empty()));
            let expected = sha1.map(|v| v.trim_start_matches("unverified:").to_ascii_lowercase());
            return Ok(HeadOutcome::Info { auth, file_id, size, expected });
        }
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

struct RangeCtx {
    agent: ureq::Agent,
    test_mode: Option<String>,
    renew: Arc<(Mutex<RenewState>, Condvar)>,
    file_id: String,
    name: String,
    size: u64,
}

fn open_b2_range(ctx: &RangeCtx, from: u64, until: u64, stall: Duration) -> RangeOpen {
    let auth = ctx.renew.0.lock().unwrap_or_else(|e| e.into_inner()).auth.clone();
    let seen_gen = auth.generation;
    let url = format!("{}/{V}/b2_download_file_by_id?fileId={}", auth.download_url, encode(&ctx.file_id));
    let mut req = ctx
        .agent
        .get(&url)
        .header("Authorization", &auth.token)
        .header("Accept-Encoding", "identity")
        .header("Range", &format!("bytes={from}-{}", until - 1))
        .config()
        .timeout_recv_response(Some(stall * 3))
        .timeout_per_read(Some(stall))
        .build();
    if let Some(m) = &ctx.test_mode {
        req = req.header("X-Bz-Test-Mode", m);
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(e) => {
            let why = Fail::Network(e.to_string());
            return RangeOpen::Retry { reason: tr!("b2.the_download_of_name_stopped", name = &ctx.name, text = why.text()), wait: None };
        }
    };
    let status = resp.status().as_u16();
    if status == 206 {
        let cr = resp.headers().get("content-range").and_then(|v| v.to_str().ok());
        if !segmented::content_range_matches_start(cr, from) {
            return RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
        }
        return RangeOpen::Stream(Box::new(resp.into_body().into_reader()));
    }
    if status == 200 {
        if from == 0 && until == ctx.size {
            return RangeOpen::Stream(Box::new(resp.into_body().into_reader()));
        }
        return RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
    }
    let why = failure(&mut resp);
    if why.expired() {
        let mut st = ctx.renew.0.lock().unwrap_or_else(|e| e.into_inner());
        if st.cancelled {
            return RangeOpen::Fatal(CANCELLED.into());
        }
        if let Some(err) = &st.fatal {
            return RangeOpen::Fatal(err.clone());
        }
        if st.auth.generation > seen_gen {
            return RangeOpen::Retry { reason: why.text(), wait: Some(Duration::ZERO) };
        }
        if st.renewed >= 2 {
            let err = tr!("b2.the_download_of_name_stopped", name = &ctx.name, text = t!("b2.the_b2_authorization_expired_and"));
            st.fatal = Some(err.clone());
            ctx.renew.1.notify_all();
            return RangeOpen::Fatal(err);
        }
        if st.pending_seen.is_none() {
            st.pending_seen = Some(seen_gen);
            ctx.renew.1.notify_all();
        }
        let deadline = Instant::now() + stall.saturating_mul(2).max(Duration::from_millis(500));
        loop {
            if st.cancelled {
                return RangeOpen::Fatal(CANCELLED.into());
            }
            if let Some(err) = &st.fatal {
                return RangeOpen::Fatal(err.clone());
            }
            if st.auth.generation > seen_gen || st.done {
                return RangeOpen::Retry { reason: why.text(), wait: Some(Duration::ZERO) };
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return RangeOpen::Retry { reason: why.text(), wait: Some(Duration::from_millis(100)) };
            }
            let (guard, _) = ctx.renew.1.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner());
            st = guard;
        }
    }
    if why.status() == 404 {
        return RangeOpen::Fatal(tr!("b2.name_is_no_longer_on", name = &ctx.name));
    }
    if why.transient() {
        let wait = why.retry_after().map(|s| Duration::from_secs(s.min(120)));
        return RangeOpen::Retry { reason: tr!("b2.the_download_of_name_stopped", name = &ctx.name, text = why.text()), wait };
    }
    RangeOpen::Fatal(tr!("b2.the_download_of_name_stopped", name = &ctx.name, text = why.text()))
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

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::path::PathBuf;
    use std::sync::atomic::Ordering;
    use std::time::Instant;

    use openexplorer_cloud::segmented::{Config, Split};

    use super::*;
    use crate::mock::Mock;

    fn temp_file(tag: &str) -> (PathBuf, File) {
        let path = std::env::temp_dir().join(format!("oe-b2-seg-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        (path, file)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
    }

    fn fast_cfg(pieces: usize) -> Config {
        Config {
            pieces,
            split: Split { ask: 0.02, after: 0.02, min: 16 * 1024, stall: Duration::from_millis(150) },
            retries: 3,
            cancelled: CANCELLED,
        }
    }

    #[test]
    fn segmented_download_matches_sha1() {
        let mock = Mock::start();
        let data = pattern(1024 * 1024 + 137);
        mock.lock().add("bkt_fotos", "big.bin", &data);
        let account = mock.account();
        let (path, file) = temp_file("ok");
        let mut last = 0u64;
        account
            .download_file_with("/fotos/big.bin", &file, true, 0, fast_cfg(4), &mut |n| {
                last = n;
                true
            })
            .unwrap();
        assert_eq!(last, data.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert!(mock.calls("b2_download_file_by_id") >= 4);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_rejects_corrupt_sha1() {
        let mock = Mock::start();
        let data = pattern(512 * 1024);
        let id = mock.lock().add("bkt_fotos", "bad.bin", &data);
        mock.lock().versions.iter_mut().find(|v| v.id == id).unwrap().sha1 = "0".repeat(40);
        let account = mock.account();
        let (path, file) = temp_file("corrupt");
        let err = account.download_file_with("/fotos/bad.bin", &file, true, 0, fast_cfg(4), &mut |_| true).unwrap_err();
        assert_eq!(err, tr!("b2.name_arrived_corrupted_its_sha", name = "bad.bin"));
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_renews_expired_token_mid_segment() {
        let mock = Mock::start();
        let data = pattern(1024 * 1024);
        mock.lock().add("bkt_fotos", "renew.bin", &data);
        mock.faults.expire_range.store(1, Ordering::SeqCst);
        let account = mock.account();
        let (path, file) = temp_file("renew");
        account.download_file_with("/fotos/renew.bin", &file, true, 0, fast_cfg(4), &mut |_| true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        assert_eq!(mock.calls("b2_authorize_account"), 2);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_recovers_from_stalled_segment() {
        let mock = Mock::start();
        let data = pattern(1024 * 1024);
        mock.lock().add("bkt_fotos", "stall.bin", &data);
        mock.faults.stall_first_range_ms.store(3000, Ordering::SeqCst);
        let account = mock.account();
        let (path, file) = temp_file("stall");
        let started = Instant::now();
        account.download_file_with("/fotos/stall.bin", &file, true, 0, fast_cfg(4), &mut |_| true).unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(2), "expected stall recovery promptly, took {elapsed:?}");
        assert_eq!(std::fs::read(&path).unwrap(), data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn cached_small_file_skips_head_request() {
        let mock = Mock::start();
        let data = pattern(32 * 1024);
        mock.lock().add("bkt_fotos", "small.bin", &data);
        let account = mock.account();
        // Warm the listing cache.
        let _ = account.list("/fotos").unwrap();
        let before = mock.lock().requests;
        let (path, file) = temp_file("cached-small");
        account
            .download_file_with("/fotos/small.bin", &file, true, 64 * 1024, fast_cfg(4), &mut |_| true)
            .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        // Only the single GET should have been sent (no HEAD probe).
        assert_eq!(mock.lock().requests - before, 1, "expected 1 GET without HEAD");
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_cancel_returns_cancelled() {
        let mock = Mock::start();
        let data = pattern(1024 * 1024);
        mock.lock().add("bkt_fotos", "cancel.bin", &data);
        mock.faults.stall_first_range_ms.store(3000, Ordering::SeqCst);
        let account = mock.account();
        let (path, file) = temp_file("cancel");
        let started = Instant::now();
        let err = account.download_file_with("/fotos/cancel.bin", &file, true, 0, fast_cfg(4), &mut |_| false).unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(started.elapsed() < Duration::from_secs(2), "cancel took too long: {:?}", started.elapsed());
        drop(file);
        let _ = std::fs::remove_file(path);
    }
}
