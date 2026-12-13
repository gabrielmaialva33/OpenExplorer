//! Downloading a file: MEGA hands out a URL (`g`) to the encrypted bytes, decrypted here with
//! AES-CTR as they arrive and checked against the file's MAC at the end. A connection that drops
//! midway is picked up from where it stopped.

use std::io::{Read, Write};
use std::time::Duration;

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

impl Account {
    /// The file at `path` into `out`.
    pub fn download(&self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let n = self.node(path)?;
        self.download_node(&n, out, progress)
    }

    pub fn download_node(&self, n: &Node, out: &mut dyn Write, progress: Progress) -> Result<()> {
        if n.kind != Kind::File || n.key.len() < 32 {
            return Err(tr!("mega.name_is_a_folder_not", name = n.name));
        }
        let (key, nonce, mac) = split_file_key(&n.key);
        let answer = self.api.run(json!({"a": "g", "g": 1, "ssl": 2, "n": n.handle}))?;
        if let Some(code) = answer.get("e").and_then(Value::as_i64).filter(|c| *c < 0) {
            return Err(crate::api::error_text(code));
        }
        let url = answer.get("g").and_then(Value::as_str).ok_or(t!("mega.mega_didnt_give_the_files"))?.to_string();
        let size = answer.get("s").and_then(Value::as_u64).unwrap_or(n.size);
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
}
