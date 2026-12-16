//! The Seafile accounts connected: their ids, server URLs, usernames and display names in
//! `seafile-accounts.json` (a file of their own, so an older Open Explorer reading
//! `servers.json` never meets an entry it doesn't know), and their API tokens in the OS
//! credential store, never on disk in the clear.

use std::path::PathBuf;

use openexplorer_i18n::{t, tr};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::Result;

const SERVICE: &str = "OpenExplorer Seafile";

/// Metadata kept in `seafile-accounts.json` (no secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAccount {
    /// Deterministic key distinguishing `(url, username)`, without `/` so `seafile://<id>/...`
    /// addresses stay unambiguous.
    pub id: String,
    /// Normalized server base URL (`https://cloud.seafile.com`, no trailing `/`).
    pub url: String,
    pub username: String,
    /// What the tree and hub show.
    pub name: String,
}

/// Secrets kept in the OS credential store under [`StoredAccount::id`].
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub url: String,
    pub username: String,
    pub token: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials").field("url", &self.url).field("username", &self.username).finish_non_exhaustive()
    }
}

/// Normalizes a Seafile username/e-mail.
pub fn normal_username(username: &str) -> String {
    username.trim().to_lowercase()
}

/// Normalizes a Seafile server URL:
/// - accepts `https://` and `http://`
/// - defaults a bare host (`cloud.seafile.com` or `localhost:8000`) to `https://`
/// - lowercases host, strips default port and trailing `/`, rejects embedded credentials/query/fragment.
pub fn normalize_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(t!("seafile.enter_the_server_address").into());
    }
    let with_scheme = if trimmed.contains("://") { trimmed.to_string() } else { format!("https://{trimmed}") };
    let mut parsed = Url::parse(&with_scheme).map_err(|_| t!("seafile.invalid_server_address").to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(t!("seafile.invalid_server_address").into());
    }
    if parsed.host_str().is_none_or(|h| h.is_empty()) {
        return Err(t!("seafile.invalid_server_address").into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(t!("seafile.invalid_server_address").into());
    }
    let clean_path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(&clean_path);
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

/// Builds a deterministic account id from `(url, username)` so the same e-mail on two different
/// Seafile servers gets distinct ids, and the id never contains `/`.
pub fn account_id(url: &str, username: &str) -> Result<String> {
    let norm = normalize_url(url)?;
    let user = normal_username(username);
    if user.is_empty() {
        return Err(t!("seafile.bad_credentials").into());
    }
    let parsed = Url::parse(&norm).map_err(|_| t!("seafile.invalid_server_address").to_string())?;
    let host = parsed.host_str().unwrap_or("");
    let host_port = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    };
    let scheme_prefix = if parsed.scheme() == "http" { "http:" } else { "" };
    let path_suffix = match parsed.path().trim_end_matches('/') {
        "" => String::new(),
        p => p.replace('/', "%2F"),
    };
    let safe_user = user.replace('/', "%2F");
    Ok(format!("{safe_user}@{scheme_prefix}{host_port}{path_suffix}"))
}

/// Default display name for an account (`username · host`).
pub fn display_name(url: &str, username: &str) -> String {
    let user = username.trim();
    let host = Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    if host.is_empty() {
        user.to_string()
    } else if user.is_empty() {
        host
    } else {
        format!("{user} ({host})")
    }
}

/// Checks that an API token has no control characters (`\r`, `\n`, NUL, etc.) and consists only
/// of printable ASCII graphic bytes so it is always safe in HTTP headers.
pub(crate) fn check_token(token: &str) -> Result<String> {
    if token.chars().any(|c| c.is_control()) {
        return Err(t!("seafile.unexpected_answer").into());
    }
    let trimmed = token.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(t!("seafile.unexpected_answer").into());
    }
    Ok(trimmed.to_string())
}

/// Where the list is kept: the app's config folder, a temporary one in tests.
#[derive(Clone, Debug)]
pub struct Store {
    pub file: PathBuf,
}

impl Store {
    pub fn at(file: PathBuf) -> Store {
        Store { file }
    }

    pub fn accounts(&self) -> Vec<StoredAccount> {
        std::fs::read_to_string(&self.file).ok().and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()).unwrap_or_default()
    }

    fn write(&self, list: &[StoredAccount]) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| tr!("common.couldnt_create_dir_error", dir = dir.display(), error = e))?;
        }
        let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        std::fs::write(&self.file, text).map_err(|e| tr!("seafile.couldnt_save_the_list_of", error = e))
    }

    /// Adds an account (once per `id`), or updates its metadata.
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

/// The stored credentials (URL, username and token) kept for `id`.
pub fn credentials(id: &str) -> Result<Credentials> {
    let raw = entry(id)?.get_password().map_err(|_| t!("seafile.session_not_stored").to_string())?;
    let mut creds: Credentials = serde_json::from_str(&raw).map_err(|_| t!("seafile.session_not_stored").to_string())?;
    creds.url = normalize_url(&creds.url)?;
    creds.token = check_token(&creds.token)?;
    Ok(creds)
}

pub fn set_credentials(id: &str, creds: &Credentials) -> Result<()> {
    let _ = check_token(&creds.token)?;
    let raw = serde_json::to_string(creds).map_err(|e| e.to_string())?;
    entry(id)?.set_password(&raw).map_err(|e| tr!("seafile.couldnt_keep_the_token_in", error = e))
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
    fn urls_normalize_and_same_email_on_two_servers_has_distinct_ids() {
        assert_eq!(normalize_url("cloud.seafile.com").unwrap(), "https://cloud.seafile.com");
        assert_eq!(normalize_url("https://Cloud.Seafile.com:443/").unwrap(), "https://cloud.seafile.com");
        assert_eq!(normalize_url("http://localhost:8000/seafile/").unwrap(), "http://localhost:8000/seafile");
        assert!(normalize_url("").is_err());
        assert!(normalize_url("ftp://cloud.seafile.com").is_err());
        assert!(normalize_url("https://user:pass@cloud.seafile.com").is_err());

        let a = account_id("https://cloud.seafile.com", "Ana@Exemplo.com").unwrap();
        let b = account_id("https://seafile.empresa.com", "ana@exemplo.com").unwrap();
        let c = account_id("http://localhost:8000/sub", "ana@exemplo.com").unwrap();
        assert_ne!(a, b);
        assert_ne!(a, c);
        let d = account_id("https://cloud.seafile.com", "domain/ana").unwrap();
        assert!(!a.contains('/') && !b.contains('/') && !c.contains('/') && !d.contains('/'));
        assert_eq!(a, account_id("cloud.seafile.com/", " ana@exemplo.com ").unwrap());
    }

    #[test]
    fn tokens_with_control_chars_are_rejected() {
        assert!(check_token("0123456789abcdef").is_ok());
        assert!(check_token("").is_err());
        assert!(check_token("abc\r\n").is_err());
        assert!(check_token("abc\r\nX-Injected: 1").is_err());
        assert!(check_token("abc\0def").is_err());
        assert!(check_token("abc def").is_err());
        assert!(check_token("abcé").is_err());
    }

    #[test]
    fn the_list_keeps_each_account_once() {
        let dir = std::env::temp_dir().join(format!("oe-seafile-store-{}", std::process::id()));
        let store = Store::at(dir.join("seafile-accounts.json"));
        assert!(store.accounts().is_empty());
        let id1 = account_id("https://a.example.com", "ana@ex.com").unwrap();
        let id2 = account_id("https://b.example.com", "ana@ex.com").unwrap();
        store.add(StoredAccount { id: id1.clone(), url: "https://a.example.com".into(), username: "ana@ex.com".into(), name: "Ana A".into() }).unwrap();
        store.add(StoredAccount { id: id1.clone(), url: "https://a.example.com".into(), username: "ana@ex.com".into(), name: "Ana A2".into() }).unwrap();
        store.add(StoredAccount { id: id2.clone(), url: "https://b.example.com".into(), username: "ana@ex.com".into(), name: "Ana B".into() }).unwrap();
        assert_eq!(store.accounts().into_iter().map(|a| a.name).collect::<Vec<_>>(), ["Ana A2", "Ana B"]);
        store.remove(&id1).unwrap();
        assert_eq!(store.accounts().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
