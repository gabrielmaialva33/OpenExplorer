//! SSRF-safe network fetch, URL/host validation, and remote image cache pruning for plugins.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use rune_psychoscript::{Data, JsError};

use super::PluginPermissions;

pub(super) const MAX_FETCH_BYTES: usize = 1024 * 1024;
const MAX_FETCH_REQ_BODY_BYTES: usize = 256 * 1024;
const MAX_FETCH_HOPS: usize = 3;
pub(super) const MAX_IMAGE_FETCH_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_IMAGE_DIMENSION: usize = 4096;
const MAX_PLUGIN_IMAGE_CACHE_FILES: usize = 256;
const MAX_PLUGIN_IMAGE_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Validates a lowercase hostname allowed in `permissions.network` (no wildcards, ports, paths, or private/local hosts).
pub fn is_safe_network_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    #[cfg(test)]
    if host == "127.0.0.1" {
        return true;
    }
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.parse::<IpAddr>().is_ok()
    {
        return false;
    }
    if !host.contains('.') || host.contains('*') || host.contains(':') || host.contains('/') || host.contains('@') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    })
}

#[derive(Clone)]
pub(super) struct FetchOptions {
    pub(super) method: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Option<String>,
}

const MAX_FETCH_HEADER_KEY_BYTES: usize = 128;
const MAX_FETCH_HEADER_VAL_BYTES: usize = 8192;

pub(super) fn is_forbidden_fetch_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "proxy-connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "keep-alive"
            | "proxy-authorization"
    )
}

pub(super) fn parse_fetch_options(
    ctx: &mut rune_psychoscript::bridge::HostCtx<'_>,
    val: Option<rune_psychoscript::bridge::Val>,
) -> Result<FetchOptions, JsError> {
    let mut out = FetchOptions {
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
    };
    let Some(v) = val else {
        return Ok(out);
    };
    if v.is_nullish() {
        return Ok(out);
    }
    if !ctx.is_plain_object(v) {
        return Err(JsError::type_error("fetch options must be an object"));
    }
    if let Some(m_val) = ctx.obj_get_str(v, "method")
        && !m_val.is_nullish()
    {
        let Some(m) = ctx.as_str(m_val) else {
            return Err(JsError::type_error("fetch method must be a string"));
        };
        let upper = m.trim().to_ascii_uppercase();
        if !matches!(upper.as_str(), "GET" | "HEAD" | "POST") {
            return Err(JsError::type_error("fetch supports GET, HEAD, or POST only"));
        }
        out.method = upper;
    }
    if let Some(h_val) = ctx.obj_get_str(v, "headers")
        && !h_val.is_nullish()
    {
        if !ctx.is_plain_object(h_val) {
            return Err(JsError::type_error("fetch headers must be an object"));
        }
        let mut bad: Option<&'static str> = None;
        ctx.obj_for_each(h_val, |k, item| {
            if bad.is_some() {
                return;
            }
            if out.headers.len() >= 16 {
                bad = Some("too many fetch headers (max 16)");
                return;
            }
            let Some(val_str) = ctx.as_str(item) else {
                bad = Some("fetch header values must be strings");
                return;
            };
            if k.is_empty()
                || k.len() > MAX_FETCH_HEADER_KEY_BYTES
                || val_str.len() > MAX_FETCH_HEADER_VAL_BYTES
                || k.chars().any(|c| c.is_control() || c.is_whitespace() || c == ':')
                || val_str.chars().any(char::is_control)
                || is_forbidden_fetch_header(k)
            {
                bad = Some("invalid or disallowed fetch header");
                return;
            }
            out.headers.push((k.to_string(), val_str));
        });
        if let Some(msg) = bad {
            return Err(JsError::type_error(msg));
        }
    }
    if let Some(b_val) = ctx.obj_get_str(v, "body")
        && !b_val.is_nullish()
    {
        let Some(b) = ctx.as_str(b_val) else {
            return Err(JsError::type_error("fetch body must be a string"));
        };
        if b.len() > MAX_FETCH_REQ_BODY_BYTES {
            return Err(JsError::type_error("fetch body exceeds 256 KB limit"));
        }
        if matches!(out.method.as_str(), "GET" | "HEAD") {
            return Err(JsError::type_error("GET and HEAD requests cannot carry a body"));
        }
        out.body = Some(b);
    }
    Ok(out)
}

pub(super) fn parse_fetch_origin(url: &str) -> Result<(String, u16, bool), String> {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("invalid fetch URL".into());
    }
    let (rest, is_test_local) = if let Some(r) = url.strip_prefix("https://") {
        (r, false)
    } else {
        #[cfg(test)]
        if let Some(r) = url.strip_prefix("http://127.0.0.1:") {
            (r, true)
        } else {
            return Err("fetch requires an https:// URL".into());
        }
        #[cfg(not(test))]
        return Err("fetch requires an https:// URL".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("invalid fetch URL authority".into());
    }
    if is_test_local {
        if authority.is_empty() || !authority.bytes().all(|b| b.is_ascii_digit()) {
            return Err("invalid local test port".into());
        }
        let port = authority.parse::<u16>().map_err(|_| "invalid local test port".to_string())?;
        return Ok(("127.0.0.1".into(), port, true));
    }
    let (host, port_opt) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(port) = port_opt
        && port != "443"
    {
        return Err("fetch only allows standard HTTPS port 443".into());
    }
    let host_low = host.to_ascii_lowercase();
    if !is_safe_network_host(&host_low) {
        return Err("fetch host is not allowed".into());
    }
    Ok((host_low, 443, false))
}

#[cfg_attr(test, allow(dead_code))]
pub(super) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_unspecified()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..=127).contains(&b))
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(IpAddr::V4(v4));
            }
            let segs = v6.segments();
            (segs[0] & 0xe000) == 0x2000
                && !(segs[0] == 0x2001 && segs[1] == 0)
                && !(segs[0] == 0x2001 && segs[1] == 2 && segs[2] == 0)
                && !(segs[0] == 0x2001 && (segs[1] & 0xfff0) == 0x0010)
                && !(segs[0] == 0x2001 && segs[1] == 0x0db8)
                && segs[0] != 0x2002
        }
    }
}

#[cfg(not(test))]
#[derive(Debug, Default)]
struct PublicIpResolver;

#[cfg(not(test))]
impl ureq::unversioned::resolver::Resolver for PublicIpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let addrs = ureq::unversioned::resolver::DefaultResolver::default().resolve(uri, config, timeout)?;
        let mut safe = self.empty();
        for addr in &*addrs {
            if !is_public_ip(addr.ip()) {
                return Err(ureq::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "network target resolved to a non-public address",
                )));
            }
            safe.push(*addr);
        }
        if safe.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(safe)
    }
}

pub(super) fn resolve_redirect_url(base: &str, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.starts_with("https://") || loc.starts_with("http://") {
        return Ok(loc.to_string());
    }
    let scheme_end = base.find("://").ok_or_else(|| "invalid base URL".to_string())? + 3;
    let authority_end = base[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(base.len(), |i| scheme_end + i);
    let origin = &base[..authority_end];
    if loc.starts_with("//") {
        let scheme = &base[..scheme_end - 3];
        return Ok(format!("{scheme}:{loc}"));
    }
    if loc.starts_with('/') {
        return Ok(format!("{origin}{loc}"));
    }
    let path_end = base[authority_end..]
        .find(['?', '#'])
        .map_or(base.len(), |i| authority_end + i);
    let base_path = &base[..path_end];
    let prefix = base_path[..authority_end.max(base_path.rfind('/').unwrap_or(authority_end))].trim_end_matches('/');
    Ok(format!("{prefix}/{loc}"))
}

fn is_sensitive_cross_origin_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "cookie" | "proxy-authorization" | "x-api-key"
    )
}

fn is_body_descriptor_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "content-type" | "content-encoding" | "content-language" | "content-location"
    )
}

pub(super) fn prune_image_cache_dir(dir: &Path, keep: Option<&Path>) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return removed;
    };
    let mut entries: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            if name.to_string_lossy().starts_with('.') {
                return None;
            }
            let p = e.path();
            let meta = std::fs::symlink_metadata(&p).ok()?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return None;
            }
            Some((meta.modified().unwrap_or(UNIX_EPOCH), meta.len(), p))
        })
        .collect();
    let mut total: u64 = entries.iter().map(|(_, len, _)| *len).sum();
    if entries.len() <= MAX_PLUGIN_IMAGE_CACHE_FILES && total <= MAX_PLUGIN_IMAGE_CACHE_BYTES {
        return removed;
    }
    entries.sort_by_key(|(mtime, _, _)| *mtime);
    let mut remaining = entries.len();
    for (_, len, path) in entries {
        if remaining <= MAX_PLUGIN_IMAGE_CACHE_FILES && total <= MAX_PLUGIN_IMAGE_CACHE_BYTES {
            break;
        }
        if keep.is_some_and(|k| k == path) {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {
                remaining = remaining.saturating_sub(1);
                total = total.saturating_sub(len);
                removed.push(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                remaining = remaining.saturating_sub(1);
                total = total.saturating_sub(len);
                removed.push(path);
            }
            Err(_) => {}
        }
    }
    removed
}

pub(super) enum FetchImageError {
    Transient,
    Permanent,
}

fn build_fetch_agent() -> ureq::Agent {
    let builder = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false);
    #[cfg(not(test))]
    {
        use ureq::unversioned::transport::{Connector, RustlsConnector, TcpConnector};
        let config = builder.https_only(true).build();
        let connector = ().chain(TcpConnector::default()).chain(RustlsConnector::default());
        ureq::Agent::with_parts(config, connector, PublicIpResolver)
    }
    #[cfg(test)]
    {
        builder.build().into()
    }
}

struct FetchedResponse {
    status: u16,
    content_type: String,
    bytes: Vec<u8>,
}

enum FetchError {
    Cancelled,
    InvalidOrigin(String),
    NetworkDenied(String),
    Transport(String),
    RedirectMissingLocation(u16),
    TooManyRedirects,
    InvalidRedirect(String),
    CrossOriginBody,
    HttpStatus(u16),
    TooLarge,
}

fn execute_confined_fetch(
    url: &str,
    opts: FetchOptions,
    max_bytes: usize,
    require_ok_status: bool,
    perms_fn: impl Fn() -> PluginPermissions,
    alive: impl Fn() -> bool,
) -> Result<FetchedResponse, FetchError> {
    let mut cur_url = url.to_string();
    let mut cur_method = opts.method;
    let mut cur_body = opts.body;
    let mut cur_headers = opts.headers;
    let agent = build_fetch_agent();

    for hop in 0..=MAX_FETCH_HOPS {
        if !alive() {
            return Err(FetchError::Cancelled);
        }
        let (host, port, _is_test_local) =
            parse_fetch_origin(&cur_url).map_err(FetchError::InvalidOrigin)?;
        if !perms_fn().is_network_allowed(&host) {
            return Err(FetchError::NetworkDenied(host));
        }

        let mut resp = match cur_method.as_str() {
            "HEAD" => {
                let mut req = agent.head(&cur_url);
                for (k, v) in &cur_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call().map_err(|e| FetchError::Transport(e.to_string()))?
            }
            "POST" => {
                let mut req = agent.post(&cur_url);
                for (k, v) in &cur_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.send(cur_body.as_deref().unwrap_or(""))
                    .map_err(|e| FetchError::Transport(e.to_string()))?
            }
            _ => {
                let mut req = agent.get(&cur_url);
                for (k, v) in &cur_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                req.call().map_err(|e| FetchError::Transport(e.to_string()))?
            }
        };

        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(FetchError::RedirectMissingLocation(status));
            };
            if hop >= MAX_FETCH_HOPS {
                return Err(FetchError::TooManyRedirects);
            }
            let next_url =
                resolve_redirect_url(&cur_url, loc).map_err(FetchError::InvalidRedirect)?;
            let (next_host, next_port, _) =
                parse_fetch_origin(&next_url).map_err(FetchError::InvalidOrigin)?;
            if next_host != host || next_port != port {
                cur_headers.retain(|(k, _)| !is_sensitive_cross_origin_header(k));
                if matches!(status, 307 | 308) && cur_body.is_some() {
                    return Err(FetchError::CrossOriginBody);
                }
            }
            cur_url = next_url;
            if matches!(status, 301..=303) {
                cur_method = "GET".into();
                cur_body = None;
                cur_headers.retain(|(k, _)| !is_body_descriptor_header(k));
            }
            continue;
        }

        if require_ok_status && !(200..300).contains(&status) {
            return Err(FetchError::HttpStatus(status));
        }

        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = resp
            .body_mut()
            .with_config()
            .limit(max_bytes as u64 + 1)
            .read_to_vec()
            .map_err(|e| FetchError::Transport(e.to_string()))?;
        if bytes.len() > max_bytes {
            return Err(FetchError::TooLarge);
        }
        if !alive() || !perms_fn().is_network_allowed(&host) {
            return Err(FetchError::NetworkDenied(host));
        }

        return Ok(FetchedResponse {
            status,
            content_type,
            bytes,
        });
    }
    Err(FetchError::TooManyRedirects)
}

pub(super) fn fetch_image_bytes_confined(
    url: &str,
    perms_fn: impl Fn() -> PluginPermissions,
    alive: impl Fn() -> bool,
) -> Result<Vec<u8>, FetchImageError> {
    let opts = FetchOptions {
        method: "GET".into(),
        headers: Vec::new(),
        body: None,
    };
    let resp = execute_confined_fetch(url, opts, MAX_IMAGE_FETCH_BYTES, true, perms_fn, alive).map_err(|err| {
        match err {
            FetchError::Cancelled | FetchError::NetworkDenied(_) | FetchError::Transport(_) => {
                FetchImageError::Transient
            }
            FetchError::HttpStatus(status)
                if matches!(status, 408 | 425 | 429) || status >= 500 =>
            {
                FetchImageError::Transient
            }
            FetchError::InvalidOrigin(_)
            | FetchError::RedirectMissingLocation(_)
            | FetchError::TooManyRedirects
            | FetchError::InvalidRedirect(_)
            | FetchError::CrossOriginBody
            | FetchError::HttpStatus(_)
            | FetchError::TooLarge => FetchImageError::Permanent,
        }
    })?;
    let size = imagesize::blob_size(&resp.bytes).map_err(|_| FetchImageError::Permanent)?;
    if size.width == 0
        || size.height == 0
        || size.width > MAX_IMAGE_DIMENSION
        || size.height > MAX_IMAGE_DIMENSION
    {
        return Err(FetchImageError::Permanent);
    }
    Ok(resp.bytes)
}

pub(super) fn fetch_confined(
    url: &str,
    opts: FetchOptions,
    perms_fn: impl Fn() -> PluginPermissions,
    alive: impl Fn() -> bool,
) -> Result<Data, String> {
    let resp = execute_confined_fetch(url, opts, MAX_FETCH_BYTES, false, perms_fn, alive).map_err(|err| {
        match err {
            FetchError::Cancelled => "plugin request cancelled".into(),
            FetchError::InvalidOrigin(e) | FetchError::Transport(e) | FetchError::InvalidRedirect(e) => e,
            FetchError::NetworkDenied(host) => format!("permission required: network ({host})"),
            FetchError::RedirectMissingLocation(status) => {
                format!("HTTP {status} redirect missing location")
            }
            FetchError::TooManyRedirects => "too many redirects".into(),
            FetchError::CrossOriginBody => {
                "cross-origin redirect with request body is not allowed".into()
            }
            FetchError::TooLarge => "fetch response exceeds 1 MB limit".into(),
            FetchError::HttpStatus(status) => format!("HTTP {status}"),
        }
    })?;
    let mut map = BTreeMap::new();
    map.insert("ok".into(), Data::Bool((200..300).contains(&resp.status)));
    map.insert("status".into(), Data::Integer(i64::from(resp.status)));
    map.insert("contentType".into(), Data::String(resp.content_type));
    map.insert("text".into(), Data::String(String::from_utf8_lossy(&resp.bytes).into_owned()));
    Ok(Data::Map(map))
}
