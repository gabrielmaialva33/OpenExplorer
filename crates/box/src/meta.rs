//! Box API v2.0 metadata shapes: entries, trash items, user profile/quota, and RFC 3339
//! timestamps with timezone offsets.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A file or folder in Box.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(rename = "i")]
    pub id: String,
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "d", default, skip_serializing_if = "std::ops::Not::not")]
    pub dir: bool,
    #[serde(rename = "s", default)]
    pub size: u64,
    /// Seconds since 1970 (`content_modified_at` or `modified_at`).
    #[serde(rename = "m", default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<i64>,
    /// Lowercase hex SHA-1 digest of a file's content.
    #[serde(rename = "h", default, skip_serializing_if = "String::is_empty")]
    pub sha1: String,
    #[serde(rename = "e", default, skip_serializing_if = "String::is_empty")]
    pub etag: String,
    #[serde(rename = "p", default, skip_serializing_if = "String::is_empty")]
    pub parent_id: String,
}

/// An item listed in Box's Trash (`/2.0/folders/trash/items`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashItem {
    pub id: String,
    pub name: String,
    pub dir: bool,
    pub size: u64,
    pub trashed_at: Option<i64>,
    pub origin: String,
    pub shown_name: String,
}

/// Storage usage and limits returned by `GET /2.0/users/me`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Quota {
    /// Total allocated bytes; `None` when unlimited (`space_amount < 0`, e.g. `-1`).
    pub total: Option<u64>,
    pub used: u64,
    /// Maximum single-file upload size allowed by the user's Box plan (0 if unspecified).
    pub max_upload_size: u64,
}

impl Quota {
    pub fn free(&self) -> Option<u64> {
        self.total.map(|t| t.saturating_sub(self.used))
    }
}

/// Account identity and quota from `GET /2.0/users/me`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInfo {
    pub id: String,
    pub email: String,
    pub name: String,
    pub quota: Quota,
}

/// Box folder namespaces are case-insensitive.
pub fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Splits a path into non-empty segments, returning `None` if any segment is `.` or `..`.
pub fn split_path(path: &str) -> Option<Vec<&str>> {
    let mut segs = Vec::new();
    for s in path.split('/') {
        if s.is_empty() {
            continue;
        }
        if s == "." || s == ".." {
            return None;
        }
        segs.push(s);
    }
    Some(segs)
}

/// Splits a Box path into `(parent_dir, leaf_name)`, rejecting `.` and `..` segments.
pub fn split_parent(path: &str) -> Option<(String, String)> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let segs = split_path(trimmed)?;
    let (&leaf, parent) = segs.split_last()?;
    if parent.is_empty() {
        Some(("/".into(), leaf.to_string()))
    } else {
        Some((format!("/{}", parent.join("/")), leaf.to_string()))
    }
}

/// Parses a Box JSON item (`file` or `folder`). Returns `None` for other types (e.g. `web_link`).
pub fn parse_entry(v: &Value) -> Option<Entry> {
    let kind = v.get("type").and_then(Value::as_str)?;
    let dir = match kind {
        "folder" => true,
        "file" => false,
        _ => return None,
    };
    let id = v.get("id").and_then(Value::as_str)?.to_string();
    let name = v.get("name").and_then(Value::as_str)?.to_string();
    let size = if dir { 0 } else { v.get("size").and_then(Value::as_u64).unwrap_or(0) };
    let modified = v
        .get("content_modified_at")
        .or_else(|| v.get("modified_at"))
        .and_then(Value::as_str)
        .and_then(parse_iso_seconds);
    let sha1 = v.get("sha1").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
    let etag = v.get("etag").and_then(Value::as_str).unwrap_or("").to_string();
    let parent_id = v.pointer("/parent/id").and_then(Value::as_str).unwrap_or("").to_string();
    Some(Entry { id, name, dir, size, modified, sha1, etag, parent_id })
}

/// Parses a trashed item from `GET /2.0/folders/trash/items`.
pub fn parse_trash_item(v: &Value) -> Option<TrashItem> {
    let e = parse_entry(v)?;
    let trashed_at = v
        .get("trashed_at")
        .or_else(|| v.get("modified_at"))
        .and_then(Value::as_str)
        .and_then(parse_iso_seconds);
    let origin = v
        .pointer("/path_collection/entries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    let id = p.get("id").and_then(Value::as_str).unwrap_or("");
                    if id == "0" {
                        return None;
                    }
                    p.get("name").and_then(Value::as_str)
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default();
    let shown_name = e.name.clone();
    Some(TrashItem { id: e.id, name: e.name, dir: e.dir, size: e.size, trashed_at, origin, shown_name })
}

/// Assigns unique `shown_name` values when multiple trashed items share a name (case-insensitively).
pub fn disambiguate_trash_names(items: &mut [TrashItem]) {
    let mut seen: HashMap<String, usize> = HashMap::new();
    for item in items.iter_mut() {
        let base_key = item.name.to_lowercase();
        let count = *seen.get(&base_key).unwrap_or(&0);
        if count == 0 {
            seen.insert(base_key, 1);
            item.shown_name = item.name.clone();
            continue;
        }
        let mut n = count + 1;
        loop {
            let candidate = numbered_name(&item.name, item.dir, n);
            let ck = candidate.to_lowercase();
            if !seen.contains_key(&ck) {
                seen.insert(ck, 1);
                seen.insert(base_key, n);
                item.shown_name = candidate;
                break;
            }
            n += 1;
        }
    }
}

fn numbered_name(name: &str, is_dir: bool, n: usize) -> String {
    if !is_dir
        && let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
    {
        return format!("{stem} ({n}).{ext}");
    }
    format!("{name} ({n})")
}

/// Parses a `GET /2.0/users/me` response.
pub fn parse_user(v: &Value) -> Option<UserInfo> {
    let id = v.get("id").and_then(Value::as_str)?.to_string();
    let email = v.get("login").and_then(Value::as_str)?.trim().to_lowercase();
    let name = v.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    let total = match v.get("space_amount").and_then(Value::as_i64) {
        Some(n) if n >= 0 => Some(n as u64),
        _ => None,
    };
    let used = v.get("space_used").and_then(Value::as_u64).unwrap_or(0);
    let max_upload_size = v.get("max_upload_size").and_then(Value::as_u64).unwrap_or(0);
    Some(UserInfo { id, email, name, quota: Quota { total, used, max_upload_size } })
}

/// Parses RFC 3339 timestamps (`YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`) into Unix seconds.
pub fn parse_iso_seconds(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| text.get(r)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        rest = &after_dot[frac_len..];
    }
    let offset_secs = if rest.is_empty() || rest == "Z" || rest == "z" {
        0i64
    } else {
        let sign = if rest.starts_with('+') { 1i64 } else if rest.starts_with('-') { -1i64 } else { return None };
        let tz = &rest[1..];
        let (oh, om) = if tz.len() >= 5 && tz.as_bytes()[2] == b':' {
            (tz[0..2].parse::<i64>().ok()?, tz[3..5].parse::<i64>().ok()?)
        } else if tz.len() >= 4 {
            (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?)
        } else {
            return None;
        };
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    };
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss - offset_secs)
}

/// Formats Unix seconds as `YYYY-MM-DDTHH:MM:SSZ` (used by `fake.rs` and tests).
pub fn format_iso_seconds(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}
