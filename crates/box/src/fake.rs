//! In-process fake of the Box API v2.0 for crate, remote, app, and CLI tests.
//! Enforces strict Box semantics: single-use refresh token rotation, `302` downloads to a
//! pre-signed path that rejects `Authorization` headers, `Range`/`206` with `Content-Range`,
//! `202 Retry-After`, `429`/`503` `Retry-After`, `attributes`-before-`file` multipart uploads,
//! case-insensitive `409 item_name_in_use`, chunked upload session `Digest` checks, and
//! `folder_not_empty` on non-recursive folder deletes.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

use crate::account::Account;
use crate::api::{Api, Hosts, RefreshHook};
use crate::meta::format_iso_seconds;

#[derive(Clone)]
struct Node {
    id: String,
    parent: String,
    name: String,
    dir: bool,
    data: Vec<u8>,
    sha1: String,
    etag: u64,
    modified: i64,
    trashed: bool,
    trashed_at: Option<i64>,
    shared_url: Option<String>,
}

struct Session {
    folder_id: String,
    file_id: Option<String>,
    file_name: String,
    file_size: u64,
    part_size: u64,
    parts: HashMap<u64, Vec<u8>>,
}

struct Db {
    next_id: u64,
    nodes: HashMap<String, Node>,
    sessions: HashMap<String, Session>,
    dl_tokens: HashMap<String, String>,
    access_token: String,
    refresh_token: String,
    used_refresh_tokens: Vec<String>,
    force_401: u32,
    force_status: Vec<(u16, u64)>,
    force_dl_202: u32,
    force_commit_202: u32,
    force_part_status: Option<u16>,
    cut_first_download_at: Option<usize>,
    page_size: usize,
    part_size: u64,
    space_amount: i64,
    space_used: u64,
    events: Vec<Value>,
    calls: Vec<String>,
    aborted_sessions: Vec<String>,
}

impl Db {
    fn new() -> Db {
        let mut nodes = HashMap::new();
        nodes.insert(
            "0".into(),
            Node {
                id: "0".into(),
                parent: String::new(),
                name: "All Files".into(),
                dir: true,
                data: Vec::new(),
                sha1: String::new(),
                etag: 1,
                modified: 1_750_000_000,
                trashed: false,
                trashed_at: None,
                shared_url: None,
            },
        );
        Db {
            next_id: 10,
            nodes,
            sessions: HashMap::new(),
            dl_tokens: HashMap::new(),
            access_token: "access-1".into(),
            refresh_token: "refresh-1".into(),
            used_refresh_tokens: Vec::new(),
            force_401: 0,
            force_status: Vec::new(),
            force_dl_202: 0,
            force_commit_202: 0,
            force_part_status: None,
            cut_first_download_at: None,
            page_size: 1000,
            part_size: 8 * 1024 * 1024,
            space_amount: 10 * 1024 * 1024 * 1024,
            space_used: 0,
            events: Vec::new(),
            calls: Vec::new(),
            aborted_sessions: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> String {
        self.next_id += 1;
        self.next_id.to_string()
    }

    fn find_child(&self, parent: &str, name: &str) -> Option<&Node> {
        let lower = name.to_lowercase();
        self.nodes
            .values()
            .find(|n| !n.trashed && n.parent == parent && n.name.to_lowercase() == lower)
    }

    fn has_children(&self, folder_id: &str) -> bool {
        self.nodes.values().any(|n| !n.trashed && n.parent == folder_id)
    }

    fn path_collection(&self, node: &Node) -> Value {
        let mut chain = Vec::new();
        let mut cur = node.parent.as_str();
        while !cur.is_empty() {
            if let Some(p) = self.nodes.get(cur) {
                chain.push(json!({ "type": "folder", "id": p.id, "name": p.name }));
                cur = p.parent.as_str();
            } else {
                break;
            }
        }
        chain.reverse();
        json!({ "total_count": chain.len(), "entries": chain })
    }

    fn node_json(&self, n: &Node, include_shared: bool) -> Value {
        let mut v = json!({
            "type": if n.dir { "folder" } else { "file" },
            "id": n.id,
            "name": n.name,
            "etag": n.etag.to_string(),
            "modified_at": format_iso_seconds(n.modified),
            "content_modified_at": format_iso_seconds(n.modified),
            "parent": { "type": "folder", "id": n.parent },
            "path_collection": self.path_collection(n),
        });
        if !n.dir {
            v["size"] = json!(n.data.len() as u64);
            v["sha1"] = json!(n.sha1);
        }
        if let Some(t) = n.trashed_at {
            v["trashed_at"] = json!(format_iso_seconds(t));
        }
        if include_shared {
            v["shared_link"] = match &n.shared_url {
                Some(u) => json!({ "url": u, "access": "open" }),
                None => Value::Null,
            };
        }
        v
    }

    fn ensure_folder_path(&mut self, path: &str) -> String {
        let mut parent = "0".to_string();
        for seg in path.split('/').filter(|s| !s.is_empty()) {
            if let Some(existing) = self.find_child(&parent, seg) {
                parent = existing.id.clone();
            } else {
                let id = self.alloc_id();
                self.nodes.insert(
                    id.clone(),
                    Node {
                        id: id.clone(),
                        parent: parent.clone(),
                        name: seg.to_string(),
                        dir: true,
                        data: Vec::new(),
                        sha1: String::new(),
                        etag: 1,
                        modified: 1_750_000_000,
                        trashed: false,
                        trashed_at: None,
                        shared_url: None,
                    },
                );
                parent = id;
            }
        }
        parent
    }

    fn record_event(&mut self, kind: &str, node: &Node) {
        let ev_id = self.events.len() + 1;
        self.events.push(json!({
            "event_id": ev_id.to_string(),
            "event_type": kind,
            "source": {
                "type": if node.dir { "folder" } else { "file" },
                "id": node.id,
                "name": node.name,
                "parent": { "type": "folder", "id": node.parent },
            }
        }));
    }

    fn copy_node_recursive(&mut self, src_id: &str, dst_parent: &str, dst_name: &str) -> Option<String> {
        let (dir, data, sha1, children) = {
            let src = self.nodes.get(src_id)?;
            let kids: Vec<(String, String)> = if src.dir {
                self.nodes
                    .values()
                    .filter(|n| !n.trashed && n.parent == src_id)
                    .map(|n| (n.id.clone(), n.name.clone()))
                    .collect()
            } else {
                Vec::new()
            };
            (src.dir, src.data.clone(), src.sha1.clone(), kids)
        };
        let new_id = self.alloc_id();
        self.nodes.insert(
            new_id.clone(),
            Node {
                id: new_id.clone(),
                parent: dst_parent.to_string(),
                name: dst_name.to_string(),
                dir,
                data,
                sha1,
                etag: 1,
                modified: 1_750_000_000,
                trashed: false,
                trashed_at: None,
                shared_url: None,
            },
        );
        for (kid_id, kid_name) in children {
            let _ = self.copy_node_recursive(&kid_id, &new_id, &kid_name);
        }
        Some(new_id)
    }

    fn set_trashed_recursive(&mut self, id: &str, trashed: bool) {
        let kids: Vec<String> = self
            .nodes
            .values()
            .filter(|n| n.parent == id)
            .map(|n| n.id.clone())
            .collect();
        if let Some(n) = self.nodes.get_mut(id) {
            n.trashed = trashed;
            n.trashed_at = trashed.then_some(1_750_000_100);
        }
        for kid in kids {
            self.set_trashed_recursive(&kid, trashed);
        }
    }

    fn purge_recursive(&mut self, id: &str) {
        let kids: Vec<String> = self
            .nodes
            .values()
            .filter(|n| n.parent == id)
            .map(|n| n.id.clone())
            .collect();
        self.nodes.remove(id);
        for kid in kids {
            self.purge_recursive(&kid);
        }
    }
}

/// Running local Box API v2.0 fake server.
pub struct Fake {
    pub base: String,
    db: Arc<Mutex<Db>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

impl Fake {
    pub fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake Box server");
        listener.set_nonblocking(true).ok();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{}", addr.port());
        let db = Arc::new(Mutex::new(Db::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (db_bg, stop_bg, base_bg) = (Arc::clone(&db), Arc::clone(&stop), base.clone());
        std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let (db_c, base_c) = (Arc::clone(&db_bg), base_bg.clone());
                        std::thread::spawn(move || handle(stream, &db_c, &base_c));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Fake { base, db, stop }
    }

    pub fn account(&self) -> Account {
        let api = Api::fixed(Hosts::all(&self.base), "access-1").short_waits();
        Account::open("ana@exemplo.com".into(), "Ana".into(), "u-1".into(), api)
    }

    pub fn account_with_refresh(&self, on_refresh: Option<RefreshHook>) -> Account {
        let api = Api::logged_in(Hosts::all(&self.base), "cid", "csec", "refresh-1", "access-1", 3600, on_refresh).short_waits();
        Account::open("ana@exemplo.com".into(), "Ana".into(), "u-1".into(), api)
    }

    pub fn put_file(&self, path_in_all_files: &str, bytes: &[u8]) {
        let mut db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        let trimmed = path_in_all_files.trim_matches('/');
        let (parent_path, name) = match trimmed.rsplit_once('/') {
            Some((p, n)) => (p, n),
            None => ("", trimmed),
        };
        let parent = db.ensure_folder_path(parent_path);
        let sha1 = hex::encode(Sha1::digest(bytes));
        if let Some(id) = db.find_child(&parent, name).map(|n| n.id.clone()) {
            let n = db.nodes.get_mut(&id).unwrap();
            n.data = bytes.to_vec();
            n.sha1 = sha1;
            n.etag += 1;
            return;
        }
        let id = db.alloc_id();
        db.nodes.insert(
            id.clone(),
            Node {
                id,
                parent,
                name: name.to_string(),
                dir: false,
                data: bytes.to_vec(),
                sha1,
                etag: 1,
                modified: 1_750_000_000,
                trashed: false,
                trashed_at: None,
                shared_url: None,
            },
        );
    }

    pub fn make_dir(&self, path_in_all_files: &str) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).ensure_folder_path(path_in_all_files);
    }

    pub fn has(&self, path_in_all_files: &str) -> bool {
        let db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        let mut parent = "0".to_string();
        for seg in path_in_all_files.split('/').filter(|s| !s.is_empty()) {
            let Some(n) = db.find_child(&parent, seg) else { return false };
            parent = n.id.clone();
        }
        true
    }

    pub fn set_quota(&self, used: u64, amount: i64) {
        let mut db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        db.space_used = used;
        db.space_amount = amount;
    }

    pub fn set_page_size(&self, size: usize) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).page_size = size.max(1);
    }

    pub fn set_part_size(&self, size: u64) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).part_size = size.max(1);
    }

    pub fn fail_upload_parts(&self, status: Option<u16>) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).force_part_status = status;
    }

    pub fn force_401(&self, count: u32) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).force_401 = count;
    }

    pub fn force_status(&self, status: u16, retry_after: u64, count: u32) {
        let mut db = self.db.lock().unwrap_or_else(PoisonError::into_inner);
        for _ in 0..count {
            db.force_status.push((status, retry_after));
        }
    }

    pub fn force_download_202(&self, count: u32) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).force_dl_202 = count;
    }

    pub fn force_commit_202(&self, count: u32) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).force_commit_202 = count;
    }

    pub fn cut_first_download_at(&self, bytes: usize) {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).cut_first_download_at = Some(bytes);
    }

    pub fn current_refresh_token(&self) -> String {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).refresh_token.clone()
    }

    pub fn aborted_sessions(&self) -> usize {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).aborted_sessions.len()
    }

    pub fn calls(&self) -> Vec<String> {
        self.db.lock().unwrap_or_else(PoisonError::into_inner).calls.clone()
    }
}

struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Option<Req> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let (path, query_str) = target.split_once('?').unwrap_or((&target, ""));
    let mut query = HashMap::new();
    for pair in query_str.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded = percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned();
        query.insert(k.to_string(), decoded);
    }
    let mut headers = HashMap::new();
    let mut content_len = 0usize;
    let mut chunked = false;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vl = v.trim().to_string();
            if kl == "content-length" {
                content_len = vl.parse().unwrap_or(0);
            } else if kl == "transfer-encoding" && vl.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            headers.insert(kl, vl);
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let mut sz_line = String::new();
            if reader.read_line(&mut sz_line).ok()? == 0 {
                break;
            }
            let sz = usize::from_str_radix(sz_line.trim(), 16).unwrap_or(0);
            if sz == 0 {
                let _ = reader.read_line(&mut sz_line);
                break;
            }
            let start = body.len();
            body.resize(start + sz, 0);
            reader.read_exact(&mut body[start..]).ok()?;
            let mut crlf = [0u8; 2];
            let _ = reader.read_exact(&mut crlf);
        }
    } else if content_len > 0 {
        body.resize(content_len, 0);
        reader.read_exact(&mut body).ok()?;
    }
    Some(Req { method, path: path.to_string(), query, headers, body })
}

fn write_resp(stream: &mut TcpStream, status: u16, reason: &str, headers: &[(&str, String)], body: &[u8]) {
    let _ = write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in headers {
        let _ = write!(stream, "{k}: {v}\r\n");
    }
    let _ = stream.write_all(b"\r\n");
    let _ = stream.write_all(body);
}

fn write_json(stream: &mut TcpStream, status: u16, val: &Value) {
    let text = val.to_string();
    write_resp(stream, status, "OK", &[("Content-Type", "application/json".into())], text.as_bytes());
}

fn err_json(stream: &mut TcpStream, status: u16, code: &str, message: &str, context_info: Value) {
    write_json(stream, status, &json!({ "type": "error", "status": status, "code": code, "message": message, "context_info": context_info }));
}

fn parse_form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).map(|(k, v)| (k.into_owned(), v.into_owned())).collect()
}

fn parse_multipart(ct: &str, body: &[u8]) -> Result<(Value, Vec<u8>), &'static str> {
    let boundary = ct
        .split(';')
        .find_map(|p| p.trim().strip_prefix("boundary="))
        .map(|b| b.trim_matches('"'))
        .ok_or("missing_boundary")?;
    let delim = format!("--{boundary}").into_bytes();
    let mut parts = Vec::new();
    let mut pos = 0;
    while let Some(rel) = body[pos..].windows(delim.len()).position(|w| w == delim.as_slice()) {
        let start = pos + rel + delim.len();
        if body[start..].starts_with(b"--") {
            break;
        }
        let content_start = if body[start..].starts_with(b"\r\n") { start + 2 } else { start };
        let next_rel = body[content_start..].windows(delim.len()).position(|w| w == delim.as_slice()).ok_or("bad_multipart")?;
        let mut end = content_start + next_rel;
        if end >= 2 && &body[end - 2..end] == b"\r\n" {
            end -= 2;
        }
        parts.push(&body[content_start..end]);
        pos = content_start + next_rel;
    }
    let mut order = Vec::new();
    let mut attrs = Value::Null;
    let mut file_bytes = Vec::new();
    for p in parts {
        let sep = p.windows(4).position(|w| w == b"\r\n\r\n").ok_or("bad_part")?;
        let head = String::from_utf8_lossy(&p[..sep]);
        let data = &p[sep + 4..];
        if head.contains("name=\"attributes\"") {
            order.push("attributes");
            attrs = serde_json::from_slice(data).map_err(|_| "bad_attrs")?;
        } else if head.contains("name=\"file\"") {
            order.push("file");
            file_bytes = data.to_vec();
        }
    }
    if order.len() < 2 || order[0] != "attributes" {
        return Err("metadata_after_file_contents");
    }
    Ok((attrs, file_bytes))
}

fn handle(mut stream: TcpStream, db: &Arc<Mutex<Db>>, base: &str) {
    let Some(req) = read_request(&mut stream) else { return };
    {
        let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
        g.calls.push(format!("{} {}", req.method, req.path));
    }

    if req.path == "/oauth2/token" && req.method == "POST" {
        return handle_token(&mut stream, db, &req);
    }
    if req.path == "/oauth2/revoke" && req.method == "POST" {
        return write_resp(&mut stream, 200, "OK", &[], b"");
    }
    if let Some(tok) = req.path.strip_prefix("/dl/") {
        return handle_download_blob(&mut stream, db, &req, tok);
    }

    // Check faults and bearer auth for all /2.0/ and /api/2.0/ routes.
    {
        let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
        if !g.force_status.is_empty() {
            let (st, wait) = g.force_status.remove(0);
            return write_resp(&mut stream, st, "Retry", &[("Retry-After", wait.to_string())], b"{}");
        }
        let expected = format!("Bearer {}", g.access_token);
        if g.force_401 > 0 {
            g.force_401 -= 1;
            return write_resp(&mut stream, 401, "Unauthorized", &[], b"{\"error\":\"invalid_token\"}");
        }
        if req.headers.get("authorization").map(String::as_str) != Some(expected.as_str()) {
            return write_resp(&mut stream, 401, "Unauthorized", &[], b"{\"error\":\"invalid_token\"}");
        }
    }

    let path = req.path.strip_prefix("/api/2.0").or_else(|| req.path.strip_prefix("/2.0")).unwrap_or(&req.path);
    match (req.method.as_str(), path) {
        ("GET", "/users/me") => {
            let g = db.lock().unwrap_or_else(PoisonError::into_inner);
            write_json(&mut stream, 200, &json!({
                "type": "user", "id": "u-1", "name": "Ana", "login": "ana@exemplo.com",
                "space_amount": g.space_amount, "space_used": g.space_used, "max_upload_size": 5_368_709_120u64,
            }));
        }
        ("GET", "/folders/trash/items") => handle_list_trash(&mut stream, db, &req),
        ("GET", p) if p.starts_with("/folders/") && p.ends_with("/items") => {
            let id = &p["/folders/".len()..p.len() - "/items".len()];
            handle_list_folder(&mut stream, db, &req, id);
        }
        ("POST", "/folders") => handle_mkdir(&mut stream, db, &req),
        ("GET", "/events") => {
            let g = db.lock().unwrap_or_else(PoisonError::into_inner);
            let pos: usize = req.query.get("stream_position").and_then(|s| s.parse().ok()).unwrap_or(g.events.len());
            let entries: Vec<Value> = g.events.iter().skip(pos).cloned().collect();
            write_json(&mut stream, 200, &json!({ "next_stream_position": g.events.len(), "entries": entries }));
        }
        ("POST", "/files/content") => handle_direct_upload(&mut stream, db, &req, None),
        ("POST", p) if p.starts_with("/files/") && p.ends_with("/content") => {
            let fid = &p["/files/".len()..p.len() - "/content".len()];
            handle_direct_upload(&mut stream, db, &req, Some(fid));
        }
        ("POST", "/files/upload_sessions") => handle_create_session(&mut stream, db, base, &req, None),
        ("POST", p) if p.starts_with("/files/") && p.ends_with("/upload_sessions") => {
            let fid = &p["/files/".len()..p.len() - "/upload_sessions".len()];
            handle_create_session(&mut stream, db, base, &req, Some(fid));
        }
        ("PUT", p) if p.starts_with("/files/upload_sessions/") => {
            let sid = &p["/files/upload_sessions/".len()..];
            handle_upload_part(&mut stream, db, &req, sid);
        }
        ("POST", p) if p.starts_with("/files/upload_sessions/") && p.ends_with("/commit") => {
            let sid = &p["/files/upload_sessions/".len()..p.len() - "/commit".len()];
            handle_commit_session(&mut stream, db, &req, sid);
        }
        ("DELETE", p) if p.starts_with("/files/upload_sessions/") => {
            let sid = &p["/files/upload_sessions/".len()..];
            let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
            g.sessions.remove(sid);
            g.aborted_sessions.push(sid.to_string());
            write_resp(&mut stream, 204, "No Content", &[], b"");
        }
        ("GET", p) if p.starts_with("/files/") && p.ends_with("/content") => {
            let fid = &p["/files/".len()..p.len() - "/content".len()];
            handle_download_redirect(&mut stream, db, base, fid);
        }
        ("GET", p) if p.starts_with("/files/") || p.starts_with("/folders/") => {
            let id = p.split('/').nth(2).unwrap_or("");
            let g = db.lock().unwrap_or_else(PoisonError::into_inner);
            match g.nodes.get(id) {
                Some(n) => write_json(&mut stream, 200, &g.node_json(n, true)),
                None => err_json(&mut stream, 404, "not_found", "Not Found", Value::Null),
            }
        }
        ("PUT", p) if p.starts_with("/files/") || p.starts_with("/folders/") => {
            let id = p.split('/').nth(2).unwrap_or("");
            handle_update_item(&mut stream, db, &req, id);
        }
        ("POST", p) if (p.starts_with("/files/") || p.starts_with("/folders/")) && p.ends_with("/copy") => {
            let id = p.split('/').nth(2).unwrap_or("");
            handle_copy_item(&mut stream, db, &req, id);
        }
        ("POST", p) if p.starts_with("/files/") || p.starts_with("/folders/") => {
            let id = p.split('/').nth(2).unwrap_or("");
            handle_restore_item(&mut stream, db, id);
        }
        ("DELETE", p) if (p.starts_with("/files/") || p.starts_with("/folders/")) && p.ends_with("/trash") => {
            let id = p.split('/').nth(2).unwrap_or("");
            let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
            if !g.nodes.get(id).is_some_and(|n| n.trashed) {
                return err_json(&mut stream, 404, "not_found", "Not Found", Value::Null);
            }
            g.purge_recursive(id);
            write_resp(&mut stream, 204, "No Content", &[], b"");
        }
        ("DELETE", p) if p.starts_with("/files/") || p.starts_with("/folders/") => {
            let is_folder = p.starts_with("/folders/");
            let id = p.split('/').nth(2).unwrap_or("");
            let recursive = req.query.get("recursive").is_some_and(|v| v == "true");
            let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
            if !g.nodes.get(id).is_some_and(|n| !n.trashed) {
                return err_json(&mut stream, 404, "not_found", "Not Found", Value::Null);
            }
            if is_folder && !recursive && g.has_children(id) {
                return err_json(&mut stream, 400, "folder_not_empty", "Folder not empty", Value::Null);
            }
            g.set_trashed_recursive(id, true);
            if let Some(node) = g.nodes.get(id).cloned() {
                g.record_event("ITEM_TRASH", &node);
            }
            write_resp(&mut stream, 204, "No Content", &[], b"");
        }
        _ => err_json(&mut stream, 404, "not_found", "Unknown route", Value::Null),
    }
}

fn handle_token(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req) {
    let form = parse_form(&req.body);
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if form.get("grant_type").map(String::as_str) == Some("refresh_token") {
        let presented = form.get("refresh_token").map(String::as_str).unwrap_or("");
        if g.used_refresh_tokens.iter().any(|r| r == presented) || presented != g.refresh_token {
            return write_json(stream, 400, &json!({ "error": "invalid_grant", "error_description": "Refresh token expired or reused" }));
        }
        g.used_refresh_tokens.push(presented.to_string());
        let n = g.used_refresh_tokens.len() + 1;
        g.access_token = format!("access-{n}");
        g.refresh_token = format!("refresh-{n}");
        g.force_401 = 0;
        return write_json(stream, 200, &json!({
            "access_token": g.access_token,
            "refresh_token": g.refresh_token,
            "expires_in": 3600,
            "token_type": "bearer",
        }));
    }
    write_json(stream, 200, &json!({
        "access_token": g.access_token,
        "refresh_token": g.refresh_token,
        "expires_in": 3600,
        "token_type": "bearer",
    }));
}

fn handle_list_folder(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, id: &str) {
    let g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if !g.nodes.get(id).is_some_and(|n| n.dir && !n.trashed) {
        return err_json(stream, 404, "not_found", "Folder not found", Value::Null);
    }
    let mut items: Vec<&Node> = g.nodes.values().filter(|n| !n.trashed && n.parent == id).collect();
    items.sort_by_key(|a| a.name.to_lowercase());
    let limit = req.query.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(g.page_size).min(g.page_size);
    let use_marker = req.query.get("usemarker").is_some_and(|v| v == "true");
    let start = if use_marker {
        req.query.get("marker").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0)
    } else {
        req.query.get("offset").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0)
    };
    let end = (start + limit).min(items.len());
    let entries: Vec<Value> = items[start..end].iter().map(|n| g.node_json(n, false)).collect();
    let resp = if use_marker {
        let mut r = json!({ "entries": entries, "limit": limit });
        if end < items.len() {
            r["next_marker"] = json!(end.to_string());
        }
        r
    } else {
        json!({ "total_count": items.len(), "entries": entries, "limit": limit, "offset": start })
    };
    write_json(stream, 200, &resp);
}

fn handle_list_trash(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req) {
    let g = db.lock().unwrap_or_else(PoisonError::into_inner);
    let mut items: Vec<&Node> = g.nodes.values().filter(|n| n.trashed && !g.nodes.get(&n.parent).is_some_and(|p| p.trashed)).collect();
    items.sort_by_key(|a| a.name.to_lowercase());
    let limit = req.query.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(g.page_size).min(g.page_size);
    let start = req.query.get("marker").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
    let end = (start + limit).min(items.len());
    let entries: Vec<Value> = items[start..end].iter().map(|n| g.node_json(n, false)).collect();
    let mut resp = json!({ "total_count": items.len(), "entries": entries });
    if end < items.len() {
        resp["next_marker"] = json!(end.to_string());
    }
    write_json(stream, 200, &resp);
}

fn handle_mkdir(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req) {
    let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let Some(name) = v.get("name").and_then(Value::as_str) else {
        return err_json(stream, 400, "item_name_invalid", "Missing name", Value::Null);
    };
    let parent = v.pointer("/parent/id").and_then(Value::as_str).unwrap_or("0").to_string();
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(ex) = g.find_child(&parent, name) {
        let info = json!({ "conflicts": [{ "type": if ex.dir { "folder" } else { "file" }, "id": ex.id, "name": ex.name }] });
        return err_json(stream, 409, "item_name_in_use", "Item already exists", info);
    }
    let id = g.alloc_id();
    let node = Node {
        id: id.clone(), parent, name: name.to_string(), dir: true, data: Vec::new(), sha1: String::new(),
        etag: 1, modified: 1_750_000_000, trashed: false, trashed_at: None, shared_url: None,
    };
    let out = g.node_json(&node, false);
    g.record_event("ITEM_CREATE", &node);
    g.nodes.insert(id, node);
    write_json(stream, 201, &out);
}

fn handle_update_item(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, id: &str) {
    let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((cur_parent, cur_name)) = g.nodes.get(id).filter(|n| !n.trashed).map(|n| (n.parent.clone(), n.name.clone())) else {
        return err_json(stream, 404, "not_found", "Not Found", Value::Null);
    };
    let new_parent = v.pointer("/parent/id").and_then(Value::as_str).unwrap_or(&cur_parent).to_string();
    let new_name = v.get("name").and_then(Value::as_str).unwrap_or(&cur_name).to_string();
    if let Some(ex) = g.find_child(&new_parent, &new_name)
        && ex.id != id
    {
        return err_json(stream, 409, "item_name_in_use", "Conflict", Value::Null);
    }
    let node = g.nodes.get_mut(id).unwrap();
    node.parent = new_parent;
    node.name = new_name;
    node.etag += 1;
    if let Some(sl) = v.get("shared_link") {
        node.shared_url = if sl.is_null() { None } else { Some(format!("https://app.box.com/s/{id}")) };
    }
    let snap = Node {
        id: node.id.clone(), parent: node.parent.clone(), name: node.name.clone(), dir: node.dir,
        data: Vec::new(), sha1: node.sha1.clone(), etag: node.etag, modified: node.modified,
        trashed: node.trashed, trashed_at: node.trashed_at, shared_url: node.shared_url.clone(),
    };
    let out = g.node_json(g.nodes.get(id).unwrap(), true);
    g.record_event("ITEM_RENAME", &snap);
    write_json(stream, 200, &out);
}

fn handle_copy_item(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, id: &str) {
    let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((cur_parent, cur_name)) = g.nodes.get(id).filter(|n| !n.trashed).map(|n| (n.parent.clone(), n.name.clone())) else {
        return err_json(stream, 404, "not_found", "Not Found", Value::Null);
    };
    let dst_parent = v.pointer("/parent/id").and_then(Value::as_str).unwrap_or(&cur_parent).to_string();
    let dst_name = v.get("name").and_then(Value::as_str).unwrap_or(&cur_name).to_string();
    if g.find_child(&dst_parent, &dst_name).is_some() {
        return err_json(stream, 409, "item_name_in_use", "Conflict", Value::Null);
    }
    let new_id = g.copy_node_recursive(id, &dst_parent, &dst_name).unwrap();
    let out = g.node_json(g.nodes.get(&new_id).unwrap(), false);
    write_json(stream, 201, &out);
}

fn handle_restore_item(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, id: &str) {
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if !g.nodes.get(id).is_some_and(|n| n.trashed) {
        return err_json(stream, 404, "not_found", "Not Found", Value::Null);
    }
    g.set_trashed_recursive(id, false);
    let out = g.node_json(g.nodes.get(id).unwrap(), false);
    write_json(stream, 201, &out);
}

fn handle_direct_upload(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, file_id: Option<&str>) {
    let ct = req.headers.get("content-type").map(String::as_str).unwrap_or("");
    let (attrs, bytes) = match parse_multipart(ct, &req.body) {
        Ok(v) => v,
        Err("metadata_after_file_contents") => return err_json(stream, 400, "metadata_after_file_contents", "attributes must precede file", Value::Null),
        Err(e) => return err_json(stream, 400, e, e, Value::Null),
    };
    let name = attrs.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    let sha1 = hex::encode(Sha1::digest(&bytes));
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    let id = match file_id {
        Some(fid) => {
            let Some(n) = g.nodes.get_mut(fid) else {
                return err_json(stream, 404, "not_found", "Not Found", Value::Null);
            };
            n.data = bytes;
            n.sha1 = sha1;
            n.etag += 1;
            if !name.is_empty() { n.name = name; }
            fid.to_string()
        }
        None => {
            let parent = attrs.pointer("/parent/id").and_then(Value::as_str).unwrap_or("0").to_string();
            if let Some(ex) = g.find_child(&parent, &name) {
                let info = json!({ "conflicts": { "type": if ex.dir { "folder" } else { "file" }, "id": ex.id, "name": ex.name } });
                return err_json(stream, 409, "item_name_in_use", "Item already exists", info);
            }
            let new_id = g.alloc_id();
            g.nodes.insert(new_id.clone(), Node {
                id: new_id.clone(), parent, name, dir: false, data: bytes, sha1,
                etag: 1, modified: 1_750_000_000, trashed: false, trashed_at: None, shared_url: None,
            });
            new_id
        }
    };
    let out = g.node_json(g.nodes.get(&id).unwrap(), false);
    write_json(stream, 201, &json!({ "total_count": 1, "entries": [out] }));
}

fn handle_create_session(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, base: &str, req: &Req, file_id: Option<&str>) {
    let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let file_name = v.get("file_name").and_then(Value::as_str).unwrap_or("").to_string();
    let file_size = v.get("file_size").and_then(Value::as_u64).unwrap_or(0);
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    let folder_id = match file_id {
        Some(fid) => match g.nodes.get(fid) {
            Some(n) => n.parent.clone(),
            None => return err_json(stream, 404, "not_found", "Not Found", Value::Null),
        },
        None => {
            let pid = v.get("folder_id").and_then(Value::as_str).unwrap_or("0").to_string();
            if let Some(ex) = g.find_child(&pid, &file_name) {
                let info = json!({ "conflicts": [{ "type": if ex.dir { "folder" } else { "file" }, "id": ex.id, "name": ex.name }] });
                return err_json(stream, 409, "item_name_in_use", "Conflict", info);
            }
            pid
        }
    };
    let sid = format!("sess-{}", g.alloc_id());
    let part_size = g.part_size;
    let total_parts = file_size.div_ceil(part_size);
    g.sessions.insert(sid.clone(), Session { folder_id, file_id: file_id.map(str::to_string), file_name, file_size, part_size, parts: HashMap::new() });
    write_json(stream, 201, &json!({
        "id": sid, "part_size": part_size, "total_parts": total_parts, "num_parts_processed": 0,
        "session_endpoints": {
            "upload_part": format!("{base}/api/2.0/files/upload_sessions/{sid}"),
            "commit": format!("{base}/api/2.0/files/upload_sessions/{sid}/commit"),
            "abort": format!("{base}/api/2.0/files/upload_sessions/{sid}"),
        }
    }));
}

fn handle_upload_part(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, sid: &str) {
    let range = req.headers.get("content-range").map(String::as_str).unwrap_or("");
    let digest = req.headers.get("digest").map(String::as_str).unwrap_or("");
    let got_raw: [u8; 20] = Sha1::digest(&req.body).into();
    let expected_digest = format!("sha={}", base64::engine::general_purpose::STANDARD.encode(got_raw));
    if digest != expected_digest {
        return err_json(stream, 400, "bad_digest", "Part digest mismatch", Value::Null);
    }
    let Some(offset) = range.strip_prefix("bytes ").and_then(|r| r.split_once('-')).and_then(|(s, _)| s.parse::<u64>().ok()) else {
        return err_json(stream, 400, "invalid_request_parameters", "Invalid Content-Range", Value::Null);
    };
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(status) = g.force_part_status {
        return err_json(stream, status, "unauthorized", "Part upload rejected", Value::Null);
    }
    let Some(sess) = g.sessions.get_mut(sid) else {
        return err_json(stream, 404, "not_found", "Session not found", Value::Null);
    };
    if offset % sess.part_size != 0 {
        return err_json(stream, 400, "invalid_request_parameters", "Bad part offset", Value::Null);
    }
    sess.parts.insert(offset, req.body.clone());
    let sha1_hex = hex::encode(got_raw);
    write_json(stream, 200, &json!({ "part": { "part_id": format!("P{offset}"), "offset": offset, "size": req.body.len(), "sha1": sha1_hex } }));
}

fn handle_commit_session(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, sid: &str) {
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if g.force_commit_202 > 0 {
        g.force_commit_202 -= 1;
        return write_resp(stream, 202, "Accepted", &[("Retry-After", "1".into())], b"");
    }
    let Some(sess) = g.sessions.remove(sid) else {
        return err_json(stream, 404, "not_found", "Session not found", Value::Null);
    };
    let mut offsets: Vec<u64> = sess.parts.keys().copied().collect();
    offsets.sort_unstable();
    let mut full = Vec::with_capacity(sess.file_size as usize);
    for off in offsets {
        if let Some(chunk) = sess.parts.get(&off) {
            full.extend_from_slice(chunk);
        }
    }
    let full_raw: [u8; 20] = Sha1::digest(&full).into();
    let expected_digest = format!("sha={}", base64::engine::general_purpose::STANDARD.encode(full_raw));
    if req.headers.get("digest").map(String::as_str) != Some(expected_digest.as_str()) {
        return err_json(stream, 400, "bad_digest", "Commit digest mismatch", Value::Null);
    }
    let sha1 = hex::encode(full_raw);
    let id = match sess.file_id {
        Some(fid) => {
            let n = g.nodes.get_mut(&fid).unwrap();
            n.data = full;
            n.sha1 = sha1;
            n.etag += 1;
            fid
        }
        None => {
            let new_id = g.alloc_id();
            g.nodes.insert(new_id.clone(), Node {
                id: new_id.clone(), parent: sess.folder_id, name: sess.file_name, dir: false, data: full,
                sha1, etag: 1, modified: 1_750_000_000, trashed: false, trashed_at: None, shared_url: None,
            });
            new_id
        }
    };
    let out = g.node_json(g.nodes.get(&id).unwrap(), false);
    write_json(stream, 201, &json!({ "total_count": 1, "entries": [out] }));
}

fn handle_download_redirect(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, base: &str, fid: &str) {
    let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
    if g.force_dl_202 > 0 {
        g.force_dl_202 -= 1;
        return write_resp(stream, 202, "Accepted", &[("Retry-After", "1".into())], b"");
    }
    if !g.nodes.get(fid).is_some_and(|n| !n.dir && !n.trashed) {
        return err_json(stream, 404, "not_found", "File not found", Value::Null);
    }
    let tok = format!("dltok-{}", g.alloc_id());
    g.dl_tokens.insert(tok.clone(), fid.to_string());
    write_resp(stream, 302, "Found", &[("Location", format!("{base}/dl/{tok}"))], b"");
}

fn handle_download_blob(stream: &mut TcpStream, db: &Arc<Mutex<Db>>, req: &Req, tok: &str) {
    if req.headers.contains_key("authorization") {
        return err_json(stream, 400, "invalid_request_parameters", "Authorization header MUST NOT be forwarded to download host", Value::Null);
    }
    let (data, cut_at) = {
        let mut g = db.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(fid) = g.dl_tokens.get(tok).cloned() else {
            return err_json(stream, 404, "not_found", "Invalid download token", Value::Null);
        };
        let Some(n) = g.nodes.get(&fid) else {
            return err_json(stream, 404, "not_found", "File gone", Value::Null);
        };
        (n.data.clone(), g.cut_first_download_at.take())
    };
    let total = data.len();
    let (status, reason, slice, extra) = if let Some(rh) = req.headers.get("range")
        && let Some(spec) = rh.strip_prefix("bytes=")
    {
        let (s, e) = spec.split_once('-').unwrap_or((spec, ""));
        let start = s.parse::<usize>().unwrap_or(0).min(total);
        let end = if e.is_empty() { total } else { (e.parse::<usize>().unwrap_or(total - 1) + 1).min(total) };
        let cr = format!("bytes {start}-{}/{total}", end.saturating_sub(1));
        (206, "Partial Content", &data[start..end], vec![("Content-Range", cr)])
    } else {
        (200, "OK", &data[..], Vec::new())
    };
    if let Some(cut) = cut_at {
        let cut = cut.min(slice.len());
        let _ = write!(stream, "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", slice.len());
        for (k, v) in &extra {
            let _ = write!(stream, "{k}: {v}\r\n");
        }
        let _ = stream.write_all(b"\r\n");
        let _ = stream.write_all(&slice[..cut]);
        let _ = stream.flush();
        return;
    }
    write_resp(stream, status, reason, &extra, slice);
}
