//! S3-compatible object storage client for Open Explorer.
//!
//! Supports Amazon S3, Wasabi, iDrive e2, Cloudflare R2, Alibaba Cloud OSS, Flexible Engine, and
//! custom S3-compatible endpoints over blocking `ureq` with AWS Signature Version 4 signing,
//! paginated delimiter listings, server-side copy (`CopyObject` + parallel `UploadPartCopy`),
//! single-request and parallel multipart uploads, resumable and segmented `Range` downloads,
//! `read_range` streaming, `Retry-After` backoff on 429/503, and immediate cancellation.

pub mod account;
pub mod api;
pub mod cache;
pub mod download;
pub mod preset;
pub mod sigv4;
pub mod store;
pub mod upload;
pub mod watch;
pub mod xml;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

#[cfg(test)]
mod tests;

pub use account::{Account, Bucket, Fresh, Item, cached, connect, disconnect, reach, save_caches};
pub use api::set_log;
pub use cache::set_dir as set_cache_dir;
pub use preset::Preset;
pub use store::{Credentials, Store, StoredAccount, account_id, display_name, normalize_endpoint};
pub use watch::Polled;

/// Errors are plain localized sentences shown directly to the user.
pub type Result<T> = std::result::Result<T, String>;

/// Error returned when a transfer is cancelled via its progress callback.
pub const CANCELLED: &str = "Cancelado.";

/// Progress callback reporting cumulative bytes transferred; returning `false` cancels.
pub type Progress<'a> = &'a mut dyn FnMut(u64) -> bool;
