//! In-process HTTP/1.1 fake S3 server for tests.
//!
//! Verifies AWS SigV4 signatures on every request, supports path-style and virtual-hosted-style
//! addressing, `ListBuckets`, `HeadBucket`, paginated `ListObjectsV2` with `encoding-type=url`
//! (encoding keys/prefixes with `+` for space while keeping `NextContinuationToken` unencoded),
//! `HeadObject`, `GetObject` (`Range` 206/416, `If-Match` 412, mid-stream drops, stalls,
//! ignore-range, corrupt ETag), `PutObject`, `CopyObject` (including HTTP 200 XML `<Error>`
//! injection), multipart upload & `UploadPartCopy` with abort tracking, `DeleteObject`,
//! `DeleteObjects` (`Content-MD5` verification, optional `501` fallback), `429`/`503`
//! `Retry-After` fault injection, and `301` bucket-region redirect fault injection.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use md5::{Digest, Md5};
use percent_encoding::percent_decode_str;

use crate::account::Account;
use crate::api::Api;
use crate::preset::Preset;
use crate::sigv4::{self, SignParams};
use crate::xml::escape_xml;

#[derive(Clone)]
struct FakeObject {
    data: Vec<u8>,
    etag: String,
    modified_iso: String,
    modified_http: String,
}

impl FakeObject {
    fn new(data: Vec<u8>) -> FakeObject {
        let etag = format!("\"{}\"", hex::encode(Md5::digest(&data)));
        FakeObject {
            data,
            etag,
            modified_iso: "2026-01-15T12:00:00.000Z".into(),
            modified_http: "Thu, 15 Jan 2026 12:00:00 GMT".into(),
        }
    }

    fn with_etag(data: Vec<u8>, etag: String) -> FakeObject {
        FakeObject {
            data,
            etag,
            modified_iso: "2026-01-15T12:00:00.000Z".into(),
            modified_http: "Thu, 15 Jan 2026 12:00:00 GMT".into(),
        }
    }
}

struct FakeMultipart {
    bucket: String,
    key: String,
    parts: BTreeMap<u32, (Vec<u8>, String)>,
}

#[derive(Default)]
pub struct Faults {
    pub forbid_list_buckets: bool,
    pub max_page_size: usize,
    pub disable_batch_delete: bool,
    pub ignore_range: bool,
    pub cut_download_at: Option<usize>,
    pub stall_first_range: Option<Duration>,
    pub throttle_429: usize,
    pub throttle_503: usize,
    pub copy_200_error_once: bool,
    pub complete_200_error_once: bool,
    pub fail_copy_on_substring: Option<String>,
    pub corrupt_etag_on_get: bool,
    pub delete_error_on_key: Option<String>,
    pub region_redirect_once: Option<(String, String)>,
}

struct FakeState {
    access_key: String,
    secret_key: String,
    region: String,
    buckets: BTreeMap<String, BTreeMap<String, FakeObject>>,
    multiparts: HashMap<String, FakeMultipart>,
    next_upload_id: u64,
    faults: Faults,
    calls: Vec<String>,
    ranges_seen: Vec<String>,
    aborted_uploads: usize,
    copy_part_calls: usize,
    head_calls: usize,
    stalled_once: bool,
    cut_once: bool,
    batch_delete_calls: usize,
    sig_failures: usize,
    md5_failures: usize,
}

impl FakeState {
    fn new(access_key: &str, secret_key: &str, region: &str) -> FakeState {
        let mut buckets = BTreeMap::new();
        buckets.insert("bucket-a".to_string(), BTreeMap::new());
        FakeState {
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
            region: region.to_string(),
            buckets,
            multiparts: HashMap::new(),
            next_upload_id: 1,
            faults: Faults::default(),
            calls: Vec::new(),
            ranges_seen: Vec::new(),
            aborted_uploads: 0,
            copy_part_calls: 0,
            head_calls: 0,
            stalled_once: false,
            cut_once: false,
            batch_delete_calls: 0,
            sig_failures: 0,
            md5_failures: 0,
        }
    }
}

pub struct Fake {
    pub endpoint: String,
    pub access_key: String,
    pub secret_key: String,
    pub region: String,
    state: Arc<Mutex<FakeState>>,
    stop: Arc<AtomicBool>,
}

impl Fake {
    pub fn start() -> Fake {
        Self::with_credentials("AKIAFAKEKEY001", "SECRETFAKEKEY001", "us-east-1")
    }

    pub fn with_credentials(access_key: &str, secret_key: &str, region: &str) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake s3");
        listener.set_nonblocking(true).expect("set nonblocking");
        let port = listener.local_addr().unwrap().port();
        let endpoint = format!("http://127.0.0.1:{port}");
        let state = Arc::new(Mutex::new(FakeState::new(access_key, secret_key, region)));
        let stop = Arc::new(AtomicBool::new(false));
        let st_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
                        let st = Arc::clone(&st_bg);
                        std::thread::spawn(move || handle_connection(stream, st));
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Fake {
            endpoint,
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
            region: region.to_string(),
            state,
            stop,
        }
    }

    pub fn account(&self) -> Account {
        let api = Api::new(Preset::Custom, &self.endpoint, &self.region, &self.access_key, &self.secret_key, true);
        let mut api = api;
        api.backoff = Duration::from_millis(15);
        Account::new(format!("fake-{}", self.endpoint), api, None, None)
    }

    pub fn account_for_bucket(&self, bucket: &str) -> Account {
        let mut api = Api::new(Preset::Custom, &self.endpoint, &self.region, &self.access_key, &self.secret_key, true);
        api.backoff = Duration::from_millis(15);
        Account::new(format!("fake-{bucket}-{}", self.endpoint), api, Some(bucket.to_string()), None)
    }

    pub fn add_bucket(&self, name: &str) {
        self.lock().buckets.entry(name.to_string()).or_default();
    }

    pub fn put_object(&self, bucket: &str, key: &str, data: &[u8]) {
        let mut st = self.lock();
        st.buckets
            .entry(bucket.to_string())
            .or_default()
            .insert(key.to_string(), FakeObject::new(data.to_vec()));
    }

    pub fn get_object(&self, bucket: &str, key: &str) -> Option<Vec<u8>> {
        self.lock().buckets.get(bucket)?.get(key).map(|o| o.data.clone())
    }

    pub fn list_keys(&self, bucket: &str) -> Vec<String> {
        self.lock()
            .buckets
            .get(bucket)
            .map(|b| b.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub fn with_faults(&self, f: impl FnOnce(&mut Faults)) {
        f(&mut self.lock().faults);
    }

    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }

    pub fn aborted_uploads(&self) -> usize {
        self.lock().aborted_uploads
    }

    pub fn active_uploads(&self) -> usize {
        self.lock().multiparts.len()
    }

    pub fn copy_part_calls(&self) -> usize {
        self.lock().copy_part_calls
    }

    pub fn head_calls(&self) -> usize {
        self.lock().head_calls
    }

    pub fn batch_delete_calls(&self) -> usize {
        self.lock().batch_delete_calls
    }

    pub fn sig_failures(&self) -> usize {
        self.lock().sig_failures
    }

    pub fn md5_failures(&self) -> usize {
        self.lock().md5_failures
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Request {
    method: String,
    raw_path: String,
    query: Vec<(String, String)>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    fn query(&self, key: &str) -> Option<&str> {
        self.query.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn has_query(&self, key: &str) -> bool {
        self.query.iter().any(|(k, _)| k == key)
    }
}

fn read_request(reader: &mut BufReader<TcpStream>) -> Option<Request> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).ok()?;
    if n == 0 {
        return None;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let (raw_path_enc, qs) = target.split_once('?').unwrap_or((&target, ""));
    let raw_path = percent_decode_str(raw_path_enc).decode_utf8_lossy().into_owned();
    let mut query = Vec::new();
    if !qs.is_empty() {
        for pair in qs.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let dk = percent_decode_str(k).decode_utf8_lossy().into_owned();
            let dv = percent_decode_str(v).decode_utf8_lossy().into_owned();
            query.push((dk, dv));
        }
    }
    let mut headers = HashMap::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body).ok()?;
    }
    Some(Request { method, raw_path, query, headers, body })
}

fn verify_sigv4(req: &Request, st: &FakeState) -> Result<(), &'static str> {
    let auth = req.header("authorization").ok_or("AccessDenied")?;
    let rest = auth.strip_prefix("AWS4-HMAC-SHA256 ").ok_or("SignatureDoesNotMatch")?;
    let mut cred = "";
    let mut signed_headers = "";
    let mut sig = "";
    for part in rest.split(',') {
        let p = part.trim();
        if let Some(v) = p.strip_prefix("Credential=") {
            cred = v;
        } else if let Some(v) = p.strip_prefix("SignedHeaders=") {
            signed_headers = v;
        } else if let Some(v) = p.strip_prefix("Signature=") {
            sig = v;
        }
    }
    let cred_parts: Vec<&str> = cred.split('/').collect();
    if cred_parts.len() != 5 || cred_parts[0] != st.access_key {
        return Err("InvalidAccessKeyId");
    }
    let date_stamp = cred_parts[1];
    let region = cred_parts[2];
    let amz_date = req.header("x-amz-date").ok_or("SignatureDoesNotMatch")?;
    let payload_hash = req.header("x-amz-content-sha256").ok_or("SignatureDoesNotMatch")?;
    let host = req.header("host").ok_or("SignatureDoesNotMatch")?;
    let mut extra = Vec::new();
    for h in signed_headers.split(';') {
        if matches!(h, "host" | "x-amz-content-sha256" | "x-amz-date") {
            continue;
        }
        let val = req.header(h).ok_or("SignatureDoesNotMatch")?;
        extra.push((h, val));
    }
    let q_refs: Vec<(&str, &str)> = req.query.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let expected = sigv4::sign_with_date(
        &SignParams {
            method: &req.method,
            path: &req.raw_path,
            query: &q_refs,
            host,
            extra_headers: &extra,
            payload_hash,
            access_key: &st.access_key,
            secret_key: &st.secret_key,
            region,
        },
        amz_date,
        date_stamp,
    );
    let expected_sig = expected.authorization.rsplit("Signature=").next().unwrap_or("");
    if sig != expected_sig {
        return Err("SignatureDoesNotMatch");
    }
    Ok(())
}

fn write_response(stream: &mut TcpStream, status: u16, reason: &str, headers: &[(&str, String)], body: &[u8]) {
    let mut head = format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_xml_error(stream: &mut TcpStream, status: u16, code: &str, msg: &str, extra: &[(&str, String)]) {
    let body = format!("<Error><Code>{}</Code><Message>{}</Message></Error>", escape_xml(code), escape_xml(msg));
    let mut hdrs = vec![("Content-Type", "application/xml".to_string())];
    hdrs.extend_from_slice(extra);
    write_response(stream, status, "Error", &hdrs, body.as_bytes());
}

fn split_bucket_key(req: &Request) -> (Option<String>, String) {
    let host = req.header("host").unwrap_or("");
    let host_no_port = host.split(':').next().unwrap_or(host);
    if !matches!(host_no_port, "127.0.0.1" | "localhost")
        && let Some((sub, _)) = host_no_port.split_once('.')
        && !sub.is_empty()
    {
        let key = req.raw_path.trim_start_matches('/').to_string();
        return (Some(sub.to_string()), key);
    }
    let trimmed = req.raw_path.trim_start_matches('/');
    if trimmed.is_empty() {
        return (None, String::new());
    }
    match trimmed.split_once('/') {
        Some((b, k)) => (Some(b.to_string()), k.to_string()),
        None => (Some(trimmed.to_string()), String::new()),
    }
}

fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<FakeState>>) {
    let Ok(clone) = stream.try_clone() else { return };
    let mut reader = BufReader::new(clone);
    let Some(req) = read_request(&mut reader) else { return };
    let (bucket, key) = split_bucket_key(&req);

    // Phase 1: validate signature and handle global fault injection under lock.
    let stall = {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.calls.push(format!("{} {}{}", req.method, req.raw_path, format_qs(&req.query)));
        if let Err(code) = verify_sigv4(&req, &st) {
            st.sig_failures += 1;
            write_xml_error(&mut stream, 403, code, code, &[]);
            return;
        }
        if st.faults.throttle_429 > 0 {
            st.faults.throttle_429 -= 1;
            write_xml_error(&mut stream, 429, "SlowDown", "Please slow down", &[("Retry-After", "0".into())]);
            return;
        }
        if st.faults.throttle_503 > 0 {
            st.faults.throttle_503 -= 1;
            write_xml_error(&mut stream, 503, "ServiceUnavailable", "Busy", &[("Retry-After", "0".into())]);
            return;
        }
        if let Some((b_match, new_reg)) = st.faults.region_redirect_once.clone()
            && bucket.as_deref() == Some(b_match.as_str())
        {
            st.faults.region_redirect_once = None;
            write_xml_error(&mut stream, 301, "PermanentRedirect", "Wrong region", &[("x-amz-bucket-region", new_reg)]);
            return;
        }
        if req.method == "GET"
            && req.header("range").is_some()
            && !st.stalled_once
            && let Some(d) = st.faults.stall_first_range
        {
            st.stalled_once = true;
            Some(d)
        } else {
            None
        }
    };
    if let Some(d) = stall {
        std::thread::sleep(d);
    }

    dispatch(&mut stream, &req, bucket, key, &state);
}

fn format_qs(query: &[(String, String)]) -> String {
    if query.is_empty() {
        String::new()
    } else {
        format!("?{}", query.iter().map(|(k, v)| if v.is_empty() { k.clone() } else { format!("{k}={v}") }).collect::<Vec<_>>().join("&"))
    }
}

fn dispatch(stream: &mut TcpStream, req: &Request, bucket: Option<String>, key: String, state: &Arc<Mutex<FakeState>>) {
    match (req.method.as_str(), bucket.as_deref(), key.is_empty()) {
        ("GET", None, _) => handle_list_buckets(stream, state),
        ("HEAD", Some(b), true) => handle_head_bucket(stream, b, state),
        ("GET", Some(b), true) if req.query("list-type") == Some("2") => handle_list_v2(stream, req, b, state),
        ("POST", Some(b), true) if req.has_query("delete") => handle_batch_delete(stream, req, b, state),
        ("POST", Some(b), false) if req.has_query("uploads") => handle_initiate_multipart(stream, b, &key, state),
        ("POST", Some(b), false) if req.has_query("uploadId") => handle_complete_multipart(stream, req, b, &key, state),
        ("DELETE", Some(_b), false) if req.has_query("uploadId") => handle_abort_multipart(stream, req, state),
        ("PUT", Some(_b), false) if req.has_query("partNumber") && req.has_query("uploadId") => {
            if req.header("x-amz-copy-source").is_some() {
                handle_upload_part_copy(stream, req, state);
            } else {
                handle_upload_part(stream, req, state);
            }
        }
        ("PUT", Some(b), false) if req.header("x-amz-copy-source").is_some() => handle_copy_object(stream, req, b, &key, state),
        ("PUT", Some(b), false) => handle_put_object(stream, req, b, &key, state),
        ("HEAD", Some(b), false) => handle_head_object(stream, b, &key, state),
        ("GET", Some(b), false) => handle_get_object(stream, req, b, &key, state),
        ("DELETE", Some(b), false) => handle_delete_object(stream, b, &key, state),
        _ => write_xml_error(stream, 400, "InvalidRequest", "Unsupported operation", &[]),
    }
}

fn handle_list_buckets(stream: &mut TcpStream, state: &Arc<Mutex<FakeState>>) {
    let st = state.lock().unwrap_or_else(|e| e.into_inner());
    if st.faults.forbid_list_buckets {
        return write_xml_error(stream, 403, "AccessDenied", "Access Denied", &[]);
    }
    let mut xml = String::from("<ListAllMyBucketsResult><Buckets>");
    for name in st.buckets.keys() {
        xml.push_str(&format!("<Bucket><Name>{}</Name><CreationDate>2026-01-01T00:00:00.000Z</CreationDate></Bucket>", escape_xml(name)));
    }
    xml.push_str("</Buckets></ListAllMyBucketsResult>");
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml.as_bytes());
}

fn handle_head_bucket(stream: &mut TcpStream, bucket: &str, state: &Arc<Mutex<FakeState>>) {
    let st = state.lock().unwrap_or_else(|e| e.into_inner());
    if st.buckets.contains_key(bucket) {
        write_response(stream, 200, "OK", &[("x-amz-bucket-region", st.region.clone())], &[]);
    } else {
        write_xml_error(stream, 404, "NoSuchBucket", bucket, &[]);
    }
}

fn encode_s3_url_val(s: &str) -> String {
    sigv4::encode_param(s).replace("%20", "+")
}

fn handle_list_v2(stream: &mut TcpStream, req: &Request, bucket: &str, state: &Arc<Mutex<FakeState>>) {
    let st = state.lock().unwrap_or_else(|e| e.into_inner());
    let Some(objs) = st.buckets.get(bucket) else {
        return write_xml_error(stream, 404, "NoSuchBucket", bucket, &[]);
    };
    let prefix = req.query("prefix").unwrap_or("");
    let delimiter = req.query("delimiter").unwrap_or("");
    let url_enc = req.query("encoding-type") == Some("url");
    let req_max = req.query("max-keys").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1000);
    let max_keys = if st.faults.max_page_size > 0 { req_max.min(st.faults.max_page_size) } else { req_max };
    let after = req.query("continuation-token").and_then(|t| t.strip_prefix("tok+offset=")).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);

    let mut entries: Vec<(bool, String, Option<&FakeObject>)> = Vec::new();
    let mut seen_prefixes = std::collections::BTreeSet::new();
    for (k, o) in objs {
        if !k.starts_with(prefix) {
            continue;
        }
        if !delimiter.is_empty() {
            let rest = &k[prefix.len()..];
            if let Some(pos) = rest.find(delimiter) {
                let cp = format!("{prefix}{}", &rest[..pos + delimiter.len()]);
                if seen_prefixes.insert(cp.clone()) {
                    entries.push((true, cp, None));
                }
                continue;
            }
        }
        entries.push((false, k.clone(), Some(o)));
    }
    entries.sort_by(|a, b| a.1.cmp(&b.1));
    let slice_end = (after + max_keys).min(entries.len());
    let truncated = slice_end < entries.len();
    let mut xml = String::from("<ListBucketResult>");
    if url_enc {
        xml.push_str("<EncodingType>url</EncodingType>");
    }
    xml.push_str(&format!("<IsTruncated>{truncated}</IsTruncated>"));
    if truncated {
        // Deliberately include '+' and '=' to ensure clients do NOT URL-decode continuation tokens.
        xml.push_str(&format!("<NextContinuationToken>tok+offset={slice_end}</NextContinuationToken>"));
    }
    for (is_cp, name, obj) in &entries[after..slice_end] {
        let out_name = if url_enc { encode_s3_url_val(name) } else { name.clone() };
        if *is_cp {
            xml.push_str(&format!("<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>", escape_xml(&out_name)));
        } else if let Some(o) = obj {
            xml.push_str(&format!(
                "<Contents><Key>{}</Key><LastModified>{}</LastModified><ETag>{}</ETag><Size>{}</Size></Contents>",
                escape_xml(&out_name),
                o.modified_iso,
                escape_xml(&o.etag),
                o.data.len()
            ));
        }
    }
    xml.push_str("</ListBucketResult>");
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml.as_bytes());
}

fn handle_put_object(stream: &mut TcpStream, req: &Request, bucket: &str, key: &str, state: &Arc<Mutex<FakeState>>) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    let Some(objs) = st.buckets.get_mut(bucket) else {
        return write_xml_error(stream, 404, "NoSuchBucket", bucket, &[]);
    };
    let obj = FakeObject::new(req.body.clone());
    let etag = obj.etag.clone();
    objs.insert(key.to_string(), obj);
    write_response(stream, 200, "OK", &[("ETag", etag)], &[]);
}

fn handle_head_object(stream: &mut TcpStream, bucket: &str, key: &str, state: &Arc<Mutex<FakeState>>) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.head_calls += 1;
    let Some(obj) = st.buckets.get(bucket).and_then(|b| b.get(key)) else {
        return write_xml_error(stream, 404, "NoSuchKey", key, &[]);
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\nETag: {}\r\nLast-Modified: {}\r\n\r\n",
        obj.data.len(),
        obj.etag,
        obj.modified_http
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.flush();
}

fn handle_get_object(stream: &mut TcpStream, req: &Request, bucket: &str, key: &str, state: &Arc<Mutex<FakeState>>) {
    let (obj, ignore_range, cut_at, corrupt_etag) = {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(o) = st.buckets.get(bucket).and_then(|b| b.get(key)).cloned() else {
            return write_xml_error(stream, 404, "NoSuchKey", key, &[]);
        };
        if let Some(if_match) = req.header("if-match")
            && if_match != o.etag
        {
            return write_xml_error(stream, 412, "PreconditionFailed", "ETag mismatch", &[]);
        }
        if let Some(r) = req.header("range") {
            st.ranges_seen.push(r.to_string());
        }
        let cut = if !st.cut_once && st.faults.cut_download_at.is_some() {
            st.cut_once = true;
            st.faults.cut_download_at
        } else {
            None
        };
        (o, st.faults.ignore_range, cut, st.faults.corrupt_etag_on_get)
    };
    let etag = if corrupt_etag { "\"00000000000000000000000000000000\"".to_string() } else { obj.etag };
    let total = obj.data.len();

    let (status, reason, slice, hdrs) = if let Some(range) = req.header("range") && !ignore_range {
        let Some(spec) = range.strip_prefix("bytes=") else {
            return write_xml_error(stream, 416, "InvalidRange", range, &[]);
        };
        let Some((s_str, e_str)) = spec.split_once('-') else {
            return write_xml_error(stream, 416, "InvalidRange", range, &[]);
        };
        let Ok(start) = s_str.parse::<usize>() else {
            return write_xml_error(stream, 416, "InvalidRange", range, &[]);
        };
        if start >= total {
            return write_xml_error(stream, 416, "InvalidRange", range, &[("Content-Range", format!("bytes */{total}"))]);
        }
        let end = if e_str.is_empty() { total - 1 } else { e_str.parse::<usize>().unwrap_or(total - 1).min(total - 1) };
        (
            206,
            "Partial Content",
            &obj.data[start..=end],
            vec![
                ("ETag", etag),
                ("Content-Range", format!("bytes {start}-{end}/{total}")),
                ("Last-Modified", obj.modified_http),
            ],
        )
    } else {
        (200, "OK", obj.data.as_slice(), vec![("ETag", etag), ("Last-Modified", obj.modified_http)])
    };

    if let Some(cut) = cut_at && cut < slice.len() {
        let mut head = format!("HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Length: {}\r\n", slice.len());
        for (k, v) in hdrs {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&slice[..cut]);
        let _ = stream.flush();
        return;
    }
    write_response(stream, status, reason, &hdrs, slice);
}

fn handle_delete_object(stream: &mut TcpStream, bucket: &str, key: &str, state: &Arc<Mutex<FakeState>>) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    let Some(objs) = st.buckets.get_mut(bucket) else {
        return write_xml_error(stream, 404, "NoSuchBucket", bucket, &[]);
    };
    objs.remove(key);
    write_response(stream, 204, "No Content", &[], &[]);
}

fn handle_batch_delete(stream: &mut TcpStream, req: &Request, bucket: &str, state: &Arc<Mutex<FakeState>>) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.batch_delete_calls += 1;
    if st.faults.disable_batch_delete {
        return write_xml_error(stream, 501, "NotImplemented", "Batch delete disabled", &[]);
    }
    let expected_md5 = base64::engine::general_purpose::STANDARD.encode(Md5::digest(&req.body));
    if req.header("content-md5") != Some(expected_md5.as_str()) {
        st.md5_failures += 1;
        return write_xml_error(stream, 400, "InvalidDigest", "Missing or invalid Content-MD5", &[]);
    }
    let err_key = st.faults.delete_error_on_key.clone();
    let Some(objs) = st.buckets.get_mut(bucket) else {
        return write_xml_error(stream, 404, "NoSuchBucket", bucket, &[]);
    };
    let text = String::from_utf8_lossy(&req.body);
    let mut xml_out = String::from("<DeleteResult>");
    for part in text.split("<Key>").skip(1) {
        if let Some((k_esc, _)) = part.split_once("</Key>") {
            let k = k_esc.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
            if err_key.as_deref() == Some(k.as_str()) {
                xml_out.push_str(&format!("<Error><Key>{}</Key><Code>AccessDenied</Code><Message>Denied</Message></Error>", escape_xml(&k)));
            } else {
                objs.remove(&k);
            }
        }
    }
    xml_out.push_str("</DeleteResult>");
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml_out.as_bytes());
}

fn parse_copy_source(raw: &str) -> Option<(String, String)> {
    let decoded = percent_decode_str(raw.trim_start_matches('/')).decode_utf8_lossy().into_owned();
    let (b, k) = decoded.split_once('/')?;
    Some((b.to_string(), k.to_string()))
}

fn handle_copy_object(stream: &mut TcpStream, req: &Request, dst_bucket: &str, dst_key: &str, state: &Arc<Mutex<FakeState>>) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sub) = &st.faults.fail_copy_on_substring
        && dst_key.contains(sub.as_str())
    {
        return write_xml_error(stream, 403, "AccessDenied", "Injected copy failure", &[]);
    }
    if st.faults.copy_200_error_once {
        st.faults.copy_200_error_once = false;
        let body = "<Error><Code>InternalError</Code><Message>Transient 200 copy error</Message></Error>";
        return write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], body.as_bytes());
    }
    let Some((src_bucket, src_key)) = req.header("x-amz-copy-source").and_then(parse_copy_source) else {
        return write_xml_error(stream, 400, "InvalidArgument", "Bad copy source", &[]);
    };
    let Some(obj) = st.buckets.get(&src_bucket).and_then(|b| b.get(&src_key)).cloned() else {
        return write_xml_error(stream, 404, "NoSuchKey", &src_key, &[]);
    };
    let etag = obj.etag.clone();
    let Some(dst) = st.buckets.get_mut(dst_bucket) else {
        return write_xml_error(stream, 404, "NoSuchBucket", dst_bucket, &[]);
    };
    dst.insert(dst_key.to_string(), obj);
    let xml = format!("<CopyObjectResult><ETag>{}</ETag></CopyObjectResult>", escape_xml(&etag));
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml.as_bytes());
}

fn handle_initiate_multipart(stream: &mut TcpStream, bucket: &str, key: &str, state: &Arc<Mutex<FakeState>>) {
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    if !st.buckets.contains_key(bucket) {
        return write_xml_error(stream, 404, "NoSuchBucket", bucket, &[]);
    }
    let id = format!("up-{}", st.next_upload_id);
    st.next_upload_id += 1;
    st.multiparts.insert(id.clone(), FakeMultipart { bucket: bucket.to_string(), key: key.to_string(), parts: BTreeMap::new() });
    let xml = format!("<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>");
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml.as_bytes());
}

fn handle_upload_part(stream: &mut TcpStream, req: &Request, state: &Arc<Mutex<FakeState>>) {
    let Some(upload_id) = req.query("uploadId") else {
        return write_xml_error(stream, 400, "InvalidArgument", "Missing uploadId", &[]);
    };
    let Some(num) = req.query("partNumber").and_then(|v| v.parse::<u32>().ok()) else {
        return write_xml_error(stream, 400, "InvalidArgument", "Bad partNumber", &[]);
    };
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mp) = st.multiparts.get_mut(upload_id) else {
        return write_xml_error(stream, 404, "NoSuchUpload", upload_id, &[]);
    };
    let etag = format!("\"{}\"", hex::encode(Md5::digest(&req.body)));
    mp.parts.insert(num, (req.body.clone(), etag.clone()));
    write_response(stream, 200, "OK", &[("ETag", etag)], &[]);
}

fn handle_upload_part_copy(stream: &mut TcpStream, req: &Request, state: &Arc<Mutex<FakeState>>) {
    let Some(upload_id) = req.query("uploadId") else {
        return write_xml_error(stream, 400, "InvalidArgument", "Missing uploadId", &[]);
    };
    let Some(num) = req.query("partNumber").and_then(|v| v.parse::<u32>().ok()) else {
        return write_xml_error(stream, 400, "InvalidArgument", "Bad partNumber", &[]);
    };
    let Some((src_bucket, src_key)) = req.header("x-amz-copy-source").and_then(parse_copy_source) else {
        return write_xml_error(stream, 400, "InvalidArgument", "Bad copy source", &[]);
    };
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.copy_part_calls += 1;
    let Some(src) = st.buckets.get(&src_bucket).and_then(|b| b.get(&src_key)).cloned() else {
        return write_xml_error(stream, 404, "NoSuchKey", &src_key, &[]);
    };
    let slice = if let Some(r) = req.header("x-amz-copy-source-range").and_then(|v| v.strip_prefix("bytes=")) {
        let (a, b) = r.split_once('-').unwrap_or(("0", "0"));
        let start = a.parse::<usize>().unwrap_or(0);
        let end = b.parse::<usize>().unwrap_or(src.data.len().saturating_sub(1)).min(src.data.len().saturating_sub(1));
        src.data[start..=end].to_vec()
    } else {
        src.data
    };
    let etag = format!("\"{}\"", hex::encode(Md5::digest(&slice)));
    let Some(mp) = st.multiparts.get_mut(upload_id) else {
        return write_xml_error(stream, 404, "NoSuchUpload", upload_id, &[]);
    };
    mp.parts.insert(num, (slice, etag.clone()));
    let xml = format!("<CopyPartResult><ETag>{}</ETag></CopyPartResult>", escape_xml(&etag));
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml.as_bytes());
}

fn handle_complete_multipart(stream: &mut TcpStream, req: &Request, bucket: &str, key: &str, state: &Arc<Mutex<FakeState>>) {
    let Some(upload_id) = req.query("uploadId") else {
        return write_xml_error(stream, 400, "InvalidArgument", "Missing uploadId", &[]);
    };
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    if st.faults.complete_200_error_once {
        st.faults.complete_200_error_once = false;
        let body = "<Error><Code>InternalError</Code><Message>Transient complete error</Message></Error>";
        return write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], body.as_bytes());
    }
    let Some(mp) = st.multiparts.remove(upload_id) else {
        return write_xml_error(stream, 404, "NoSuchUpload", upload_id, &[]);
    };
    let mut assembled = Vec::new();
    let count = mp.parts.len();
    for (_, (bytes, _)) in mp.parts {
        assembled.extend_from_slice(&bytes);
    }
    let etag = format!("\"{}-{count}\"", hex::encode(Md5::digest(&assembled)));
    st.buckets.entry(mp.bucket).or_default().insert(mp.key, FakeObject::with_etag(assembled, etag.clone()));
    let xml = format!("<CompleteMultipartUploadResult><Bucket>{}</Bucket><Key>{}</Key><ETag>{}</ETag></CompleteMultipartUploadResult>", escape_xml(bucket), escape_xml(key), escape_xml(&etag));
    write_response(stream, 200, "OK", &[("Content-Type", "application/xml".into())], xml.as_bytes());
}

fn handle_abort_multipart(stream: &mut TcpStream, req: &Request, state: &Arc<Mutex<FakeState>>) {
    let Some(upload_id) = req.query("uploadId") else {
        return write_xml_error(stream, 400, "InvalidArgument", "Missing uploadId", &[]);
    };
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    st.multiparts.remove(upload_id);
    st.aborted_uploads += 1;
    write_response(stream, 204, "No Content", &[], &[]);
}
