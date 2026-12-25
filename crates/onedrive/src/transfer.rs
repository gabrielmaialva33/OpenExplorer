//! Downloads and uploads.
//!
//! A download reads the item's pre-authenticated address and fetches it with no token, asking
//! again from where it stopped (`Range`) when the connection drops, with a fresh address (they
//! expire). An upload of up to 4 MiB goes in one request; a bigger one in an upload session, in
//! parts of 56.25 MiB (a multiple of 320 KiB, as Graph asks), each part held in memory so it can be
//! sent again from the byte the session says it's missing. Both check the QuickXorHash Graph
//! gives against the bytes that went through. Both report progress as the bytes go, and
//! Cancelar cuts the body short, so what wasn't all sent is never made; what was is kept.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use openexplorer_cloud::{fill, segmented};
use openexplorer_i18n::{t, tn, tr};
use serde_json::{Value, json};

use crate::account::{Account, Item, StreamUrl};
use crate::graph::{Counted, transfer_agent};
use crate::quickxor::QuickXor;
use crate::tree::Seen;
use crate::{CANCELLED, Result, log};

/// Files up to this go in one request.
pub const SIMPLE: u64 = 4 * 1024 * 1024;
/// An upload session's part: 180 × 320 KiB (56.25 MiB), near the 60 MiB Graph takes at most in
/// one request ("less than 60 MiB"). The parts go one after the other, as Graph asks, each
/// waiting for its answer: in parts of 10 MiB, 100 MiB took 12.9 s, about a second of it each
/// waiting.
pub const PART: usize = 180 * 320 * 1024;
/// How many times a dropped transfer is taken up again.
const RETRIES: u32 = 5;
/// Maximum number of download URL refreshes performed during one segmented download.
const MAX_URL_REFRESHES: u32 = 2;
/// Internal sentinel returned when the download endpoint answers 200 to a Range request.
const NO_RANGE_SENTINEL: &str = "\0openexplorer-onedrive-no-range";

struct UrlState {
    epoch: u64,
    url: String,
    stale_epoch: Option<u64>,
    refreshes: u32,
    fatal: Option<String>,
    cancelled: bool,
    done: bool,
}

/// The hash Graph gives for a file, if any.
fn graph_hash(v: &Value) -> Option<String> {
    v.pointer("/file/hashes/quickXorHash").and_then(Value::as_str).map(str::to_string)
}

fn mismatch(name: &str) -> String {
    tr!("onedrive.name_arrived_different_from_what", name)
}

impl Account {
    /// Writes the file at `path` into `out`.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: &mut dyn FnMut(u64) -> bool) -> Result<()> {
        let item = self.item_with_url(path)?;
        self.download_item(path, item, out, progress)
    }

    /// Writes the file at `path` into `file` (opened read+write so QuickXor can be verified),
    /// using parallel byte-range segments for large files when `segmented` is true.
    pub fn download_file(&self, path: &str, file: &File, segmented: bool, progress: &mut dyn FnMut(u64) -> bool) -> Result<()> {
        self.download_file_with(path, file, segmented, segmented::SEGMENT_MIN, segmented::Config::default_with(CANCELLED), progress)
    }

    pub(crate) fn download_file_with(
        &self,
        path: &str,
        file: &File,
        segmented: bool,
        min_size: u64,
        cfg: segmented::Config,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<()> {
        let mut item = self.item_with_url(path)?;
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        if item.get("folder").is_some() {
            return Err(tr!("onedrive.name_is_a_folder", name));
        }
        let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
        if !segmented || size == 0 || size < min_size {
            let mut out = file;
            return self.download_item(path, item, &mut out, progress);
        }
        let want = graph_hash(&item);
        let initial_url = item
            .get("@microsoft.graph.downloadUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| t!("onedrive.onedrive_gave_no_address_for").to_string())?;
        let url_state = Arc::new((
            Mutex::new(UrlState { epoch: 0, url: initial_url, stale_epoch: None, refreshes: 0, fatal: None, cancelled: false, done: false }),
            Condvar::new(),
        ));
        let open_state = Arc::clone(&url_state);
        let open_name = name.clone();
        let agent = transfer_agent();
        let open_range: Arc<dyn Fn(u64, u64, Duration) -> segmented::RangeOpen + Send + Sync> = Arc::new(move |from, until, stall| {
            let (saw_epoch, url) = {
                let st = open_state.0.lock().unwrap_or_else(|e| e.into_inner());
                if st.cancelled {
                    return segmented::RangeOpen::Fatal(CANCELLED.into());
                }
                if let Some(err) = &st.fatal {
                    return segmented::RangeOpen::Fatal(err.clone());
                }
                (st.epoch, st.url.clone())
            };
            // Pre-authenticated downloadUrl: never send an Authorization header.
            let req = agent
                .get(&url)
                .header("Accept-Encoding", "identity")
                .header("Range", format!("bytes={from}-{}", until - 1))
                .config()
                .timeout_recv_response(Some(stall * 3))
                .timeout_per_read(Some(stall))
                .build();
            match req.call() {
                Ok(resp) => match resp.status().as_u16() {
                    206 => {
                        let cr = resp.headers().get("content-range").and_then(|v| v.to_str().ok());
                        if !segmented::content_range_matches_start(cr, from) {
                            return segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
                        }
                        segmented::RangeOpen::Stream(Box::new(resp.into_body().into_reader()))
                    }
                    429 | 503 => segmented::RangeOpen::Retry {
                        reason: format!("HTTP {}", resp.status().as_u16()),
                        wait: crate::graph::retry_after(&resp).map(|s| Duration::from_secs(s.min(60))),
                    },
                    status @ (401 | 403 | 404) => wait_for_url_refresh(&open_state, saw_epoch, status, stall, &open_name),
                    200 => segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into()),
                    s if s >= 500 => segmented::RangeOpen::Retry { reason: format!("HTTP {s}"), wait: None },
                    s => segmented::RangeOpen::Fatal(tr!("onedrive.the_download_of_name_stopped", name = open_name, dropped = format!("HTTP {s}"))),
                },
                Err(e) => segmented::RangeOpen::Retry { reason: safe_net_error(&e), wait: None },
            }
        });
        let refresh_state = Arc::clone(&url_state);
        let res = std::thread::scope(|scope| {
            // Single-flight URL refresher off the coordinator progress/cancel loop.
            scope.spawn(move || loop {
                {
                    let mut st = refresh_state.0.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if st.done || st.cancelled || st.fatal.is_some() {
                            return;
                        }
                        if st.stale_epoch == Some(st.epoch) {
                            break;
                        }
                        st = refresh_state.1.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                }
                match self.item_with_url(path) {
                    Ok(fresh) => {
                        let new_url = fresh.get("@microsoft.graph.downloadUrl").and_then(Value::as_str).map(str::to_string);
                        let mut st = refresh_state.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.stale_epoch = None;
                        match new_url {
                            Some(u) => {
                                st.url = u;
                                st.epoch += 1;
                                st.refreshes += 1;
                            }
                            None => {
                                st.fatal = Some(t!("onedrive.onedrive_gave_no_address_for").to_string());
                            }
                        }
                        refresh_state.1.notify_all();
                    }
                    Err(e) => {
                        let mut st = refresh_state.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.stale_epoch = None;
                        st.fatal = Some(e);
                        refresh_state.1.notify_all();
                        return;
                    }
                }
            });
            let res = segmented::download_file(
                file,
                size,
                cfg,
                open_range,
                |done| {
                    let already_cancelled = url_state.0.lock().unwrap_or_else(|e| e.into_inner()).cancelled;
                    if already_cancelled {
                        return false;
                    }
                    if !progress(done) {
                        let mut st = url_state.0.lock().unwrap_or_else(|e| e.into_inner());
                        st.cancelled = true;
                        url_state.1.notify_all();
                        return false;
                    }
                    url_state.0.lock().unwrap_or_else(|e| e.into_inner()).fatal.is_none()
                },
                Arc::new(|msg: &str| log(&format!("OneDrive: {msg}"))),
            );
            {
                let mut st = url_state.0.lock().unwrap_or_else(|e| e.into_inner());
                st.done = true;
                url_state.1.notify_all();
            }
            res
        });
        match res {
            Ok(()) => {
                if let Some(want) = want {
                    let mut hash = QuickXor::new();
                    segmented::read_file_chunks(file, |chunk| {
                        if !progress(size) {
                            return Err(CANCELLED.into());
                        }
                        hash.update(chunk);
                        Ok(())
                    })?;
                    if want != hash.base64() {
                        return Err(mismatch(&name));
                    }
                }
                Ok(())
            }
            Err(e) if e == NO_RANGE_SENTINEL => {
                let latest_url = url_state.0.lock().unwrap_or_else(|e| e.into_inner()).url.clone();
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("@microsoft.graph.downloadUrl".into(), Value::String(latest_url));
                }
                file.set_len(0).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                (&*file).seek(SeekFrom::Start(0)).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                let mut out = file;
                self.download_item(path, item, &mut out, progress)
            }
            Err(e) => {
                let st = url_state.0.lock().unwrap_or_else(|e| e.into_inner());
                if st.cancelled {
                    return Err(CANCELLED.into());
                }
                Err(st.fatal.clone().unwrap_or(e))
            }
        }
    }

    fn download_item(&self, path: &str, mut item: Value, out: &mut dyn Write, progress: &mut dyn FnMut(u64) -> bool) -> Result<()> {
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        if item.get("folder").is_some() {
            return Err(tr!("onedrive.name_is_a_folder", name));
        }
        let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
        let want = graph_hash(&item);
        let agent = transfer_agent();
        let mut done = 0u64;
        let mut hash = QuickXor::new();
        let mut tries = 0;
        let mut buf = vec![0u8; 256 * 1024];
        while done < size {
            let url = item.get("@microsoft.graph.downloadUrl").and_then(Value::as_str).map(str::to_string).ok_or_else(|| t!("onedrive.onedrive_gave_no_address_for"))?;
            let mut req = agent.get(&url);
            if done > 0 {
                req = req.header("Range", format!("bytes={done}-"));
            }
            let dropped: String = match req.call() {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if status == 429 || status == 503 {
                        std::thread::sleep(Duration::from_secs(crate::graph::retry_after(&resp).unwrap_or(2).min(60)));
                        format!("HTTP {status}")
                    } else if !(200..300).contains(&status) {
                        format!("HTTP {status}")
                    } else {
                        // A server that ignored the range sends it all again: skip what's here.
                        let mut skip = if status == 200 { done } else { 0 };
                        let mut body = resp.body_mut().as_reader();
                        let mut failed = None;
                        loop {
                            match body.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    let s = (skip.min(n as u64)) as usize;
                                    skip -= s as u64;
                                    let fresh = &buf[s..n];
                                    if fresh.is_empty() {
                                        continue;
                                    }
                                    out.write_all(fresh).map_err(|e| tr!("common.couldnt_write_the_file_error", error = e))?;
                                    hash.update(fresh);
                                    done += fresh.len() as u64;
                                    if !progress(done) {
                                        return Err(CANCELLED.into());
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                                Err(e) => {
                                    failed = Some(e.to_string());
                                    break;
                                }
                            }
                        }
                        match failed {
                            None if done >= size => break,
                            None => t!("common.the_connection_ended_early").to_string(),
                            Some(e) => e,
                        }
                    }
                }
                Err(e) => e.to_string(),
            };
            tries += 1;
            if tries > RETRIES {
                return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped));
            }
            log(&format!("OneDrive: download de {name} caiu em {done} de {size} ({dropped}); retomando"));
            std::thread::sleep(Duration::from_millis(500 << tries.min(4)));
            // The address may have expired: a fresh one.
            item = self.item_with_url(path)?;
        }
        if done != size {
            return Err(tn!("onedrive.came_short", done, name, size));
        }
        if want.as_ref().is_some_and(|w| *w != hash.base64()) {
            return Err(mismatch(&name));
        }
        Ok(())
    }

    /// Reads bytes `[start, end)` of the file at `path` for preview `session`, caching
    /// `@microsoft.graph.downloadUrl` for that session and renewing it once on 401/403/410.
    /// Stops with [`CANCELLED`] when `keep_going` turns false.
    pub fn read_range(&self, path: &str, session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path).to_string();
        let key = path.to_lowercase();
        let agent = transfer_agent();
        for renewed in [false, true] {
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let StreamUrl { url, size, .. } = self.cached_download_url(path, &key, session, &name)?;
            let end = end.min(size);
            if start >= end {
                return Ok(Vec::new());
            }
            let want = usize::try_from(end - start).map_err(|_| tr!("onedrive.the_download_of_name_stopped", name, dropped = "range too large"))?;
            if !keep_going() {
                return Err(CANCELLED.into());
            }
            let req = agent
                .get(&url)
                .header("Accept-Encoding", "identity")
                .header("Range", format!("bytes={start}-{}", end - 1));
            match req.call() {
                Ok(resp) => match resp.status().as_u16() {
                    206 => return read_exact_range(resp.into_body().into_reader(), want, &name, keep_going),
                    200 if start == 0 && size <= end => {
                        return read_exact_range(resp.into_body().into_reader(), want, &name, keep_going);
                    }
                    200 => return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = "HTTP 200")),
                    401 | 403 | 410 if !renewed => {
                        self.download_urls.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                        continue;
                    }
                    404 => {
                        self.download_urls.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
                        return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = "HTTP 404"));
                    }
                    416 if start >= size => return Ok(Vec::new()),
                    s => return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = format!("HTTP {s}"))),
                },
                Err(e) => {
                    return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = safe_net_error(&e)));
                }
            }
        }
        Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = "HTTP 403"))
    }

    fn cached_download_url(&self, path: &str, key: &str, session: u64, fallback_name: &str) -> Result<StreamUrl> {
        if let Some(cached) = self.download_urls.lock().unwrap_or_else(|e| e.into_inner()).get(key).filter(|c| c.session == session).cloned() {
            return Ok(cached);
        }
        let item = self.item_with_url(path)?;
        let name = item.get("name").and_then(Value::as_str).unwrap_or(fallback_name);
        if item.get("folder").is_some() {
            return Err(tr!("onedrive.name_is_a_folder", name));
        }
        let size = item.get("size").and_then(Value::as_u64).unwrap_or(0);
        let url = item
            .get("@microsoft.graph.downloadUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| t!("onedrive.onedrive_gave_no_address_for").to_string())?;
        let entry = StreamUrl { session, url, size };
        let mut map = self.download_urls.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 8 {
            map.retain(|_, v| v.session == session);
        }
        map.insert(key.to_string(), entry.clone());
        Ok(entry)
    }

    /// The item at `path` with its download address (which `$select` can't ask for).
    fn item_with_url(&self, path: &str) -> Result<Value> {
        let addr = self.addr_of(path)?;
        Ok(self.graph.get(&addr, t!("onedrive.download"))?)
    }

    /// Creates or replaces the file at `path` with the `len` bytes of `src`.
    pub fn upload(&self, path: &str, src: &mut dyn Read, len: u64, progress: &mut dyn FnMut(u64) -> bool) -> Result<Item> {
        let (url, name) = self.new_child(path)?;
        let mut hash = QuickXor::new();
        let v = if len <= SIMPLE {
            let mut data = vec![0u8; len as usize];
            let n = fill(src, &mut data).map_err(|e| tr!("common.couldnt_read_the_file_error", error = e))?;
            if n as u64 != len {
                return Err(tr!("onedrive.name_changed_size_while_being", name));
            }
            hash.update(&data);
            // Cancelar cuts the body short, so the file is never made; once all of it went, the
            // upload is done, and isn't undone by a Cancelar that came while Graph answered.
            self.graph.send_counted("PUT", &format!("{url}/content"), &data, "application/octet-stream", progress)?.json(t!("onedrive.upload"))?
        } else {
            self.upload_session(&url, &name, src, len, &mut hash, progress)?
        };
        if v.get("size").and_then(Value::as_u64).is_some_and(|s| s != len) {
            return Err(mismatch(&name));
        }
        if let Some(h) = graph_hash(&v)
            && h != hash.base64()
        {
            log(&format!("OneDrive: hash de {name} não confere: {h} ≠ {}", hash.base64()));
            return Err(mismatch(&name));
        }
        self.took(&v);
        Seen::of(&v).map(|s| Item { name: s.name.clone().unwrap_or(name.clone()), is_dir: false, size: Some(len), modified: Some(s.modified), id: Some(s.id) }).ok_or_else(|| t!("onedrive.unexpected_answer_from_onedrive").into())
    }

    fn upload_session(&self, url: &str, name: &str, src: &mut dyn Read, len: u64, hash: &mut QuickXor, progress: &mut dyn FnMut(u64) -> bool) -> Result<Value> {
        let body = json!({ "item": { "@microsoft.graph.conflictBehavior": "replace" } });
        let session = self.graph.call("POST", &format!("{url}/createUploadSession"), Some(&body), t!("onedrive.upload"))?;
        let up = session.get("uploadUrl").and_then(Value::as_str).ok_or_else(|| t!("onedrive.onedrive_didnt_open_the_upload"))?.to_string();
        let agent = transfer_agent();
        let cancel = |agent: &ureq::Agent| {
            let _ = agent.delete(&up).call();
        };
        let mut part = vec![0u8; PART.min(len as usize)];
        let mut offset = 0u64;
        loop {
            let want = (len - offset).min(PART as u64) as usize;
            let n = fill(src, &mut part[..want]).map_err(|e| {
                cancel(&agent);
                tr!("common.couldnt_read_the_file_error", error = e)
            })?;
            if n != want {
                cancel(&agent);
                return Err(tr!("onedrive.name_changed_size_while_being", name));
            }
            hash.update(&part[..n]);
            // Within this part, from where the session says it's missing bytes.
            let mut from = 0usize;
            let mut tries = 0;
            let answer = loop {
                let start = offset + from as u64;
                let end = offset + n as u64 - 1;
                let mut counted = Counted { data: &part[from..n], at: 0, base: start, progress, stopped: false };
                let result = {
                    let req = ureq::http::Request::builder()
                        .method("PUT")
                        .uri(&up)
                        .header("Content-Length", (n - from).to_string())
                        .header("Content-Range", format!("bytes {start}-{end}/{len}"))
                        .body(ureq::SendBody::from_reader(&mut counted))
                        .map_err(|e| e.to_string())?;
                    agent.run(req)
                };
                if counted.stopped {
                    cancel(&agent);
                    return Err(CANCELLED.into());
                }
                let problem = match result {
                    Ok(mut resp) => {
                        let status = resp.status().as_u16();
                        let text = resp.body_mut().read_to_string().unwrap_or_default();
                        match status {
                            200 | 201 => break Some(serde_json::from_str::<Value>(&text).map_err(|e| e.to_string())?),
                            202 => break None,
                            404 => return Err(tr!("onedrive.the_upload_session_of_name", name)),
                            429 | 503 => {
                                std::thread::sleep(Duration::from_secs(crate::graph::retry_after(&resp).unwrap_or(2).min(60)));
                                format!("HTTP {status}")
                            }
                            s if (400..500).contains(&s) && s != 416 => {
                                cancel(&agent);
                                return Err(crate::graph::failure(s, &text, t!("onedrive.upload")).text);
                            }
                            s => format!("HTTP {s}"),
                        }
                    }
                    Err(e) => e.to_string(),
                };
                tries += 1;
                if tries > RETRIES {
                    cancel(&agent);
                    return Err(tr!("onedrive.the_upload_of_name_stopped", name, problem));
                }
                log(&format!("OneDrive: parte de {name} em {start} caiu ({problem}); perguntando à sessão"));
                std::thread::sleep(Duration::from_millis(500 << tries.min(4)));
                // What the session is missing now.
                match missing_from(&agent, &up) {
                    Some(s) if s >= offset + n as u64 => break None,
                    Some(s) if s >= offset => from = (s - offset) as usize,
                    Some(_) | None => {}
                }
            };
            offset += n as u64;
            if let Some(item) = answer {
                return if offset == len { Ok(item) } else { Err(mismatch(name)) };
            }
            if offset >= len {
                // Every byte went, but the session never gave the file: ask it once more.
                return Err(tr!("onedrive.onedrive_didnt_confirm_the_upload", name));
            }
        }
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
            Ok(0) => return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = t!("common.the_connection_ended_early"))),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(tr!("onedrive.the_download_of_name_stopped", name, dropped = e.to_string())),
        }
    }
    Ok(out)
}

fn safe_net_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => "invalid address".into(),
        other => other.to_string(),
    }
}

/// Signals the progress thread to refresh the download URL once per generation and waits briefly
/// so concurrent workers share a single `item_with_url` call.
fn wait_for_url_refresh(url_state: &(Mutex<UrlState>, Condvar), saw_epoch: u64, status: u16, stall: Duration, name: &str) -> segmented::RangeOpen {
    let mut st = url_state.0.lock().unwrap_or_else(|e| e.into_inner());
    if st.cancelled {
        return segmented::RangeOpen::Fatal(CANCELLED.into());
    }
    if let Some(err) = &st.fatal {
        return segmented::RangeOpen::Fatal(err.clone());
    }
    if st.epoch != saw_epoch {
        return segmented::RangeOpen::Retry { reason: format!("HTTP {status}"), wait: Some(Duration::ZERO) };
    }
    if st.refreshes >= MAX_URL_REFRESHES {
        let err = tr!("onedrive.the_download_of_name_stopped", name, dropped = format!("HTTP {status}"));
        st.fatal = Some(err.clone());
        url_state.1.notify_all();
        return segmented::RangeOpen::Fatal(err);
    }
    if st.stale_epoch.is_none() {
        st.stale_epoch = Some(saw_epoch);
        url_state.1.notify_all();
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
        let (guard, _) = url_state.1.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner());
        st = guard;
    }
}

/// The first byte an upload session still waits for (`nextExpectedRanges`).
fn missing_from(agent: &ureq::Agent, up: &str) -> Option<u64> {
    let mut resp = agent.get(up).call().ok()?;
    let v: Value = serde_json::from_str(&resp.body_mut().read_to_string().ok()?).ok()?;
    let first = v.get("nextExpectedRanges")?.as_array()?.first()?.as_str()?.to_string();
    first.split('-').next()?.parse().ok()
}

impl Account {
    /// The address of the item at `path`, by id (on this drive or the one it's shared from).
    fn addr_of(&self, path: &str) -> Result<String> {
        Ok(self.found_addr(path)?.url())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::account::{Kind, on};
    use crate::fake::{Fake, ROOT};

    fn test_data(len: usize) -> Vec<u8> {
        (0..len as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
    }

    fn temp_rw(tag: &str) -> (PathBuf, File) {
        let path = std::env::temp_dir().join(format!("oe-od-seg-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        (path, file)
    }

    fn fast_cfg() -> segmented::Config {
        segmented::Config {
            pieces: 4,
            split: segmented::Split { ask: 0.02, after: 0.02, min: 16 * 1024, stall: Duration::from_millis(200) },
            retries: 4,
            cancelled: CANCELLED,
        }
    }

    fn setup_file(name: &str, data: &[u8]) -> (Fake, Account, String) {
        let fake = Fake::start();
        fake.with(|st| {
            st.add(ROOT, name, false, data);
        });
        let a = on(fake.ends(), Kind::Personal, None).unwrap();
        (fake, a, format!("/Meus arquivos/{name}"))
    }

    #[test]
    fn segmented_download_matches_quickxor_and_sends_no_auth() {
        let data = test_data(512 * 1024 + 123);
        let (fake, a, remote) = setup_file("big.bin", &data);
        let (path, file) = temp_rw("ok");
        let mut last = 0u64;
        a.download_file_with(&remote, &file, true, 128 * 1024, fast_cfg(), &mut |n| {
            last = n;
            true
        })
        .unwrap();
        assert_eq!(last, data.len() as u64);
        assert_eq!(std::fs::read(&path).unwrap(), data);
        fake.with(|st| {
            assert!(!st.dl_saw_auth, "Authorization header must not be sent to downloadUrl");
            assert!(st.dl_requests >= 4);
        });
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_rejects_corrupt_hash() {
        let data = test_data(512 * 1024);
        let (fake, a, remote) = setup_file("corrupt.bin", &data);
        fake.with(|st| st.dl_corrupt_body = true);
        let (path, file) = temp_rw("corrupt");
        let err = a.download_file_with(&remote, &file, true, 128 * 1024, fast_cfg(), &mut |_| true).unwrap_err();
        assert!(err.contains("corrupt.bin"), "unexpected error: {err}");
        assert!(err.contains("diferente"), "unexpected error: {err}");
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_takes_over_stalled_segment() {
        let data = test_data(512 * 1024);
        let (fake, a, remote) = setup_file("stalled.bin", &data);
        fake.with(|st| st.dl_stall_first_zero = Some(Duration::from_secs(3)));
        let (path, file) = temp_rw("stalled");
        let started = Instant::now();
        a.download_file_with(&remote, &file, true, 128 * 1024, fast_cfg(), &mut |_| true).unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_millis(1500), "stalled segment was not taken over quickly: {elapsed:?}");
        assert_eq!(std::fs::read(&path).unwrap(), data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_refreshes_expired_url_once() {
        let data = test_data(512 * 1024);
        let (fake, a, remote) = setup_file("expired.bin", &data);
        fake.with(|st| st.dl_expire_first = true);
        let (path, file) = temp_rw("expired");
        a.download_file_with(&remote, &file, true, 128 * 1024, fast_cfg(), &mut |_| true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        fake.with(|st| {
            // 1 initial item_with_url + 1 shared refresh for all concurrent 403s.
            assert_eq!(st.item_gets, 2, "expected exactly one refresh call, saw {} item GETs", st.item_gets);
        });
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_falls_back_when_range_ignored() {
        let data = test_data(512 * 1024 + 77);
        let (fake, a, remote) = setup_file("norange.bin", &data);
        fake.with(|st| st.dl_ignore_range = true);
        let (path, file) = temp_rw("norange");
        a.download_file_with(&remote, &file, true, 128 * 1024, fast_cfg(), &mut |_| true).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn segmented_download_cancels_promptly() {
        let data = test_data(512 * 1024);
        let (fake, a, remote) = setup_file("cancel.bin", &data);
        fake.with(|st| st.dl_stall_first_zero = Some(Duration::from_secs(3)));
        let (path, file) = temp_rw("cancel");
        let saw_progress = AtomicBool::new(false);
        let started = Instant::now();
        let err = a
            .download_file_with(&remote, &file, true, 128 * 1024, fast_cfg(), &mut |_| {
                saw_progress.store(true, Ordering::Relaxed);
                false
            })
            .unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(saw_progress.load(Ordering::Relaxed));
        assert!(started.elapsed() < Duration::from_millis(1500), "cancel took too long: {:?}", started.elapsed());
        drop(file);
        let _ = std::fs::remove_file(path);
    }
}
