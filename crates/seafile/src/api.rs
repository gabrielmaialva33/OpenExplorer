//! Seafile's REST API (hybrid `/api2/...` and `/api/v2.1/...`) over a shared blocking
//! `ureq::Agent`.
//!
//! - Login uses `POST /api2/auth-token/` with `username`, `password`, and optional `X-SEAFILE-OTP`.
//! - Authenticated calls send `Authorization: Token <token>` and `Accept: application/json`,
//!   never forwarding `Authorization` on cross-host redirects.
//! - HTTP `440`/`441` (locked encrypted library) is returned as [`Fail::Locked`] so `Account` can
//!   transparently re-unlock from its in-memory password cache or ask the user.
//! - HTTP `429` (`Retry-After` or DRF `"Expected available in X second"`), `408`, `5xx` and
//!   network errors are retried with backoff when `patient` is true.

use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use openexplorer_i18n::{t, tr};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::Value;

use crate::Result;
use crate::store::{check_token, normalize_url};

/// Pause after a 429 or 503 with no `Retry-After`, in seconds.
pub const PAUSE: u64 = 60;

/// Query-value encoding (application/x-www-form-urlencoded safe set).
const QUERY_ENCODE: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

pub(crate) fn encode_param(s: &str) -> String {
    utf8_percent_encode(s, QUERY_ENCODE).to_string()
}

/// Encodes a Seafile path query param (`p=/dir/file`), keeping `/` readable while escaping
/// everything else that could confuse query parsing or proxies.
pub(crate) fn encode_path_param(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for (i, seg) in path.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.extend(utf8_percent_encode(seg, QUERY_ENCODE));
    }
    out
}

pub(crate) fn encode_form(fields: &[(&str, &str)]) -> String {
    fields.iter().map(|(k, v)| format!("{}={}", encode_param(k), encode_param(v))).collect::<Vec<_>>().join("&")
}

/// Where request timings and events go: the app points it at its log.
static LOG: RwLock<Option<fn(&str)>> = RwLock::new(None);

pub fn set_log(f: fn(&str)) {
    *LOG.write().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

pub(crate) fn log(line: &str) {
    if let Some(f) = *LOG.read().unwrap_or_else(|e| e.into_inner()) {
        f(line);
    }
}

pub fn user_agent() -> String {
    format!("OpenExplorer/{}+ureq/3 ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS)
}

/// An agent that hands back error statuses so Seafile's error bodies can be parsed, and never
/// forwards `Authorization` across hosts on redirects.
pub(crate) fn agent(read: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .redirect_auth_headers(ureq::config::RedirectAuthHeaders::SameHost)
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(read))
        .timeout_per_read(Some(read))
        .user_agent(user_agent())
        .build()
        .into()
}

/// Why a Seafile login didn't succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The account requires a two-factor authentication OTP code (`X-SEAFILE-OTP`).
    NeedsCode,
    /// The two-factor authentication OTP code was invalid.
    WrongCode,
    Failed(String),
}

impl Refused {
    pub fn text(&self) -> String {
        match self {
            Refused::NeedsCode => t!("seafile.needs_two_factor_code").into(),
            Refused::WrongCode => t!("seafile.wrong_two_factor_code").into(),
            Refused::Failed(e) => e.clone(),
        }
    }
}

/// A call to Seafile that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    /// Encrypted library requires password unlock (HTTP 440 or 441).
    Locked,
    /// Seafile answered with an HTTP error status.
    Status { status: u16, message: String, retry_after: Option<u64> },
    /// Network or timeout failure.
    Network(String),
    /// Malformed or unexpected response.
    Other(String),
}

impl Fail {
    pub fn status(&self) -> u16 {
        match self {
            Fail::Locked => 440,
            Fail::Status { status, .. } => *status,
            _ => 0,
        }
    }

    pub fn is_locked(&self) -> bool {
        matches!(self, Fail::Locked)
    }

    pub fn busy(&self) -> bool {
        matches!(self.status(), 429 | 503)
    }

    pub fn retry_after(&self) -> Option<u64> {
        match self {
            Fail::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub fn transient(&self) -> bool {
        match self {
            Fail::Status { status, .. } => matches!(status, 408 | 429 | 500 | 502 | 503 | 504),
            Fail::Network(_) => true,
            Fail::Locked | Fail::Other(_) => false,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Fail::Locked => tr!("seafile.library_is_locked", name = "Seafile"),
            Fail::Status { status, message, .. } => error_text(*status, message),
            Fail::Network(e) => tr!("seafile.no_connection_to_seafile", error = e),
            Fail::Other(e) => e.clone(),
        }
    }
}

impl From<Fail> for String {
    fn from(f: Fail) -> String {
        f.text()
    }
}

pub fn error_text(status: u16, message: &str) -> String {
    match status {
        401 => t!("seafile.token_invalid").into(),
        403 => t!("seafile.permission_denied").into(),
        413 => t!("seafile.file_too_large_for_server").into(),
        429 => t!("seafile.too_many_requests").into(),
        _ => tr!("seafile.seafile_answered_status", status, message = if message.is_empty() { "-" } else { message }),
    }
}

/// Parses DRF throttle message `"Expected available in X second(s)."` as fallback when
/// `Retry-After` header is absent.
pub(crate) fn parse_drf_retry_after(message: &str) -> Option<u64> {
    let lower = message.to_ascii_lowercase();
    let idx = lower.find("available in ")?;
    let rest = &lower[idx + "available in ".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

pub(crate) fn parse_error_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if let Some(s) = v.get("error_msg").and_then(Value::as_str) {
            return s.to_string();
        }
        if let Some(s) = v.get("detail").and_then(Value::as_str) {
            return s.to_string();
        }
        if let Some(arr) = v.get("non_field_errors").and_then(Value::as_array) {
            let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if !joined.is_empty() {
                return joined.join("; ");
            }
        }
        if let Some(s) = v.as_str() {
            return s.to_string();
        }
    }
    trimmed.chars().take(200).collect()
}

pub(crate) fn failure(resp: &mut ureq::http::Response<ureq::Body>) -> Fail {
    let status = resp.status().as_u16();
    if status == 440 || status == 441 {
        return Fail::Locked;
    }
    let header_retry = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok());
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    let message = parse_error_body(&body);
    let retry_after = header_retry.or_else(|| if status == 429 { parse_drf_retry_after(&message) } else { None });
    Fail::Status { status, message, retry_after }
}

/// Logs in via `POST /api2/auth-token/` and returns the API token (control chars rejected).
pub fn login(base_url: &str, username: &str, password: &str, code: Option<&str>) -> std::result::Result<String, Refused> {
    let base = normalize_url(base_url).map_err(Refused::Failed)?;
    let user = username.trim();
    if user.is_empty() || password.is_empty() {
        return Err(Refused::Failed(t!("seafile.bad_credentials").into()));
    }
    let otp = code.map(|c| c.trim()).filter(|c| !c.is_empty());
    if let Some(c) = otp
        && c.chars().any(|ch| ch.is_control())
    {
        return Err(Refused::WrongCode);
    }
    let ag = agent(Duration::from_secs(30));
    let url = format!("{base}/api2/auth-token/");
    let form = encode_form(&[("username", user), ("password", password)]);
    let mut req = ag.post(&url).header("Content-Type", "application/x-www-form-urlencoded").header("Accept", "application/json");
    if let Some(c) = otp {
        req = req.header("X-SEAFILE-OTP", c);
    }
    let mut resp = req.send(&form).map_err(|e| Refused::Failed(tr!("seafile.no_connection_to_seafile", error = e)))?;
    let status = resp.status().as_u16();
    let otp_header = resp.headers().get("x-seafile-otp").and_then(|v| v.to_str().ok()).map(|s| s.trim().to_ascii_lowercase());
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    if status == 200 {
        let v: Value = serde_json::from_str(&body).map_err(|_| Refused::Failed(t!("seafile.unexpected_answer").into()))?;
        let raw = v.get("token").and_then(Value::as_str).ok_or_else(|| Refused::Failed(t!("seafile.unexpected_answer").into()))?;
        let token = check_token(raw).map_err(Refused::Failed)?;
        return Ok(token);
    }
    let msg = parse_error_body(&body);
    let lower = msg.to_ascii_lowercase();
    if status == 400 {
        if lower.contains("two factor auth token is invalid") || (otp.is_some() && (lower.contains("two factor") || otp_header.as_deref() == Some("required"))) {
            return Err(Refused::WrongCode);
        }
        if (otp.is_none() && otp_header.as_deref() == Some("required")) || lower.contains("two factor auth token is missing") {
            return Err(Refused::NeedsCode);
        }
        if lower.contains("unable to login") {
            return Err(Refused::Failed(t!("seafile.bad_credentials").into()));
        }
    }
    Err(Refused::Failed(error_text(status, &msg)))
}

/// One account's connection to its Seafile server, shared by every pane and transfer.
pub struct Api {
    pub(crate) agent: ureq::Agent,
    pub(crate) base_url: String,
    token: String,
    pub(crate) backoff: Duration,
    pub(crate) attempts: u32,
    pause_until: AtomicU64,
    pub requests: AtomicU64,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api").field("base_url", &self.base_url).finish_non_exhaustive()
    }
}

impl Api {
    pub fn new(base_url: &str, token: &str) -> Result<Api> {
        let base_url = normalize_url(base_url)?;
        let token = check_token(token)?;
        Ok(Api {
            agent: agent(Duration::from_secs(60)),
            base_url,
            token,
            backoff: Duration::from_secs(1),
            attempts: 5,
            pause_until: AtomicU64::new(0),
            requests: AtomicU64::new(0),
        })
    }

    /// Fast backoff for in-process fake tests.
    #[cfg(any(test, feature = "fake"))]
    pub fn with_fast_backoff(mut self) -> Self {
        self.backoff = Duration::from_millis(10);
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn auth_header(&self) -> String {
        format!("Token {}", self.token)
    }

    pub(crate) fn url(&self, path: &str) -> String {
        if path.starts_with('/') { format!("{}{path}", self.base_url) } else { format!("{}/{path}", self.base_url) }
    }

    /// Seconds left in a pause Seafile asked for (429/503), if any.
    pub(crate) fn paused(&self, now: u64) -> Option<u64> {
        let until = self.pause_until.load(Ordering::Relaxed);
        (until > now).then(|| until - now)
    }

    pub(crate) fn note_pause(&self, wait_secs: u64) {
        let until = crate::cache::now().saturating_add(wait_secs);
        self.pause_until.fetch_max(until, Ordering::Relaxed);
    }

    fn run_with<T>(&self, patient: bool, mut send: impl FnMut() -> std::result::Result<T, Fail>) -> std::result::Result<T, Fail> {
        let mut delay = self.backoff;
        let max_tries = if patient { self.attempts.max(1) } else { 1 };
        for attempt in 0..max_tries {
            self.requests.fetch_add(1, Ordering::Relaxed);
            match send() {
                Ok(v) => return Ok(v),
                Err(f) => {
                    if f.busy() {
                        self.note_pause(f.retry_after().unwrap_or(PAUSE));
                    }
                    if f.transient() && attempt + 1 < max_tries {
                        let wait = match f.retry_after() {
                            Some(s) => Duration::from_secs(s).min(Duration::from_secs(120)),
                            None => delay,
                        };
                        log(&format!("Seafile tentativa {} falhou ({}), aguardando {:?}", attempt + 1, f.status(), wait));
                        std::thread::sleep(wait);
                        delay = (delay * 2).min(Duration::from_secs(32));
                        continue;
                    }
                    return Err(f);
                }
            }
        }
        unreachable!("max_tries >= 1")
    }

    fn read_json_resp(mut resp: ureq::http::Response<ureq::Body>) -> std::result::Result<Value, Fail> {
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(failure(&mut resp));
        }
        let body = resp.body_mut().read_to_string().map_err(|e| Fail::Network(e.to_string()))?;
        if body.trim().is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_str(&body).map_err(|_| Fail::Other(t!("seafile.unexpected_answer").into()))
    }

    pub(crate) fn get_json(&self, path: &str, patient: bool) -> std::result::Result<Value, Fail> {
        let url = self.url(path);
        let auth = self.auth_header();
        self.run_with(patient, || {
            let resp = self.agent.get(&url).header("Authorization", &auth).header("Accept", "application/json").call().map_err(|e| Fail::Network(e.to_string()))?;
            Self::read_json_resp(resp)
        })
    }

    pub(crate) fn post_form(&self, path: &str, fields: &[(&str, &str)], patient: bool) -> std::result::Result<Value, Fail> {
        let url = self.url(path);
        let auth = self.auth_header();
        let body = encode_form(fields);
        self.run_with(patient, || {
            let resp = self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/json")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(&body)
                .map_err(|e| Fail::Network(e.to_string()))?;
            Self::read_json_resp(resp)
        })
    }

    /// Sends a form POST and returns `(status, body_text)` without failing on 409 (used for
    /// library unlock where `409 Conflict` means "not encrypted / already unlocked").
    pub(crate) fn post_form_raw(&self, path: &str, fields: &[(&str, &str)]) -> std::result::Result<(u16, String), Fail> {
        let url = self.url(path);
        let auth = self.auth_header();
        let body = encode_form(fields);
        self.run_with(true, || {
            let mut resp = self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/json")
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(&body)
                .map_err(|e| Fail::Network(e.to_string()))?;
            let status = resp.status().as_u16();
            if matches!(status, 408 | 429 | 500 | 502 | 503 | 504) {
                return Err(failure(&mut resp));
            }
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            Ok((status, text))
        })
    }

    pub(crate) fn post_json(&self, path: &str, body: &Value, patient: bool) -> std::result::Result<Value, Fail> {
        let url = self.url(path);
        let auth = self.auth_header();
        let payload = serde_json::to_string(body).map_err(|e| Fail::Other(e.to_string()))?;
        self.run_with(patient, || {
            let resp = self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .send(&payload)
                .map_err(|e| Fail::Network(e.to_string()))?;
            Self::read_json_resp(resp)
        })
    }

    pub(crate) fn delete(&self, path: &str, patient: bool) -> std::result::Result<Value, Fail> {
        let url = self.url(path);
        let auth = self.auth_header();
        self.run_with(patient, || {
            let resp = self.agent.delete(&url).header("Authorization", &auth).header("Accept", "application/json").call().map_err(|e| Fail::Network(e.to_string()))?;
            Self::read_json_resp(resp)
        })
    }

    pub(crate) fn delete_json(&self, path: &str, body: &Value, patient: bool) -> std::result::Result<Value, Fail> {
        let url = self.url(path);
        let auth = self.auth_header();
        let payload = serde_json::to_string(body).map_err(|e| Fail::Other(e.to_string()))?;
        self.run_with(patient, || {
            let req = ureq::http::Request::builder()
                .method("DELETE")
                .uri(&url)
                .header("Authorization", &auth)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .body(payload.clone())
                .map_err(|e| Fail::Other(e.to_string()))?;
            let resp = self.agent.run(req).map_err(|e| Fail::Network(e.to_string()))?;
            Self::read_json_resp(resp)
        })
    }
}
