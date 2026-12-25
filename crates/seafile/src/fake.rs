//! In-process Seafile REST API (v2/v2.1 + `seafhttp`) stand-in server for tests.
//!
//! Serves `/api2/server-info/`, `/api2/auth-token/` (normal + 2FA `X-SEAFILE-OTP`),
//! `/api2/account/info/`, `/api2/repos/`, `POST /api2/repos/{id}/` (encrypted unlock + 440 TTL
//! expiry simulation), `/api/v2.1/repos/{id}/dir/`, mkdir/rename/delete/batch-delete/
//! sync-batch-copy/sync-batch-move, `reuse=1` download links + `Range` 206 + dropped mid-stream
//! connections, single & chunked `Content-Range` multipart uploads, and `429 Retry-After`.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use crate::account::Account;
use crate::api::Api;

#[derive(Clone)]
struct FakeNode {
    is_dir: bool,
    data: Vec<u8>,
    mtime: i64,
    oid: String,
}

impl FakeNode {
    fn file(data: Vec<u8>, mtime: i64) -> FakeNode {
        let oid = format!("blob-{}-{}", data.len(), data.first().copied().unwrap_or(0));
        FakeNode { is_dir: false, data, mtime, oid }
    }

    fn dir(mtime: i64) -> FakeNode {
        FakeNode { is_dir: true, data: Vec::new(), mtime, oid: "dir-oid".into() }
    }
}

#[derive(Clone)]
struct FakeRepo {
    id: String,
    name: String,
    permission: String,
    encrypted: bool,
    password: Option<String>,
    unlocked: bool,
    is_virtual: bool,
    commit: u64,
    /// Inner paths starting with `/` (excluding `/` itself).
    nodes: BTreeMap<String, FakeNode>,
}

impl FakeRepo {
    fn new(id: &str, name: &str) -> FakeRepo {
        FakeRepo {
            id: id.into(),
            name: name.into(),
            permission: "rw".into(),
            encrypted: false,
            password: None,
            unlocked: true,
            is_virtual: false,
            commit: 1,
            nodes: BTreeMap::new(),
        }
    }

    fn head_commit_id(&self) -> String {
        format!("{:040x}", self.commit)
    }

    fn bump(&mut self) {
        self.commit += 1;
    }

    fn dir_entries(&self, dir_path: &str) -> Option<Vec<(String, &FakeNode)>> {
        let dir = norm_inner(dir_path);
        if dir != "/" && !self.nodes.get(&dir).is_some_and(|n| n.is_dir) {
            return None;
        }
        let prefix = if dir == "/" { "/".to_string() } else { format!("{dir}/") };
        let mut out = Vec::new();
        for (p, n) in &self.nodes {
            if let Some(rest) = p.strip_prefix(&prefix)
                && !rest.is_empty()
                && !rest.contains('/')
            {
                out.push((rest.to_string(), n));
            }
        }
        Some(out)
    }

    fn ensure_parents(&mut self, inner: &str) {
        let mut cur = String::new();
        let segs: Vec<&str> = inner.split('/').filter(|s| !s.is_empty()).collect();
        for seg in segs.iter().take(segs.len().saturating_sub(1)) {
            cur.push('/');
            cur.push_str(seg);
            self.nodes.entry(cur.clone()).or_insert_with(|| FakeNode::dir(1_700_000_000));
        }
    }
}

struct DownloadToken {
    repo_id: String,
    inner: String,
    reuse: bool,
    used: bool,
}

struct UploadToken {
    repo_id: String,
    parent_dir: String,
    /// In-flight chunked uploads keyed by filename: assembled bytes + expected total.
    chunks: HashMap<String, (Vec<u8>, u64)>,
}

struct State {
    token: String,
    username: String,
    password: String,
    /// If `Some(code)`, `/api2/auth-token/` requires `X-SEAFILE-OTP: <code>`.
    otp_code: Option<String>,
    /// Whether 2FA challenge sends `X-SEAFILE-OTP: required` header (in addition to body).
    otp_header: bool,
    /// Whether 2FA challenge sends `non_field_errors` body (disable to test header-only).
    otp_body: bool,
    /// Also send `X-SEAFILE-OTP: required` header when OTP is invalid.
    otp_header_on_invalid: bool,
    /// Duplicate repo entries in `/api2/repos/` response to test client deduplication.
    duplicate_repo_in_listing: bool,
    usage: u64,
    total: i64,
    repos: Vec<FakeRepo>,
    download_tokens: HashMap<String, DownloadToken>,
    upload_tokens: HashMap<String, UploadToken>,
    next_tok: u64,
    calls: Vec<String>,
    /// Next N authenticated calls return 429.
    throttle_header: usize,
    throttle_drf: usize,
    throttled: usize,
    /// Drop connection once on `seafhttp/files` after writing this many bytes.
    cut_download_at: Option<usize>,
    /// Ignore `Range` header on `seafhttp/files` and send `200 OK` from byte 0.
    ignore_range: bool,
    /// Advertise `Accept-Ranges: none` on `HEAD /seafhttp/files/...`.
    no_accept_ranges: bool,
    /// Sleep once before answering the first ranged `GET /seafhttp/files/...` (simulates stalled segment).
    stall_first_range: Option<Duration>,
    /// Count of `HEAD` requests seen on `seafhttp/files`.
    download_heads: usize,
    /// Expire the first download token after its first request so client must refresh link.
    expire_download_after_first: bool,
    /// Override the URL returned by `/upload-link/` (for cross-origin secret-leak test).
    upload_link_override: Option<String>,
    /// Recorded `Range` headers seen on `seafhttp/files`.
    download_ranges: Vec<String>,
    /// Recorded whether `Authorization` was ever sent to `seafhttp/files`.
    download_saw_auth: bool,
    /// Recorded `Content-Range` headers seen on `seafhttp/upload-api`.
    upload_ranges: Vec<String>,
}

impl Default for State {
    fn default() -> State {
        let r = FakeRepo::new("repo-default-1", "My Library");
        State {
            token: "0123456789abcdef0123456789abcdef01234567".into(),
            username: "ana@exemplo.com".into(),
            password: "secret".into(),
            otp_code: None,
            otp_header: true,
            otp_body: true,
            otp_header_on_invalid: false,
            duplicate_repo_in_listing: false,
            usage: 512 * 1024 * 1024,
            total: 10 * 1024 * 1024 * 1024,
            repos: vec![r],
            download_tokens: HashMap::new(),
            upload_tokens: HashMap::new(),
            next_tok: 1,
            calls: Vec::new(),
            throttle_header: 0,
            throttle_drf: 0,
            throttled: 0,
            cut_download_at: None,
            ignore_range: false,
            no_accept_ranges: false,
            stall_first_range: None,
            download_heads: 0,
            expire_download_after_first: false,
            upload_link_override: None,
            download_ranges: Vec::new(),
            download_saw_auth: false,
            upload_ranges: Vec::new(),
        }
    }
}

fn norm_inner(p: &str) -> String {
    let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() { "/".into() } else { format!("/{}", segs.join("/")) }
}

/// Stand-in Seafile server on `127.0.0.1:<port>`, serving until dropped.
pub struct Fake {
    pub base: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(addr) = self.base.strip_prefix("http://") {
            let _ = TcpStream::connect(addr);
        }
    }
}

impl Fake {
    pub fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake seafile");
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let st = state.clone();
        let flag = stop.clone();
        let base_srv = base.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(s) = stream {
                    let st = st.clone();
                    let base_srv = base_srv.clone();
                    std::thread::spawn(move || handle_conn(s, &st, &base_srv));
                }
            }
        });
        Fake { base, state, stop }
    }

    pub fn token(&self) -> String {
        self.state.lock().unwrap().token.clone()
    }

    pub fn account(&self) -> Account {
        let st = self.state.lock().unwrap();
        let id = crate::store::account_id(&self.base, &st.username).unwrap();
        let api = Api::new(&self.base, &st.token).unwrap().with_fast_backoff();
        Account::new(id, self.base.clone(), st.username.clone(), api, None)
    }

    pub fn account_kept(&self, cache_file: &Path) -> Account {
        let st = self.state.lock().unwrap();
        let id = crate::store::account_id(&self.base, &st.username).unwrap();
        let api = Api::new(&self.base, &st.token).unwrap().with_fast_backoff();
        Account::new(id, self.base.clone(), st.username.clone(), api, Some(cache_file.to_path_buf()))
    }

    pub fn set_auth(&self, username: &str, password: &str, otp: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        st.username = username.into();
        st.password = password.into();
        st.otp_code = otp.map(str::to_string);
    }

    pub fn set_otp_challenge_mode(&self, header: bool, body: bool) {
        let mut st = self.state.lock().unwrap();
        st.otp_header = header;
        st.otp_body = body;
    }

    pub fn set_otp_header_on_invalid(&self, on: bool) {
        self.state.lock().unwrap().otp_header_on_invalid = on;
    }

    pub fn set_ignore_range(&self, on: bool) {
        self.state.lock().unwrap().ignore_range = on;
    }

    pub fn set_no_accept_ranges(&self, on: bool) {
        self.state.lock().unwrap().no_accept_ranges = on;
    }

    pub fn stall_first_range(&self, delay: Duration) {
        self.state.lock().unwrap().stall_first_range = Some(delay);
    }

    pub fn download_heads(&self) -> usize {
        self.state.lock().unwrap().download_heads
    }

    pub fn clear_download_records(&self) {
        let mut st = self.state.lock().unwrap();
        st.download_ranges.clear();
        st.download_saw_auth = false;
        st.download_heads = 0;
    }

    pub fn set_expire_download_after_first(&self, on: bool) {
        self.state.lock().unwrap().expire_download_after_first = on;
    }

    pub fn set_upload_link_override(&self, url: Option<String>) {
        self.state.lock().unwrap().upload_link_override = url;
    }

    pub fn set_quota(&self, usage: u64, total: i64) {
        let mut st = self.state.lock().unwrap();
        st.usage = usage;
        st.total = total;
    }

    pub fn set_duplicate_repo_in_listing(&self, on: bool) {
        self.state.lock().unwrap().duplicate_repo_in_listing = on;
    }

    pub fn add_repo(&self, id: &str, name: &str, permission: &str, encrypted_password: Option<&str>, is_virtual: bool) {
        let mut st = self.state.lock().unwrap();
        let mut r = FakeRepo::new(id, name);
        r.permission = permission.into();
        r.encrypted = encrypted_password.is_some();
        r.password = encrypted_password.map(str::to_string);
        r.unlocked = encrypted_password.is_none();
        r.is_virtual = is_virtual;
        st.repos.push(r);
    }

    /// Simulates Seafile's ~1h server-side decryption key TTL expiry.
    pub fn expire_unlock(&self, repo_id: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(r) = st.repos.iter_mut().find(|r| r.id == repo_id) {
            r.unlocked = false;
        }
    }

    /// Changes the encrypted library's password on the server (simulating password rotation).
    pub fn change_repo_password(&self, repo_id: &str, new_password: &str) {
        let mut st = self.state.lock().unwrap();
        if let Some(r) = st.repos.iter_mut().find(|r| r.id == repo_id) {
            r.password = Some(new_password.into());
            r.unlocked = false;
        }
    }

    /// Seeds a file at `/<repo_name_or_id>/<inner>`.
    pub fn put_file(&self, repo_id: &str, inner: &str, bytes: &[u8]) {
        let mut st = self.state.lock().unwrap();
        let r = st.repos.iter_mut().find(|r| r.id == repo_id || r.name == repo_id).expect("fake repo");
        let p = norm_inner(inner);
        r.ensure_parents(&p);
        r.nodes.insert(p, FakeNode::file(bytes.to_vec(), 1_700_000_000));
        r.bump();
    }

    pub fn make_dir(&self, repo_id: &str, inner: &str) {
        let mut st = self.state.lock().unwrap();
        let r = st.repos.iter_mut().find(|r| r.id == repo_id || r.name == repo_id).expect("fake repo");
        let p = norm_inner(inner);
        r.ensure_parents(&p);
        r.nodes.insert(p, FakeNode::dir(1_700_000_000));
        r.bump();
    }

    pub fn has(&self, repo_id: &str, inner: &str) -> bool {
        let st = self.state.lock().unwrap();
        let Some(r) = st.repos.iter().find(|r| r.id == repo_id || r.name == repo_id) else { return false };
        r.nodes.contains_key(&norm_inner(inner))
    }

    pub fn read_file(&self, repo_id: &str, inner: &str) -> Option<Vec<u8>> {
        let st = self.state.lock().unwrap();
        let r = st.repos.iter().find(|r| r.id == repo_id || r.name == repo_id)?;
        let n = r.nodes.get(&norm_inner(inner))?;
        (!n.is_dir).then(|| n.data.clone())
    }

    pub fn throttle(&self, count: usize) {
        self.state.lock().unwrap().throttle_header = count;
    }

    pub fn throttle_drf(&self, count: usize) {
        self.state.lock().unwrap().throttle_drf = count;
    }

    pub fn throttled(&self) -> usize {
        self.state.lock().unwrap().throttled
    }

    pub fn cut_download_at(&self, bytes: usize) {
        self.state.lock().unwrap().cut_download_at = Some(bytes);
    }

    pub fn download_ranges(&self) -> Vec<String> {
        self.state.lock().unwrap().download_ranges.clone()
    }

    pub fn download_saw_auth(&self) -> bool {
        self.state.lock().unwrap().download_saw_auth
    }

    pub fn upload_ranges(&self) -> Vec<String> {
        self.state.lock().unwrap().upload_ranges.clone()
    }

    pub fn calls(&self) -> usize {
        self.state.lock().unwrap().calls.len()
    }

    pub fn calls_since(&self, since: usize) -> Vec<String> {
        self.state.lock().unwrap().calls[since..].to_vec()
    }
}

struct HttpReq {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let dk = percent_decode_str(&k.replace('+', " ")).decode_utf8_lossy().to_string();
        let dv = percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().to_string();
        map.insert(dk, dv);
    }
    map
}

fn read_request(stream: &mut TcpStream) -> Option<HttpReq> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let parts: Vec<&str> = first.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let method = parts[0].to_string();
    let (raw_path, raw_query) = parts[1].split_once('?').unwrap_or((parts[1], ""));
    let path = percent_decode_str(raw_path).decode_utf8_lossy().to_string();
    let query = parse_query(raw_query);

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let len: usize = headers.get("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body).ok()?;
    }

    Some(HttpReq { method, path, query, headers, body })
}

fn send_resp(stream: &mut TcpStream, status: u16, reason: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn send_json(stream: &mut TcpStream, status: u16, val: &Value) {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        429 => "Too Many Requests",
        440 => "Repo Password Required",
        _ => "Error",
    };
    let bytes = serde_json::to_vec(val).unwrap();
    send_resp(stream, status, reason, &[("Content-Type", "application/json".into())], &bytes);
}

fn handle_conn(mut stream: TcpStream, state: &Arc<Mutex<State>>, base: &str) {
    let Some(req) = read_request(&mut stream) else { return };
    // Unauthenticated routes first.
    if req.method == "GET" && req.path == "/api2/server-info/" {
        send_json(&mut stream, 200, &json!({"version": "11.0.5", "features": ["seafile-basic"]}));
        return;
    }
    if req.method == "POST" && req.path == "/api2/auth-token/" {
        handle_auth_token(&mut stream, &req, state);
        return;
    }
    if matches!(req.method.as_str(), "GET" | "HEAD") && req.path.starts_with("/seafhttp/files/") {
        handle_seafhttp_download(&mut stream, &req, state);
        return;
    }

    // All remaining routes require `Authorization: Token <token>`.
    {
        let mut st = state.lock().unwrap();
        let want = format!("Token {}", st.token);
        if req.headers.get("authorization").map(String::as_str) != Some(want.as_str()) {
            send_json(&mut stream, 401, &json!({"detail": "Invalid token."}));
            return;
        }
        st.calls.push(format!("{} {}", req.method, req.path));
        if st.throttle_header > 0 {
            st.throttle_header -= 1;
            st.throttled += 1;
            let body = serde_json::to_vec(&json!({"detail": "Request was throttled."})).unwrap();
            send_resp(&mut stream, 429, "Too Many Requests", &[("Content-Type", "application/json".into()), ("Retry-After", "0".into())], &body);
            return;
        }
        if st.throttle_drf > 0 {
            st.throttle_drf -= 1;
            st.throttled += 1;
            send_json(&mut stream, 429, &json!({"detail": "Request was throttled. Expected available in 0 second."}));
            return;
        }
    }

    if req.method == "POST" && req.path.starts_with("/seafhttp/upload-api/") {
        handle_seafhttp_upload(&mut stream, &req, state);
        return;
    }
    if req.method == "GET" && req.path == "/api2/account/info/" {
        let st = state.lock().unwrap();
        send_json(&mut stream, 200, &json!({"email": st.username, "usage": st.usage, "total": st.total}));
        return;
    }
    if req.method == "GET" && req.path == "/api2/repos/" {
        let st = state.lock().unwrap();
        let mut arr: Vec<Value> = Vec::new();
        for r in &st.repos {
            let obj = json!({
                "id": r.id,
                "name": r.name,
                "permission": r.permission,
                "encrypted": r.encrypted,
                "virtual": r.is_virtual,
                "owner": st.username,
                "size": r.nodes.values().map(|n| n.data.len() as u64).sum::<u64>(),
                "mtime": 1_700_000_000i64,
                "head_commit_id": r.head_commit_id(),
                "type": "repo",
            });
            arr.push(obj.clone());
            if st.duplicate_repo_in_listing && !r.is_virtual {
                arr.push(obj);
            }
        }
        send_json(&mut stream, 200, &Value::Array(arr));
        return;
    }
    if req.method == "DELETE" && req.path == "/api/v2.1/repos/batch-delete-item/" {
        handle_batch_delete(&mut stream, &req, state);
        return;
    }
    if req.method == "POST" && (req.path == "/api/v2.1/repos/sync-batch-copy-item/" || req.path == "/api/v2.1/repos/sync-batch-move-item/") {
        handle_batch_relocate(&mut stream, &req, state, req.path.contains("move"));
        return;
    }

    // Repo-scoped endpoints.
    if let Some(rest) = req.path.strip_prefix("/api/v2.1/repos/")
        && let Some((repo_id, sub)) = rest.split_once('/')
        && req.method == "GET"
        && sub == "dir/"
    {
        handle_list_dir(&mut stream, repo_id, &req, state);
        return;
    }

    if let Some(rest) = req.path.strip_prefix("/api2/repos/")
        && let Some((repo_id, sub)) = rest.split_once('/')
    {
        match (req.method.as_str(), sub) {
            ("POST", "") => handle_unlock(&mut stream, repo_id, &req, state),
            ("GET", "file/") => handle_download_link(&mut stream, repo_id, &req, state, base),
            ("GET", "upload-link/") => handle_upload_link(&mut stream, repo_id, &req, state, base),
            ("POST", "dir/") => handle_dir_post(&mut stream, repo_id, &req, state),
            ("POST", "file/") => handle_file_post(&mut stream, repo_id, &req, state),
            ("DELETE", "file/") => handle_delete_item(&mut stream, repo_id, &req, state, false),
            ("DELETE", "dir/") => handle_delete_item(&mut stream, repo_id, &req, state, true),
            _ => send_json(&mut stream, 404, &json!({"error_msg": "Not found"})),
        }
        return;
    }

    send_json(&mut stream, 404, &json!({"error_msg": "Not found"}));
}

fn handle_auth_token(stream: &mut TcpStream, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let form = parse_query(&String::from_utf8_lossy(&req.body));
    let user = form.get("username").map(String::as_str).unwrap_or("");
    let pass = form.get("password").map(String::as_str).unwrap_or("");
    let st = state.lock().unwrap();
    if user != st.username || pass != st.password {
        send_json(stream, 400, &json!({"non_field_errors": ["Unable to login with provided credentials."]}));
        return;
    }
    if let Some(want_otp) = &st.otp_code {
        match req.headers.get("x-seafile-otp").map(String::as_str) {
            None | Some("") => {
                let mut hdrs = vec![("Content-Type", "application/json".into())];
                if st.otp_header {
                    hdrs.push(("X-SEAFILE-OTP", "required".into()));
                }
                let body = if st.otp_body {
                    serde_json::to_vec(&json!({"non_field_errors": ["Two factor auth token is missing."]})).unwrap()
                } else {
                    serde_json::to_vec(&json!({"non_field_errors": ["OTP required"]})).unwrap()
                };
                send_resp(stream, 400, "Bad Request", &hdrs, &body);
                return;
            }
            Some(got) if got != want_otp => {
                let mut hdrs = vec![("Content-Type", "application/json".into())];
                if st.otp_header_on_invalid {
                    hdrs.push(("X-SEAFILE-OTP", "required".into()));
                }
                let body = serde_json::to_vec(&json!({"non_field_errors": ["Two factor auth token is invalid."]})).unwrap();
                send_resp(stream, 400, "Bad Request", &hdrs, &body);
                return;
            }
            Some(_) => {}
        }
    }
    send_json(stream, 200, &json!({"token": st.token}));
}

fn handle_unlock(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let form = parse_query(&String::from_utf8_lossy(&req.body));
    let pw = form.get("password").map(String::as_str).unwrap_or("");
    let mut st = state.lock().unwrap();
    let Some(repo) = st.repos.iter_mut().find(|r| r.id == repo_id) else {
        send_json(stream, 404, &json!({"error_msg": "Library not found"}));
        return;
    };
    if !repo.encrypted {
        send_json(stream, 409, &json!({"error_msg": "Library is not encrypted"}));
        return;
    }
    if repo.password.as_deref() == Some(pw) {
        repo.unlocked = true;
        send_json(stream, 200, &json!("success"));
    } else {
        send_json(stream, 400, &json!({"error_msg": "Wrong password"}));
    }
}

fn check_repo_access<'a>(repos: &'a [FakeRepo], repo_id: &str, write: bool) -> Result<&'a FakeRepo, (u16, Value)> {
    let Some(r) = repos.iter().find(|r| r.id == repo_id) else {
        return Err((404, json!({"error_msg": "Library not found"})));
    };
    if r.encrypted && !r.unlocked {
        return Err((440, json!({"error_msg": "Library password is needed."})));
    }
    if write && r.permission == "r" {
        return Err((403, json!({"error_msg": "Permission denied"})));
    }
    Ok(r)
}

fn handle_list_dir(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let dir = req.query.get("p").map(String::as_str).unwrap_or("/");
    let st = state.lock().unwrap();
    let repo = match check_repo_access(&st.repos, repo_id, false) {
        Ok(r) => r,
        Err((s, v)) => {
            send_json(stream, s, &v);
            return;
        }
    };
    let Some(entries) = repo.dir_entries(dir) else {
        send_json(stream, 404, &json!({"error_msg": "Folder not found"}));
        return;
    };
    let list: Vec<Value> = entries
        .into_iter()
        .map(|(name, n)| {
            json!({
                "id": n.oid,
                "name": name,
                "type": if n.is_dir { "dir" } else { "file" },
                "size": if n.is_dir { 0 } else { n.data.len() },
                "mtime": n.mtime,
                "permission": repo.permission,
            })
        })
        .collect();
    send_json(stream, 200, &json!({"user_perm": repo.permission, "dir_id": format!("dir-{}-{}", repo.commit, norm_inner(dir)), "dirent_list": list}));
}

fn handle_dir_post(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let p = norm_inner(req.query.get("p").map(String::as_str).unwrap_or("/"));
    let form = parse_query(&String::from_utf8_lossy(&req.body));
    let op = form.get("operation").map(String::as_str).unwrap_or("");
    let mut st = state.lock().unwrap();
    if let Err((s, v)) = check_repo_access(&st.repos, repo_id, true) {
        send_json(stream, s, &v);
        return;
    }
    let repo = st.repos.iter_mut().find(|r| r.id == repo_id).unwrap();
    match op {
        "mkdir" => {
            if repo.nodes.contains_key(&p) {
                send_json(stream, 520, &json!({"error_msg": "Already exists"}));
                return;
            }
            repo.nodes.insert(p, FakeNode::dir(1_700_000_000));
            repo.bump();
            send_json(stream, 201, &json!("success"));
        }
        "rename" => {
            let newname = form.get("newname").map(String::as_str).unwrap_or("");
            if !rename_node(repo, &p, newname, true) {
                send_json(stream, 404, &json!({"error_msg": "Not found"}));
                return;
            }
            send_json(stream, 200, &json!("success"));
        }
        _ => send_json(stream, 400, &json!({"error_msg": "Bad operation"})),
    }
}

fn handle_file_post(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let p = norm_inner(req.query.get("p").map(String::as_str).unwrap_or("/"));
    let form = parse_query(&String::from_utf8_lossy(&req.body));
    let op = form.get("operation").map(String::as_str).unwrap_or("");
    let mut st = state.lock().unwrap();
    if let Err((s, v)) = check_repo_access(&st.repos, repo_id, true) {
        send_json(stream, s, &v);
        return;
    }
    let repo = st.repos.iter_mut().find(|r| r.id == repo_id).unwrap();
    if op == "rename" {
        let newname = form.get("newname").map(String::as_str).unwrap_or("");
        if !rename_node(repo, &p, newname, false) {
            send_json(stream, 404, &json!({"error_msg": "Not found"}));
            return;
        }
        send_json(stream, 200, &json!("success"));
    } else {
        send_json(stream, 400, &json!({"error_msg": "Bad operation"}));
    }
}

fn rename_node(repo: &mut FakeRepo, old_inner: &str, new_name: &str, is_dir: bool) -> bool {
    let Some(node) = repo.nodes.get(old_inner) else { return false };
    if node.is_dir != is_dir {
        return false;
    }
    let parent = match old_inner.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((dir, _)) => dir.to_string(),
        None => "/".to_string(),
    };
    let new_inner = if parent == "/" { format!("/{new_name}") } else { format!("{parent}/{new_name}") };
    if is_dir {
        let prefix = format!("{old_inner}/");
        let moved: Vec<(String, FakeNode)> = repo
            .nodes
            .keys()
            .filter(|k| *k == old_inner || k.starts_with(&prefix))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|k| {
                let n = repo.nodes.remove(&k)?;
                let dst = if k == old_inner { new_inner.clone() } else { format!("{new_inner}{}", &k[old_inner.len()..]) };
                Some((dst, n))
            })
            .collect();
        for (k, n) in moved {
            repo.nodes.insert(k, n);
        }
    } else if let Some(n) = repo.nodes.remove(old_inner) {
        repo.nodes.insert(new_inner, n);
    }
    repo.bump();
    true
}

fn delete_node_recursive(repo: &mut FakeRepo, inner: &str) -> bool {
    if !repo.nodes.contains_key(inner) {
        return false;
    }
    let prefix = format!("{inner}/");
    let keys: Vec<String> = repo.nodes.keys().filter(|k| *k == inner || k.starts_with(&prefix)).cloned().collect();
    for k in keys {
        repo.nodes.remove(&k);
    }
    repo.bump();
    true
}

fn handle_delete_item(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>, _is_dir: bool) {
    let p = norm_inner(req.query.get("p").map(String::as_str).unwrap_or("/"));
    let mut st = state.lock().unwrap();
    if let Err((s, v)) = check_repo_access(&st.repos, repo_id, true) {
        send_json(stream, s, &v);
        return;
    }
    let repo = st.repos.iter_mut().find(|r| r.id == repo_id).unwrap();
    if !delete_node_recursive(repo, &p) {
        send_json(stream, 404, &json!({"error_msg": "Not found"}));
        return;
    }
    send_json(stream, 200, &json!("success"));
}

fn handle_batch_delete(stream: &mut TcpStream, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let Ok(v) = serde_json::from_slice::<Value>(&req.body) else {
        send_json(stream, 400, &json!({"error_msg": "Bad JSON"}));
        return;
    };
    let repo_id = v.get("repo_id").and_then(Value::as_str).unwrap_or("");
    let parent = norm_inner(v.get("parent_dir").and_then(Value::as_str).unwrap_or("/"));
    let dirents: Vec<String> = v.get("dirents").and_then(Value::as_array).into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
    let mut st = state.lock().unwrap();
    if let Err((s, v)) = check_repo_access(&st.repos, repo_id, true) {
        send_json(stream, s, &v);
        return;
    }
    let repo = st.repos.iter_mut().find(|r| r.id == repo_id).unwrap();
    let mut failed = Vec::new();
    for name in dirents {
        let p = if parent == "/" { format!("/{name}") } else { format!("{parent}/{name}") };
        if !delete_node_recursive(repo, &p) {
            failed.push(json!({"obj_name": name, "error_msg": "Not found"}));
        }
    }
    if failed.is_empty() {
        send_json(stream, 200, &json!({"success": true}));
    } else {
        send_json(stream, 200, &json!({"success": false, "failed": failed}));
    }
}

fn autorename_target(dst: &FakeRepo, dst_parent: &str, name: &str) -> String {
    let candidate = |n: &str| if dst_parent == "/" { format!("/{n}") } else { format!("{dst_parent}/{n}") };
    let first = candidate(name);
    if !dst.nodes.contains_key(&first) {
        return first;
    }
    for i in 1..100 {
        let alt = candidate(&format!("{name} ({i})"));
        if !dst.nodes.contains_key(&alt) {
            return alt;
        }
    }
    first
}

fn handle_batch_relocate(stream: &mut TcpStream, req: &HttpReq, state: &Arc<Mutex<State>>, moving: bool) {
    let Ok(v) = serde_json::from_slice::<Value>(&req.body) else {
        send_json(stream, 400, &json!({"error_msg": "Bad JSON"}));
        return;
    };
    let src_id = v.get("src_repo_id").and_then(Value::as_str).unwrap_or("");
    let src_parent = norm_inner(v.get("src_parent_dir").and_then(Value::as_str).unwrap_or("/"));
    let dst_id = v.get("dst_repo_id").and_then(Value::as_str).unwrap_or("");
    let dst_parent = norm_inner(v.get("dst_parent_dir").and_then(Value::as_str).unwrap_or("/"));
    let dirents: Vec<String> = v.get("src_dirents").and_then(Value::as_array).into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();

    let mut st = state.lock().unwrap();
    if let Err((s, v)) = check_repo_access(&st.repos, src_id, moving) {
        send_json(stream, s, &v);
        return;
    }
    if let Err((s, v)) = check_repo_access(&st.repos, dst_id, true) {
        send_json(stream, s, &v);
        return;
    }

    let mut failed = Vec::new();
    for name in dirents {
        let src_path = if src_parent == "/" { format!("/{name}") } else { format!("{src_parent}/{name}") };
        let src_prefix = format!("{src_path}/");
        let collected: Vec<(String, FakeNode)> = {
            let src = st.repos.iter().find(|r| r.id == src_id).unwrap();
            if !src.nodes.contains_key(&src_path) {
                failed.push(json!({"obj_name": name, "error_msg": "Not found"}));
                continue;
            }
            src.nodes
                .iter()
                .filter(|(k, _)| *k == &src_path || k.starts_with(&src_prefix))
                .map(|(k, n)| (k[src_path.len()..].to_string(), n.clone()))
                .collect()
        };
        let dst_base = {
            let dst = st.repos.iter().find(|r| r.id == dst_id).unwrap();
            autorename_target(dst, &dst_parent, &name)
        };
        {
            let dst = st.repos.iter_mut().find(|r| r.id == dst_id).unwrap();
            for (suffix, node) in collected {
                dst.nodes.insert(format!("{dst_base}{suffix}"), node);
            }
            dst.bump();
        }
        if moving {
            let src = st.repos.iter_mut().find(|r| r.id == src_id).unwrap();
            delete_node_recursive(src, &src_path);
        }
    }
    if failed.is_empty() {
        send_json(stream, 200, &json!({"success": true}));
    } else {
        send_json(stream, 200, &json!({"success": false, "failed": failed}));
    }
}

fn handle_download_link(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>, base: &str) {
    let p = norm_inner(req.query.get("p").map(String::as_str).unwrap_or("/"));
    let reuse = req.query.get("reuse").map(String::as_str) == Some("1");
    let mut st = state.lock().unwrap();
    let repo = match check_repo_access(&st.repos, repo_id, false) {
        Ok(r) => r,
        Err((s, v)) => {
            send_json(stream, s, &v);
            return;
        }
    };
    if !repo.nodes.get(&p).is_some_and(|n| !n.is_dir) {
        send_json(stream, 404, &json!({"error_msg": "File not found"}));
        return;
    }
    let tok = format!("dl-{}", st.next_tok);
    st.next_tok += 1;
    let filename = p.rsplit('/').next().unwrap_or("file");
    st.download_tokens.insert(tok.clone(), DownloadToken { repo_id: repo_id.into(), inner: p.clone(), reuse, used: false });
    send_json(stream, 200, &Value::String(format!("{base}/seafhttp/files/{tok}/{filename}")));
}

fn handle_seafhttp_download(stream: &mut TcpStream, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let rest = req.path.trim_start_matches("/seafhttp/files/");
    let tok = rest.split('/').next().unwrap_or("");
    let is_head = req.method == "HEAD";
    let (data, cut_at, ignore_range, no_accept_ranges, stall_for) = {
        let mut st = state.lock().unwrap();
        if req.headers.contains_key("authorization") {
            st.download_saw_auth = true;
        }
        if is_head {
            st.download_heads += 1;
        } else if let Some(range) = req.headers.get("range") {
            st.download_ranges.push(range.clone());
        }
        if st.throttle_header > 0 {
            st.throttle_header -= 1;
            st.throttled += 1;
            let body = b"throttled";
            send_resp(stream, 429, "Too Many Requests", &[("Retry-After", "0".into())], body);
            return;
        }
        let Some(dt) = st.download_tokens.get_mut(tok) else {
            send_resp(stream, 404, "Not Found", &[], b"bad token");
            return;
        };
        if !is_head && dt.used && !dt.reuse {
            send_resp(stream, 400, "Bad Request", &[], b"token already used (reuse=1 required)");
            return;
        }
        if !is_head {
            dt.used = true;
        }
        let repo_id = dt.repo_id.clone();
        let inner = dt.inner.clone();
        if !is_head && st.expire_download_after_first {
            st.expire_download_after_first = false;
            st.download_tokens.remove(tok);
        }
        let Some(data) = st.repos.iter().find(|r| r.id == repo_id).and_then(|r| r.nodes.get(&inner)).map(|n| n.data.clone()) else {
            send_resp(stream, 404, "Not Found", &[], b"missing file");
            return;
        };
        let cut = if is_head { None } else { st.cut_download_at.take() };
        let stall = if !is_head && req.headers.contains_key("range") { st.stall_first_range.take() } else { None };
        let ignore_range = st.ignore_range;
        let no_accept_ranges = st.no_accept_ranges;
        (data, cut, ignore_range, no_accept_ranges, stall)
    };

    let total = data.len();
    if is_head {
        let ranges = if no_accept_ranges { "none" } else { "bytes" };
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nAccept-Ranges: {ranges}\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.flush();
        return;
    }

    if let Some(delay) = stall_for {
        std::thread::sleep(delay);
    }

    let (status, reason, start, end) = if !ignore_range
        && let Some(r) = req.headers.get("range").and_then(|s| s.strip_prefix("bytes="))
    {
        let (a, b) = r.split_once('-').unwrap_or((r, ""));
        let s: usize = a.parse().unwrap_or(0);
        let e: usize = if b.is_empty() { total.saturating_sub(1) } else { b.parse().unwrap_or(total.saturating_sub(1)).min(total.saturating_sub(1)) };
        (206, "Partial Content", s.min(total), e)
    } else {
        (200, "OK", 0, total.saturating_sub(1))
    };

    if status == 206 && (start >= total || start > end) {
        let head = format!("HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.flush();
        return;
    }

    let slice = if start >= total { &[][..] } else { &data[start..=end] };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n", slice.len());
    if status == 206 {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{total}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    if let Some(cut) = cut_at {
        let n = cut.min(slice.len());
        let _ = stream.write_all(&slice[..n]);
        let _ = stream.flush();
        // Abruptly close socket mid-stream!
        return;
    }
    let _ = stream.write_all(slice);
    let _ = stream.flush();
}

fn handle_upload_link(stream: &mut TcpStream, repo_id: &str, req: &HttpReq, state: &Arc<Mutex<State>>, base: &str) {
    let parent_dir = norm_inner(req.query.get("p").map(String::as_str).unwrap_or("/"));
    let mut st = state.lock().unwrap();
    if let Err((s, v)) = check_repo_access(&st.repos, repo_id, true) {
        send_json(stream, s, &v);
        return;
    }
    if let Some(override_url) = st.upload_link_override.clone() {
        send_json(stream, 200, &Value::String(override_url));
        return;
    }
    let tok = format!("ul-{}", st.next_tok);
    st.next_tok += 1;
    st.upload_tokens.insert(tok.clone(), UploadToken { repo_id: repo_id.into(), parent_dir, chunks: HashMap::new() });
    send_json(stream, 200, &Value::String(format!("{base}/seafhttp/upload-api/{tok}")));
}

struct MultipartParsed {
    parent_dir: String,
    replace: String,
    filename: String,
    data: Vec<u8>,
}

fn parse_multipart(content_type: &str, body: &[u8]) -> Option<MultipartParsed> {
    let boundary = content_type.split("boundary=").nth(1)?.trim().trim_matches('"');
    let delim = format!("--{boundary}").into_bytes();
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut pos = 0;
    while let Some(idx) = find_subslice(&body[pos..], &delim) {
        let start = pos + idx + delim.len();
        if body[start..].starts_with(b"--") {
            break;
        }
        let part_start = if body[start..].starts_with(b"\r\n") { start + 2 } else { start };
        let next = find_subslice(&body[part_start..], &delim)?;
        let mut part_end = part_start + next;
        if part_end >= 2 && &body[part_end - 2..part_end] == b"\r\n" {
            part_end -= 2;
        }
        parts.push(&body[part_start..part_end]);
        pos = part_start + next;
    }

    let mut parent_dir = None;
    let mut replace = String::new();
    let mut file_part = None;
    for part in parts {
        let sep = find_subslice(part, b"\r\n\r\n")?;
        let head = std::str::from_utf8(&part[..sep]).ok()?;
        let data = &part[sep + 4..];
        if head.contains("Content-Disposition: form-data; name=\"parent_dir\"") {
            parent_dir = Some(String::from_utf8_lossy(data).to_string());
        } else if head.contains("Content-Disposition: form-data; name=\"replace\"") {
            replace = String::from_utf8_lossy(data).to_string();
        } else if let Some(idx) = head.find("Content-Disposition: form-data; name=\"file\"; filename=\"") {
            // Enforce exact `Content-Disposition` casing just like `seafhttp`!
            let rest = &head[idx + "Content-Disposition: form-data; name=\"file\"; filename=\"".len()..];
            let end = rest.find('"')?;
            let filename = rest[..end].replace("\\\"", "\"").replace("\\\\", "\\");
            file_part = Some((filename, data.to_vec()));
        }
    }
    let (filename, data) = file_part?;
    Some(MultipartParsed { parent_dir: parent_dir?, replace, filename, data })
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_content_range(h: &str) -> Option<(usize, usize, usize)> {
    let rest = h.strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
}

fn handle_seafhttp_upload(stream: &mut TcpStream, req: &HttpReq, state: &Arc<Mutex<State>>) {
    let tok = req.path.trim_start_matches("/seafhttp/upload-api/").trim_end_matches('/');
    let ct = req.headers.get("content-type").map(String::as_str).unwrap_or("");
    let Some(parsed) = parse_multipart(ct, &req.body) else {
        send_json(stream, 400, &json!({"error_msg": "Invalid multipart form (check Content-Disposition casing)"}));
        return;
    };
    let mut st = state.lock().unwrap();
    if let Some(cr) = req.headers.get("content-range") {
        st.upload_ranges.push(cr.clone());
    }
    let Some(ut) = st.upload_tokens.get_mut(tok) else {
        send_json(stream, 404, &json!({"error_msg": "Invalid upload token"}));
        return;
    };
    if norm_inner(&parsed.parent_dir) != ut.parent_dir {
        send_json(stream, 400, &json!({"error_msg": "parent_dir mismatch"}));
        return;
    }
    let repo_id = ut.repo_id.clone();
    let parent_dir = ut.parent_dir.clone();

    let final_bytes = if let Some(cr_hdr) = req.headers.get("content-range") {
        let Some((start, end, total)) = parse_content_range(cr_hdr) else {
            send_json(stream, 400, &json!({"error_msg": "Invalid Content-Range"}));
            return;
        };
        let entry = ut.chunks.entry(parsed.filename.clone()).or_insert_with(|| (Vec::with_capacity(total), total as u64));
        if entry.0.len() != start || end + 1 != start + parsed.data.len() {
            send_json(stream, 400, &json!({"error_msg": "Out-of-order chunk"}));
            return;
        }
        entry.0.extend_from_slice(&parsed.data);
        if end + 1 < total {
            send_json(stream, 200, &json!([{"name": parsed.filename, "id": "partial", "size": entry.0.len()}]));
            return;
        }
        ut.chunks.remove(&parsed.filename).unwrap().0
    } else {
        parsed.data
    };

    let size = final_bytes.len();
    let repo = st.repos.iter_mut().find(|r| r.id == repo_id).unwrap();
    let target = if parsed.replace == "1" {
        if parent_dir == "/" { format!("/{}", parsed.filename) } else { format!("{parent_dir}/{}", parsed.filename) }
    } else {
        autorename_target(repo, &parent_dir, &parsed.filename)
    };
    repo.nodes.insert(target, FakeNode::file(final_bytes, 1_700_000_001));
    repo.bump();
    send_json(stream, 200, &json!([{"name": parsed.filename, "id": "uploaded-sha1", "size": size}]));
}
