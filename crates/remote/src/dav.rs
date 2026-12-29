//! WebDAV, over ureq: PROPFIND lists, GET and PUT move the files, MKCOL, MOVE and DELETE do the
//! rest.

use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use openexplorer_cloud::segmented;
use openexplorer_i18n::{t, tr};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use quick_xml::Reader;
use quick_xml::events::Event;
use ureq::Agent;
use ureq::http::{Method, Request, Response};

use crate::{CANCELLED, Conn, Item, Progress, Protocol, PumpErr, Result, Server, TIMEOUT, pump_split};

pub struct Dav {
    agent: Agent,
    /// `https://host:port`, without a path.
    origin: String,
    host: String,
    auth: Option<String>,
    /// Maximum concurrent connections configured for this server (caps segmented downloads).
    limit: usize,
    /// Whether the server keeps the date sent with a file (`X-OC-Mtime`), once that is known:
    /// from the first file sent with one, read back.
    keeps_dates: Option<bool>,
}

/// What a path segment may not hold unescaped.
const SEGMENT: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'#').add(b'%').add(b'<').add(b'>').add(b'?').add(b'`').add(b'{').add(b'}').add(b'/').add(b'[').add(b']').add(b'^').add(b'|').add(b'\\');

const PROPS: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;

static LOG: std::sync::RwLock<Option<fn(&str)>> = std::sync::RwLock::new(None);

/// Where WebDAV diagnostic log lines go (optional).
pub fn set_log(f: fn(&str)) {
    *LOG.write().unwrap_or_else(|e| e.into_inner()) = Some(f);
}

fn log(line: &str) {
    if let Some(f) = *LOG.read().unwrap_or_else(|e| e.into_inner()) {
        f(line);
    }
}

/// Sentinel returned from `open_range` when the server ignored `Range` and answered `200 OK`.
const NO_RANGE_SENTINEL: &str = "\x00oe-dav-no-range";

/// Maximum retries on `429 Too Many Requests` / `503 Service Unavailable` for idempotent reads.
const MAX_RATE_RETRIES: u32 = 4;

/// Maximum time to wait for a `Retry-After` header before retrying.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(120);

/// Parses the response `Date` header as a [`SystemTime`].
fn response_date(res: &Response<ureq::Body>) -> Option<SystemTime> {
    res.headers()
        .get("date")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| chrono::DateTime::parse_from_rfc2822(v.trim()).ok())
        .map(SystemTime::from)
}

/// Parses a `Retry-After` header (delta seconds or RFC 2822 HTTP-date) clamped to `MAX_RETRY_WAIT`,
/// returning `None` when absent or unparseable so callers can apply their own backoff.
/// HTTP-dates are measured against the response `Date` header (falling back to local clock).
fn retry_after_wait_opt(res: &Response<ureq::Body>) -> Option<Duration> {
    parse_retry_after(
        res.headers().get("retry-after").and_then(|v| v.to_str().ok()),
        response_date(res),
    )
}

fn parse_retry_after(header: Option<&str>, server_now: Option<SystemTime>) -> Option<Duration> {
    let raw = header.map(str::trim).filter(|s| !s.is_empty())?;
    if raw.bytes().all(|b| b.is_ascii_digit()) {
        return Some(raw.parse::<u64>().map(Duration::from_secs).unwrap_or(MAX_RETRY_WAIT).min(MAX_RETRY_WAIT));
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(raw) {
        let at = SystemTime::from(dt);
        let now = server_now.unwrap_or_else(SystemTime::now);
        let delta = at.duration_since(now).unwrap_or(Duration::ZERO);
        return Some(delta.min(MAX_RETRY_WAIT));
    }
    None
}

fn retry_after_wait_from(header: Option<&str>, server_now: Option<SystemTime>, attempt: u32) -> Duration {
    parse_retry_after(header, server_now)
        .unwrap_or_else(|| Duration::from_secs(1u64 << attempt.min(4)).min(MAX_RETRY_WAIT))
}

/// Sleeps for `wait` in small slices, returning `false` as soon as `keep_going()` says to stop.
fn sleep_cancelable(wait: Duration, keep_going: &mut dyn FnMut() -> bool) -> bool {
    if wait.is_zero() {
        return keep_going();
    }
    let deadline = Instant::now() + wait;
    loop {
        if !keep_going() {
            return false;
        }
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return true;
        };
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
}

fn method(name: &str) -> Method {
    Method::from_bytes(name.as_bytes()).expect("a valid method name")
}

impl Dav {
    pub fn connect(server: &Server, secret: &str, trust: &crate::tls::Trust) -> Result<Dav> {
        use ureq::unversioned::resolver::DefaultResolver;
        use ureq::unversioned::transport::{Connector, TcpConnector};
        let config = Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .max_redirects(0)
            .timeout_connect(Some(TIMEOUT))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            // The connector below goes straight to the server: no proxy from the environment.
            .proxy(None)
            .build();
        // TCP, then TLS that trusts the certificate the user did (see `tls`).
        let connector = ().chain(TcpConnector::default()).chain(crate::tls::Connector { config: crate::tls::config(trust) });
        let agent = Agent::with_parts(config, connector, DefaultResolver::default());
        let scheme = if server.protocol == Protocol::Davs { "https" } else { "http" };
        let host = if server.host.contains(':') { format!("[{}]", server.host) } else { server.host.clone() };
        let port = if server.port == server.protocol.default_port() { String::new() } else { format!(":{}", server.port) };
        let auth = (!server.user.is_empty() || !secret.is_empty()).then(|| {
            let pair = format!("{}:{secret}", server.user);
            format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair))
        });
        let mut dav = Dav { agent, origin: format!("{scheme}://{host}{port}"), host: server.host.clone(), auth, limit: server.limit().max(1), keeps_dates: None };
        // Checks the address and the login now, with a clear message.
        dav.stat(if server.root.is_empty() { "/" } else { &server.root })?;
        Ok(dav)
    }

    /// The address of `path`, each segment escaped; a folder's ends in `/`.
    fn url(&self, path: &str, dir: bool) -> String {
        let mut out = self.origin.clone();
        for seg in path.split('/').filter(|s| !s.is_empty()) {
            out.push('/');
            out.extend(utf8_percent_encode(seg, SEGMENT));
        }
        if dir || out.len() == self.origin.len() {
            out.push('/');
        }
        out
    }

    fn request(&self, name: &str, url: &str) -> ureq::http::request::Builder {
        let mut r = Request::builder().method(method(name)).uri(url);
        if let Some(a) = &self.auth {
            r = r.header("Authorization", a);
        }
        r
    }

    /// Sends a request with a body that can be sent again: follows up to two same-origin
    /// redirects (e.g. a folder's address without its `/`). For idempotent read methods (`HEAD`,
    /// `GET`, `PROPFIND`), retries once on a stale-connection disconnect and up to
    /// [`MAX_RATE_RETRIES`] times on `429`/`503` honoring `Retry-After`.
    fn call_url(&self, name: &str, url: &str, headers: &[(&str, String)], body: &str) -> Result<(String, Response<ureq::Body>)> {
        self.call_url_cancelable(name, url, headers, body, true, &mut || true)
    }

    fn call_url_cancelable(
        &self,
        name: &str,
        url: &str,
        headers: &[(&str, String)],
        body: &str,
        retry_rate_limit: bool,
        keep_going: &mut dyn FnMut() -> bool,
    ) -> Result<(String, Response<ureq::Body>)> {
        let idempotent = matches!(name, "HEAD" | "GET" | "PROPFIND");
        let mut url = url.to_string();
        let mut redirects = 0u32;
        let mut retried_disconnect = false;
        let mut rate_retries = 0u32;
        loop {
            let mut r = self.request(name, &url);
            for (k, v) in headers {
                r = r.header(*k, v);
            }
            let req = r.body(body.to_string()).map_err(|e| e.to_string())?;
            let res = match self.agent.run(req) {
                Ok(res) => res,
                Err(e)
                    if idempotent
                        && !retried_disconnect
                        && match &e {
                            ureq::Error::Protocol(_) => true,
                            ureq::Error::Io(io) => matches!(
                                io.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                                    | std::io::ErrorKind::BrokenPipe
                                    | std::io::ErrorKind::UnexpectedEof
                            ),
                            _ => false,
                        } =>
                {
                    retried_disconnect = true;
                    continue;
                }
                Err(e) => return Err(self.failed(e)),
            };
            let status = res.status().as_u16();
            if matches!(status, 301 | 302 | 307 | 308)
                && let Some(to) = res.headers().get("location").and_then(|v| v.to_str().ok())
            {
                let Some(next) = same_origin_redirect(&self.origin, to) else {
                    break;
                };
                if redirects >= 2 {
                    break;
                }
                redirects += 1;
                url = next;
                continue;
            }
            if retry_rate_limit && idempotent && matches!(status, 429 | 503) && rate_retries < MAX_RATE_RETRIES {
                let wait = retry_after_wait_from(
                    res.headers().get("retry-after").and_then(|v| v.to_str().ok()),
                    response_date(&res),
                    rate_retries,
                );
                drop(res);
                rate_retries += 1;
                log(&format!("DAV {name} {status}, retrying in {}ms (try {rate_retries})", wait.as_millis()));
                if !sleep_cancelable(wait, keep_going) {
                    return Err(CANCELLED.into());
                }
                continue;
            }
            return Ok((url, res));
        }
        Err(tr!("remote.host_redirected_to_another_address", host = self.host))
    }

    fn call(&self, name: &str, url: &str, headers: &[(&str, String)], body: &str) -> Result<Response<ureq::Body>> {
        self.call_url(name, url, headers, body).map(|(_, res)| res)
    }

    fn failed(&self, e: ureq::Error) -> String {
        failed_host(&self.host, e)
    }

    /// The message for an answer that isn't a success.
    fn refused(&self, status: u16) -> String {
        refused_host(&self.host, status)
    }

    fn propfind(&self, path: &str, depth: &str, dir: bool) -> Result<Option<Found>> {
        Ok(self.propfind_at(path, depth, dir)?.map(|(_, items)| items))
    }

    /// [`Dav::propfind`], with the server's own time when it answered.
    fn propfind_at(&self, path: &str, depth: &str, dir: bool) -> Result<Option<(Option<SystemTime>, Found)>> {
        self.propfind_at_opts(path, depth, dir, true)
    }

    fn propfind_at_opts(&self, path: &str, depth: &str, dir: bool, retry_rate_limit: bool) -> Result<Option<(Option<SystemTime>, Found)>> {
        let res = self.call_url_cancelable(
            "PROPFIND",
            &self.url(path, dir),
            &[("Depth", depth.into()), ("Content-Type", "application/xml; charset=utf-8".into())],
            PROPS,
            retry_rate_limit,
            &mut || true,
        )?.1;
        match res.status().as_u16() {
            207 => {}
            404 => return Ok(None),
            s => return Err(self.refused(s)),
        }
        let now = response_date(&res);
        let text = res.into_body().read_to_string().map_err(|e| tr!("remote.the_servers_answer_didnt_arrive", error = e))?;
        Ok(Some((now, parse_multistatus(&text))))
    }

    fn ok(&self, res: Response<ureq::Body>) -> Result<()> {
        match res.status().as_u16() {
            200..=299 => Ok(()),
            s => Err(self.refused(s)),
        }
    }
}

/// Items, each with its decoded path.
type Found = Vec<(String, Item)>;

/// The items of a multistatus answer.
pub(crate) fn parse_multistatus(text: &str) -> Found {
    let mut out = Vec::new();
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(true);
    // Inside a <response>: its href, and what its successful propstat said.
    let mut href: Option<String> = None;
    let mut item: Option<(bool, Option<u64>, Option<SystemTime>)> = None;
    // Inside a <propstat>: what it says, and whether its status is a success.
    let mut props = (false, None, None);
    let mut good = true;
    let mut text = String::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name();
                let b = name.as_ref();
                if b.eq_ignore_ascii_case(b"response") {
                    href = None;
                    item = None;
                } else if b.eq_ignore_ascii_case(b"propstat") {
                    props = (false, None, None);
                    good = true;
                } else if b.eq_ignore_ascii_case(b"collection") {
                    props.0 = true;
                }
                text.clear();
            }
            Ok(Event::Empty(e)) => {
                if e.local_name().as_ref().eq_ignore_ascii_case(b"collection") {
                    props.0 = true;
                }
            }
            Ok(Event::Text(t)) => text.push_str(&t.decode().unwrap_or_default()),
            // quick-xml hands `&amp;` and the like over apart from the text around them.
            Ok(Event::GeneralRef(r)) => {
                let name = r.decode().unwrap_or_default();
                match r.resolve_char_ref() {
                    Ok(Some(c)) => text.push(c),
                    _ => text.push_str(quick_xml::escape::resolve_xml_entity(&name).unwrap_or("")),
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name();
                let b = name.as_ref();
                if b.eq_ignore_ascii_case(b"href") {
                    href = Some(text.clone());
                } else if b.eq_ignore_ascii_case(b"getcontentlength") {
                    props.1 = text.trim().parse().ok();
                } else if b.eq_ignore_ascii_case(b"getlastmodified") {
                    props.2 = chrono::DateTime::parse_from_rfc2822(text.trim()).ok().map(SystemTime::from);
                } else if b.eq_ignore_ascii_case(b"status") {
                    good = text.contains(" 200");
                } else if b.eq_ignore_ascii_case(b"propstat") {
                    if good {
                        item = Some(props);
                    }
                } else if b.eq_ignore_ascii_case(b"response") {
                    // A member the server only gives a status for (403, 404) isn't listed.
                    if let (Some(h), Some((is_dir, size, modified))) = (href.take(), item.take()) {
                        // The href may be a whole address: keep its path.
                        let path = match h.find("://") {
                            Some(i) => h[i + 3..].find('/').map(|j| h[i + 3 + j..].to_string()).unwrap_or_else(|| "/".into()),
                            None => h,
                        };
                        let path = percent_decode_str(&path).decode_utf8_lossy().into_owned();
                        let trimmed = path.trim_end_matches('/');
                        let name = trimmed.rsplit('/').next().unwrap_or("").to_string();
                        let is_dir = is_dir || path.ends_with('/') && size.is_none();
                        out.push((trimmed.to_string(), Item { name, is_dir, size: if is_dir { None } else { size.or(Some(0)) }, modified, link: false }));
                    }
                }
                text.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

fn same_origin_redirect(origin: &str, location: &str) -> Option<String> {
    if location.starts_with("//") {
        return None;
    }
    let next = if location.starts_with('/') { format!("{origin}{location}") } else { location.to_string() };
    next.strip_prefix(origin).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')).then_some(next)
}

fn failed_host(host: &str, e: ureq::Error) -> String {
    match e {
        ureq::Error::Io(e) => crate::unreachable(host, &e),
        ureq::Error::HostNotFound => tr!("remote.couldnt_find_the_server_host", host),
        ureq::Error::ConnectionFailed => tr!("remote.host_refused_the_connection_the", host),
        ureq::Error::Timeout(_) => tr!("remote.host_didnt_answer_in_time", host),
        ureq::Error::Tls(m) => tr!("remote.tls_error_with_host_message", host, message = m),
        ureq::Error::Rustls(e) => tr!("remote.tls_error_with_host_error", host, error = e),
        e => tr!("remote.error_with_host_error", host, error = e),
    }
}

fn refused_host(host: &str, status: u16) -> String {
    match status {
        401 => tr!("remote.host_refused_the_user_name", host),
        403 => t!("remote.the_server_denied_permission").into(),
        404 | 409 => t!("remote.it_doesnt_exist_on_the").into(),
        405 => t!("remote.the_server_doesnt_allow_that").into(),
        412 => t!("remote.theres_already_an_item_with").into(),
        423 => t!("remote.the_item_is_locked_on").into(),
        507 => t!("remote.the_server_is_out_of").into(),
        s => tr!("remote.the_server_answered_status", status = s),
    }
}

/// Whether two server paths name the same place, whatever their final `/`.
fn same(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

impl Conn for Dav {
    fn list(&mut self, dir: &str) -> Result<Vec<Item>> {
        let all = self.propfind(dir, "1", true)?.ok_or_else(|| t!("remote.it_doesnt_exist_on_the").to_string())?;
        // The answer starts with the folder itself.
        Ok(all.into_iter().filter(|(p, _)| !same(p, dir) && !p.is_empty()).map(|(_, i)| i).collect())
    }

    fn stat(&mut self, path: &str) -> Result<Option<Item>> {
        Ok(self.propfind(path, "0", false)?.and_then(|v| v.into_iter().next()).map(|(_, mut i)| {
            if i.name.is_empty() {
                i.name = "/".into();
            }
            i
        }))
    }

    /// WebDAV has no links.
    fn is_link(&mut self, _: &str) -> Result<bool> {
        Ok(false)
    }

    fn mkdir(&mut self, path: &str) -> Result<()> {
        let res = self.call("MKCOL", &self.url(path, true), &[], "")?;
        if res.status().as_u16() == 405 {
            return Err(t!("remote.theres_already_an_item_with").into());
        }
        self.ok(res)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let dir = self.stat(from)?.is_some_and(|i| i.is_dir);
        let res = self.call("MOVE", &self.url(from, dir), &[("Destination", self.url(to, dir)), ("Overwrite", "F".into())], "")?;
        self.ok(res)
    }

    /// COPY, with all a folder holds (Depth infinity), never over something there.
    fn copy(&mut self, from: &str, to: &str) -> Result<bool> {
        let dir = self.stat(from)?.is_some_and(|i| i.is_dir);
        let res = self.call("COPY", &self.url(from, dir), &[("Destination", self.url(to, dir)), ("Overwrite", "F".into()), ("Depth", "infinity".into())], "")?;
        self.ok(res).map(|_| true)
    }

    fn remove_file(&mut self, path: &str) -> Result<()> {
        let res = self.call("DELETE", &self.url(path, false), &[], "")?;
        self.ok(res)
    }

    fn remove_dir(&mut self, path: &str) -> Result<()> {
        let res = self.call("DELETE", &self.url(path, true), &[], "")?;
        self.ok(res)
    }

    /// DELETE takes a folder and all it holds at once.
    fn remove(&mut self, path: &str, is_dir: bool) -> Result<()> {
        if is_dir { self.remove_dir(path) } else { self.remove_file(path) }
    }

    fn download(&mut self, path: &str, out: &mut dyn Write, progress: Progress) -> Result<()> {
        let url = self.url(path, false);
        let mut done = 0u64;
        let mut expected_total: Option<u64> = None;
        let mut etag: Option<String> = None;
        let mut tries = 0u32;
        const MAX_TRIES: u32 = 4;
        loop {
            let mut headers: Vec<(&str, String)> = vec![("Accept-Encoding", "identity".into())];
            if done > 0 {
                headers.push(("Range", format!("bytes={done}-")));
                if let Some(tag) = &etag {
                    headers.push(("If-Range", tag.clone()));
                }
            }
            let res = match self.call_url_cancelable("GET", &url, &headers, "", true, &mut || progress(done)).map(|(_, r)| r) {
                Ok(r) => r,
                Err(e) if e == CANCELLED => return Err(e),
                Err(e) if done > 0 && tries + 1 < MAX_TRIES => {
                    log(&format!("DAV download GET retry (try {}): {e} at {done}", tries + 1));
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(300 << tries.min(3)));
                    continue;
                }
                Err(e) => {
                    log(&format!("DAV download GET fail (try {}): {e} at {done}", tries + 1));
                    return Err(e);
                }
            };
            let status = res.status().as_u16();
            if done > 0 {
                let cr = res.headers().get("content-range").and_then(|v| v.to_str().ok());
                log(&format!("DAV download resume status={status} done={done} cr={cr:?} expected={expected_total:?}"));
                let same_total = match (expected_total, cr.and_then(|s| s.rsplit('/').next()).and_then(|t| t.trim().parse::<u64>().ok())) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if status != 206 || !segmented::content_range_matches_start(cr, done) || !same_total {
                    return Err(self.refused(status));
                }
            } else {
                if !res.status().is_success() {
                    return Err(self.refused(status));
                }
                expected_total = res
                    .headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok());
                etag = res
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .filter(|v| !v.starts_with("W/"))
                    .map(str::to_string);
                log(&format!("DAV download status={status} len={expected_total:?}"));
            }
            let mut body = res.into_body();
            let mut reader = body.as_reader();
            let start = done;
            let mut got = 0u64;
            match pump_split(&mut reader, out, &mut |n| {
                got = n;
                progress(start + n)
            }) {
                Ok(n) => {
                    done = start + n;
                    if let Some(total) = expected_total
                        && done < total
                    {
                        if tries + 1 < MAX_TRIES {
                            log(&format!("DAV download short read {done}/{total}, resuming"));
                            tries += 1;
                            continue;
                        }
                        return Err(tr!("remote.the_transfer_stopped_error", error = t!("common.the_connection_ended_early")));
                    }
                    return Ok(());
                }
                Err(PumpErr::Cancelled) => return Err(CANCELLED.into()),
                Err(PumpErr::Write(e)) => return Err(e),
                Err(PumpErr::Read(e)) if tries + 1 < MAX_TRIES => {
                    done = start + got;
                    tries += 1;
                    log(&format!("DAV download pump err (try {tries}): {e} (start={start} got={got} done={done})"));
                    if done > 0 {
                        std::thread::sleep(Duration::from_millis(300 << tries.min(3)));
                    }
                    continue;
                }
                Err(PumpErr::Read(e)) => return Err(e),
            }
        }
    }

    fn download_file(&mut self, path: &str, file: &std::fs::File, segmented: bool, progress: Progress) -> Result<()> {
        let pieces = self.limit.min(segmented::SEGMENTS);
        let cfg = segmented::Config {
            pieces,
            split: segmented::Split { stall: Duration::from_secs(5), ..segmented::SPLIT },
            ..segmented::Config::default_with(CANCELLED)
        };
        self.download_file_with(path, file, segmented && pieces > 1, segmented::SEGMENT_MIN, cfg, progress)
    }

    fn read_range(&mut self, path: &str, _session: u64, start: u64, end: u64, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        if start >= end {
            return Ok(Vec::new());
        }
        let want = usize::try_from(end - start).map_err(|_| t!("remote.the_server_doesnt_allow_that").to_string())?;
        let res = self.call_url_cancelable(
            "GET",
            &self.url(path, false),
            &[("Range", format!("bytes={start}-{}", end - 1)), ("Accept-Encoding", "identity".into())],
            "",
            true,
            &mut || keep_going(),
        )?.1;
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        let status = res.status().as_u16();
        let content_length = res.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok());
        match status {
            206 => {
                let (expected, exact) = match content_length {
                    Some(cl) => ((cl as usize).min(want), true),
                    None => (want, false),
                };
                read_exact_range(res.into_body().into_reader(), expected, exact, keep_going)
            }
            200 => {
                if start > 0 || content_length.is_none_or(|total| total > crate::STREAM_CAP) {
                    return Err(t!("remote.the_server_doesnt_allow_that").into());
                }
                let expected = want.min(content_length.unwrap_or(0) as usize);
                read_exact_range(res.into_body().into_reader(), expected, true, keep_going)
            }
            416 => Ok(Vec::new()),
            s => Err(self.refused(s)),
        }
    }

    fn upload(&mut self, path: &str, src: &mut dyn Read, len: u64, progress: Progress) -> Result<()> {
        self.put(path, src, len, None, progress)
    }

    /// The date goes with the file, in the `X-OC-Mtime` header that ownCloud, Nextcloud,
    /// Fastmail and rclone take (plain WebDAV has no way to set one, and some servers answer a
    /// PROPPATCH of the date with a success and leave it as it was). Nothing in the answer says
    /// whether it was kept, so the first file sent is read back, and the rest go by that.
    fn upload_file_dated(&mut self, path: &str, local: &std::path::Path, modified: SystemTime, progress: Progress) -> Result<Option<bool>> {
        let mut file = std::fs::File::open(local).map_err(|e| tr!("common.couldnt_open_local_error", local = local.display(), error = e))?;
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.put(path, &mut file, len, Some(modified), progress)?;
        // An answer that doesn't come says nothing of the server: asked again of the next file.
        if self.keeps_dates.is_none()
            && let Ok(there) = self.stat(path)
        {
            self.keeps_dates = Some(there.and_then(|i| i.modified).is_some_and(|there| same_second(there, modified)));
        }
        Ok(self.keeps_dates)
    }

    fn home(&mut self) -> Result<String> {
        Ok("/".into())
    }

    fn alive(&mut self) -> bool {
        // Each request is its own; ureq keeps the connection open itself.
        true
    }
}

/// Reads up to `want` bytes from `body` in chunks, stopping with [`CANCELLED`] when `keep_going` turns false.
fn read_exact_range(mut body: impl Read, want: usize, exact: bool, keep_going: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(want.min(64 << 10));
    let mut buf = [0u8; 64 << 10];
    while out.len() < want {
        if !keep_going() {
            return Err(CANCELLED.into());
        }
        let take = buf.len().min(want - out.len());
        match body.read(&mut buf[..take]) {
            Ok(0) => {
                if exact {
                    return Err(tr!("remote.the_transfer_stopped_error", error = t!("common.the_connection_ended_early")));
                }
                break;
            }
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(tr!("remote.the_transfer_stopped_error", error = e)),
        }
    }
    Ok(out)
}

/// Whether two times are the same to the second, give or take one: a date kept by a server
/// comes back without its fraction.
fn same_second(a: SystemTime, b: SystemTime) -> bool {
    a.duration_since(b).or_else(|_| b.duration_since(a)).is_ok_and(|apart| apart < Duration::from_secs(2))
}

impl Dav {
    fn download_file_with(
        &mut self,
        path: &str,
        file: &std::fs::File,
        segmented: bool,
        min_size: u64,
        cfg: segmented::Config,
        progress: Progress,
    ) -> Result<()> {
        if !segmented {
            let mut out = file;
            return self.download(path, &mut out, progress);
        }
        let probe = match self.call_url_cancelable("HEAD", &self.url(path, false), &[], "", true, &mut || progress(0)) {
            Ok((resolved_url, res)) if res.status().as_u16() == 200 => {
                let no_ranges = res
                    .headers()
                    .get("accept-ranges")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"));
                let len = res
                    .headers()
                    .get("content-length")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok());
                let etag = res
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .filter(|v| !v.starts_with("W/"))
                    .map(str::to_string);
                log(&format!("DAV HEAD status=200 len={len:?} no_ranges={no_ranges}"));
                if no_ranges { None } else { len.filter(|&sz| sz >= min_size).map(|sz| (resolved_url, sz, etag)) }
            }
            Ok((_, res)) if matches!(res.status().as_u16(), 429 | 503) => {
                let status = res.status().as_u16();
                log(&format!("DAV HEAD exhausted with status={status}"));
                return Err(self.refused(status));
            }
            Ok((_, res)) => {
                log(&format!("DAV HEAD status={}", res.status().as_u16()));
                None
            }
            Err(e) if e == CANCELLED => return Err(e),
            Err(e) => {
                log(&format!("DAV HEAD err={e}"));
                None
            }
        };
        let Some((resolved_url, size, head_etag)) = probe else {
            let mut out = file;
            return self.download(path, &mut out, progress);
        };

        let agent = self.agent.clone();
        let origin = self.origin.clone();
        let host = self.host.clone();
        let auth = self.auth.clone();
        let open_range: Arc<dyn Fn(u64, u64, Duration) -> segmented::RangeOpen + Send + Sync> = Arc::new(move |from, until, stall| {
            let mut url = resolved_url.clone();
            for _ in 0..2 {
                let mut req = agent
                    .get(&url)
                    .header("Accept-Encoding", "identity")
                    .header("Range", &format!("bytes={from}-{}", until - 1));
                if let Some(tag) = &head_etag {
                    req = req.header("If-Range", tag);
                }
                if let Some(a) = &auth {
                    req = req.header("Authorization", a);
                }
                let res = req
                    .config()
                    .timeout_recv_response(Some(stall.saturating_mul(3)))
                    .timeout_per_read(Some(stall))
                    .build()
                    .call();
                let res = match res {
                    Ok(r) => r,
                    Err(e) => return segmented::RangeOpen::Retry { reason: failed_host(&host, e), wait: None },
                };
                let status = res.status().as_u16();
                if matches!(status, 301 | 302 | 307 | 308)
                    && let Some(to) = res.headers().get("location").and_then(|v| v.to_str().ok())
                {
                    let Some(next) = same_origin_redirect(&origin, to) else {
                        return segmented::RangeOpen::Fatal(tr!("remote.host_redirected_to_another_address", host = host));
                    };
                    url = next;
                    continue;
                }
                return match status {
                    206 => {
                        let content_range = res.headers().get("content-range").and_then(|v| v.to_str().ok());
                        let same_total = match content_range.and_then(|s| s.rsplit('/').next()).and_then(|t| t.trim().parse::<u64>().ok()) {
                            Some(t) => t == size,
                            None => true,
                        };
                        if !segmented::content_range_matches_start(content_range, from) || !same_total {
                            return segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into());
                        }
                        segmented::RangeOpen::Stream(Box::new(res.into_body().into_reader()))
                    }
                    200 => segmented::RangeOpen::Fatal(NO_RANGE_SENTINEL.into()),
                    429 | 503 => {
                        let wait = retry_after_wait_opt(&res);
                        segmented::RangeOpen::Retry { reason: refused_host(&host, status), wait }
                    }
                    408 | 500 | 502 | 504 => segmented::RangeOpen::Retry { reason: refused_host(&host, status), wait: None },
                    _ => segmented::RangeOpen::Fatal(refused_host(&host, status)),
                };
            }
            segmented::RangeOpen::Fatal(tr!("remote.host_redirected_to_another_address", host = host))
        });

        match segmented::download_file(file, size, cfg, open_range, &mut *progress, Arc::new(|line| log(&format!("DAV seg: {line}")))) {
            Ok(()) => Ok(()),
            Err(e) if e == NO_RANGE_SENTINEL => {
                file.set_len(0).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                let mut out = file;
                out.seek(SeekFrom::Start(0)).map_err(|err| tr!("common.couldnt_write_the_file_error", error = err))?;
                self.download(path, &mut out, progress)
            }
            Err(e) => Err(e),
        }
    }

    /// Whether the file at `path` was written since `started`, going by the server's own clock:
    /// `false` too when the server doesn't say, and `None` when there's no file.
    fn written_since(&self, path: &str, started: Instant) -> Result<Option<bool>> {
        // Never retry 429/503 during upload cancel cleanup.
        let Some((now, items)) = self.propfind_at_opts(path, "0", false, false)? else { return Ok(None) };
        let written = items.first().and_then(|(_, i)| i.modified);
        // A second more, as the dates come without their fractions.
        let since = started.elapsed() + Duration::from_secs(1);
        Ok(Some(now.zip(written).is_some_and(|(now, written)| now.duration_since(written).is_ok_and(|ago| ago <= since))))
    }

    /// PUT of `len` bytes of `src` at `path`, with the modification time `modified` for a server
    /// that takes one.
    fn put(&mut self, path: &str, src: &mut dyn Read, len: u64, modified: Option<SystemTime>, progress: Progress) -> Result<()> {
        // Counts what was read off the file, which is what has gone out.
        struct Counting<'a, 'b> {
            src: &'a mut dyn Read,
            done: u64,
            progress: Progress<'b>,
            stopped: bool,
        }
        impl Read for Counting<'_, '_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.src.read(buf)?;
                self.done += n as u64;
                if !(self.progress)(self.done) {
                    self.stopped = true;
                    return Err(std::io::Error::other(CANCELLED));
                }
                Ok(n)
            }
        }
        let mut counting = Counting { src, done: 0, progress, stopped: false };
        // A length, not chunks: some servers (nginx) refuse a chunked upload.
        let mut req = self.request("PUT", &self.url(path, false)).header("Content-Length", len.to_string());
        if let Some(secs) = modified.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok()) {
            req = req.header("X-OC-Mtime", secs.as_secs().to_string());
        }
        let req = req.body(ureq::SendBody::from_reader(&mut counting)).map_err(|e| e.to_string())?;
        let started = Instant::now();
        let res = self.agent.run(req);
        if counting.stopped {
            // The server may still be writing what arrived, and keep it once the request ends:
            // delete until it's gone. A file from before the upload stays: some servers (Apache)
            // keep it until the new one is whole. Others (rclone) go on giving its date for a
            // moment after writing over it, so one look isn't enough.
            for _ in 0..10 {
                match self.written_since(path, started) {
                    Ok(Some(true)) => drop(self.remove_file(path)),
                    Ok(Some(false)) | Err(_) => {}
                    Ok(None) => break,
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            return Err(CANCELLED.into());
        }
        self.ok(res.map_err(|e| self.failed(e))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_multistatus_from_apache_and_nextcloud() {
        let apache = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:" xmlns:ns0="DAV:">
<D:response xmlns:lp1="DAV:"><D:href>/dav/Fotos%20de%20f%C3%A9rias/</D:href>
<D:propstat><D:prop><lp1:resourcetype><D:collection/></lp1:resourcetype><lp1:getlastmodified>Mon, 12 Feb 2024 10:00:00 GMT</lp1:getlastmodified></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
</D:response>
<D:response><D:href>/dav/Fotos%20de%20f%C3%A9rias/a&amp;b.jpg</D:href>
<D:propstat><D:prop><lp1:resourcetype xmlns:lp1="DAV:"/><lp1:getcontentlength xmlns:lp1="DAV:">1234</lp1:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>
<D:propstat><D:prop><D:getlastmodified/></D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>
</D:response>
</D:multistatus>"#;
        let items = parse_multistatus(apache);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].0, "/dav/Fotos de férias");
        assert!(items[0].1.is_dir);
        assert!(items[0].1.modified.is_some());
        assert_eq!(items[1].1, Item { name: "a&b.jpg".into(), is_dir: false, size: Some(1234), modified: None, link: false });

        // A member given only a status (no access) isn't listed.
        let nextcloud = r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:s="http://sabredav.org/ns"><d:response><d:href>https://cloud.example.com/remote.php/dav/files/ana/Docs/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response><d:response><d:href>/remote.php/dav/files/ana/Docs/segredo</d:href><d:status>HTTP/1.1 403 Forbidden</d:status></d:response></d:multistatus>"#;
        let items = parse_multistatus(nextcloud);
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].0, "/remote.php/dav/files/ana/Docs");
        assert_eq!(items[0].1.name, "Docs");
        assert!(items[0].1.is_dir);
    }

    #[test]
    fn addresses_escape_each_segment() {
        let server = Server { id: "x".into(), name: "x".into(), protocol: Protocol::Davs, brand: None, host: "h".into(), port: 443, user: String::new(), root: "/".into(), key: None, host_key: None, cert: None, connections: 4, implicit: false, base_id: String::new(), base_path: Vec::new(), base: None };
        let dav = Dav { agent: Agent::new_with_defaults(), origin: "https://h".into(), host: server.host.clone(), auth: None, limit: 4, keeps_dates: None };
        assert_eq!(dav.url("/a b/c#d%", false), "https://h/a%20b/c%23d%25");
        assert_eq!(dav.url("/a", true), "https://h/a/");
        assert_eq!(dav.url("/", true), "https://h/");
        assert_eq!(dav.url("", false), "https://h/");
    }

    #[test]
    fn read_range_enforces_206_and_rejects_unranged_200_over_cap() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let payload: Vec<u8> = (0..1024u32).map(|i| (i * 7 % 251) as u8).collect();
        let served = payload.clone();
        let fake = std::thread::spawn(move || {
            for idx in 0..4 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut headers = Vec::new();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                    }
                }
                assert!(headers.iter().any(|(k, v)| k == "accept-encoding" && v == "identity"));
                match idx {
                    0 => {
                        // Valid 206 Partial Content.
                        let slice = &served[100..300];
                        let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 100-299/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", served.len(), slice.len());
                        sock.write_all(head.as_bytes()).unwrap();
                        sock.write_all(slice).unwrap();
                    }
                    1 => {
                        // Server ignores Range on start > 0 and answers 200 OK -> must be rejected.
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", served.len());
                        let _ = sock.write_all(head.as_bytes());
                    }
                    2 => {
                        // Server answers 200 OK on start == 0 with Content-Length > STREAM_CAP -> rejected.
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", crate::STREAM_CAP + 1);
                        let _ = sock.write_all(head.as_bytes());
                    }
                    _ => {
                        // Server answers 200 OK on start == 0 with small Content-Length <= STREAM_CAP -> reads requested prefix.
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", served.len());
                        let _ = sock.write_all(head.as_bytes());
                        let _ = sock.write_all(&served);
                    }
                }
            }
        });

        let mut dav = Dav { agent: Agent::config_builder().http_status_as_error(false).build().into(), origin: format!("http://127.0.0.1:{port}"), host: "127.0.0.1".into(), auth: None, limit: 4, keeps_dates: None };
        assert_eq!(dav.read_range("/clip.mp4", 1, 100, 300, &|| true).unwrap(), &payload[100..300]);
        assert!(dav.read_range("/clip.mp4", 1, 100, 300, &|| true).is_err(), "200 OK on start > 0 must fail");
        assert!(dav.read_range("/clip.mp4", 1, 0, 200, &|| true).is_err(), "200 OK with total > STREAM_CAP must fail");
        assert_eq!(dav.read_range("/clip.mp4", 1, 0, 200, &|| true).unwrap(), &payload[0..200]);
        assert_eq!(dav.read_range("/clip.mp4", 1, 0, 100, &|| false).unwrap_err(), CANCELLED);
        fake.join().unwrap();
    }

    struct TestDavServer {
        port: u16,
        stop: Arc<std::sync::atomic::AtomicBool>,
        ranges: Arc<std::sync::Mutex<Vec<String>>>,
        handle: std::thread::JoinHandle<()>,
    }

    impl TestDavServer {
        fn stop(self) {
            self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
            let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
            self.handle.join().unwrap();
        }
    }

    fn spawn_dav_server(
        payload: Vec<u8>,
        accept_ranges: Option<&'static str>,
        include_len: bool,
        ignore_range: bool,
    ) -> TestDavServer {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let ranges = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ranges_srv = Arc::clone(&ranges);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_srv.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut sock) = stream else { continue };
                let payload = payload.clone();
                let ranges_srv = Arc::clone(&ranges_srv);
                std::thread::spawn(move || {
                    let mut r = BufReader::new(sock.try_clone().unwrap());
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let method = line.split_whitespace().next().unwrap_or("");
                    let mut range = None;
                    loop {
                        let mut h = String::new();
                        if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':')
                            && k.trim().eq_ignore_ascii_case("range")
                        {
                            range = Some(v.trim().to_string());
                        }
                    }
                    if method == "HEAD" {
                        let mut head = "HTTP/1.1 200 OK\r\nConnection: close\r\n".to_string();
                        if include_len {
                            head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
                        }
                        if let Some(ar) = accept_ranges {
                            head.push_str(&format!("Accept-Ranges: {ar}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = sock.write_all(head.as_bytes());
                        return;
                    }
                    if let Some(rg) = &range {
                        ranges_srv.lock().unwrap().push(rg.clone());
                    }
                    let total = payload.len();
                    if !ignore_range
                        && let Some(spec) = range.as_deref().and_then(|s| s.strip_prefix("bytes="))
                    {
                        let (a, b) = spec.split_once('-').unwrap_or((spec, ""));
                        let s: usize = a.parse().unwrap_or(0);
                        let e: usize = if b.is_empty() { total - 1 } else { b.parse().unwrap_or(total - 1).min(total - 1) };
                        let slice = &payload[s..=e];
                        let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{e}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", slice.len());
                        let _ = sock.write_all(head.as_bytes());
                        let _ = sock.write_all(slice);
                    } else {
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n");
                        let _ = sock.write_all(head.as_bytes());
                        let _ = sock.write_all(&payload);
                    }
                });
            }
        });
        TestDavServer { port, stop, ranges, handle }
    }

    fn test_dav(port: u16) -> Dav {
        Dav {
            agent: Agent::config_builder().http_status_as_error(false).max_redirects(0).allow_non_standard_methods(true).build().into(),
            origin: format!("http://127.0.0.1:{port}"),
            host: "127.0.0.1".into(),
            auth: None,
            limit: 4,
            keeps_dates: None,
        }
    }

    /// Cancels an upload over a file that the server says was written `written` seconds ago, each
    /// time it's asked (the last one from then on), and returns how many times it was deleted.
    fn deletes_after_a_cancel(written: &'static [Option<i64>]) -> usize {
        use std::io::{BufRead, BufReader};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let deleted = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&deleted);
        std::thread::spawn(move || {
            let mut asked = 0;
            for sock in listener.incoming() {
                let mut sock = sock.unwrap();
                let mut request = BufReader::new(sock.try_clone().unwrap());
                let head: Vec<String> = request.by_ref().lines().map_while(std::result::Result::ok).take_while(|l| !l.is_empty()).collect();
                let http = |ago| (chrono::Utc::now() - chrono::Duration::seconds(ago)).format("%a, %d %b %Y %H:%M:%S GMT");
                let (status, body) = match head.first().and_then(|l| l.split(' ').next()) {
                    Some("PROPFIND") if seen.load(Ordering::SeqCst) == 0 => {
                        // Closing with some of the request unread would drop the answer.
                        request.read_exact(&mut vec![0; PROPS.len()]).unwrap();
                        let date = written[asked.min(written.len() - 1)].map(|ago| format!("<d:getlastmodified>{}</d:getlastmodified>", http(ago))).unwrap_or_default();
                        asked += 1;
                        ("207 Multi-Status", format!("<d:multistatus xmlns:d=\"DAV:\"><d:response><d:href>/a.bin</d:href><d:propstat><d:prop>{date}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"))
                    }
                    Some("DELETE") => {
                        seen.fetch_add(1, Ordering::SeqCst);
                        ("204 No Content", String::new())
                    }
                    _ => ("404 Not Found", String::new()),
                };
                let _ = write!(sock, "HTTP/1.1 {status}\r\nDate: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", http(0), body.len());
            }
        });
        let data = vec![0u8; 4 << 20];
        let stopped = test_dav(port).upload("/a.bin", &mut data.as_slice(), data.len() as u64, &mut |_| false);
        assert_eq!(stopped, Err(CANCELLED.to_string()));
        deleted.load(Ordering::SeqCst)
    }

    /// A cancelled upload takes away what arrived of the file, and not the old one that a server
    /// keeps until the new one is whole.
    #[test]
    fn a_cancelled_upload_leaves_the_old_file() {
        // Old, a leftover, a leftover that still has the old date at first, one dated ahead of
        // the server's clock, and no date.
        let cases: [(&[Option<i64>], usize); 5] = [(&[Some(3600)], 0), (&[Some(0)], 1), (&[Some(3600), Some(0)], 1), (&[Some(-3600)], 0), (&[None], 0)];
        let runs = cases.map(|(written, deletes)| (written, deletes, std::thread::spawn(move || deletes_after_a_cancel(written))));
        for (written, deletes, run) in runs {
            assert_eq!(run.join().unwrap(), deletes, "written {written:?} s ago");
        }
    }

    fn temp_dav_file(tag: &str) -> (std::path::PathBuf, std::fs::File) {
        let path = std::env::temp_dir().join(format!("oe-dav-seg-{tag}-{}-{:?}.bin", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        (path, file)
    }

    #[test]
    fn download_file_segmented_and_fallbacks() {
        let payload: Vec<u8> = (0..512 * 1024 + 97).map(|i| ((i * 19 + 3) % 251) as u8).collect();
        let cfg = segmented::Config {
            pieces: 4,
            split: segmented::Split { ask: 0.02, after: 0.02, min: 32 * 1024, stall: Duration::from_millis(200) },
            retries: 2,
            cancelled: CANCELLED,
        };

        // 1. 206 segmented download writes exact bytes.
        let srv = spawn_dav_server(payload.clone(), Some("bytes"), true, false);
        let mut dav = test_dav(srv.port);
        let (p, f) = temp_dav_file("206");
        dav.download_file_with("/big.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), payload);
        assert!(srv.ranges.lock().unwrap().len() >= 4);
        let _ = std::fs::remove_file(&p);
        // Cancel returns CANCELLED promptly.
        let (p, f) = temp_dav_file("cancel");
        assert_eq!(dav.download_file_with("/big.bin", &f, true, 64 * 1024, cfg, &mut |_| false).unwrap_err(), CANCELLED);
        drop(f);
        let _ = std::fs::remove_file(&p);
        srv.stop();

        // 2. HTTP 200 ignoring Range falls back cleanly with exact bytes.
        let srv = spawn_dav_server(payload.clone(), Some("bytes"), true, true);
        let mut dav = test_dav(srv.port);
        let (p, f) = temp_dav_file("200");
        dav.download_file_with("/big.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), payload);
        let _ = std::fs::remove_file(&p);
        srv.stop();

        // 3. Accept-Ranges: none falls back cleanly without sending Range.
        let srv = spawn_dav_server(payload.clone(), Some("none"), true, false);
        let mut dav = test_dav(srv.port);
        let (p, f) = temp_dav_file("none");
        dav.download_file_with("/big.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), payload);
        assert!(srv.ranges.lock().unwrap().is_empty());
        let _ = std::fs::remove_file(&p);
        srv.stop();

        // 4. Missing Content-Length falls back cleanly without sending Range.
        let srv = spawn_dav_server(payload.clone(), Some("bytes"), false, false);
        let mut dav = test_dav(srv.port);
        let (p, f) = temp_dav_file("nolen");
        dav.download_file_with("/big.bin", &f, true, 64 * 1024, cfg, &mut |_| true).unwrap();
        drop(f);
        assert_eq!(std::fs::read(&p).unwrap(), payload);
        assert!(srv.ranges.lock().unwrap().is_empty());
        let _ = std::fs::remove_file(&p);
        srv.stop();
    }

    #[test]
    fn download_resumes_mid_stream_with_range_and_if_range() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let payload: Vec<u8> = (0..128 * 1024).map(|i| ((i * 13 + 7) % 251) as u8).collect();
        let served = payload.clone();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let seen_ranges = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen_ranges);
        let handle = std::thread::spawn(move || {
            for idx in 0..2 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut range = None;
                let mut if_range = None;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("range") {
                            range = Some(v.trim().to_string());
                        } else if k.trim().eq_ignore_ascii_case("if-range") {
                            if_range = Some(v.trim().to_string());
                        }
                    }
                }
                if let Some(rg) = range.clone() {
                    seen_srv.lock().unwrap().push((rg, if_range));
                }
                if idx == 0 {
                    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n", served.len());
                    sock.write_all(head.as_bytes()).unwrap();
                    sock.write_all(&served[..32 * 1024]).unwrap();
                } else {
                    let start = 32 * 1024;
                    let slice = &served[start..];
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        served.len() - 1,
                        served.len(),
                        slice.len()
                    );
                    sock.write_all(head.as_bytes()).unwrap();
                    sock.write_all(slice).unwrap();
                }
            }
        });
        let mut dav = test_dav(port);
        let mut out = Vec::new();
        let mut last = 0u64;
        dav.download("/big.bin", &mut out, &mut |n| {
            assert!(n >= last, "progress must not regress across resume");
            last = n;
            true
        })
        .unwrap();
        assert_eq!(out, payload);
        let ranges = seen_ranges.lock().unwrap();
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0].0, format!("bytes={}-", 32 * 1024));
        assert_eq!(ranges[0].1.as_deref(), Some("\"v1\""));
        handle.join().unwrap();
    }

    #[test]
    fn download_fails_after_exhausting_short_reads() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for idx in 0..4 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut accept_encoding = None;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.trim().eq_ignore_ascii_case("accept-encoding")
                    {
                        accept_encoding = Some(v.trim().to_string());
                    }
                }
                assert_eq!(accept_encoding.as_deref(), Some("identity"), "GET attempt {idx} must send Accept-Encoding: identity");
                if idx == 0 {
                    let head = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n";
                    sock.write_all(head.as_bytes()).unwrap();
                    sock.write_all(&[1u8; 10]).unwrap();
                } else {
                    let start = idx * 10;
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-99/100\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        100 - start
                    );
                    sock.write_all(head.as_bytes()).unwrap();
                    sock.write_all(&[1u8; 10]).unwrap();
                }
            }
        });
        let mut dav = test_dav(port);
        let mut out = Vec::new();
        let err = dav.download("/short.bin", &mut out, &mut |_| true).unwrap_err();
        assert!(!err.is_empty(), "short read exhausting retries must fail");
        assert!(out.len() < 100);
        handle.join().unwrap();
    }

    #[test]
    fn download_does_not_retry_local_write_errors() {
        struct FailWrite;
        impl Write for FailWrite {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disk full"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            let mut sock = server.accept().unwrap().0;
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            let head = "HTTP/1.1 200 OK\r\nContent-Length: 16\r\nConnection: close\r\n\r\n";
            let _ = sock.write_all(head.as_bytes());
            let _ = sock.write_all(&[0x42u8; 16]);
        });
        let mut dav = test_dav(port);
        let mut out = FailWrite;
        let err = dav.download("/disk-full.bin", &mut out, &mut |_| true).unwrap_err();
        assert!(err.contains("disk full"), "unexpected error: {err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "write errors must not be retried");
        handle.join().unwrap();
    }

    #[test]
    fn retry_after_wait_parses_seconds_http_date_and_caps() {
        assert_eq!(retry_after_wait_from(Some("0"), None, 3), Duration::ZERO);
        assert_eq!(retry_after_wait_from(Some("17"), None, 0), Duration::from_secs(17));
        assert_eq!(retry_after_wait_from(Some("999"), None, 0), MAX_RETRY_WAIT);
        assert_eq!(retry_after_wait_from(Some("9999999999999999999999999999"), None, 0), MAX_RETRY_WAIT);
        assert_eq!(parse_retry_after(None, None), None);
        assert_eq!(parse_retry_after(Some("not-a-date"), None), None);
        // HTTP-date measured against skewed server Date header (independent of local clock).
        let server_now = SystemTime::from(chrono::DateTime::parse_from_rfc2822("Mon, 01 Jan 2024 00:00:00 GMT").unwrap());
        assert_eq!(
            parse_retry_after(Some("Mon, 01 Jan 2024 00:00:25 GMT"), Some(server_now)),
            Some(Duration::from_secs(25))
        );
        let future = chrono::DateTime::<chrono::Utc>::from(SystemTime::now() + Duration::from_secs(10));
        let rfc2822 = future.to_rfc2822();
        let imf = future.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        for s in [rfc2822, imf] {
            let parsed = retry_after_wait_from(Some(&s), None, 0);
            assert!(parsed >= Duration::from_secs(5) && parsed <= Duration::from_secs(15), "unexpected date wait for {s}: {parsed:?}");
        }
        assert_eq!(retry_after_wait_from(None, None, 0), Duration::from_secs(1));
        assert_eq!(retry_after_wait_from(Some("not-a-date"), None, 2), Duration::from_secs(4));
    }

    #[test]
    fn propfind_retries_on_429_with_retry_after() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for idx in 0..3 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let mut len = 0usize;
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                let _ = r.read_exact(&mut body);
                if idx < 2 {
                    sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    let xml = r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:"><d:response><d:href>/dir/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response><d:response><d:href>/dir/a.txt</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>5</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
                    let head = format!("HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", xml.len());
                    sock.write_all(head.as_bytes()).unwrap();
                    sock.write_all(xml.as_bytes()).unwrap();
                }
            }
        });
        let mut dav = test_dav(port);
        let items = dav.list("/dir").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "a.txt");
        handle.join().unwrap();
    }

    #[test]
    fn download_retries_on_429_initial_and_mid_stream() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let payload = b"hello world 429 retry payload".to_vec();
        let served = payload.clone();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for idx in 0..4 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                match idx {
                    0 | 2 => {
                        sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                    }
                    1 => {
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", served.len());
                        sock.write_all(head.as_bytes()).unwrap();
                        sock.write_all(&served[..10]).unwrap();
                    }
                    _ => {
                        let slice = &served[10..];
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 10-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            served.len() - 1,
                            served.len(),
                            slice.len()
                        );
                        sock.write_all(head.as_bytes()).unwrap();
                        sock.write_all(slice).unwrap();
                    }
                }
            }
        });
        let mut dav = test_dav(port);
        let mut out = Vec::new();
        dav.download("/retry.bin", &mut out, &mut |_| true).unwrap();
        assert_eq!(out, payload);
        handle.join().unwrap();
    }

    #[test]
    fn download_cancel_stops_during_429_retry_after_wait() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let mut sock = server.accept().unwrap().0;
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
            }
            let _ = sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let mut dav = test_dav(port);
        let started = Instant::now();
        let mut out = Vec::new();
        let err = dav.download("/wait.bin", &mut out, &mut |_| false).unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(started.elapsed() < Duration::from_secs(1), "cancel took {:?}", started.elapsed());
        handle.join().unwrap();
    }

    #[test]
    fn read_range_retries_on_429() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for idx in 0..2 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                if idx == 0 {
                    sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    sock.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd").unwrap();
                }
            }
        });
        let mut dav = test_dav(port);
        let got = dav.read_range("/stream.bin", 1, 0, 4, &|| true).unwrap();
        assert_eq!(got, b"abcd");
        handle.join().unwrap();
    }

    #[test]
    fn written_since_does_not_retry_429() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let handle = std::thread::spawn(move || {
            let mut sock = server.accept().unwrap().0;
            hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut line = String::new();
            let _ = r.read_line(&mut line);
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0u8; len];
            let _ = r.read_exact(&mut body);
            let _ = sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let dav = test_dav(port);
        let started = Instant::now();
        let res = dav.written_since("/cancelled.bin", started);
        assert!(res.is_err(), "429 should fail immediately");
        assert!(started.elapsed() < Duration::from_secs(1), "written_since waited {:?}", started.elapsed());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        handle.join().unwrap();
    }

    #[test]
    fn download_file_returns_429_after_head_retries_without_get_fallback() {
        use std::io::{BufRead, BufReader};
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let methods = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let methods_srv = Arc::clone(&methods);
        let handle = std::thread::spawn(move || {
            for _ in 0..5 {
                let mut sock = server.accept().unwrap().0;
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                let method = line.split_whitespace().next().unwrap_or("").to_string();
                methods_srv.lock().unwrap().push(method);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                        break;
                    }
                }
                sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
        });
        let mut dav = test_dav(port);
        let tmp_path = std::env::temp_dir().join(format!("oe-dav-head-429-{}", std::process::id()));
        let file = std::fs::OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&tmp_path).unwrap();
        let cfg = segmented::Config { pieces: 2, ..segmented::Config::default_with(CANCELLED) };
        let err = dav.download_file_with("/busy.bin", &file, true, 1, cfg, &mut |_| true).unwrap_err();
        assert!(err.contains("429"), "unexpected error: {err}");
        let seen = methods.lock().unwrap().clone();
        assert_eq!(seen, vec!["HEAD"; 5], "expected 5 HEAD attempts and 0 GET fallbacks");
        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
        handle.join().unwrap();
    }

    #[test]
    #[ignore = "benchmark"]
    fn parse_multistatus_cost() {
        let mut xml = String::with_capacity(3_000_000);
        xml.push_str(r#"<?xml version="1.0" encoding="utf-8"?><d:multistatus xmlns:d="DAV:">"#);
        for i in 0..10_000u32 {
            if i % 20 == 0 {
                xml.push_str(&format!(
                    r#"<d:response><d:href>/files/folder_{i:05}/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:getlastmodified>Mon, 28 Dec 2026 12:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                ));
            } else {
                xml.push_str(&format!(
                    r#"<d:response><d:href>/files/item_{i:05}.bin</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>{}</d:getcontentlength><d:getlastmodified>Mon, 28 Dec 2026 12:00:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
                    i * 1024 + 512
                ));
            }
        }
        xml.push_str("</d:multistatus>");
        let warmup = parse_multistatus(&xml);
        assert_eq!(warmup.len(), 10_000);
        let mut samples = Vec::with_capacity(9);
        for _ in 0..9 {
            let t = Instant::now();
            let got = parse_multistatus(&xml);
            samples.push(t.elapsed().as_secs_f64() * 1000.0);
            assert_eq!(got.len(), 10_000);
        }
        samples.sort_by(f64::total_cmp);
        println!("parse_multistatus_cost: 10,000 entries ({} KB), {:.2} ms median, {:.2} ms best", xml.len() >> 10, samples[4], samples[0]);
    }
}
