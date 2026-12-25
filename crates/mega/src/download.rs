//! Downloading a file: MEGA hands out a URL (`g`) to the encrypted bytes, decrypted here with
//! AES-CTR as they arrive and checked against the file's MAC at the end. A connection that drops
//! midway is picked up from where it stopped.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use openexplorer_cloud::segmented;
use openexplorer_i18n::{t, tr};
use serde_json::{Value, json};

use crate::account::{Account, StreamTarget};
use crate::crypto::{Ctr, Mac, split_file_key};
use crate::nodes::{Kind, Node};
use crate::{CANCELLED, Result};

/// Called with the bytes so far; `false` stops the transfer with [`CANCELLED`].
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;

/// How many times a dropped connection is picked up again.
const RESUMES: u32 = 3;
/// How many times a segmented download refreshes an expired `g` URL.
const MAX_URL_REFRESHES: u32 = 2;
/// Internal sentinel returned when a range URL answers with the wrong `Content-Length`.
const RANGE_LENGTH_MISMATCH: &str = "__mega_range_length_mismatch__";

struct CtrReader<R> {
    inner: R,
    ctr: Ctr,
}

impl<R: Read> Read for CtrReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 {
            self.ctr.apply(&mut buf[..n]);
        }
        Ok(n)
    }
}

struct UrlState {
    generation: u64,
    url: String,
    refreshes: u32,
    in_flight: bool,
    cancelled: bool,
    fatal: Option<String>,
}

fn retry_after(resp: &ureq::http::Response<ureq::Body>) -> Option<Duration> {
    resp.headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

fn fetch_download_target(api: &crate::api::Api, handle: &str, fallback_size: u64) -> Result<(String, u64)> {
    let answer = api.run(json!({"a": "g", "g": 1, "ssl": 2, "n": handle}))?;
    if let Some(code) = answer.get("e").and_then(Value::as_i64).filter(|c| *c < 0) {
        return Err(crate::api::error_text(code));
    }
    let url = answer.get("g").and_then(Value::as_str).ok_or(t!("mega.mega_didnt_give_the_files"))?.to_string();
    let size = answer.get("s").and_then(Value::as_u64).unwrap_or(fallback_size);
    Ok((url, size))
}

impl Account {
    /// The file at `path` into `out`.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let n = self.node(path)?;
        self.download_node(&n, out, progress)
    }

    /// Writes the file at `path` into `file` (opened read+write for MAC verification), using
    /// parallel decrypted segments when `segmented` is true and the file is at least
    /// [`segmented::SEGMENT_MIN`] bytes.
    pub fn download_file(&self, path: &str, file: &File, segmented: bool, progress: Progress) -> Result<()> {
        let n = self.node(path)?;
        let cfg = segmented::Config { pieces: 4, ..segmented::Config::default_with(CANCELLED) };
        self.download_node_file_with(&n, file, segmented, segmented::SEGMENT_MIN, cfg, progress)
    }

    pub(crate) fn download_node_file_with(&self, n: &Node, file: &File, segmented: bool, min_size: u64, cfg: segmented::Config, progress: Progress) -> Result<()> {
        if n.kind != Kind::File || n.key.len() < 32 {
            return Err(tr!("mega.name_is_a_folder_not", name = n.name));
        }
        if !segmented || n.size < min_size {
            let mut out = file;
            return self.download_node(n, &mut out, progress);
        }
        let (url, size) = fetch_download_target(&self.api, &n.handle, n.size)?;
        if size < min_size {
            let mut out = file;
            return self.download_from_url(n, url, size, &mut out, progress);
        }
        let (key, nonce, mac) = split_file_key(&n.key);
        let state = Arc::new((
            Mutex::new(UrlState { generation: 0, url, refreshes: 0, in_flight: false, cancelled: false, fatal: None }),
            Condvar::new(),
        ));
        let refresh_api = crate::api::Api::new(self.api.base());
        refresh_api.set_sid(self.api.sid());
        let refresh_api = Arc::new(refresh_api);
        let agent = crate::api::transfers();
        let name = Arc::new(n.name.clone());
        let handle = Arc::new(n.handle.to_string());
        let open_range: Arc<dyn Fn(u64, u64, Duration) -> segmented::RangeOpen + Send + Sync> = {
            let state = Arc::clone(&state);
            let refresh_api = Arc::clone(&refresh_api);
            let name = Arc::clone(&name);
            let handle = Arc::clone(&handle);
            Arc::new(move |from, until, stall| {
                if until <= from {
                    return segmented::RangeOpen::Fatal(tr!("mega.the_download_of_name_stopped", name = name.as_str(), why = "invalid range"));
                }
                let (req_gen, url) = {
                    let st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                    if st.cancelled {
                        return segmented::RangeOpen::Fatal(CANCELLED.into());
                    }
                    if let Some(err) = &st.fatal {
                        return segmented::RangeOpen::Fatal(err.clone());
                    }
                    (st.generation, st.url.clone())
                };
                let ranged = format!("{url}/{from}-{}", until - 1);
                let resp = agent
                    .get(&ranged)
                    .config()
                    .timeout_recv_response(Some(stall * 3))
                    .timeout_per_read(Some(stall))
                    .build()
                    .call();
                match resp {
                    Ok(resp) if matches!(resp.status().as_u16(), 200 | 206) => {
                        let want = until - from;
                        if let Some(raw) = resp.headers().get("content-length") {
                            let ok = raw.to_str().ok().and_then(|s| s.trim().parse::<u64>().ok()) == Some(want);
                            if !ok {
                                return segmented::RangeOpen::Fatal(RANGE_LENGTH_MISMATCH.into());
                            }
                        }
                        let reader = CtrReader { inner: resp.into_body().into_reader(), ctr: Ctr::new(&key, &nonce, from) };
                        segmented::RangeOpen::Stream(Box::new(reader))
                    }
                    Ok(resp) if matches!(resp.status().as_u16(), 403 | 404 | 410) => {
                        // L4: never hold the mutex across blocking `/cs` refresh I/O.
                        let status = resp.status().as_u16();
                        let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                        if st.cancelled {
                            return segmented::RangeOpen::Fatal(CANCELLED.into());
                        }
                        if let Some(err) = &st.fatal {
                            return segmented::RangeOpen::Fatal(err.clone());
                        }
                        if st.generation != req_gen {
                            return segmented::RangeOpen::Retry {
                                reason: tr!("mega.mega_answered_http_status_downloading", status = status, name = name.as_str()),
                                wait: Some(Duration::ZERO),
                            };
                        }
                        if st.in_flight {
                            let deadline = std::time::Instant::now() + stall.max(Duration::from_millis(200));
                            while st.in_flight && !st.cancelled && st.fatal.is_none() && st.generation == req_gen {
                                let left = deadline.saturating_duration_since(std::time::Instant::now());
                                if left.is_zero() {
                                    return segmented::RangeOpen::Retry {
                                        reason: tr!("mega.mega_answered_http_status_downloading", status = status, name = name.as_str()),
                                        wait: Some(Duration::from_millis(100)),
                                    };
                                }
                                let (guard, _) = state.1.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner());
                                st = guard;
                            }
                            if st.cancelled {
                                return segmented::RangeOpen::Fatal(CANCELLED.into());
                            }
                            if let Some(err) = &st.fatal {
                                return segmented::RangeOpen::Fatal(err.clone());
                            }
                            return segmented::RangeOpen::Retry {
                                reason: tr!("mega.mega_answered_http_status_downloading", status = status, name = name.as_str()),
                                wait: Some(Duration::ZERO),
                            };
                        }
                        if st.refreshes >= MAX_URL_REFRESHES {
                            let err = tr!("mega.mega_answered_http_status_downloading", status = status, name = name.as_str());
                            st.fatal = Some(err.clone());
                            state.1.notify_all();
                            return segmented::RangeOpen::Fatal(err);
                        }
                        st.in_flight = true;
                        drop(st);
                        let refreshed = fetch_download_target(&refresh_api, &handle, size);
                        let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.in_flight = false;
                        let out = match refreshed {
                            Ok((new_url, new_size)) if new_size == size => {
                                st.url = new_url;
                                st.generation += 1;
                                st.refreshes += 1;
                                segmented::RangeOpen::Retry {
                                    reason: tr!("mega.mega_answered_http_status_downloading", status = status, name = name.as_str()),
                                    wait: Some(Duration::ZERO),
                                }
                            }
                            Ok(_) => {
                                let err = tr!("mega.the_download_of_name_stopped", name = name.as_str(), why = "file size changed");
                                st.fatal = Some(err.clone());
                                segmented::RangeOpen::Fatal(err)
                            }
                            Err(e) => {
                                st.fatal = Some(e.clone());
                                segmented::RangeOpen::Fatal(e)
                            }
                        };
                        state.1.notify_all();
                        out
                    }
                    Ok(resp) if matches!(resp.status().as_u16(), 429 | 500 | 502 | 503 | 504) => {
                        let status = resp.status().as_u16();
                        segmented::RangeOpen::Retry {
                            reason: tr!("mega.mega_answered_http_status_downloading", status = status, name = name.as_str()),
                            wait: retry_after(&resp).map(|d| d.min(Duration::from_secs(120))),
                        }
                    }
                    Ok(resp) => segmented::RangeOpen::Fatal(tr!("mega.mega_answered_http_status_downloading", status = resp.status().as_u16(), name = name.as_str())),
                    Err(e) => segmented::RangeOpen::Retry { reason: safe_net_error(&e), wait: None },
                }
            })
        };
        let log_handle = Arc::clone(&handle);
        let log = Arc::new(move |line: &str| crate::api::log(&format!("MEGA download {}: {line}", log_handle.as_str())));
        let res = segmented::download_file(
            file,
            size,
            cfg,
            open_range,
            |done| {
                let keep = progress(done);
                if !keep {
                    refresh_api.stop.store(true, Ordering::Relaxed);
                    let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
                    st.cancelled = true;
                    state.1.notify_all();
                }
                keep
            },
            log,
        );
        refresh_api.stop.store(true, Ordering::Relaxed);
        {
            let mut st = state.0.lock().unwrap_or_else(|e| e.into_inner());
            st.cancelled = true;
            state.1.notify_all();
        }
        match res {
            Ok(()) => {}
            Err(e) if e == RANGE_LENGTH_MISMATCH => {
                crate::api::log(&format!("MEGA download {}: servidor ignorou faixa; baixando em stream único", n.handle));
                file.set_len(0).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let mut out = file;
                out.seek(SeekFrom::Start(0)).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let fallback_url = state.0.lock().unwrap_or_else(|e| e.into_inner()).url.clone();
                return self.download_from_url(n, fallback_url, size, &mut out, progress);
            }
            Err(e) => return Err(e),
        }
        if size > 0 {
            let mut check = Mac::new(&key, &nonce);
            segmented::read_file_chunks(file, |chunk| {
                if !progress(size) {
                    return Err(CANCELLED.into());
                }
                check.update(chunk);
                Ok(())
            })?;
            if check.finish() != mac {
                return Err(tr!("mega.name_arrived_corrupted_megas_check", name = n.name));
            }
        }
        Ok(())
    }

    pub fn download_node(&self, n: &Node, out: &mut dyn Write, progress: Progress) -> Result<()> {
        if n.kind != Kind::File || n.key.len() < 32 {
            return Err(tr!("mega.name_is_a_folder_not", name = n.name));
        }
        let (url, size) = fetch_download_target(&self.api, &n.handle, n.size)?;
        self.download_from_url(n, url, size, out, progress)
    }

    fn download_from_url(&self, n: &Node, url: String, size: u64, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let (key, nonce, mac) = split_file_key(&n.key);
        let agent = crate::api::transfers();
        let mut check = Mac::new(&key, &nonce);
        let mut done = 0u64;
        let mut resumes = 0;
        let mut buf = vec![0u8; 256 * 1024];
        while done < size {
            let ranged = if done == 0 { url.clone() } else { format!("{url}/{done}-{}", size - 1) };
            let why = match agent.get(&ranged).call() {
                // A ranged request may answer 206 Partial Content.
                Ok(mut resp) if matches!(resp.status().as_u16(), 200 | 206) => {
                    let mut ctr = Ctr::new(&key, &nonce, done);
                    let mut body = resp.body_mut().as_reader();
                    loop {
                        if done == size {
                            break None;
                        }
                        let want = buf.len().min((size - done) as usize);
                        let got = match body.read(&mut buf[..want]) {
                            Ok(0) => break Some(t!("common.the_connection_ended_early").to_string()),
                            Ok(k) => k,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(e) => break Some(e.to_string()),
                        };
                        let chunk = &mut buf[..got];
                        ctr.apply(chunk);
                        check.update(chunk);
                        out.write_all(chunk).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                        done += got as u64;
                        if !progress(done) {
                            return Err(CANCELLED.into());
                        }
                    }
                }
                Ok(resp) => return Err(tr!("mega.mega_answered_http_status_downloading", status = resp.status().as_u16(), name = n.name)),
                Err(e) => Some(e.to_string()),
            };
            if let Some(why) = why {
                if resumes >= RESUMES {
                    return Err(tr!("mega.the_download_of_name_stopped", name = n.name, why));
                }
                resumes += 1;
                crate::api::log(&format!("MEGA download {} parou em {done} de {size}: {why}; retomando", n.handle));
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        // An empty file has nothing to check, and clients disagree on its MAC.
        if size > 0 && check.finish() != mac {
            return Err(tr!("mega.name_arrived_corrupted_megas_check", name = n.name));
        }
        Ok(())
    }

    /// Reads bytes `[start, end)` of `path` using MEGA's `{url}/{start}-{end}` range URL and
    /// AES-CTR from `start`, caching `g` URL + `(key, nonce)` for `session` and renewing once on
    /// 403/410. Does not verify the whole-file MAC. Stops with [`CANCELLED`] when `keep_going` turns false.
    pub fn read_range(&self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_string();
        let agent = crate::api::transfers();
        for renewed in [false, true] {
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let target = self.cached_stream_target(path, session)?;
            let end = end.min(target.size);
            if start >= end {
                return Ok(Vec::new());
            }
            let want = usize::try_from(end - start).map_err(|_| tr!("mega.the_download_of_name_stopped", name = name, why = "range too large"))?;
            let ranged = format!("{}/{start}-{}", target.url, end - 1);
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            match agent.get(&ranged).call() {
                Ok(resp) if matches!(resp.status().as_u16(), 200 | 206) => {
                    let mut ctr = Ctr::new(&target.key, &target.nonce, start);
                    let mut body = resp.into_body().into_reader();
                    let mut out = Vec::with_capacity(want.min(64 << 10));
                    let mut buf = [0u8; 64 << 10];
                    while out.len() < want {
                        if !keep_going() {
                            return Err(CANCELLED.into());
                        }
                        let take = buf.len().min(want - out.len());
                        match body.read(&mut buf[..take]) {
                            Ok(0) => {
                                return Err(tr!("mega.the_download_of_name_stopped", name = name, why = t!("common.the_connection_ended_early")));
                            }
                            Ok(k) => {
                                let at = out.len();
                                out.extend_from_slice(&buf[..k]);
                                ctr.apply(&mut out[at..]);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(e) => return Err(tr!("mega.the_download_of_name_stopped", name = name, why = e.to_string())),
                        }
                    }
                    return Ok(out);
                }
                Ok(resp) if matches!(resp.status().as_u16(), 403 | 410) && !renewed => {
                    self.stream_urls.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
                    continue;
                }
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if status == 404 {
                        self.stream_urls.lock().unwrap_or_else(|e| e.into_inner()).remove(path);
                    }
                    return Err(tr!("mega.mega_answered_http_status_downloading", status = status, name = name));
                }
                Err(e) => {
                    return Err(tr!("mega.the_download_of_name_stopped", name = name, why = safe_net_error(&e)));
                }
            }
        }
        Err(tr!("mega.mega_answered_http_status_downloading", status = 403, name = name))
    }

    fn cached_stream_target(&self, path: &str, session: u64) -> Result<StreamTarget> {
        if let Some(cached) = self.stream_urls.lock().unwrap_or_else(|e| e.into_inner()).get(path).filter(|c| c.session == session).cloned() {
            return Ok(cached);
        }
        let n = self.node(path)?;
        if n.kind != Kind::File || n.key.len() < 32 {
            return Err(tr!("mega.name_is_a_folder_not", name = n.name));
        }
        let (key, nonce, _) = split_file_key(&n.key);
        let answer = self.api.run(json!({"a": "g", "g": 1, "ssl": 2, "n": n.handle}))?;
        if let Some(code) = answer.get("e").and_then(Value::as_i64).filter(|c| *c < 0) {
            return Err(crate::api::error_text(code));
        }
        let url = answer.get("g").and_then(Value::as_str).ok_or(t!("mega.mega_didnt_give_the_files"))?.to_string();
        let size = answer.get("s").and_then(Value::as_u64).unwrap_or(n.size);
        let entry = StreamTarget { session, url, size, key, nonce };
        let mut map = self.stream_urls.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 8 {
            map.retain(|_, v| v.session == session);
        }
        map.insert(path.to_string(), entry.clone());
        Ok(entry)
    }
}

fn safe_net_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => "invalid address".into(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use crate::api::Api;
    use crate::nodes::Tree;
    use crate::nodes::tests::{keys, listing};

    #[test]
    fn read_range_decrypts_ctr_caches_g_url_and_renews_on_403_410() {
        let mut k = keys();
        let mut tree = {
            let l = listing(&k);
            Tree::from_listing(&mut k, &l)
        };
        let mut n = tree.get("FILE0001").unwrap().clone();
        n.size = 10_000;
        tree.put(n.clone());
        let (key, nonce, _) = split_file_key(&n.key);
        let plain: Vec<u8> = (0..n.size as usize).map(|i| (i * 37 % 251) as u8).collect();
        let mut cipher = plain.clone();
        Ctr::new(&key, &nonce, 0).apply(&mut cipher);

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let g_calls = std::sync::Arc::new(AtomicUsize::new(0));
        let url_gen = std::sync::Arc::new(AtomicUsize::new(0));
        let expired_status = std::sync::Arc::new(AtomicUsize::new(403));

        let g_calls_srv = g_calls.clone();
        let url_gen_srv = url_gen.clone();
        let expired_srv = expired_status.clone();
        let base_srv = base.clone();
        let cipher_srv = cipher.clone();
        let handle = std::thread::spawn(move || {
            for conn in server.incoming() {
                let Ok(mut sock) = conn else { break };
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut hlen = 0usize;
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some((name, val)) = h.split_once(':')
                        && name.trim().eq_ignore_ascii_case("content-length")
                    {
                        hlen = val.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; hlen];
                if hlen > 0 {
                    r.read_exact(&mut body).unwrap();
                }
                let target = line.split_whitespace().nth(1).unwrap_or("");
                if target.starts_with("/cs") {
                    g_calls_srv.fetch_add(1, Ordering::SeqCst);
                    let g = url_gen_srv.load(Ordering::SeqCst);
                    let resp = json!([{"g": format!("{base_srv}/dl/{g}"), "s": cipher_srv.len()}]).to_string();
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", resp.len());
                    sock.write_all(head.as_bytes()).unwrap();
                    sock.write_all(resp.as_bytes()).unwrap();
                } else if let Some(rest) = target.strip_prefix("/dl/") {
                    let (g_part, span) = rest.split_once('/').unwrap();
                    let req_g: usize = g_part.parse().unwrap();
                    if req_g < url_gen_srv.load(Ordering::SeqCst) {
                        let st = expired_srv.load(Ordering::SeqCst);
                        let head = format!("HTTP/1.1 {st} Expired\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        sock.write_all(head.as_bytes()).unwrap();
                    } else {
                        let (a, b) = span.split_once('-').unwrap();
                        let start: usize = a.parse().unwrap();
                        let end_incl: usize = b.parse().unwrap();
                        let slice = &cipher_srv[start..=end_incl.min(cipher_srv.len() - 1)];
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len());
                        sock.write_all(head.as_bytes()).unwrap();
                        sock.write_all(slice).unwrap();
                    }
                }
            }
        });

        let a = Account::offline_at(k, tree, Api::new(&base));
        let path = "/Drive na nuvem/Fotos/praia.jpg";
        // Unaligned offset (5..75) decrypts accurately and caches `g` URL for session 1.
        assert_eq!(a.read_range(path, 1, 5, 75, &|| true).unwrap(), &plain[5..75]);
        assert_eq!(g_calls.load(Ordering::SeqCst), 1);

        // Second range in session 1 reuses cached `g` URL (no extra `/cs` call).
        assert_eq!(a.read_range(path, 1, 33, 100, &|| true).unwrap(), &plain[33..100]);
        assert_eq!(g_calls.load(Ordering::SeqCst), 1);

        // Expired `g` URL with 403 then 410 renews once each time.
        for (new_gen, st) in [(1, 403), (2, 410)] {
            url_gen.store(new_gen, Ordering::SeqCst);
            expired_status.store(st, Ordering::SeqCst);
            assert_eq!(a.read_range(path, 1, 17, 63, &|| true).unwrap(), &plain[17..63]);
            assert_eq!(g_calls.load(Ordering::SeqCst), 1 + new_gen);
        }

        // Opening a new preview stream (session 2) resolves a fresh `g` URL instead of reusing session 1's cache.
        assert_eq!(a.read_range(path, 2, 17, 63, &|| true).unwrap(), &plain[17..63]);
        assert_eq!(g_calls.load(Ordering::SeqCst), 4);

        // Immediate cancellation.
        assert_eq!(a.read_range(path, 2, 0, 10, &|| false).unwrap_err(), CANCELLED);
        drop(a);
        drop(handle);
    }

    fn make_file_fixture(size: usize) -> (crate::nodes::Keys, Node, Vec<u8>, Vec<u8>) {
        use crate::crypto::merge_file_key;
        let mut k = keys();
        let mut tree = {
            let l = listing(&k);
            Tree::from_listing(&mut k, &l)
        };
        let mut n = tree.get("FILE0001").unwrap().clone();
        let (key, nonce, _) = split_file_key(&n.key);
        let plain: Vec<u8> = (0..size).map(|i| (i.wrapping_mul(37) % 251) as u8).collect();
        let mut mac_calc = Mac::new(&key, &nonce);
        mac_calc.update(&plain);
        let mac = mac_calc.finish();
        n.key = crate::nodes::NodeKey::new(&merge_file_key(&key, &nonce, &mac));
        n.size = size as u64;
        tree.put(n.clone());
        let mut cipher = plain.clone();
        Ctr::new(&key, &nonce, 0).apply(&mut cipher);
        (k, n, plain, cipher)
    }

    fn temp_rw_file(tag: &str) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("oe-mega-seg-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        (path, file)
    }

    fn spawn_mega_server<F>(handler: F) -> (String, std::sync::Arc<std::sync::atomic::AtomicBool>, std::thread::JoinHandle<()>)
    where
        F: Fn(std::net::TcpStream, String) + Send + Sync + 'static,
    {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = stop.clone();
        let handler = std::sync::Arc::new(handler);
        let handle = std::thread::spawn(move || {
            while !stop_srv.load(Ordering::SeqCst) {
                match server.accept() {
                    Ok((sock, _)) => {
                        let _ = sock.set_nonblocking(false);
                        let handler = handler.clone();
                        std::thread::spawn(move || {
                            let Ok(clone) = sock.try_clone() else { return };
                            let mut r = BufReader::new(clone);
                            let mut line = String::new();
                            if r.read_line(&mut line).unwrap_or(0) == 0 {
                                return;
                            }
                            let mut hlen = 0usize;
                            loop {
                                let mut h = String::new();
                                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                                    break;
                                }
                                if let Some((name, val)) = h.split_once(':')
                                    && name.trim().eq_ignore_ascii_case("content-length")
                                {
                                    hlen = val.trim().parse().unwrap_or(0);
                                }
                            }
                            let mut body = vec![0u8; hlen];
                            if hlen > 0 {
                                let _ = r.read_exact(&mut body);
                            }
                            let target = line.split_whitespace().nth(1).unwrap_or("").to_string();
                            handler(sock, target);
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        (base, stop, handle)
    }

    fn write_json(sock: &mut std::net::TcpStream, body: String) {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = sock.write_all(head.as_bytes());
        let _ = sock.write_all(body.as_bytes());
    }

    fn write_range(sock: &mut std::net::TcpStream, cipher: &[u8], span: &str) {
        let (a, b) = span.split_once('-').unwrap();
        let start: usize = a.parse().unwrap();
        let end_incl: usize = b.parse().unwrap();
        let slice = &cipher[start..=end_incl.min(cipher.len() - 1)];
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len());
        let _ = sock.write_all(head.as_bytes());
        let _ = sock.write_all(slice);
    }

    fn test_cfg(pieces: usize, stall: Duration) -> segmented::Config {
        segmented::Config {
            pieces,
            split: segmented::Split { ask: 0.05, after: 0.05, min: 32 * 1024, stall },
            retries: 4,
            cancelled: CANCELLED,
        }
    }

    #[test]
    fn segmented_download_decrypts_in_parallel_and_verifies_mac() {
        let size = 1024 * 1024 + 333;
        let (k, n, plain, cipher) = make_file_fixture(size);
        let cipher_srv = std::sync::Arc::new(cipher);
        let range_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let range_hits_srv = range_hits.clone();
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/0"), "s": cipher_srv.len()}]).to_string());
            } else if let Some(span) = target.strip_prefix("/dl/0/") {
                range_hits_srv.fetch_add(1, Ordering::SeqCst);
                write_range(&mut sock, &cipher_srv, span);
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("ok");
        a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(4, Duration::from_secs(2)), &mut |_| true).unwrap();
        assert!(range_hits.load(Ordering::SeqCst) >= 4);
        assert_eq!(std::fs::read(&path).unwrap(), plain);

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn segmented_download_rejects_corrupt_mac() {
        let size = 512 * 1024 + 17;
        let (k, n, _, mut cipher) = make_file_fixture(size);
        cipher[size / 2] ^= 0x01;
        let cipher_srv = std::sync::Arc::new(cipher);
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/0"), "s": cipher_srv.len()}]).to_string());
            } else if let Some(span) = target.strip_prefix("/dl/0/") {
                write_range(&mut sock, &cipher_srv, span);
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("bad-mac");
        let err = a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(4, Duration::from_secs(2)), &mut |_| true).unwrap_err();
        assert_eq!(err, tr!("mega.name_arrived_corrupted_megas_check", name = n.name));

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn segmented_download_takes_over_stalled_segment() {
        let size = 1024 * 1024;
        let (k, n, plain, cipher) = make_file_fixture(size);
        let cipher_srv = std::sync::Arc::new(cipher);
        let stalled_once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stalled_srv = stalled_once.clone();
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/0"), "s": cipher_srv.len()}]).to_string());
            } else if let Some(span) = target.strip_prefix("/dl/0/") {
                let (a, b) = span.split_once('-').unwrap();
                let start: usize = a.parse().unwrap();
                let end_incl: usize = b.parse().unwrap();
                if start == 0 && !stalled_srv.swap(true, Ordering::SeqCst) {
                    let slice = &cipher_srv[start..=end_incl];
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len());
                    let _ = sock.write_all(head.as_bytes());
                    let _ = sock.write_all(&slice[..1024]);
                    std::thread::sleep(Duration::from_secs(5));
                    return;
                }
                write_range(&mut sock, &cipher_srv, span);
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("stall");
        let started = std::time::Instant::now();
        a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(4, Duration::from_millis(250)), &mut |_| true).unwrap();
        assert!(started.elapsed() < Duration::from_secs(3), "took {:?}", started.elapsed());
        assert_eq!(std::fs::read(&path).unwrap(), plain);

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn segmented_download_refreshes_expired_url_once_on_403() {
        let size = 512 * 1024;
        let (k, n, plain, cipher) = make_file_fixture(size);
        let cipher_srv = std::sync::Arc::new(cipher);
        let g_calls = std::sync::Arc::new(AtomicUsize::new(0));
        let g_calls_srv = g_calls.clone();
        let url_gen = std::sync::Arc::new(AtomicUsize::new(0));
        let url_gen_srv = url_gen.clone();
        let expired_once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let expired_srv = expired_once.clone();
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let call = g_calls_srv.fetch_add(1, Ordering::SeqCst);
                let g = if call == 0 { 0 } else { url_gen_srv.load(Ordering::SeqCst) };
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/{g}"), "s": cipher_srv.len()}]).to_string());
            } else if let Some(rest) = target.strip_prefix("/dl/") {
                let (g_part, span) = rest.split_once('/').unwrap();
                let req_g: usize = g_part.parse().unwrap();
                if req_g == 0 && (!expired_srv.swap(true, Ordering::SeqCst) || url_gen_srv.load(Ordering::SeqCst) > 0) {
                    url_gen_srv.store(1, Ordering::SeqCst);
                    let _ = sock.write_all(b"HTTP/1.1 403 Expired\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                } else {
                    write_range(&mut sock, &cipher_srv, span);
                }
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("refresh-403");
        a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(4, Duration::from_secs(2)), &mut |_| true).unwrap();
        assert_eq!(g_calls.load(Ordering::SeqCst), 2);
        assert_eq!(std::fs::read(&path).unwrap(), plain);

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn segmented_download_falls_back_on_full_file_content_length_mismatch() {
        let size = 512 * 1024 + 9;
        let (k, n, plain, cipher) = make_file_fixture(size);
        let cipher_srv = std::sync::Arc::new(cipher);
        let full_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let full_hits_srv = full_hits.clone();
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/0"), "s": cipher_srv.len()}]).to_string());
            } else if target == "/dl/0" {
                full_hits_srv.fetch_add(1, Ordering::SeqCst);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", cipher_srv.len());
                let _ = sock.write_all(head.as_bytes());
                let _ = sock.write_all(&cipher_srv);
            } else if target.starts_with("/dl/0/") {
                // Server ignores MEGA's path range and returns full-file Content-Length.
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", cipher_srv.len());
                let _ = sock.write_all(head.as_bytes());
                let _ = sock.write_all(&cipher_srv);
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("mismatch-fallback");
        a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(4, Duration::from_secs(2)), &mut |_| true).unwrap();
        assert_eq!(full_hits.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&path).unwrap(), plain);

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn segmented_download_fails_immediately_on_http_509() {
        let size = 512 * 1024;
        let (k, n, _, cipher) = make_file_fixture(size);
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/0"), "s": cipher.len()}]).to_string());
            } else if target.starts_with("/dl/0/") {
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let _ = sock.write_all(b"HTTP/1.1 509 Bandwidth Limit Exceeded\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("509-fatal");
        let err = a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(1, Duration::from_secs(2)), &mut |_| true).unwrap_err();
        assert!(err.contains("509"), "expected HTTP 509 error, got {err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "HTTP 509 must fail without retrying");

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn segmented_download_cancels_promptly() {
        let size = 1024 * 1024;
        let (k, n, _, cipher) = make_file_fixture(size);
        let cipher_srv = std::sync::Arc::new(cipher);
        let base_slot = std::sync::Arc::new(Mutex::new(String::new()));
        let base_srv = base_slot.clone();
        let (base, stop, handle) = spawn_mega_server(move |mut sock, target| {
            if target.starts_with("/cs") {
                let b = base_srv.lock().unwrap().clone();
                write_json(&mut sock, json!([{"g": format!("{b}/dl/0"), "s": cipher_srv.len()}]).to_string());
            } else if target.starts_with("/dl/0/") {
                std::thread::sleep(Duration::from_secs(5));
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        *base_slot.lock().unwrap() = base.clone();

        let a = Account::offline_at(k, Tree::default(), Api::new(&base));
        let (path, file) = temp_rw_file("cancel");
        let started = std::time::Instant::now();
        let err = a.download_node_file_with(&n, &file, true, 64 * 1024, test_cfg(4, Duration::from_secs(2)), &mut |_| false).unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());

        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        drop(file);
        let _ = std::fs::remove_file(&path);
    }
}
