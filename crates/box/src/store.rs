//! Connected Box accounts: metadata in `box-accounts.json` (separate from `servers.json`),
//! refresh tokens in the OS credential store (never on disk).

use std::path::PathBuf;

use openexplorer_i18n::{t, tr};
use serde::{Deserialize, Serialize};

use crate::Result;

const SERVICE: &str = "OpenExplorer Box";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAccount {
    pub email: String,
    #[serde(default)]
    pub name: String,
    /// Box's numeric user id.
    #[serde(default)]
    pub user_id: String,
    /// The OAuth client id that issued this account's refresh token.
    #[serde(default)]
    pub client_id: String,
}

/// Normalizes an account e-mail (trimmed, lowercase).
pub fn normal_email(email: &str) -> String {
    email.trim().to_lowercase()
}

/// Account list stored in `box-accounts.json`.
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
            .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
            .unwrap_or_default()
    }

    fn write(&self, list: &[StoredAccount]) -> Result<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| tr!("common.couldnt_create_dir_error", dir = dir.display(), error = e))?;
        }
        let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        std::fs::write(&self.file, text).map_err(|e| tr!("box.couldnt_save_accounts", error = e))
    }

    /// Adds `account`, or updates the entry matching its normalized e-mail.
    pub fn add(&self, mut account: StoredAccount) -> Result<()> {
        account.email = normal_email(&account.email);
        let mut list = self.accounts();
        match list.iter_mut().find(|a| a.email == account.email) {
            Some(a) => *a = account,
            None => list.push(account),
        }
        self.write(&list)
    }

    pub fn remove(&self, email: &str) -> Result<()> {
        let email = normal_email(email);
        let mut list = self.accounts();
        list.retain(|a| a.email != email);
        self.write(&list)
    }
}

fn entry(email: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, &normal_email(email)).map_err(|e| tr!("common.credential_store_unavailable_error", error = e))
}

/// The refresh token kept for `email` in the OS credential store.
pub fn refresh_token(email: &str) -> Result<String> {
    entry(email)?.get_password().map_err(|_| t!("box.account_access_missing").to_string())
}

pub fn set_refresh_token(email: &str, token: &str) -> Result<()> {
    entry(email)?.set_password(token).map_err(|e| tr!("common.couldnt_keep_the_access_in", error = e))
}

pub fn forget_refresh_token(email: &str) {
    if let Ok(e) = entry(email) {
        let _ = e.delete_credential();
    }
}

fn cache_entry(email: &str) -> Result<keyring::Entry> {
    let key = format!("{}::cache", normal_email(email));
    keyring::Entry::new(SERVICE, &key).map_err(|e| tr!("common.credential_store_unavailable_error", error = e))
}

/// Persistent random cache key stored separately from the rotating OAuth refresh token,
/// so the sealed disk listing cache survives hourly token rotations.
pub fn ensure_cache_key(email: &str) -> Option<String> {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let e = cache_entry(email).ok()?;
    if let Ok(existing) = e.get_password()
        && !existing.is_empty()
    {
        return Some(existing);
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).ok()?;
    let generated = URL_SAFE_NO_PAD.encode(raw);
    e.set_password(&generated).ok()?;
    Some(generated)
}

pub fn forget_cache_key(email: &str) {
    if let Ok(e) = cache_entry(email) {
        let _ = e.delete_credential();
    }
}
