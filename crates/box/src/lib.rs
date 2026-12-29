//! Box cloud storage for Open Explorer (Box API v2.0): OAuth 2.0 login with a loopback
//! redirect, single-use refresh token rotation stored in the OS credential store, paginated
//! folder listings, storage quota, folder creation, rename/move, server-side copy, trash /
//! restore / permanent delete, direct multipart uploads (< 50 MB) and concurrent chunked upload
//! sessions (>= 50 MB), resumable Range downloads (`read_range` for media preview), shared
//! links, events polling, sealed disk cache, and retry/backoff honoring `Retry-After`.
//!
//! Everything here blocks; the app runs it on background threads.

pub mod account;
pub mod api;
pub mod cache;
pub mod meta;
pub mod oauth;
pub mod store;
pub mod transfer;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use openexplorer_i18n::{t, tr};
use serde::{Deserialize, Serialize};

pub use account::{Account, Area, Changes, cached, connect, disconnect, reach, save_caches, woke};
pub use api::set_log;
pub use cache::set_dir as set_cache_dir;
pub use meta::{Entry, Quota, TrashItem, UserInfo};
pub use oauth::PendingLogin;
pub use store::{Store, StoredAccount};

/// Errors are shown to the user as they are, so they're plain sentences in the interface's
/// language (see `openexplorer_i18n`).
pub type Result<T> = std::result::Result<T, String>;

/// The error of a transfer stopped by Cancelar.
pub const CANCELLED: &str = "Cancelado.";

/// The loopback port the login listens on unless the client config specifies another.
/// Register `http://localhost:53721` in the Box Developer Console.
pub const DEFAULT_PORT: u16 = 53721;

fn default_port() -> u16 {
    DEFAULT_PORT
}

/// The Box OAuth 2.0 app credentials: saved in `box-client.json`, passed via environment
/// variables (`OPENEXPLORER_BOX_CLIENT_ID` / `OPENEXPLORER_BOX_CLIENT_SECRET`), or baked in at
/// build time.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientConfig {
    pub client_id: String,
    pub client_secret: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("port", &self.port)
            .finish()
    }
}

impl ClientConfig {
    /// Reads [`client_file`] when saved, else `OPENEXPLORER_BOX_CLIENT_ID` +
    /// `OPENEXPLORER_BOX_CLIENT_SECRET` (and optional `OPENEXPLORER_BOX_PORT`), else
    /// [`Self::built_in`].
    pub fn load() -> Result<ClientConfig> {
        let path = client_file();
        if let Ok(text) = std::fs::read_to_string(&path) {
            return ClientConfig::parse(&text).map_err(|e| format!("{}: {e}", path.display()));
        }
        let env = |k| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        match (env("OPENEXPLORER_BOX_CLIENT_ID"), env("OPENEXPLORER_BOX_CLIENT_SECRET")) {
            (Some(client_id), Some(client_secret)) => {
                let port = match env("OPENEXPLORER_BOX_PORT") {
                    Some(p) => p.parse().map_err(|_| tr!("box.invalid_port_env", port = p))?,
                    None => DEFAULT_PORT,
                };
                let cfg = ClientConfig { client_id, client_secret, port };
                cfg.check()?;
                return Ok(cfg);
            }
            (Some(_), None) => return Err(t!("box.env_client_id_without_secret").into()),
            (None, Some(_)) => return Err(t!("box.env_client_secret_without_id").into()),
            (None, None) => {}
        }
        Self::built_in().ok_or_else(|| tr!("box.credentials_not_found", path = path.display()))
    }

    /// Returns the client matching `client_id` if the account signed in with a built-in app
    /// while a custom client is now configured, else [`Self::load`].
    pub fn for_account(client_id: &str) -> Result<ClientConfig> {
        let loaded = Self::load();
        if client_id.is_empty() || loaded.as_ref().is_ok_and(|c| c.client_id == client_id) {
            return loaded;
        }
        if let Some(b) = Self::built_in()
            && b.client_id == client_id
        {
            return Ok(b);
        }
        loaded
    }

    /// OAuth credentials baked into the binary at build time when both
    /// `OPENEXPLORER_BOX_CLIENT_ID` and `OPENEXPLORER_BOX_CLIENT_SECRET` are set.
    pub fn built_in() -> Option<ClientConfig> {
        let client_id = option_env!("OPENEXPLORER_BOX_CLIENT_ID").map(str::trim).filter(|v| !v.is_empty())?;
        let client_secret = option_env!("OPENEXPLORER_BOX_CLIENT_SECRET").map(str::trim).filter(|v| !v.is_empty())?;
        Some(ClientConfig { client_id: client_id.into(), client_secret: client_secret.into(), port: DEFAULT_PORT })
    }

    /// Parses `{"client_id": "…", "client_secret": "…", "port": 53721}` (`port` optional).
    pub fn parse(text: &str) -> Result<ClientConfig> {
        let text = text.trim_start_matches('\u{feff}');
        let mut c: ClientConfig = serde_json::from_str(text).map_err(|e| tr!("common.is_not_valid_json_error", error = e))?;
        c.client_id = c.client_id.trim().to_string();
        c.client_secret = c.client_secret.trim().to_string();
        c.check()?;
        Ok(c)
    }

    fn check(&self) -> Result<()> {
        if self.client_id.is_empty() || self.client_secret.is_empty() {
            return Err(t!("box.client_id_and_secret_required").into());
        }
        if self.client_id.chars().any(char::is_whitespace) || self.client_secret.chars().any(char::is_whitespace) {
            return Err(t!("box.client_id_and_secret_no_spaces").into());
        }
        if self.port == 0 {
            return Err(t!("box.port_cant_be_zero").into());
        }
        Ok(())
    }

    /// Saves the OAuth client credentials to [`client_file`] (owner-only on Unix).
    pub fn save(&self) -> Result<()> {
        use std::io::Write;
        self.check()?;
        let dir = config_dir();
        std::fs::create_dir_all(&dir).map_err(|e| tr!("common.couldnt_create_dir_error", dir = dir.display(), error = e))?;
        let path = client_file();
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&path).map_err(|e| tr!("box.couldnt_save_client_file", path = path.display(), error = e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(text.as_bytes()).map_err(|e| tr!("box.couldnt_save_client_file", path = path.display(), error = e))
    }

    /// Redirect URI registered in the Box Developer Console: `http://localhost:<port>`.
    pub fn redirect(&self) -> String {
        format!("http://localhost:{}", self.port)
    }
}

/// `%APPDATA%\OpenExplorer` (or `~/.config/OpenExplorer` elsewhere).
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("OpenExplorer")
}

/// `box-client.json` in [`config_dir`].
pub fn client_file() -> PathBuf {
    config_dir().join("box-client.json")
}
