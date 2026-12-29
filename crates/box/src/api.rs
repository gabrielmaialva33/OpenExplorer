//! Box API v2.0 HTTP transport: shared `ureq` agents, single-flight OAuth 2.0 refresh with
//! single-use refresh token rotation, `429`/`503` retry/backoff honoring `Retry-After`,
//! `202 Accepted` download waiting, manual `302` redirect handling without forwarding
//! `Authorization` headers to pre-signed download hosts, and interruptible sleep on cancel.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use openexplorer_i18n::{t, tr};
use serde_json::Value;

/// API and upload hosts. Tests point both at a local stand-in server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hosts {
    pub api: String,
    pub upload: String,
}

impl Default for Hosts {
    fn default() -> Hosts {
        Hosts { api: "https://api.box.com".into(), upload: "https://upload.box.com".into() }
    }
}

impl Hosts {
    pub fn all(base: &str) -> Hosts {
        let base = base.trim_end_matches('/');
        Hosts { api: base.into(), upload: base.into() }
    }
}

/// An HTTP or transport error from Box.
#[derive(Clone, Debug, PartialEq)]
pub enum Fail {
    /// Box API error payload (`{"code": "...", "message": "...", "context_info": ...}`).
    Status { status: u16, code: String, message: String, context_info: Value },
    /// Access ended: revoked, expired refresh token, or invalid credentials.
    Auth(String),
    /// Request may have reached Box, but the answer did not come back.
    Lost(String),
    /// Any other failure, already translated for the user.
    Other(String),
}

impl Fail {
    pub fn is_code(&self, code: &str) -> bool {
        matches!(self, Fail::Status { code: c, .. } if c == code)
    }

    pub fn is_status(&self, status: u16) -> bool {
        matches!(self, Fail::Status { status: s, .. } if *s == status)
    }

    pub fn text(&self) -> String {
        match self {
            Fail::Status { status, code, message, .. } => status_text(*status, code, message),
            Fail::Auth(e) | Fail::Lost(e) | Fail::Other(e) => e.clone(),
        }
    }
}

impl From<Fail> for String {
    fn from(f: Fail) -> String {
        f.text()
    }
}

/// Translates Box error codes/messages into user-facing text.
pub fn status_text(status: u16, code: &str, message: &str) -> String {
    match code {
        "not_found" | "trashed" => t!("box.not_found").into(),
        "item_name_in_use" => t!("box.name_in_use").into(),
        "item_name_too_long" | "item_name_invalid" => t!("box.invalid_name").into(),
        "storage_limit_exceeded" => t!("box.out_of_space").into(),
        "access_denied_insufficient_permissions" | "forbidden" => t!("box.no_permission").into(),
        "folder_not_empty" => t!("box.folder_not_empty").into(),
        "cannot_move_folder_into_itself" | "cyclic_folder_structure" | "cannot_copy_folder_into_itself" => {
            t!("box.cant_move_into_itself").into()
        }
        "file_size_limit_exceeded" => t!("box.file_too_large").into(),
        "metadata_after_file_contents" => t!("box.upload_rejected").into(),
        _ if status == 404 => t!("box.not_found").into(),
        _ if status == 403 => t!("box.no_permission").into(),
        _ if status == 409 => t!("box.name_in_use").into(),
        _ => {
            let reason = if !message.is_empty() { message } else if !code.is_empty() { code } else { "" };
            if reason.is_empty() {
                tr!("box.http_error", status)
            } else {
                tr!("box.refused_reason", reason)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Logging

static LOG: RwLock<Option<fn(&str)>> = RwLock::new(None);

pub fn set_log(f: fn(&str)) {
    *LOG.write().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

pub(crate) fn log(line: &str) {
    if let Some(f) = *LOG.read().unwrap_or_else(|e| e.into_inner()) {
        f(line);
    }
}

// ---------------------------------------------------------------------------------------------
// Auth & Token Rotation

pub(crate) type RefreshHook = Arc<dyn Fn(&str) + Send + Sync>;

struct TokenState {
    refresh: String,
    access: Option<(String, Instant)>,
}

enum Auth {
    Refresh {
        client_id: String,
        client_secret: String,
        state: Mutex<TokenState>,
        on_refresh: Option<RefreshHook>,
    },
    Fixed(String),
}

/// Callback invoked whenever Box rotates a refresh token.
/// Shares `forgotten` with [`crate::Account`] so a refresh finishing after `disconnect()`
/// never writes a removed account's token back into the OS keyring.
pub fn store_hook(email: String, forgotten: Arc<Mutex<bool>>) -> RefreshHook {
    Arc::new(move |new_refresh: &str| {
        let fg = forgotten.lock().unwrap_or_else(|e| e.into_inner());
        if *fg {
            return;
        }
        if let Err(e) = crate::store::set_refresh_token(&email, new_refresh) {
            log(&format!("Box {email}: failed to save rotated refresh token: {e}"));
        }
    })
}

/// Download response after resolving `GET /2.0/files/{id}/content`.
pub enum DownloadTarget {
    Redirect(String),
    Direct(ureq::http::Response<ureq::Body>),
}

/// HTTP body sender for retryable requests.
pub(crate) enum Body<'a> {
    Empty,
    Json(String),
    Bytes(&'a [u8], &'static str),
    Reader(Box<dyn FnMut() -> std::io::Result<Box<dyn Read + 'a>> + 'a>, u64, String),
}

/// Shared Box API client for one account.
pub struct Api {
    pub hosts: Hosts,
    auth: Arc<Auth>,
    /// Metadata calls (90 s global timeout, manual redirects).
    rpc: ureq::Agent,
    /// Uploads and direct API downloads (no global timeout, stall detection).
    transfer: ureq::Agent,
    /// Pre-signed CDN download host (`dl.boxcloud.com`): no `Authorization`, manual redirects.
    cdn: ureq::Agent,
    pub requests: AtomicU64,
    max_wait: Duration,
}

const WAITS: u32 = 6;
const TRIES: u32 = 3;

fn build_agent(global: Option<Duration>, per_read: Option<Duration>, per_write: Option<Duration>, max_redirects: u32) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(max_redirects)
        .timeout_global(global)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(if global.is_some() { 90 } else { 300 })))
        .timeout_per_read(per_read)
        .timeout_per_write(per_write)
        .build()
        .into()
}

pub(crate) fn is_http_or_https(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

pub(crate) fn resolve_redirect_url(current: &str, location: &str) -> Option<String> {
    let base = url::Url::parse(current).ok()?;
    let next = base.join(location).ok()?;
    if !matches!(next.scheme(), "http" | "https") {
        return None;
    }
    if base.scheme() == "https" && next.scheme() != "https" {
        return None;
    }
    Some(next.into())
}

fn retry_after_secs(resp: &ureq::http::Response<ureq::Body>) -> Option<u64> {
    resp.headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

pub(crate) fn pause_unless(d: Duration, keep_going: Option<&dyn Fn() -> bool>) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if keep_going.is_some_and(|go| !go()) {
            return false;
        }
        let step = Duration::from_millis(50).min(until.saturating_duration_since(Instant::now()));
        std::thread::sleep(step);
    }
    keep_going.is_none_or(|go| go())
}

pub(crate) fn never_sent(e: &ureq::Error) -> bool {
    matches!(e, ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect))
        || matches!(e, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused)
}

pub(crate) fn net_text(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(_) => t!("box.timeout").into(),
        ureq::Error::HostNotFound => t!("box.host_not_found").into(),
        other => tr!("box.network_error", error = other),
    }
}

fn parse_fail(status: u16, text: &str) -> Fail {
    let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let code = v.get("code").and_then(Value::as_str).unwrap_or("").to_string();
    let message = v.get("message").and_then(Value::as_str).unwrap_or("").to_string();
    let context_info = v.get("context_info").cloned().unwrap_or(Value::Null);
    Fail::Status { status, code, message, context_info }
}

impl Api {
    pub fn new(hosts: Hosts, client_id: &str, client_secret: &str, refresh: &str, on_refresh: Option<RefreshHook>) -> Api {
        let auth = Auth::Refresh {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            state: Mutex::new(TokenState { refresh: refresh.into(), access: None }),
            on_refresh,
        };
        Api::with_auth(hosts, auth)
    }

    pub fn logged_in(
        hosts: Hosts,
        client_id: &str,
        client_secret: &str,
        refresh: &str,
        access: &str,
        expires_in: u64,
        on_refresh: Option<RefreshHook>,
    ) -> Api {
        let until = Instant::now() + Duration::from_secs(expires_in);
        let auth = Auth::Refresh {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            state: Mutex::new(TokenState { refresh: refresh.into(), access: Some((access.into(), until)) }),
            on_refresh,
        };
        Api::with_auth(hosts, auth)
    }

    pub fn fixed(hosts: Hosts, token: &str) -> Api {
        Api::with_auth(hosts, Auth::Fixed(token.into()))
    }

    fn with_auth(hosts: Hosts, auth: Auth) -> Api {
        Api {
            hosts,
            auth: Arc::new(auth),
            rpc: build_agent(Some(Duration::from_secs(90)), None, None, 0),
            transfer: build_agent(None, Some(Duration::from_secs(120)), Some(Duration::from_secs(120)), 0),
            cdn: build_agent(None, Some(Duration::from_secs(120)), None, 0),
            requests: AtomicU64::new(0),
            max_wait: Duration::from_secs(60),
        }
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn short_waits(mut self) -> Api {
        self.max_wait = Duration::from_millis(50);
        self
    }

    pub fn refresh_token(&self) -> Option<String> {
        match &*self.auth {
            Auth::Refresh { state, .. } => Some(state.lock().unwrap_or_else(|e| e.into_inner()).refresh.clone()),
            Auth::Fixed(_) => None,
        }
    }

    pub fn current_access(&self) -> Option<(String, u64)> {
        match &*self.auth {
            Auth::Refresh { state, .. } => state.lock().unwrap_or_else(|e| e.into_inner()).access.as_ref().map(|(tok, until)| {
                let left = until.saturating_duration_since(Instant::now()).as_secs();
                (tok.clone(), left)
            }),
            Auth::Fixed(t) => Some((t.clone(), 3600)),
        }
    }

    pub fn revoke_current(&self) {
        if let Auth::Refresh { client_id, client_secret, state, .. } = &*self.auth {
            let refresh = state.lock().unwrap_or_else(|e| e.into_inner()).refresh.clone();
            crate::oauth::revoke(&self.rpc, &self.hosts.api, client_id, client_secret, &refresh);
        }
    }

    /// Single-flight token acquisition. Holds the mutex across refresh so concurrent 401s
    /// never reuse a single-use Box refresh token.
    fn token(&self, stale: Option<&str>) -> Result<String, Fail> {
        match &*self.auth {
            Auth::Fixed(t) => Ok(t.clone()),
            Auth::Refresh { client_id, client_secret, state, on_refresh } => {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((tok, until)) = &st.access
                    && Some(tok.as_str()) != stale
                    && Instant::now() + Duration::from_secs(60) < *until
                {
                    return Ok(tok.clone());
                }
                let fresh = crate::oauth::refresh(&self.rpc, &self.hosts.api, client_id, client_secret, &st.refresh)?;
                let access = fresh.access_token.clone();
                st.access = Some((fresh.access_token, Instant::now() + Duration::from_secs(fresh.expires_in.max(60))));
                if let Some(new_refresh) = fresh.refresh_token.filter(|r| !r.is_empty()) {
                    st.refresh = new_refresh.clone();
                    if let Some(hook) = on_refresh {
                        hook(&new_refresh);
                    }
                }
                Ok(access)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn send_with(
        &self,
        method: &str,
        url: &str,
        transfer_agent: bool,
        headers: &[(&str, &str)],
        body: &mut Body<'_>,
        repeat: bool,
        keep_going: Option<&dyn Fn() -> bool>,
    ) -> Result<ureq::http::Response<ureq::Body>, Fail> {
        let agent = if transfer_agent { &self.transfer } else { &self.rpc };
        let mut refreshed: Option<String> = None;
        let (mut waits, mut tries) = (0u32, 0u32);
        let mut reached = false;
        loop {
            if keep_going.is_some_and(|go| !go()) {
                return Err(Fail::Other(crate::CANCELLED.into()));
            }
            let tk = self.token(refreshed.as_deref())?;
            if keep_going.is_some_and(|go| !go()) {
                return Err(Fail::Other(crate::CANCELLED.into()));
            }
            self.requests.fetch_add(1, Ordering::Relaxed);
            let sent = self.dispatch(agent, method, url, &tk, headers, body);
            let mut resp = match sent {
                Ok(r) => r,
                Err(e) => {
                    if keep_going.is_some_and(|go| !go()) {
                        return Err(Fail::Other(crate::CANCELLED.into()));
                    }
                    tries += 1;
                    reached |= !never_sent(&e);
                    if !reached && tries >= TRIES {
                        return Err(Fail::Other(net_text(&e)));
                    }
                    if tries >= TRIES || !(repeat || never_sent(&e)) {
                        log(&format!("Box {method} {url}: {e}"));
                        return Err(Fail::Lost(net_text(&e)));
                    }
                    if !pause_unless(Duration::from_millis(250 << tries).min(self.max_wait), keep_going) {
                        return Err(Fail::Other(crate::CANCELLED.into()));
                    }
                    continue;
                }
            };
            let status = resp.status().as_u16();
            if (200..400).contains(&status) {
                return Ok(resp);
            }
            let header_wait = retry_after_secs(&resp);
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            match status {
                401 if refreshed.is_none() && matches!(&*self.auth, Auth::Refresh { .. }) => {
                    refreshed = Some(tk);
                }
                401 => {
                    log(&format!("Box 401 on {method} {url}"));
                    return Err(Fail::Auth(t!("box.access_revoked").into()));
                }
                429 | 503 if waits + 1 < WAITS => {
                    waits += 1;
                    let asked = header_wait.unwrap_or(1 << waits.min(5));
                    let wait = Duration::from_secs(asked.max(1)).min(self.max_wait);
                    log(&format!("Box {status} on {method} {url}: waiting {} s", wait.as_secs_f32()));
                    if !pause_unless(wait, keep_going) {
                        return Err(Fail::Other(crate::CANCELLED.into()));
                    }
                }
                429 | 503 => return Err(Fail::Other(t!("box.too_many_requests").into())),
                500..=599 if repeat && tries + 1 < TRIES => {
                    tries += 1;
                    if !pause_unless(Duration::from_millis(250 << tries).min(self.max_wait), keep_going) {
                        return Err(Fail::Other(crate::CANCELLED.into()));
                    }
                }
                500..=599 => {
                    log(&format!("Box HTTP {status} on {method} {url}"));
                    return Err(Fail::Lost(tr!("box.http_error", status)));
                }
                _ => return Err(parse_fail(status, &text)),
            }
        }
    }

    fn dispatch(
        &self,
        agent: &ureq::Agent,
        method: &str,
        url: &str,
        token: &str,
        headers: &[(&str, &str)],
        body: &mut Body<'_>,
    ) -> std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error> {
        let auth_header = format!("Bearer {token}");
        macro_rules! with_headers {
            ($req:expr) => {{
                let mut r = $req.header("Authorization", &auth_header);
                for (k, v) in headers {
                    r = r.header(*k, *v);
                }
                r
            }};
        }
        match body {
            Body::Empty => match method {
                "GET" => with_headers!(agent.get(url)).call(),
                "DELETE" => with_headers!(agent.delete(url)).call(),
                "POST" => with_headers!(agent.post(url)).send_empty(),
                "PUT" => with_headers!(agent.put(url)).send_empty(),
                _ => with_headers!(agent.get(url)).call(),
            },
            Body::Json(json) => match method {
                "PUT" => with_headers!(agent.put(url)).header("Content-Type", "application/json").send(json.as_bytes()),
                _ => with_headers!(agent.post(url)).header("Content-Type", "application/json").send(json.as_bytes()),
            },
            Body::Bytes(data, ct) => match method {
                "PUT" => with_headers!(agent.put(url))
                    .header("Content-Type", *ct)
                    .header("Content-Length", &data.len().to_string())
                    .send(*data),
                _ => with_headers!(agent.post(url))
                    .header("Content-Type", *ct)
                    .header("Content-Length", &data.len().to_string())
                    .send(*data),
            },
            Body::Reader(make_reader, len, ct) => {
                let mut reader = make_reader().map_err(ureq::Error::Io)?;
                match method {
                    "PUT" => with_headers!(agent.put(url))
                        .header("Content-Type", ct.as_str())
                        .header("Content-Length", &len.to_string())
                        .send(ureq::SendBody::from_reader(&mut reader)),
                    _ => with_headers!(agent.post(url))
                        .header("Content-Type", ct.as_str())
                        .header("Content-Length", &len.to_string())
                        .send(ureq::SendBody::from_reader(&mut reader)),
                }
            }
        }
    }

    pub fn read_json(&self, mut resp: ureq::http::Response<ureq::Body>) -> Result<Value, Fail> {
        let text = resp.body_mut().with_config().limit(64 << 20).read_to_string().map_err(|e| Fail::Lost(net_text(&e)))?;
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&text).map_err(|e| Fail::Other(tr!("box.unexpected_answer", error = e)))
    }

    pub fn get_json(&self, path: &str) -> Result<Value, Fail> {
        let url = format!("{}/2.0{path}", self.hosts.api);
        let resp = self.send_with("GET", &url, false, &[], &mut Body::Empty, true, None)?;
        self.read_json(resp)
    }

    pub fn post_json(&self, path: &str, body: &Value, repeat: bool) -> Result<Value, Fail> {
        let url = format!("{}/2.0{path}", self.hosts.api);
        let resp = self.send_with("POST", &url, false, &[], &mut Body::Json(body.to_string()), repeat, None)?;
        self.read_json(resp)
    }

    pub fn post_json_abs(&self, url: &str, body: &Value, headers: &[(&str, &str)], keep_going: Option<&dyn Fn() -> bool>) -> Result<ureq::http::Response<ureq::Body>, Fail> {
        self.send_with("POST", url, false, headers, &mut Body::Json(body.to_string()), true, keep_going)
    }

    pub fn put_json(&self, path: &str, body: &Value) -> Result<Value, Fail> {
        let url = format!("{}/2.0{path}", self.hosts.api);
        let resp = self.send_with("PUT", &url, false, &[], &mut Body::Json(body.to_string()), true, None)?;
        self.read_json(resp)
    }

    pub fn delete(&self, path: &str) -> Result<(), Fail> {
        let url = format!("{}/2.0{path}", self.hosts.api);
        let _ = self.send_with("DELETE", &url, false, &[], &mut Body::Empty, false, None)?;
        Ok(())
    }

    pub fn delete_abs_best_effort(&self, url: &str) {
        let _ = self.send_with("DELETE", url, false, &[], &mut Body::Empty, false, None);
    }

    pub(crate) fn upload_body(&self, url: &str, body: &mut Body<'_>, headers: &[(&str, &str)], keep_going: Option<&dyn Fn() -> bool>) -> Result<Value, Fail> {
        let resp = self.send_with("POST", url, true, headers, body, false, keep_going)?;
        let status = resp.status().as_u16();
        if status >= 400 {
            return Err(Fail::Other(tr!("box.http_error", status)));
        }
        self.read_json(resp)
    }

    pub(crate) fn put_part(&self, url: &str, data: &[u8], headers: &[(&str, &str)], keep_going: &dyn Fn() -> bool) -> Result<Value, Fail> {
        let resp = self.send_with("PUT", url, true, headers, &mut Body::Bytes(data, "application/octet-stream"), true, Some(keep_going))?;
        self.read_json(resp)
    }

    /// Calls `GET /2.0/files/{file_id}/content` with redirects disabled.
    /// Waits on `202 Accepted` honoring `Retry-After`.
    pub fn resolve_download_url(&self, file_id: &str, keep_going: &dyn Fn() -> bool) -> Result<DownloadTarget, Fail> {
        let url = format!("{}/2.0/files/{file_id}/content", self.hosts.api);
        let mut waits = 0u32;
        loop {
            let resp = self.send_with("GET", &url, true, &[], &mut Body::Empty, true, Some(keep_going))?;
            let status = resp.status().as_u16();
            match status {
                301 | 302 | 307 | 308 => {
                    let loc = resp
                        .headers()
                        .get("Location")
                        .and_then(|v| v.to_str().ok())
                        .ok_or_else(|| Fail::Other(t!("box.download_missing_location").into()))?;
                    let resolved = resolve_redirect_url(&url, loc)
                        .ok_or_else(|| Fail::Other(t!("box.download_invalid_location").into()))?;
                    return Ok(DownloadTarget::Redirect(resolved));
                }
                202 if waits + 1 < WAITS => {
                    waits += 1;
                    let wait = Duration::from_secs(retry_after_secs(&resp).unwrap_or(1).max(1)).min(self.max_wait);
                    if !pause_unless(wait, Some(keep_going)) {
                        return Err(Fail::Other(crate::CANCELLED.into()));
                    }
                }
                202 => return Err(Fail::Other(t!("box.file_not_ready").into())),
                200 => return Ok(DownloadTarget::Direct(resp)),
                other => return Err(Fail::Other(tr!("box.http_error", status = other))),
            }
        }
    }

    /// Fetches a pre-signed download URL WITHOUT sending any `Authorization` header.
    pub fn cdn_get(&self, initial_url: &str, range: Option<(u64, Option<u64>)>, keep_going: &dyn Fn() -> bool) -> Result<ureq::http::Response<ureq::Body>, Fail> {
        if !is_http_or_https(initial_url) {
            return Err(Fail::Other(t!("box.download_invalid_location").into()));
        }
        let mut url = initial_url.to_string();
        let mut hops = 0u32;
        let mut waits = 0u32;
        loop {
            if !keep_going() {
                return Err(Fail::Other(crate::CANCELLED.into()));
            }
            let mut req = self.cdn.get(&url).header("Accept-Encoding", "identity");
            if let Some((from, to)) = range {
                let value = match to {
                    Some(end) if end > from => format!("bytes={from}-{}", end - 1),
                    _ => format!("bytes={from}-"),
                };
                req = req.header("Range", value);
            }
            self.requests.fetch_add(1, Ordering::Relaxed);
            let resp = req.call().map_err(|e| Fail::Lost(net_text(&e)))?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 307 | 308) {
                if hops >= 4 {
                    return Err(Fail::Other(t!("box.too_many_redirects").into()));
                }
                let loc = resp
                    .headers()
                    .get("Location")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| Fail::Other(t!("box.download_missing_location").into()))?;
                url = resolve_redirect_url(&url, loc).ok_or_else(|| Fail::Other(t!("box.download_invalid_location").into()))?;
                hops += 1;
                continue;
            }
            if matches!(status, 429 | 503) && waits + 1 < WAITS {
                waits += 1;
                let wait = Duration::from_secs(retry_after_secs(&resp).unwrap_or(1 << waits.min(5)).max(1)).min(self.max_wait);
                if !pause_unless(wait, Some(keep_going)) {
                    return Err(Fail::Other(crate::CANCELLED.into()));
                }
                continue;
            }
            return Ok(resp);
        }
    }
}
