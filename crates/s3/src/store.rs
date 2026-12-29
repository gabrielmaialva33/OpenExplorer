//! Account list storage (`s3-accounts.json`) and OS keyring credential storage.
//!
//! Secret access keys live only in the OS credential store, never in `s3-accounts.json` or logs.

use std::path::PathBuf;

use openexplorer_i18n::{t, tr};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::Result;
use crate::preset::Preset;

const SERVICE: &str = "OpenExplorer S3";

/// Non-secret account metadata kept in `s3-accounts.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAccount {
    /// Deterministic key without `/` so `s3://<id>/<bucket>/...` addresses are unambiguous.
    pub id: String,
    pub preset: Preset,
    /// Normalized endpoint URL without trailing slash.
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    /// Optional single bucket for IAM keys scoped to one bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    #[serde(default)]
    pub path_style: bool,
    /// Display name shown in the tree and CLI (`s3-<name>`). Contains no `:`, `/`, or `\`.
    pub name: String,
}

/// Full S3 credentials stored in the OS keyring under [`StoredAccount::id`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub preset: Preset,
    pub endpoint: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub path_style: bool,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("preset", &self.preset)
            .field("endpoint", &self.endpoint)
            .field("region", &self.region)
            .field("access_key", &self.access_key)
            .field("bucket", &self.bucket)
            .field("path_style", &self.path_style)
            .finish_non_exhaustive()
    }
}

/// Normalizes an S3 endpoint URL (`https://` default when bare host is provided).
pub fn normalize_endpoint(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(t!("s3.enter_the_endpoint").into());
    }
    if trimmed.contains('\\') {
        return Err(t!("s3.invalid_endpoint").into());
    }
    let with_scheme = if trimmed.contains("://") { trimmed.to_string() } else { format!("https://{trimmed}") };
    let mut parsed = Url::parse(&with_scheme).map_err(|_| t!("s3.invalid_endpoint").to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(t!("s3.invalid_endpoint").into());
    }
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err(t!("s3.invalid_endpoint").into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(t!("s3.invalid_endpoint").into());
    }
    let clean_path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&clean_path);
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Validates a credential key contains no control characters or surrounding whitespace.
pub(crate) fn check_key_text(raw: &str, err_key: &str) -> Result<String> {
    if raw.chars().any(|c| c.is_control()) {
        return Err(err_key.to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(err_key.to_string());
    }
    Ok(trimmed.to_string())
}

/// Strips `:`, `/`, and `\` from a tree/CLI display name so `s3-<name>:` stays unambiguous.
pub fn sanitize_name(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|c| if matches!(c, ':' | '/' | '\\') { '-' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

/// Deterministic account identifier distinguishing `(preset, endpoint, access_key, bucket)` with
/// no `/` characters.
pub fn account_id(preset: Preset, endpoint: &str, access_key: &str, bucket: Option<&str>) -> Result<String> {
    let norm = normalize_endpoint(endpoint)?;
    let key = check_key_text(access_key, t!("s3.enter_the_access_key"))?;
    let bucket = bucket.map(str::trim).filter(|b| !b.is_empty());
    if let Some(b) = bucket
        && !crate::api::is_valid_bucket(b)
    {
        return Err(t!("common.that_name_cant_be_used").into());
    }
    let parsed = Url::parse(&norm).map_err(|_| t!("s3.invalid_endpoint").to_string())?;
    let host_raw = parsed.host_str().unwrap_or("");
    let host: String = host_raw
        .chars()
        .filter(|c| !matches!(c, '[' | ']'))
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '-' })
        .collect();
    let host_port = match parsed.port() {
        Some(p) => format!("{host}-{p}"),
        None => host,
    };
    let scheme = if parsed.scheme() == "http" { "http-" } else { "" };
    let safe_key: String = key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    let key_part: String = safe_key.chars().take(16).collect();
    let mut hash_input = format!("{}|{norm}|{key}", preset.key());
    if let Some(b) = bucket {
        hash_input.push('|');
        hash_input.push_str(b);
    }
    let digest = crate::sigv4::sha256_hex(hash_input.as_bytes());
    let short_hash = &digest[..12];
    let bucket_part = bucket
        .map(|b| format!("-{}", b.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect::<String>()))
        .unwrap_or_default();
    Ok(format!("{}-{scheme}{host_port}-{key_part}{bucket_part}-{short_hash}", preset.key()))
}

/// Default display name guaranteed to contain no `:`, `/`, or `\`.
pub fn display_name(preset: Preset, endpoint: &str, access_key: &str, bucket: Option<&str>) -> String {
    if let Some(b) = bucket.map(str::trim).filter(|b| !b.is_empty()) {
        return sanitize_name(&format!("{} · {b}", preset.label()));
    }
    let host = Url::parse(endpoint).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    if matches!(preset, Preset::Custom | Preset::IdriveE2 | Preset::CloudflareR2) && !host.is_empty() {
        return sanitize_name(&format!("{} · {host}", preset.label()));
    }
    let short_key: String = access_key.trim().chars().take(8).collect();
    if !short_key.is_empty() {
        sanitize_name(&format!("{} · {short_key}", preset.label()))
    } else {
        sanitize_name(preset.label())
    }
}

/// Persistent list of connected S3 accounts (`s3-accounts.json`).
#[derive(Clone, Debug)]
pub struct Store {
    pub file: PathBuf,
}

impl Store {
    pub fn at(file: PathBuf) -> Store {
        Store { file }
    }

    pub fn accounts(&self) -> Vec<StoredAccount> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str(text.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    fn write(&self, list: &[StoredAccount]) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| tr!("common.couldnt_create_dir_error", dir = dir.display(), error = e))?;
        }
        let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        std::fs::write(&self.file, text).map_err(|e| tr!("s3.couldnt_save_the_list_of", error = e))
    }

    pub fn add(&self, account: StoredAccount) -> Result<()> {
        let mut list = self.accounts();
        match list.iter_mut().find(|a| a.id == account.id) {
            Some(existing) => *existing = account,
            None => list.push(account),
        }
        self.write(&list)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let mut list = self.accounts();
        list.retain(|a| a.id != id);
        self.write(&list)
    }
}

fn entry(id: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, id.trim()).map_err(|e| tr!("common.credential_store_unavailable_error", error = e))
}

pub fn credentials(id: &str) -> Result<Credentials> {
    let raw = entry(id)?.get_password().map_err(|_| t!("s3.credentials_not_stored").to_string())?;
    let mut creds: Credentials = serde_json::from_str(&raw).map_err(|_| t!("s3.credentials_not_stored").to_string())?;
    creds.endpoint = normalize_endpoint(&creds.endpoint)?;
    creds.access_key = check_key_text(&creds.access_key, t!("s3.enter_the_access_key"))?;
    creds.secret_key = check_key_text(&creds.secret_key, t!("s3.enter_the_secret_key"))?;
    Ok(creds)
}

pub fn set_credentials(id: &str, creds: &Credentials) -> Result<()> {
    let _ = check_key_text(&creds.access_key, t!("s3.enter_the_access_key"))?;
    let _ = check_key_text(&creds.secret_key, t!("s3.enter_the_secret_key"))?;
    let raw = serde_json::to_string(creds).map_err(|e| e.to_string())?;
    entry(id)?.set_password(&raw).map_err(|e| tr!("s3.couldnt_keep_the_key_in", error = e))
}

pub fn forget_credentials(id: &str) {
    if let Ok(e) = entry(id) {
        let _ = e.delete_credential();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_ids_isolate_endpoints_keys_and_buckets_without_slashes() {
        let a = account_id(Preset::Aws, "https://s3.us-east-1.amazonaws.com", "AKIA1", None).unwrap();
        let b = account_id(Preset::Aws, "https://s3.us-east-1.amazonaws.com", "AKIA2", None).unwrap();
        let c = account_id(Preset::Aws, "https://s3.us-east-1.amazonaws.com", "AKIA1", Some("photos")).unwrap();
        let d = account_id(Preset::Custom, "http://127.0.0.1:9000/s3/", "AKIA1", None).unwrap();
        let ipv6 = account_id(Preset::Custom, "http://[::1]:9000", "AKIA1", None).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        for id in [&a, &b, &c, &d, &ipv6] {
            assert!(!id.contains('/') && !id.contains(':') && !id.contains('[') && !id.contains(']'), "{id}");
        }
        assert!(account_id(Preset::Aws, "https://s3.us-east-1.amazonaws.com", "AKIA1", Some("bad/bucket")).is_err());
        let dn = display_name(Preset::Custom, "https://host:9000/a/b", "k", None);
        assert!(!dn.contains(':') && !dn.contains('/') && !dn.contains('\\'), "{dn}");
    }

    #[test]
    fn debug_redacts_secret_key() {
        let c = Credentials {
            preset: Preset::Aws,
            endpoint: "https://s3.us-east-1.amazonaws.com".into(),
            region: "us-east-1".into(),
            access_key: "AKIA1".into(),
            secret_key: "TOP-SECRET-VALUE".into(),
            bucket: None,
            path_style: false,
        };
        let shown = format!("{c:?}");
        assert!(!shown.contains("TOP-SECRET-VALUE"), "{shown}");
    }
}
