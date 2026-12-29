//! Shared blocking HTTP client for S3-compatible APIs over `ureq` with AWS SigV4 signing,
//! virtual-hosted vs path-style URL building, safe bucket-region redirect handling, and
//! `Retry-After` exponential backoff.

use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use chrono::DateTime;
use openexplorer_i18n::{t, tr};
use ureq::http::Response;
use url::Url;

use crate::preset::Preset;
use crate::sigv4::{self, SignParams};
use crate::xml::{self, S3Error};
use crate::{CANCELLED, Result};

type LogFn = fn(&str);
static LOGGER: LazyLock<Mutex<Option<LogFn>>> = LazyLock::new(Mutex::default);

pub fn set_log(f: LogFn) {
    *LOGGER.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

pub(crate) fn log(msg: &str) {
    if let Some(f) = *LOGGER.lock().unwrap_or_else(|e| e.into_inner()) {
        f(msg);
    }
}

pub(crate) const DEFAULT_ATTEMPTS: u32 = 5;
pub(crate) const DEFAULT_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(32);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(120);
const PAUSE_DEFAULT_SECS: u64 = 15;
const TICK: Duration = Duration::from_millis(50);

/// Seconds since the Unix epoch.
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Parses a `Retry-After` header (delta seconds or HTTP-date), capped at [`MAX_RETRY_AFTER`].
pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    let trimmed = value.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    }
    let dt = DateTime::parse_from_rfc2822(trimmed).ok()?;
    let now = chrono::Utc::now();
    let delta = dt.signed_duration_since(now).num_seconds().max(0) as u64;
    Some(Duration::from_secs(delta).min(MAX_RETRY_AFTER))
}

/// Sleeps for `delay` in short cancel-aware ticks. Returns `false` if `stop()` becomes true.
pub(crate) fn wait_cancelable(delay: Duration, mut stop: impl FnMut() -> bool) -> bool {
    if delay.is_zero() {
        return !stop();
    }
    let deadline = Instant::now() + delay;
    while Instant::now() < deadline {
        if stop() {
            return false;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(left.min(TICK));
    }
    !stop()
}

/// Structured HTTP/network failure for retry and error formatting.
#[derive(Clone, Debug)]
pub enum Fail {
    Status {
        status: u16,
        code: String,
        message: String,
        region: Option<String>,
        retry_after: Option<Duration>,
    },
    Network(String),
    Cancelled,
}

impl Fail {
    pub fn status(&self) -> u16 {
        match self {
            Fail::Status { status, .. } => *status,
            _ => 0,
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Fail::Status { code, .. } => code.as_str(),
            _ => "",
        }
    }

    pub fn transient(&self) -> bool {
        match self {
            Fail::Network(_) => true,
            Fail::Status { status, code, .. } => {
                matches!(*status, 408 | 429 | 500 | 502 | 503 | 504)
                    || matches!(code.as_str(), "SlowDown" | "RequestTimeout" | "InternalError" | "ServiceUnavailable")
            }
            Fail::Cancelled => false,
        }
    }

    pub fn rate_limited(&self) -> bool {
        matches!(self, Fail::Status { status: 429 | 503, .. })
            || matches!(self, Fail::Status { code, .. } if code == "SlowDown")
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Fail::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub fn redirect_region(&self) -> Option<&str> {
        match self {
            Fail::Status { status: 301 | 307 | 400, region: Some(r), .. } if !r.is_empty() => Some(r.as_str()),
            _ => None,
        }
    }

    pub fn text(&self) -> String {
        match self {
            Fail::Cancelled => CANCELLED.into(),
            Fail::Network(msg) => msg.clone(),
            Fail::Status { status, code, message, .. } => format_s3_error(*status, code, message),
        }
    }
}

impl From<Fail> for String {
    fn from(f: Fail) -> String {
        f.text()
    }
}

pub(crate) fn format_s3_error(status: u16, code: &str, message: &str) -> String {
    match code {
        "InvalidAccessKeyId" | "SignatureDoesNotMatch" => t!("s3.invalid_access_key_or_secret").into(),
        "AccessDenied" => t!("s3.access_denied").into(),
        "NoSuchBucket" if !message.is_empty() => tr!("s3.bucket_not_found_name", name = message),
        "NoSuchKey" if !message.is_empty() => tr!("s3.name_not_found", name = message),
        _ if !message.is_empty() => tr!("s3.request_failed_status", status, message),
        _ if !code.is_empty() => tr!("s3.request_failed_status", status, message = code),
        _ => tr!("s3.request_failed_status", status, message = format!("HTTP {status}")),
    }
}

pub(crate) fn failure_from_response(resp: &mut Response<ureq::Body>) -> Fail {
    let status = resp.status().as_u16();
    let retry_after = header_str(resp, "retry-after").as_deref().and_then(parse_retry_after);
    let header_region = header_str(resp, "x-amz-bucket-region").filter(|r| !r.is_empty());
    let body = read_body_string(resp).unwrap_or_default();
    let parsed = xml::parse_error(&body).unwrap_or_default();
    Fail::Status {
        status,
        code: parsed.code,
        message: parsed.message,
        region: header_region.or(parsed.region),
        retry_after,
    }
}

pub(crate) fn header_str(resp: &Response<ureq::Body>, name: &str) -> Option<String> {
    resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
}

const MAX_XML_BODY: u64 = 16 * 1024 * 1024;

pub(crate) fn read_body_string(resp: &mut Response<ureq::Body>) -> std::result::Result<String, Fail> {
    let mut buf = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_XML_BODY + 1)
        .read_to_end(&mut buf)
        .map_err(|e| Fail::Network(e.to_string()))?;
    if buf.len() as u64 > MAX_XML_BODY {
        return Err(Fail::Network(t!("s3.unexpected_answer").into()));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Rejects bucket names that could hijack virtual-hosted URL authority or traverse path-style paths.
pub fn is_valid_bucket(bucket: &str) -> bool {
    !bucket.is_empty()
        && bucket != "."
        && bucket != ".."
        && !bucket.starts_with('.')
        && !bucket.ends_with('.')
        && bucket.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Prepared request target URL, `Host` header, canonical URI path, and signing region.
#[derive(Clone, Debug)]
pub struct RequestTarget {
    pub url: String,
    pub host: String,
    pub canonical_path: String,
    pub region: String,
    pub(crate) base_endpoint: String,
}

/// Shared blocking S3 API client. One `ureq::Agent` pools keep-alive connections across transfers.
pub struct Api {
    pub agent: ureq::Agent,
    pub preset: Preset,
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    secret_key: String,
    pub path_style: bool,
    pub attempts: u32,
    pub backoff: Duration,
    paused_until: AtomicU64,
    bucket_regions: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for Api {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Api")
            .field("preset", &self.preset)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("access_key", &self.access_key)
            .field("path_style", &self.path_style)
            .finish_non_exhaustive()
    }
}

impl Api {
    pub fn new(
        preset: Preset,
        endpoint: &str,
        region: &str,
        access_key: &str,
        secret_key: &str,
        path_style: bool,
    ) -> Api {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(120)))
            .timeout_per_write(Some(Duration::from_secs(120)))
            .build();
        let region = if region.trim().is_empty() { preset.default_region() } else { region.trim() };
        Api {
            agent: config.into(),
            preset,
            endpoint: endpoint.trim_end_matches('/').to_string(),
            region: region.to_string(),
            access_key: access_key.trim().to_string(),
            secret_key: secret_key.trim().to_string(),
            path_style,
            attempts: DEFAULT_ATTEMPTS,
            backoff: DEFAULT_BACKOFF,
            paused_until: AtomicU64::new(0),
            bucket_regions: Mutex::new(HashMap::new()),
        }
    }

    pub fn secret_key(&self) -> &str {
        &self.secret_key
    }

    pub fn paused(&self, now: u64) -> Option<u64> {
        let until = self.paused_until.load(Ordering::Relaxed);
        (until > now).then(|| until - now)
    }

    pub fn note_rate_limit(&self, wait: Option<Duration>) {
        let secs = wait.map(|d| d.as_secs().max(1)).unwrap_or(PAUSE_DEFAULT_SECS);
        let target = now_secs() + secs;
        self.paused_until.fetch_max(target, Ordering::Relaxed);
    }

    pub(crate) fn target_region_and_endpoint(&self, bucket: Option<&str>) -> (String, String) {
        let Some(b) = bucket else {
            return (self.region.clone(), self.endpoint.clone());
        };
        let learned = self.bucket_regions.lock().unwrap_or_else(|e| e.into_inner()).get(b).cloned();
        match learned {
            Some(r) => {
                let ep = self.regional_endpoint_if_trusted(&r);
                (r, ep)
            }
            None => (self.region.clone(), self.endpoint.clone()),
        }
    }

    fn regional_endpoint_if_trusted(&self, region: &str) -> String {
        let Ok(parsed) = Url::parse(&self.endpoint) else {
            return self.endpoint.clone();
        };
        let Some(host) = parsed.host_str() else {
            return self.endpoint.clone();
        };
        if self.preset.host_matches_domain(host)
            && let Some(regional) = self.preset.regional_endpoint(region)
        {
            return regional;
        }
        self.endpoint.clone()
    }

    /// Chooses whether a request to `bucket` uses path-style URLs.
    fn uses_path_style(&self, parsed: &Url, bucket: Option<&str>) -> bool {
        let Some(b) = bucket else { return true };
        if self.path_style {
            return true;
        }
        if !parsed.path().trim_matches('/').is_empty() {
            return true;
        }
        if parsed.scheme() == "https" && b.contains('.') {
            return true;
        }
        let Some(host) = parsed.host_str() else { return true };
        if host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok() || host.starts_with('[') {
            return true;
        }
        false
    }

    /// Builds endpoint, URL, `Host`, and canonical URI path for `(bucket, key, query)`.
    pub fn build_target(&self, bucket: Option<&str>, key: Option<&str>, query: &[(&str, &str)]) -> Result<RequestTarget> {
        if let Some(b) = bucket
            && !is_valid_bucket(b)
        {
            return Err(t!("common.that_name_cant_be_used").into());
        }
        if let Some(k) = key
            && k.split('/').any(|seg| seg == "..")
        {
            return Err(t!("common.that_name_cant_be_used").into());
        }
        let (region, base_str) = self.target_region_and_endpoint(bucket);
        let parsed = Url::parse(&base_str).map_err(|_| t!("s3.invalid_endpoint").to_string())?;
        let scheme = parsed.scheme();
        let raw_host = parsed.host_str().ok_or_else(|| t!("s3.invalid_endpoint").to_string())?;
        let default_port = if scheme == "https" { 443 } else { 80 };
        let port_suffix = match parsed.port() {
            Some(p) if p != default_port => format!(":{p}"),
            _ => String::new(),
        };
        let base_path_raw = percent_encoding::percent_decode_str(parsed.path().trim_end_matches('/')).decode_utf8_lossy();
        let base_path = base_path_raw.as_ref();
        let use_path_style = self.uses_path_style(&parsed, bucket);

        let (host, canonical_path) = if use_path_style {
            let mut path = base_path.to_string();
            if let Some(b) = bucket {
                path.push('/');
                path.push_str(b);
                if let Some(k) = key.filter(|k| !k.is_empty()) {
                    path.push('/');
                    path.push_str(k);
                } else {
                    path.push('/');
                }
            } else if path.is_empty() {
                path.push('/');
            }
            (format!("{raw_host}{port_suffix}"), path)
        } else {
            let b = bucket.expect("virtual-hosted requires bucket");
            let mut path = String::from("/");
            if let Some(k) = key.filter(|k| !k.is_empty()) {
                path.push_str(k);
            }
            (format!("{b}.{raw_host}{port_suffix}"), path)
        };

        let encoded_uri = sigv4::encode_path(&canonical_path);
        let mut url = format!("{scheme}://{host}{encoded_uri}");
        if !query.is_empty() {
            url.push('?');
            url.push_str(&sigv4::canonical_query(query));
        }
        Ok(RequestTarget { url, host, canonical_path, region, base_endpoint: base_str })
    }

    /// Records a valid bucket region redirect and returns `true` when either the caller's
    /// `sent_region` or `sent_endpoint` differs from the post-redirect target (so concurrent
    /// siblings hitting a global or old-region endpoint each retry once).
    pub fn apply_redirect(&self, bucket: &str, sent_region: &str, sent_endpoint: &str, new_region: &str) -> bool {
        let r = new_region.trim();
        if !crate::preset::is_valid_region(r) {
            return false;
        }
        {
            let mut map = self.bucket_regions.lock().unwrap_or_else(|e| e.into_inner());
            if map.get(bucket).map(String::as_str) != Some(r) {
                map.insert(bucket.to_string(), r.to_string());
            }
        }
        let after = self.regional_endpoint_if_trusted(r);
        sent_region != r || sent_endpoint != after
    }

    /// Signs headers for a request target and payload hash.
    pub fn sign_target(
        &self,
        method: &str,
        target: &RequestTarget,
        query: &[(&str, &str)],
        extra_headers: &[(&str, &str)],
        payload_hash: &str,
    ) -> sigv4::SignedHeaders {
        sigv4::sign(&SignParams {
            method,
            path: &target.canonical_path,
            query,
            host: &target.host,
            extra_headers,
            payload_hash,
            access_key: &self.access_key,
            secret_key: &self.secret_key,
            region: &target.region,
        })
    }

    /// Builds and sends one signed request with an optional empty/byte body.
    #[allow(clippy::too_many_arguments)]
    pub fn send_once(
        &self,
        method: &str,
        bucket: Option<&str>,
        key: Option<&str>,
        query: &[(&str, &str)],
        extra_headers: &[(&str, &str)],
        body: Option<&[u8]>,
        timeout_read: Option<Duration>,
    ) -> std::result::Result<Response<ureq::Body>, Fail> {
        let target = self.build_target(bucket, key, query).map_err(Fail::Network)?;
        let payload_bytes = body.unwrap_or(&[]);
        let payload_hash = sigv4::sha256_hex(payload_bytes);
        let signed = self.sign_target(method, &target, query, extra_headers, &payload_hash);

        fn apply_headers<B>(
            mut r: ureq::RequestBuilder<B>,
            host: &str,
            signed: &sigv4::SignedHeaders,
            extra_headers: &[(&str, &str)],
            timeout_read: Option<Duration>,
        ) -> ureq::RequestBuilder<B> {
            r = r
                .header("Host", host)
                .header("x-amz-date", &signed.amz_date)
                .header("x-amz-content-sha256", &signed.content_sha256)
                .header("Authorization", &signed.authorization);
            for &(k, v) in extra_headers {
                r = r.header(k, v);
            }
            if let Some(t) = timeout_read {
                r = r.config().timeout_recv_response(Some(t * 3)).timeout_per_read(Some(t)).build();
            }
            r
        }
        let sent = match method {
            "GET" if body.is_none() => apply_headers(self.agent.get(&target.url), &target.host, &signed, extra_headers, timeout_read).call(),
            "HEAD" if body.is_none() => apply_headers(self.agent.head(&target.url), &target.host, &signed, extra_headers, timeout_read).call(),
            "DELETE" if body.is_none() => apply_headers(self.agent.delete(&target.url), &target.host, &signed, extra_headers, timeout_read).call(),
            "GET" => apply_headers(self.agent.get(&target.url).force_send_body(), &target.host, &signed, extra_headers, timeout_read).send(payload_bytes),
            "HEAD" => apply_headers(self.agent.head(&target.url).force_send_body(), &target.host, &signed, extra_headers, timeout_read).send(payload_bytes),
            "DELETE" => apply_headers(self.agent.delete(&target.url).force_send_body(), &target.host, &signed, extra_headers, timeout_read).send(payload_bytes),
            "PUT" => apply_headers(self.agent.put(&target.url), &target.host, &signed, extra_headers, timeout_read).send(payload_bytes),
            "POST" => apply_headers(self.agent.post(&target.url), &target.host, &signed, extra_headers, timeout_read).send(payload_bytes),
            _ => return Err(Fail::Network(format!("unsupported method {method}"))),
        };
        sent.map_err(|e| Fail::Network(e.to_string()))
    }

    /// Runs a signed request with automatic region-redirect (once) and transient retry/backoff.
    #[allow(clippy::too_many_arguments)]
    pub fn request(
        &self,
        method: &str,
        bucket: Option<&str>,
        key: Option<&str>,
        query: &[(&str, &str)],
        extra_headers: &[(&str, &str)],
        body: Option<&[u8]>,
        patient: bool,
        stop: &dyn Fn() -> bool,
    ) -> std::result::Result<Response<ureq::Body>, Fail> {
        let max_tries = if patient { self.attempts } else { 1 };
        let mut delay = self.backoff;
        let mut redirected = false;
        let mut tries = 0u32;
        loop {
            if stop() {
                return Err(Fail::Cancelled);
            }
            let (sent_region, sent_ep) = self.target_region_and_endpoint(bucket);
            let fail = match self.send_once(method, bucket, key, query, extra_headers, body, None) {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    if (200..300).contains(&status) {
                        return Ok(resp);
                    }
                    failure_from_response(&mut resp)
                }
                Err(f) => f,
            };
            if fail.rate_limited() {
                self.note_rate_limit(fail.retry_after());
            }
            if !redirected
                && let Some(b) = bucket
                && let Some(region) = fail.redirect_region()
                && self.apply_redirect(b, &sent_region, &sent_ep, region)
            {
                redirected = true;
                log(&format!("S3 bucket {b}: redirect para região {region}"));
                continue;
            }
            if fail.transient() && tries + 1 < max_tries {
                tries += 1;
                let wait = fail.retry_after().unwrap_or(delay);
                log(&format!("S3 {method} retry {tries}/{max_tries} após {wait:?}: {}", fail.text()));
                if !wait_cancelable(wait, stop) {
                    return Err(Fail::Cancelled);
                }
                delay = (delay * 2).min(MAX_BACKOFF);
                continue;
            }
            return Err(fail);
        }
    }

    /// Runs a signed request whose HTTP 200 XML body might still hold `<Error>` (as S3 specifies
    /// for `CopyObject`, `UploadPartCopy`, and `CompleteMultipartUpload`).
    #[allow(clippy::too_many_arguments)]
    pub fn request_xml_checked(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        query: &[(&str, &str)],
        extra_headers: &[(&str, &str)],
        body: Option<&[u8]>,
        stop: &dyn Fn() -> bool,
    ) -> std::result::Result<String, Fail> {
        let mut delay = self.backoff;
        let mut tries = 0u32;
        loop {
            let mut resp = self.request(method, Some(bucket), Some(key), query, extra_headers, body, true, stop)?;
            let text = read_body_string(&mut resp)?;
            if let Some(S3Error { code, message, region, .. }) = xml::parse_error(&text) {
                let fail = Fail::Status { status: 200, code, message, region, retry_after: None };
                if fail.rate_limited() {
                    self.note_rate_limit(None);
                }
                if fail.transient() && tries + 1 < self.attempts {
                    tries += 1;
                    if !wait_cancelable(delay, stop) {
                        return Err(Fail::Cancelled);
                    }
                    delay = (delay * 2).min(MAX_BACKOFF);
                    continue;
                }
                return Err(fail);
            }
            return Ok(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_style_fallback_and_safe_region_rewrite() {
        let api = Api::new(Preset::Aws, "https://s3.us-east-1.amazonaws.com", "us-east-1", "ak", "sk", false);
        let t = api.build_target(Some("my-bucket"), Some("a b.txt"), &[]).unwrap();
        assert_eq!(t.host, "my-bucket.s3.us-east-1.amazonaws.com");
        assert_eq!(t.url, "https://my-bucket.s3.us-east-1.amazonaws.com/a%20b.txt");

        // Bucket containing dots under HTTPS forces path-style for TLS cert validity.
        let t_dot = api.build_target(Some("my.dotted.bucket"), Some("x.txt"), &[]).unwrap();
        assert_eq!(t_dot.host, "s3.us-east-1.amazonaws.com");
        assert_eq!(t_dot.url, "https://s3.us-east-1.amazonaws.com/my.dotted.bucket/x.txt");

        // Trusted AWS region rewrite succeeds.
        assert!(api.apply_redirect("eu-bkt", "us-east-1", "https://s3.us-east-1.amazonaws.com", "eu-west-1"));
        let t_eu = api.build_target(Some("eu-bkt"), Some("x.txt"), &[]).unwrap();
        assert_eq!(t_eu.host, "eu-bkt.s3.eu-west-1.amazonaws.com");

        // Custom/untrusted endpoint never rewrites host on region hint.
        let custom = Api::new(Preset::Custom, "https://s3.internal:9443/prefix", "us-east-1", "ak", "sk", false);
        assert!(custom.apply_redirect("bkt", "us-east-1", "https://s3.internal:9443/prefix", "eu-west-1"));
        let t_c = custom.build_target(Some("bkt"), Some("x.txt"), &[]).unwrap();
        assert_eq!(t_c.host, "s3.internal:9443");
        assert_eq!(t_c.canonical_path, "/prefix/bkt/x.txt");

        // Encoded base path is not double-encoded.
        let enc = Api::new(Preset::Custom, "https://s3.internal/my%20s3", "us-east-1", "ak", "sk", true);
        let t_enc = enc.build_target(Some("bkt"), Some("a b.txt"), &[]).unwrap();
        assert_eq!(t_enc.url, "https://s3.internal/my%20s3/bkt/a%20b.txt");

        // Invalid bucket names and `..` key segments are rejected.
        for bad in ["", ".", "..", ".dot", "dot.", "a/b", "a?b", "a#@b", "a b"] {
            assert!(api.build_target(Some(bad), Some("x.txt"), &[]).is_err(), "accepted {bad:?}");
        }
        assert!(api.build_target(Some("bucket-a"), Some("../other-bucket/secret"), &[]).is_err());
        assert!(api.build_target(Some("bucket-a"), Some("a/../b"), &[]).is_err());

        // Concurrent siblings sent to the old region both get redirected once.
        assert!(api.apply_redirect("shared-bkt", "us-east-1", "https://s3.us-east-1.amazonaws.com", "ap-northeast-1"));
        assert!(api.apply_redirect("shared-bkt", "us-east-1", "https://s3.us-east-1.amazonaws.com", "ap-northeast-1"));
        assert!(!api.apply_redirect("shared-bkt", "ap-northeast-1", "https://s3.ap-northeast-1.amazonaws.com", "ap-northeast-1"));
        assert!(!api.apply_redirect("shared-bkt", "us-east-1", "https://s3.us-east-1.amazonaws.com", "bad/region"));

        // Concurrent siblings on global/mismatched endpoint both retry when redirect matches self.region.
        let global = Api::new(Preset::Aws, "https://s3.amazonaws.com", "eu-west-1", "ak", "sk", false);
        assert!(global.apply_redirect("eu-only", "eu-west-1", "https://s3.amazonaws.com", "eu-west-1"));
        assert!(global.apply_redirect("eu-only", "eu-west-1", "https://s3.amazonaws.com", "eu-west-1"));
        assert!(!global.apply_redirect("eu-only", "eu-west-1", "https://s3.eu-west-1.amazonaws.com", "eu-west-1"));
        assert_eq!(global.build_target(Some("eu-only"), Some("a.bin"), &[]).unwrap().host, "eu-only.s3.eu-west-1.amazonaws.com");
    }
}
