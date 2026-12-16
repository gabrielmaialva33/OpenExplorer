//! Seafile REST API (v2/v2.1) for Open Explorer: connecting to a Seafile server with
//! URL + e-mail + password (and optional 2FA OTP), listing libraries (including encrypted
//! libraries unlocked in memory and read-only shared libraries), directory listing with
//! `head_commit_id`/`dir_id` sealed disk cache, Range-resumable downloads, single and chunked
//! multipart uploads, server-side copy/move/batch operations, and quota.
//!
//! Everything here blocks; the app runs it on background threads.

pub mod account;
pub mod api;
pub mod cache;
pub mod store;
pub mod transfer;
pub mod watch;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

#[cfg(test)]
mod tests;

pub use account::{Account, BATCH_MAX, Fresh, Item, Library, ListError, Quota, cached, connect, disconnect, reach, save_caches};
pub use api::{Refused, set_log};
pub use cache::set_dir as set_cache_dir;
pub use store::{Store, StoredAccount, account_id, display_name, normal_username, normalize_url};
pub use transfer::CHUNK_SIZE;
pub use watch::Polled;

/// Errors are shown to the user as they are, so they're plain sentences in the interface's
/// language (see `openexplorer_i18n`).
pub type Result<T> = std::result::Result<T, String>;

/// The error of a transfer stopped by Cancelar.
pub const CANCELLED: &str = "Cancelado.";

/// Called with the bytes moved so far; `false` stops the transfer with [`CANCELLED`].
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;
