//! Real photo and video thumbnails for local files in grid views.
//!
//! Off-UI-thread decoding uses Rune's [`ImageCache::file_scaled_with_limits`] (which downsamples in
//! sensor coordinates, converts ICC profiles to sRGB, and applies EXIF orientation) and Rune's
//! [`Thumbnails`] 4-worker video thumbnail pool. Only local files (`Location::Local` /
//! `Location::Found`) are decoded; cloud, server, directory, oversized (`> 128 MiB`), and failed
//! entries fall back to their OS/type icon without stalling headless renders.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use rune::{Image, ImageCache, ImageError, ImageId, ImageLimits, Pixels, Thumbnail, ThumbnailPrecision, Thumbnails, Waker};
use sha2::{Digest, Sha256};

use crate::layout::MAX_PANES;
use crate::model::{Entry, Location, Pane};

/// Maximum local image file size (`128 MiB`) decoded into a grid thumbnail.
pub const MAX_THUMB_IMAGE_BYTES: u64 = 128 << 20;

/// Maximum number of decoded or failed thumbnail entries retained in the LRU cache.
pub const MAX_CACHED: usize = 512;

/// Maximum number of in-flight image thumbnail decodes at once.
pub const MAX_PENDING_IMAGES: usize = 48;

/// Maximum number of in-flight video thumbnail decodes at once.
pub const MAX_PENDING_VIDEOS: usize = 16;

/// Maximum encoded payload size (`8 MiB`) accepted for remote/cloud thumbnails.
pub const MAX_REMOTE_THUMB_BYTES: u64 = 8 << 20;

/// Maximum number of in-flight remote/cloud thumbnail fetches at once (uses Rune's separate
/// `FETCHING` pool so slow remote networks never block local `DECODING`).
pub const MAX_PENDING_REMOTE: usize = 16;

const LOOKAHEAD_BEFORE_ROWS: usize = 2;
const LOOKAHEAD_AFTER_ROWS: usize = 4;

/// Whether a local file's thumbnail comes from Rune's image decoder or video thumbnail pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThumbKind {
    Image,
    Video,
}

/// Session-level codec unavailability flags learned from Rune image decode failures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MissingCodecs {
    pub heif: bool,
    pub avif: bool,
}

impl MissingCodecs {
    /// Merges newly discovered missing codecs into `self`.
    pub fn merge(&mut self, other: Self) {
        self.heif |= other.heif;
        self.avif |= other.avif;
    }
}

/// Whether `ext` (lowercased) is a HEIF/HEIC container needing system `libheif`.
pub fn is_heif_ext(ext: &str) -> bool {
    matches!(ext, "heic" | "heif")
}

/// Whether `ext` (lowercased) is an AVIF container needing a runtime AV1 codec off Apple OSes.
pub fn is_avif_ext(ext: &str) -> bool {
    ext == "avif"
}

/// Whether `ext` (lowercased) matches the image formats decoded by `preview::decodes`.
pub fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "bmp"
            | "heic"
            | "heif"
            | "ico"
            | "svg"
            | "tif"
            | "tiff"
            | "avif"
            | "jxl"
            | "exr"
    )
}

/// Whether `ext` (lowercased) is a video container supported by Rune's thumbnail extractor on this OS.
pub fn is_video_ext(ext: &str) -> bool {
    #[cfg(windows)]
    {
        matches!(ext, "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "wmv" | "mpg" | "mpeg" | "m2ts")
    }
    #[cfg(target_os = "macos")]
    {
        matches!(ext, "mp4" | "m4v" | "mov")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = ext;
        false
    }
}

/// Classifies `e` as a thumbnail candidate, enforcing directory, `missing` codec, and `128 MiB` image limits.
pub fn classify(e: &Entry, missing: MissingCodecs) -> Option<ThumbKind> {
    if e.is_dir {
        return None;
    }
    let mut buf = [0u8; 8];
    let ext = e.ext_ascii_lower(&mut buf)?;
    if is_image_ext(ext) {
        if (missing.heif && is_heif_ext(ext)) || (missing.avif && is_avif_ext(ext)) {
            return None;
        }
        if e.size.is_some_and(|n| n > MAX_THUMB_IMAGE_BYTES) {
            return None;
        }
        Some(ThumbKind::Image)
    } else if is_video_ext(ext) {
        Some(ThumbKind::Video)
    } else {
        None
    }
}

/// Returns `(local_path, kind)` only when `e` is a local file (`Location::Local` or `Location::Found`)
/// eligible for content thumbnail decoding.
pub fn local_thumb_target(loc: &Location, e: &Entry, missing: MissingCodecs) -> Option<(PathBuf, ThumbKind)> {
    let kind = classify(e, missing)?;
    let path = loc.local_path(e)?;
    Some((path, kind))
}

/// Physical pixel size for a thumbnail tile given logical `base_px` and monitor `scale`.
pub fn scaled_px(base_px: u32, scale: f32) -> u32 {
    if !scale.is_finite() || scale <= 0.0 {
        return base_px.clamp(1, 8192);
    }
    ((base_px as f32) * scale).ceil().clamp(1.0, 8192.0) as u32
}

/// Cache key identifying a specific file version and physical pixel size.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: PathBuf,
    pub len: u64,
    pub modified_secs: Option<u64>,
    pub scaled_px: u32,
}

/// Builds a [`ThumbKey`] for entry `e` at local `path` and physical `scaled_px`.
pub fn key_for(e: &Entry, path: PathBuf, scaled_px: u32) -> ThumbKey {
    let modified_secs = e
        .modified
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    ThumbKey {
        path,
        len: e.size.unwrap_or(0),
        modified_secs,
        scaled_px: scaled_px.max(1),
    }
}

/// Generation tag identifying a pane's current folder visit and physical thumbnail size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThumbGen {
    pub pane: usize,
    pub moves: u64,
    pub scaled_px: u32,
}

/// Viewport and lookahead demand recorded for one pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneDemand {
    pub generation: ThumbGen,
    pub cols: usize,
    pub entry_count: usize,
    pub visible_rows: Option<Range<usize>>,
    /// When `true`, `visible_rows` holds item indices from `El::virtual_grid`'s `on_visible_rows`.
    pub visible_is_items: bool,
    /// Entry indices in priority order: visible viewport items first, then lookahead rows.
    pub needed_indices: Vec<usize>,
    /// Number of leading items in `needed_indices` that belong to the visible viewport.
    pub visible_count: usize,
}

/// Expands `visible_rows` by lookahead (`start.saturating_sub(2) .. end + 4` rows * `cols`),
/// returning `(prioritized_indices, visible_count)` with visible entries ordered first.
pub fn expand_visible_indices(
    visible_rows: Range<usize>,
    cols: usize,
    entry_count: usize,
) -> (Vec<usize>, usize) {
    if entry_count == 0 || visible_rows.is_empty() {
        return (Vec::new(), 0);
    }
    let cols = cols.max(1);
    let vis_start = visible_rows.start.saturating_mul(cols).min(entry_count);
    let vis_end = visible_rows.end.saturating_mul(cols).min(entry_count);
    let exp_start = visible_rows
        .start
        .saturating_sub(LOOKAHEAD_BEFORE_ROWS)
        .saturating_mul(cols)
        .min(entry_count);
    let exp_end = visible_rows
        .end
        .saturating_add(LOOKAHEAD_AFTER_ROWS)
        .saturating_mul(cols)
        .min(entry_count);

    let mut indices = Vec::with_capacity(exp_end.saturating_sub(exp_start));
    indices.extend(vis_start..vis_end);
    let visible_count = indices.len();
    indices.extend(vis_end..exp_end);
    indices.extend(exp_start..vis_start);
    (indices, visible_count)
}

/// Expands `visible_items` (item indices emitted by `El::virtual_grid`'s `on_visible_rows`) by
/// lookahead (`LOOKAHEAD_BEFORE_ROWS * cols` before .. `LOOKAHEAD_AFTER_ROWS * cols` after),
/// without multiplying `visible_items` by `cols` a second time.
pub fn expand_visible_item_indices(
    visible_items: Range<usize>,
    cols: usize,
    entry_count: usize,
) -> (Vec<usize>, usize) {
    if entry_count == 0 || visible_items.is_empty() {
        return (Vec::new(), 0);
    }
    let cols = cols.max(1);
    let vis_start = visible_items.start.min(entry_count);
    let vis_end = visible_items.end.min(entry_count);
    if vis_start >= vis_end {
        return (Vec::new(), 0);
    }
    let exp_start = vis_start.saturating_sub(LOOKAHEAD_BEFORE_ROWS.saturating_mul(cols));
    let exp_end = vis_end
        .saturating_add(LOOKAHEAD_AFTER_ROWS.saturating_mul(cols))
        .min(entry_count);

    let mut indices = Vec::with_capacity(exp_end.saturating_sub(exp_start));
    indices.extend(vis_start..vis_end);
    let visible_count = indices.len();
    indices.extend(vis_end..exp_end);
    indices.extend(exp_start..vis_start);
    (indices, visible_count)
}

/// Interior-mutable per-pane viewport demand updated from `ui::view` (`&State`) and `on_visible_rows`.
#[derive(Default)]
pub struct ThumbDemand {
    slots: [RefCell<Option<PaneDemand>>; MAX_PANES],
    seq: Cell<u64>,
}

impl ThumbDemand {
    fn bump(&self) {
        self.seq.set(self.seq.get().wrapping_add(1));
    }

    /// Monotonic counter incremented whenever any pane's demand changes.
    pub fn seq(&self) -> u64 {
        self.seq.get()
    }

    /// Clears thumbnail demand for `pane` (when switched to a non-thumbnail view or hidden).
    pub fn clear_pane(&self, pane: usize) {
        let Some(slot) = self.slots.get(pane) else { return };
        if slot.borrow().is_some() {
            *slot.borrow_mut() = None;
            self.bump();
        }
    }

    /// Clears demand for panes at or above `active_count`.
    pub fn clear_inactive_panes(&self, active_count: usize) {
        for pane in active_count..MAX_PANES {
            self.clear_pane(pane);
        }
    }

    /// Records layout metadata from `ui::view(&State)` for a pane currently showing thumbnails.
    pub fn set_pane_view(
        &self,
        pane: usize,
        moves: u64,
        scaled_px: u32,
        cols: usize,
        entry_count: usize,
    ) {
        let Some(slot) = self.slots.get(pane) else { return };
        let cols = cols.max(1);
        let generation = ThumbGen { pane, moves, scaled_px: scaled_px.max(1) };
        let mut guard = slot.borrow_mut();
        match guard.as_mut() {
            Some(existing) if existing.generation == generation => {
                if existing.cols != cols || existing.entry_count != entry_count {
                    existing.cols = cols;
                    existing.entry_count = entry_count;
                    if let Some(rows) = existing.visible_rows.clone() {
                        let (indices, vis_count) = if existing.visible_is_items {
                            expand_visible_item_indices(rows, cols, entry_count)
                        } else {
                            expand_visible_indices(rows, cols, entry_count)
                        };
                        existing.needed_indices = indices;
                        existing.visible_count = vis_count;
                    }
                    self.bump();
                }
            }
            _ => {
                *guard = Some(PaneDemand {
                    generation,
                    cols,
                    entry_count,
                    visible_rows: None,
                    visible_is_items: false,
                    needed_indices: Vec::new(),
                    visible_count: 0,
                });
                self.bump();
            }
        }
    }

    /// Updates the visible virtual row range from `on_visible_rows` and expands lookahead indices.
    #[cfg(test)]
    pub fn set_visible_rows(
        &self,
        pane: usize,
        moves: u64,
        scaled_px: u32,
        cols: usize,
        entry_count: usize,
        visible_rows: Range<usize>,
    ) {
        let Some(slot) = self.slots.get(pane) else { return };
        let cols = cols.max(1);
        let generation = ThumbGen { pane, moves, scaled_px: scaled_px.max(1) };
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref()
            && existing.generation == generation
            && existing.cols == cols
            && existing.entry_count == entry_count
            && !existing.visible_is_items
            && existing.visible_rows.as_ref() == Some(&visible_rows)
        {
            return;
        }
        let (needed_indices, visible_count) =
            expand_visible_indices(visible_rows.clone(), cols, entry_count);
        *guard = Some(PaneDemand {
            generation,
            cols,
            entry_count,
            visible_rows: Some(visible_rows),
            visible_is_items: false,
            needed_indices,
            visible_count,
        });
        self.bump();
    }

    /// Updates the visible item range from `El::virtual_grid`'s `on_visible_rows` (which emits
    /// item indices `0..count`, not row indices) and expands lookahead without multiplying by `cols`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn set_visible_items(
        &self,
        pane: usize,
        moves: u64,
        scaled_px: u32,
        cols: usize,
        entry_count: usize,
        visible_items: Range<usize>,
    ) {
        let Some(slot) = self.slots.get(pane) else { return };
        let cols = cols.max(1);
        let generation = ThumbGen { pane, moves, scaled_px: scaled_px.max(1) };
        let mut guard = slot.borrow_mut();
        if let Some(existing) = guard.as_ref()
            && existing.generation == generation
            && existing.cols == cols
            && existing.entry_count == entry_count
            && existing.visible_is_items
            && existing.visible_rows.as_ref() == Some(&visible_items)
        {
            return;
        }
        let (needed_indices, visible_count) =
            expand_visible_item_indices(visible_items.clone(), cols, entry_count);
        *guard = Some(PaneDemand {
            generation,
            cols,
            entry_count,
            visible_rows: Some(visible_items),
            visible_is_items: true,
            needed_indices,
            visible_count,
        });
        self.bump();
    }

    /// Returns a cloned snapshot of `pane`'s current demand, if any.
    pub fn snapshot(&self, pane: usize) -> Option<PaneDemand> {
        self.slots.get(pane)?.borrow().clone()
    }
}

/// Decoded thumbnail artwork ready for rendering.
#[derive(Clone, Debug)]
pub struct ThumbArt {
    pub pixels: Pixels,
    pub kind: ThumbKind,
}

/// Result of querying [`ThumbStore::lookup`] for a [`ThumbKey`].
#[derive(Clone, Debug)]
pub enum ThumbLookup<'a> {
    Ready(&'a ThumbArt),
    Pending,
    Unavailable,
}

enum CacheEntry {
    Ready(ThumbArt),
    Failed,
}

struct ThumbLru {
    cap: usize,
    clock: u64,
    map: HashMap<ThumbKey, (u64, CacheEntry)>,
    order: VecDeque<(ThumbKey, u64)>,
}

impl Default for ThumbLru {
    fn default() -> Self {
        Self::new(MAX_CACHED)
    }
}

impl ThumbLru {
    fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            clock: 0,
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn contains(&self, key: &ThumbKey) -> bool {
        self.map.contains_key(key)
    }

    fn get(&self, key: &ThumbKey) -> Option<&CacheEntry> {
        self.map.get(key).map(|(_, entry)| entry)
    }

    fn next_stamp(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    fn touch(&mut self, key: &ThumbKey) {
        if !self.map.contains_key(key) {
            return;
        }
        let stamp = self.next_stamp();
        if let Some((cur, _)) = self.map.get_mut(key) {
            *cur = stamp;
        }
        self.order.push_back((key.clone(), stamp));
        self.compact_order();
    }

    fn insert_raw(&mut self, key: ThumbKey, entry: CacheEntry) {
        let stamp = self.next_stamp();
        self.map.insert(key.clone(), (stamp, entry));
        self.order.push_back((key, stamp));
    }

    #[cfg(test)]
    fn insert(&mut self, key: ThumbKey, entry: CacheEntry) {
        self.insert_raw(key, entry);
        let empty: [Vec<ThumbKey>; MAX_PANES] = std::array::from_fn(|_| Vec::new());
        self.evict_excess_except(&empty);
    }

    fn evict_excess_except(&mut self, keep_panes: &[Vec<ThumbKey>; MAX_PANES]) {
        if self.map.len() <= self.cap {
            self.compact_order();
            return;
        }
        let keep_set: HashSet<&ThumbKey> = keep_panes.iter().flat_map(|v| v.iter()).collect();
        let mut checks = self.order.len();
        while self.map.len() > self.cap && checks > 0 {
            let Some((old_key, old_stamp)) = self.order.pop_front() else { break };
            checks -= 1;
            if !self.map.get(&old_key).is_some_and(|(cur, _)| *cur == old_stamp) {
                continue;
            }
            if keep_set.contains(&old_key) {
                self.order.push_back((old_key, old_stamp));
            } else {
                self.map.remove(&old_key);
            }
        }
        self.compact_order();
    }

    fn compact_order(&mut self) {
        if self.order.len() <= self.map.len().saturating_mul(2).saturating_add(64) {
            return;
        }
        self.order.retain(|(k, s)| self.map.get(k).is_some_and(|(cur, _)| *cur == *s));
    }

    fn trim(&mut self, keep: &[ThumbKey]) {
        let keep_set: HashSet<&ThumbKey> = keep.iter().collect();
        self.map.retain(|k, _| keep_set.contains(k));
        self.order.retain(|(k, s)| self.map.get(k).is_some_and(|(cur, _)| *cur == *s));
    }
}

struct PendingThumb {
    generation: ThumbGen,
    kind: PendingKind,
}

enum PendingKind {
    Image(Image),
    Video {
        /// Dropping `Thumbnails` cancels any unstarted frame decode in Rune's video pool.
        _strip: Thumbnails,
        frame: Thumbnail,
    },
}

#[derive(Clone)]
struct DemandedTarget {
    generation: ThumbGen,
    key: ThumbKey,
    kind: ThumbKind,
}

/// Cache key identifying a remote/cloud thumbnail by account/place scope, item ID, revision,
/// and physical pixel size.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RemoteThumbKey {
    pub scope: String,
    pub item_id: String,
    pub revision: String,
    pub scaled_px: u32,
}

/// Deterministic 32-byte `ImageCache` key for [`RemoteThumbKey`].
pub fn remote_image_id(key: &RemoteThumbKey) -> ImageId {
    let mut h = Sha256::new();
    h.update(b"oe-remote-thumb-v1\0");
    h.update(key.scope.as_bytes());
    h.update(b"\0");
    h.update(key.item_id.as_bytes());
    h.update(b"\0");
    h.update(key.revision.as_bytes());
    h.update(b"\0");
    h.update(key.scaled_px.max(1).to_le_bytes());
    h.finalize().into()
}

type RemoteFetcher = Box<dyn FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static>;

enum RemoteCacheEntry {
    Ready {
        #[cfg_attr(not(test), allow(dead_code))]
        art: ThumbArt,
        #[allow(dead_code)]
        image_id: ImageId,
    },
    Failed {
        image_id: ImageId,
        #[cfg_attr(not(test), allow(dead_code))]
        error: String,
    },
}

/// Thumbnail store managing visible-first demand, bounded async decodes, LRU caching, and cancellation.
pub struct ThumbStore {
    pub demand: ThumbDemand,
    images: Option<ImageCache>,
    waker: Option<Waker>,
    cache: ThumbLru,
    pending: HashMap<ThumbKey, PendingThumb>,
    visible_keys: [Vec<ThumbKey>; MAX_PANES],
    awaiting_visible_rows: [bool; MAX_PANES],
    deferred: Vec<DemandedTarget>,
    deferred_set: HashSet<ThumbKey>,
    remote_cache: HashMap<RemoteThumbKey, RemoteCacheEntry>,
    remote_order: VecDeque<RemoteThumbKey>,
    remote_pending: HashMap<RemoteThumbKey, Image>,
    remote_deferred: VecDeque<(RemoteThumbKey, RemoteFetcher)>,
    remote_deferred_set: HashSet<RemoteThumbKey>,
    last_sync_seq: Option<u64>,
    last_pane_versions: [u64; MAX_PANES],
    last_missing_codecs: MissingCodecs,
    missing_codecs: MissingCodecs,
    version: u64,
}

impl Default for ThumbStore {
    fn default() -> Self {
        Self {
            demand: ThumbDemand::default(),
            images: None,
            waker: None,
            cache: ThumbLru::new(MAX_CACHED),
            pending: HashMap::new(),
            visible_keys: std::array::from_fn(|_| Vec::new()),
            awaiting_visible_rows: [false; MAX_PANES],
            deferred: Vec::new(),
            deferred_set: HashSet::new(),
            remote_cache: HashMap::new(),
            remote_order: VecDeque::new(),
            remote_pending: HashMap::new(),
            remote_deferred: VecDeque::new(),
            remote_deferred_set: HashSet::new(),
            last_sync_seq: None,
            last_pane_versions: [0; MAX_PANES],
            last_missing_codecs: MissingCodecs::default(),
            missing_codecs: MissingCodecs::default(),
            version: 0,
        }
    }
}

fn image_limits() -> ImageLimits {
    ImageLimits::new()
        .with_max_source_side(16_384)
        .with_max_source_pixels(64 << 20)
        .with_first_frame_only(true)
}

/// Decode and encoded-payload limits for remote/cloud thumbnails fetched via Rune's `FETCHING` pool.
pub fn remote_image_limits() -> ImageLimits {
    image_limits().with_max_encoded_bytes(MAX_REMOTE_THUMB_BYTES)
}

fn is_heif_unavailable(err: &str) -> bool {
    err.starts_with("HEIF/HEIC codec unavailable")
}

fn is_avif_unavailable(err: &str) -> bool {
    err.starts_with("AVIF codec unavailable")
}

fn start_image(images: &ImageCache, key: &ThumbKey) -> Image {
    if crate::preview::is_tiff_path(&key.path) {
        return crate::preview::load_tiff_file(images, key.path.clone(), key.len, key.modified_secs, 16_384, 64 << 20, Some(key.scaled_px), image_limits());
    }
    images.file_scaled_with_limits(&key.path, key.scaled_px as f32, 1.0, image_limits())
}

fn start_video(path: &Path, scaled_px: u32, waker: Option<&Waker>) -> Option<(Thumbnails, Thumbnail)> {
    let mut req = Thumbnails::request(path)
        .at(0.0)
        .max_size(scaled_px)
        .precision(ThumbnailPrecision::NearestKeyframe);
    if let Some(w) = waker {
        req = req.waker(w.clone());
    }
    let strip = req.start();
    let frame = strip.frame(0).cloned()?;
    Some((strip, frame))
}

impl ThumbStore {
    /// Installs the image cache and waker used to start off-thread thumbnail decodes.
    pub fn start(&mut self, images: ImageCache, waker: Waker) {
        self.images = Some(images);
        self.waker = Some(waker);
        self.last_sync_seq = None;
        let imgs = self.images.take();
        self.dispatch_remote_deferred(imgs.as_ref());
        self.images = imgs;
    }

    /// Monotonic version bumped whenever cached thumbnails finish or fail.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Runtime codecs already observed missing during thumbnail decoding.
    pub fn missing_codecs(&self) -> MissingCodecs {
        self.missing_codecs
    }

    /// Looks up `key` in the thumbnail cache or pending queue without mutating state.
    pub fn lookup(&self, key: &ThumbKey) -> ThumbLookup<'_> {
        match self.cache.get(key) {
            Some(CacheEntry::Ready(art)) => ThumbLookup::Ready(art),
            Some(CacheEntry::Failed) => ThumbLookup::Unavailable,
            None => {
                if self.pending.contains_key(key) || self.deferred_set.contains(key) {
                    ThumbLookup::Pending
                } else {
                    ThumbLookup::Unavailable
                }
            }
        }
    }

    /// Drops cached entries not listed in `keep` (for memory warnings and navigation trimming).
    pub fn trim(&mut self, keep: &[ThumbKey]) {
        let before = self.cache.map.len();
        self.cache.trim(keep);
        if self.cache.map.len() < before {
            self.invalidate_sync();
        }
    }

    /// Resets cached sync state so visible thumbnails are re-demanded and decoded again after a
    /// tray/idle cache trim without requiring a pane navigation or demand sequence change.
    pub fn invalidate_sync(&mut self) {
        self.last_sync_seq = None;
        self.deferred.clear();
        self.deferred_set.clear();
        self.version = self.version.wrapping_add(1);
    }

    /// Drops cached and queued remote/cloud thumbnails (for tray/idle memory release).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clear_remote(&mut self) {
        self.remote_cache.clear();
        self.remote_order.clear();
        self.remote_pending.clear();
        self.remote_deferred.clear();
        self.remote_deferred_set.clear();
    }

    /// Looks up a remote/cloud thumbnail by [`RemoteThumbKey`] without mutating state.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn lookup_remote(&self, key: &RemoteThumbKey) -> ThumbLookup<'_> {
        match self.remote_cache.get(key) {
            Some(RemoteCacheEntry::Ready { art, .. }) => ThumbLookup::Ready(art),
            Some(RemoteCacheEntry::Failed { .. }) => ThumbLookup::Unavailable,
            None => {
                if self.remote_pending.contains_key(key) || self.remote_deferred_set.contains(key) {
                    ThumbLookup::Pending
                } else {
                    ThumbLookup::Unavailable
                }
            }
        }
    }

    /// Whether a remote/cloud thumbnail previously failed to fetch or decode.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn has_remote_failed(&self, key: &RemoteThumbKey) -> bool {
        matches!(self.remote_cache.get(key), Some(RemoteCacheEntry::Failed { .. }))
    }

    /// Failure message for a failed remote/cloud thumbnail, if any.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn remote_error(&self, key: &RemoteThumbKey) -> Option<&str> {
        match self.remote_cache.get(key) {
            Some(RemoteCacheEntry::Failed { error, .. }) => Some(error.as_str()),
            _ => None,
        }
    }

    /// Enqueues a remote/cloud thumbnail using Rune's dedicated `FETCHING` pool
    /// (`ImageCache::fetch_keyed_scaled_with_limits`) with explicit `with_max_encoded_bytes` and
    /// `first_frame_only(true)`. Never blocks local `DECODING` thumbnail slots.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn start_remote_thumb<F>(&mut self, key: RemoteThumbKey, fetcher: F) -> bool
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        if self.remote_cache.contains_key(&key)
            || self.remote_pending.contains_key(&key)
            || self.remote_deferred_set.contains(&key)
        {
            return false;
        }
        if let Some(images) = &self.images
            && self.remote_pending.len() < MAX_PENDING_REMOTE
        {
            let img = images.fetch_keyed_scaled_with_limits(
                remote_image_id(&key),
                key.scaled_px.max(1) as f32,
                1.0,
                remote_image_limits(),
                fetcher,
            );
            self.remote_pending.insert(key, img);
        } else {
            self.remote_deferred_set.insert(key.clone());
            self.remote_deferred.push_back((key, Box::new(fetcher)));
        }
        true
    }

    /// Evicts a previously failed remote thumbnail from Rune's `ImageCache` and re-queues it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn retry_failed<F>(&mut self, key: &RemoteThumbKey, fetcher: F) -> bool
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        let Some(RemoteCacheEntry::Failed { image_id, .. }) = self.remote_cache.get(key) else {
            return false;
        };
        let image_id = *image_id;
        if let Some(images) = &self.images {
            images.evict(image_id);
        }
        self.remote_cache.remove(key);
        self.version = self.version.wrapping_add(1);
        self.start_remote_thumb(key.clone(), fetcher)
    }

    /// Evicts any cached or in-flight remote thumbnail for `key` from Rune's `ImageCache` and
    /// re-enqueues `fetcher`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn evict_and_retry<F>(&mut self, key: &RemoteThumbKey, fetcher: F) -> bool
    where
        F: FnOnce(usize) -> Result<Arc<[u8]>, ImageError> + Send + 'static,
    {
        let old_id = match self.remote_cache.remove(key) {
            Some(RemoteCacheEntry::Ready { image_id, .. })
            | Some(RemoteCacheEntry::Failed { image_id, .. }) => Some(image_id),
            None => self.remote_pending.remove(key).map(|img| img.id()),
        };
        if self.remote_deferred_set.remove(key) {
            self.remote_deferred.retain(|(k, _)| k != key);
        }
        if let Some(images) = &self.images
            && let Some(id) = old_id
        {
            images.evict(id);
        }
        self.version = self.version.wrapping_add(1);
        self.start_remote_thumb(key.clone(), fetcher)
    }

    /// Returns `true` when all queued remote thumbnail fetches have completed or failed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn remote_settled(&self) -> bool {
        self.remote_pending.is_empty() && self.remote_deferred.is_empty()
    }

    fn dispatch_remote_deferred(&mut self, images: Option<&ImageCache>) {
        let Some(cache) = images else { return };
        while self.remote_pending.len() < MAX_PENDING_REMOTE {
            let Some((key, fetcher)) = self.remote_deferred.pop_front() else {
                break;
            };
            self.remote_deferred_set.remove(&key);
            if self.remote_cache.contains_key(&key) || self.remote_pending.contains_key(&key) {
                continue;
            }
            let img = cache.fetch_keyed_scaled_with_limits(
                remote_image_id(&key),
                key.scaled_px.max(1) as f32,
                1.0,
                remote_image_limits(),
                fetcher,
            );
            self.remote_pending.insert(key, img);
        }
    }

    fn insert_remote_cached(&mut self, key: RemoteThumbKey, entry: RemoteCacheEntry) {
        if !self.remote_cache.contains_key(&key) {
            self.remote_order.push_back(key.clone());
        }
        self.remote_cache.insert(key, entry);
        while self.remote_cache.len() > MAX_CACHED {
            let Some(oldest) = self.remote_order.pop_front() else {
                break;
            };
            self.remote_cache.remove(&oldest);
        }
    }

    /// Returns all currently visible and in-flight [`ThumbKey`]s to retain during memory trimming.
    pub fn active_keys(&self) -> Vec<ThumbKey> {
        let mut keep: Vec<ThumbKey> = self
            .visible_keys
            .iter()
            .flat_map(|v| v.iter().cloned())
            .chain(self.pending.keys().cloned())
            .collect();
        keep.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.scaled_px.cmp(&b.scaled_px)));
        keep.dedup();
        keep
    }

    /// Synchronizes pending/queued decodes with `panes` and current [`ThumbDemand`] using the stored
    /// `ImageCache` and `Waker`.
    pub fn sync_panes(&mut self, panes: &[Pane], missing: MissingCodecs) {
        let images = self.images.take();
        let waker = self.waker.clone();
        self.sync_panes_opt(images.as_ref(), waker.as_ref(), panes, missing);
        self.images = images;
    }

    fn sync_panes_opt(
        &mut self,
        images: Option<&ImageCache>,
        waker: Option<&Waker>,
        panes: &[Pane],
        missing: MissingCodecs,
    ) {
        self.missing_codecs.merge(missing);
        let skip_codecs = self.missing_codecs;
        let demand_seq = self.demand.seq();
        let mut versions = [0u64; MAX_PANES];
        for (p, pane) in panes.iter().take(MAX_PANES).enumerate() {
            versions[p] = pane.version;
        }
        let unchanged = self.last_sync_seq == Some(demand_seq)
            && self.last_pane_versions == versions
            && self.last_missing_codecs == skip_codecs
            && self.deferred.is_empty();
        if unchanged {
            return;
        }

        let mut active_gens: [Option<ThumbGen>; MAX_PANES] = [None; MAX_PANES];
        let mut demanded: Vec<DemandedTarget> = Vec::new();
        let mut seen_demanded: HashSet<ThumbKey> = HashSet::new();

        for (p, active_gen) in active_gens.iter_mut().enumerate() {
            self.visible_keys[p].clear();
            self.awaiting_visible_rows[p] = false;
            let Some(pane) = panes.get(p) else { continue };
            let Some(dem) = self.demand.snapshot(p) else { continue };
            if dem.generation.moves != pane.moves {
                // Pane navigated before `ui::view` rebuilt: old row indices are stale.
                self.awaiting_visible_rows[p] = !pane.entries.is_empty();
                continue;
            }
            *active_gen = Some(dem.generation);
            if dem.visible_rows.is_none() {
                self.awaiting_visible_rows[p] = dem.entry_count > 0 && !pane.entries.is_empty();
                continue;
            }
            for (pos, &idx) in dem.needed_indices.iter().enumerate() {
                let Some(e) = pane.entries.get(idx) else { continue };
                let Some((path, kind)) = local_thumb_target(&pane.loc, e, skip_codecs) else {
                    continue;
                };
                let key = key_for(e, path, dem.generation.scaled_px);
                self.cache.touch(&key);
                if pos < dem.visible_count {
                    self.visible_keys[p].push(key.clone());
                }
                if seen_demanded.insert(key.clone()) {
                    demanded.push(DemandedTarget { generation: dem.generation, key, kind });
                }
            }
        }

        // Cancel/drop any in-flight request whose pane generation or demanded window is stale.
        self.pending.retain(|key, entry| {
            active_gens[entry.generation.pane] == Some(entry.generation) && seen_demanded.contains(key)
        });

        // Update generation tags for retained in-flight keys.
        for item in &demanded {
            if let Some(entry) = self.pending.get_mut(&item.key) {
                entry.generation = item.generation;
            }
        }

        self.deferred = demanded;
        self.dispatch_deferred(images, waker);
        self.cache.evict_excess_except(&self.visible_keys);

        self.last_sync_seq = Some(demand_seq);
        self.last_pane_versions = versions;
        self.last_missing_codecs = skip_codecs;
    }

    fn pending_counts(&self) -> (usize, usize) {
        let mut images = 0usize;
        let mut videos = 0usize;
        for entry in self.pending.values() {
            match entry.kind {
                PendingKind::Image(_) => images += 1,
                PendingKind::Video { .. } => videos += 1,
            }
        }
        (images, videos)
    }

    fn dispatch_deferred(&mut self, images: Option<&ImageCache>, waker: Option<&Waker>) {
        let (mut img_count, mut vid_count) = self.pending_counts();
        let mut remaining = Vec::new();
        self.deferred_set.clear();

        let items = std::mem::take(&mut self.deferred);
        for item in items {
            if self.cache.contains(&item.key) || self.pending.contains_key(&item.key) {
                continue;
            }
            match item.kind {
                ThumbKind::Image => {
                    if let Some(cache) = images
                        && img_count < MAX_PENDING_IMAGES
                    {
                        let img = start_image(cache, &item.key);
                        self.pending.insert(
                            item.key,
                            PendingThumb {
                                generation: item.generation,
                                kind: PendingKind::Image(img),
                            },
                        );
                        img_count += 1;
                    } else {
                        self.deferred_set.insert(item.key.clone());
                        remaining.push(item);
                    }
                }
                ThumbKind::Video => {
                    if images.is_some() && vid_count < MAX_PENDING_VIDEOS {
                        if let Some((strip, frame)) =
                            start_video(&item.key.path, item.key.scaled_px, waker)
                        {
                            self.pending.insert(
                                item.key,
                                PendingThumb {
                                    generation: item.generation,
                                    kind: PendingKind::Video { _strip: strip, frame },
                                },
                            );
                            vid_count += 1;
                        } else {
                            self.cache.insert_raw(item.key, CacheEntry::Failed);
                            self.version = self.version.wrapping_add(1);
                        }
                    } else {
                        self.deferred_set.insert(item.key.clone());
                        remaining.push(item);
                    }
                }
            }
        }
        self.deferred = remaining;
        self.cache.evict_excess_except(&self.visible_keys);
    }

    /// Polls active image and video thumbnail jobs, moves completed/failed ones into the LRU cache,
    /// refills freed pending slots, and returns `true` when any thumbnail changed state.
    pub fn tick(&mut self) -> bool {
        let images = self.images.take();
        let waker = self.waker.clone();
        let changed = self.tick_opt(images.as_ref(), waker.as_ref());
        self.images = images;
        changed
    }

    fn tick_opt(&mut self, images: Option<&ImageCache>, waker: Option<&Waker>) -> bool {
        let mut finished: Vec<(ThumbKey, CacheEntry)> = Vec::new();
        for (key, entry) in &self.pending {
            match &entry.kind {
                PendingKind::Image(img) => {
                    if img.is_ready() || img.error().is_some() {
                        let cached = match img.error() {
                            None => CacheEntry::Ready(ThumbArt {
                                pixels: img.pixels().clone(),
                                kind: ThumbKind::Image,
                            }),
                            Some(err) => {
                                if is_heif_unavailable(&err.0) {
                                    self.missing_codecs.heif = true;
                                }
                                if is_avif_unavailable(&err.0) {
                                    self.missing_codecs.avif = true;
                                }
                                CacheEntry::Failed
                            }
                        };
                        finished.push((key.clone(), cached));
                    }
                }
                PendingKind::Video { frame, .. } => {
                    if frame.is_ready() || frame.error().is_some() {
                        let cached = if frame.is_ready() && frame.error().is_none() {
                            CacheEntry::Ready(ThumbArt {
                                pixels: frame.pixels().clone(),
                                kind: ThumbKind::Video,
                            })
                        } else {
                            CacheEntry::Failed
                        };
                        finished.push((key.clone(), cached));
                    }
                }
            }
        }

        let mut remote_finished: Vec<(RemoteThumbKey, RemoteCacheEntry)> = Vec::new();
        for (key, img) in &self.remote_pending {
            if img.is_ready() || img.error().is_some() {
                let entry = match img.error() {
                    None => RemoteCacheEntry::Ready {
                        art: ThumbArt {
                            pixels: img.pixels().clone(),
                            kind: ThumbKind::Image,
                        },
                        image_id: img.id(),
                    },
                    Some(err) => RemoteCacheEntry::Failed {
                        image_id: img.id(),
                        error: err.0.clone(),
                    },
                };
                remote_finished.push((key.clone(), entry));
            }
        }

        if finished.is_empty() && remote_finished.is_empty() {
            return false;
        }

        if !finished.is_empty() {
            for (key, entry) in finished {
                self.pending.remove(&key);
                self.cache.insert_raw(key, entry);
            }
            self.cache.evict_excess_except(&self.visible_keys);
            self.dispatch_deferred(images, waker);
        }
        if !remote_finished.is_empty() {
            for (key, entry) in remote_finished {
                self.remote_pending.remove(&key);
                self.insert_remote_cached(key, entry);
            }
            self.dispatch_remote_deferred(images);
        }
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Returns `true` when all currently demanded visible entries are cached (ready or failed/unavailable),
    /// or when no pane currently shows thumbnails. Off-screen lookahead items never block settling.
    pub fn settled(&self) -> bool {
        let has_nonempty_demand = (0..MAX_PANES).any(|p| {
            self.demand
                .snapshot(p)
                .is_some_and(|d| d.entry_count > 0)
        });
        if has_nonempty_demand && self.last_sync_seq != Some(self.demand.seq()) {
            return false;
        }
        for p in 0..MAX_PANES {
            if self.awaiting_visible_rows[p] {
                return false;
            }
            for key in &self.visible_keys[p] {
                if !self.cache.contains(key) {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "openexplorer-thumbs-test-{tag}-{id}"
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn file_entry(name: &str, size: Option<u64>) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: false,
            size,
            modified: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn dir_entry(name: &str) -> Entry {
        Entry {
            id: name.into(),
            name: name.into(),
            is_dir: true,
            size: None,
            modified: None,
            target: None,
            mime: None,
            md5: None,
            starred: false,
            drive_origin: None,
        }
    }

    fn write_tiny_tiff(path: &Path) {
        let img = image::RgbImage::from_fn(4, 2, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgb([220, 40, 40])
            } else {
                image::Rgb([40, 120, 220])
            }
        });
        let mut buf = std::io::Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Tiff).unwrap();
        std::fs::write(path, buf.into_inner()).unwrap();
    }

    #[test]
    fn classify_routes_images_videos_limits_and_skips_dirs() {
        for ext in [
            "jpg", "JPEG", "png", "gif", "webp", "bmp", "heic", "HEIF", "ico", "svg", "tif",
            "tiff", "avif", "jxl", "exr",
        ] {
            let e = file_entry(&format!("photo.{ext}"), Some(1024));
            assert_eq!(classify(&e, MissingCodecs::default()), Some(ThumbKind::Image), "{ext}");
        }

        // HEIC/HEIF skipped when libheif was already observed missing; AVIF skipped when AV1 codec was missing.
        let no_heif = MissingCodecs { heif: true, avif: false };
        assert_eq!(classify(&file_entry("a.heic", Some(1024)), no_heif), None);
        assert_eq!(classify(&file_entry("b.HEIF", Some(1024)), no_heif), None);
        assert_eq!(classify(&file_entry("c.avif", Some(1024)), no_heif), Some(ThumbKind::Image));
        assert_eq!(classify(&file_entry("d.png", Some(1024)), no_heif), Some(ThumbKind::Image));

        let no_avif = MissingCodecs { heif: false, avif: true };
        assert_eq!(classify(&file_entry("a.avif", Some(1024)), no_avif), None);
        assert_eq!(classify(&file_entry("b.AVIF", Some(1024)), no_avif), None);
        assert_eq!(classify(&file_entry("c.heic", Some(1024)), no_avif), Some(ThumbKind::Image));
        assert_eq!(classify(&file_entry("d.png", Some(1024)), no_avif), Some(ThumbKind::Image));

        // Camera RAW and non-media formats do not route through image thumbnail decode.
        for ext in ["cr2", "nef", "arw", "dng", "raw", "pdf", "txt", "zip"] {
            assert_eq!(classify(&file_entry(&format!("f.{ext}"), Some(1024)), MissingCodecs::default()), None, "{ext}");
        }

        // Directories never classify as thumbnails even with media-looking names.
        assert_eq!(classify(&dir_entry("album.jpg"), MissingCodecs::default()), None);
        assert_eq!(classify(&dir_entry("clips.mp4"), MissingCodecs::default()), None);

        // 128 MiB limit applies to images, not videos.
        assert_eq!(
            classify(&file_entry("exact.png", Some(MAX_THUMB_IMAGE_BYTES)), MissingCodecs::default()),
            Some(ThumbKind::Image)
        );
        assert_eq!(
            classify(&file_entry("huge.png", Some(MAX_THUMB_IMAGE_BYTES + 1)), MissingCodecs::default()),
            None
        );

        #[cfg(windows)]
        {
            for ext in ["mp4", "m4v", "mov", "mkv", "webm", "avi", "wmv", "mpg", "mpeg", "m2ts"] {
                let e = file_entry(&format!("clip.{ext}"), Some(512 << 20));
                assert_eq!(classify(&e, MissingCodecs::default()), Some(ThumbKind::Video), "{ext}");
            }
            assert_eq!(classify(&file_entry("legacy.flv", Some(1024)), MissingCodecs::default()), None);
        }
        #[cfg(target_os = "macos")]
        {
            for ext in ["mp4", "m4v", "mov"] {
                let e = file_entry(&format!("clip.{ext}"), Some(512 << 20));
                assert_eq!(classify(&e, MissingCodecs::default()), Some(ThumbKind::Video), "{ext}");
            }
            for ext in ["mkv", "webm", "avi", "flv"] {
                assert_eq!(classify(&file_entry(&format!("clip.{ext}"), Some(1024)), MissingCodecs::default()), None);
            }
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            assert_eq!(classify(&file_entry("clip.mp4", Some(1024)), MissingCodecs::default()), None);
        }
    }

    #[test]
    fn local_only_guard_excludes_cloud_server_and_mock() {
        let e = file_entry("photo.jpg", Some(4096));
        let local = Location::Local(PathBuf::from("photos"));
        assert_eq!(
            local_thumb_target(&local, &e, MissingCodecs::default()),
            Some((PathBuf::from("photos").join("photo.jpg"), ThumbKind::Image))
        );

        let mut found_entry = e.clone();
        found_entry.id = "found/photo.jpg".into();
        let found = Location::Found(Box::new(crate::model::Found {
            text: "photo".into(),
            within: None,
            place: "Disk".into(),
        }));
        assert_eq!(
            local_thumb_target(&found, &found_entry, MissingCodecs::default()),
            Some((PathBuf::from("found/photo.jpg"), ThumbKind::Image))
        );

        assert_eq!(local_thumb_target(&Location::Mock(vec!["Fotos".into()]), &e, MissingCodecs::default()), None);
        assert_eq!(local_thumb_target(&Location::Computer, &e, MissingCodecs::default()), None);
        assert_eq!(
            local_thumb_target(
                &Location::drive("a@b.com", crate::model::Space::MyDrive),
                &e,
                MissingCodecs::default()
            ),
            None
        );
    }

    #[test]
    fn thumb_key_scale_invariance_and_dpi_separation() {
        let e = file_entry("img.png", Some(2048));
        let path = PathBuf::from("img.png");

        // 48 pt @ 2x == 96 pt @ 1x == 96 physical px.
        assert_eq!(scaled_px(48, 2.0), 96);
        assert_eq!(scaled_px(96, 1.0), 96);
        let k_med_2x = key_for(&e, path.clone(), scaled_px(48, 2.0));
        let k_lg_1x = key_for(&e, path.clone(), scaled_px(96, 1.0));
        assert_eq!(k_med_2x, k_lg_1x);

        // Moving to a 2x display for the same 96 pt mode yields a distinct key (192 px).
        let k_lg_2x = key_for(&e, path.clone(), scaled_px(96, 2.0));
        assert_eq!(k_lg_2x.scaled_px, 192);
        assert_ne!(k_lg_1x, k_lg_2x);

        // Invalid/zero scale falls back cleanly to base_px >= 1.
        assert_eq!(scaled_px(48, 0.0), 48);
        assert_eq!(scaled_px(48, f32::NAN), 48);
        assert_eq!(scaled_px(0, 1.0), 1);
    }

    #[test]
    fn expand_visible_indices_orders_visible_before_lookahead() {
        let (indices, vis_count) = expand_visible_indices(5..7, 4, 100);
        // Visible rows 5..7 * 4 = 20..28 (8 items).
        assert_eq!(vis_count, 8);
        assert_eq!(&indices[..8], &[20, 21, 22, 23, 24, 25, 26, 27]);
        // Lookahead after: rows 7..11 * 4 = 28..44 (16 items).
        assert_eq!(&indices[8..24], &(28..44).collect::<Vec<_>>());
        // Lookahead before: rows 3..5 * 4 = 12..20 (8 items).
        assert_eq!(&indices[24..], &(12..20).collect::<Vec<_>>());
    }

    #[test]
    fn lru_evicts_least_recently_used_at_max_cached() {
        let mut lru = ThumbLru::new(MAX_CACHED);
        let keys: Vec<ThumbKey> = (0..=MAX_CACHED)
            .map(|i| ThumbKey {
                path: PathBuf::from(format!("img_{i}.png")),
                len: 100,
                modified_secs: None,
                scaled_px: 96,
            })
            .collect();

        for key in &keys[..MAX_CACHED] {
            lru.insert(key.clone(), CacheEntry::Failed);
        }
        assert_eq!(lru.map.len(), MAX_CACHED);

        // Touch key 0 so key 1 becomes the oldest entry.
        lru.touch(&keys[0]);
        lru.insert(keys[MAX_CACHED].clone(), CacheEntry::Failed);

        assert_eq!(lru.map.len(), MAX_CACHED);
        assert!(lru.contains(&keys[0]), "touched entry stays cached");
        assert!(!lru.contains(&keys[1]), "oldest untouched entry is evicted");
        assert!(lru.contains(&keys[MAX_CACHED]));

        lru.trim(&[keys[0].clone()]);
        assert_eq!(lru.map.len(), 1);
        assert!(lru.contains(&keys[0]));
    }

    #[test]
    fn generation_cancellation_drops_stale_pending_and_respects_pending_cap() {
        let dir = TempDir::new("cancel-cap");
        let mut entries = Vec::new();
        for i in 0..70 {
            let name = format!("img_{i:03}.tif");
            entries.push(file_entry(&name, Some(256)));
        }

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = entries;
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        let images = ImageCache::new(Arc::new(|| {}));
        store.start(images, Arc::new(|| {}));

        // 15 rows * 4 cols = 60 visible items (> MAX_PENDING_IMAGES = 48).
        store.demand.set_visible_rows(0, 1, 96, 4, pane.entries.len(), 0..15);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());

        assert_eq!(store.pending.len(), MAX_PENDING_IMAGES);
        assert!(!store.deferred.is_empty());
        assert!(!store.settled());

        // Visible items 0..48 are pending; item 48 is deferred (still Pending).
        let k0 = key_for(&pane.entries[0], dir.path().join("img_000.tif"), 96);
        let k48 = key_for(&pane.entries[48], dir.path().join("img_048.tif"), 96);
        assert!(matches!(store.lookup(&k0), ThumbLookup::Pending));
        assert!(matches!(store.lookup(&k48), ThumbLookup::Pending));

        // Scale change from 96 px -> 192 px cancels old pending work immediately.
        store.demand.set_visible_rows(0, 1, 192, 4, pane.entries.len(), 0..15);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        assert!(!store.pending.contains_key(&k0));
        let k0_hi = key_for(&pane.entries[0], dir.path().join("img_000.tif"), 192);
        assert!(matches!(store.lookup(&k0_hi), ThumbLookup::Pending));

        // Folder navigation (pane.moves = 2) cancels all pending work for moves = 1.
        pane.moves = 2;
        pane.entries.clear();
        pane.version = 2;
        store.demand.set_pane_view(0, 2, 192, 4, 0);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        assert!(store.pending.is_empty());
        assert!(store.deferred.is_empty());
        assert!(store.settled());
    }

    #[test]
    fn decodes_visible_image_marks_corrupt_failed_and_ignores_offscreen_for_settled() {
        let dir = TempDir::new("decode-settled");
        let valid_path = dir.path().join("00_valid.tif");
        let corrupt_path = dir.path().join("01_corrupt.jpg");
        let offscreen_path = dir.path().join("99_offscreen.tif");
        write_tiny_tiff(&valid_path);
        std::fs::write(&corrupt_path, b"not a jpeg").unwrap();
        write_tiny_tiff(&offscreen_path);

        let mut entries = Vec::new();
        entries.push(file_entry(
            "00_valid.tif",
            Some(std::fs::metadata(&valid_path).unwrap().len()),
        ));
        entries.push(file_entry(
            "01_corrupt.jpg",
            Some(std::fs::metadata(&corrupt_path).unwrap().len()),
        ));
        // Pad rows 1..10 with folders so 99_offscreen.tif sits well past lookahead (rows 0..5).
        for i in 2..40 {
            entries.push(dir_entry(&format!("folder_{i:02}")));
        }
        entries.push(file_entry(
            "99_offscreen.tif",
            Some(std::fs::metadata(&offscreen_path).unwrap().len()),
        ));

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = entries;
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        store.start(ImageCache::new(Arc::new(|| {})), Arc::new(|| {}));
        assert!(store.settled(), "empty demand settles immediately");

        // Only row 0 (items 0..4) is visible.
        store.demand.set_visible_rows(0, 1, 96, 4, pane.entries.len(), 0..1);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        assert!(!store.settled());

        let start = Instant::now();
        while !store.settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(store.settled(), "visible entries settled even with corrupt and offscreen files");
        assert!(store.version() >= 1);

        let valid_key = key_for(&pane.entries[0], valid_path, 96);
        match store.lookup(&valid_key) {
            ThumbLookup::Ready(art) => {
                assert_eq!(art.kind, ThumbKind::Image);
                assert_ne!(art.pixels.size(), (0, 0));
            }
            other => panic!("expected Ready thumbnail for valid TIFF, got {other:?}"),
        }

        // Corrupt file reached terminal Failed -> Unavailable state and is never retried.
        let corrupt_key = key_for(&pane.entries[1], corrupt_path, 96);
        assert!(matches!(store.lookup(&corrupt_key), ThumbLookup::Unavailable));
        let offscreen_key = key_for(&pane.entries[40], offscreen_path, 96);
        assert!(matches!(store.lookup(&offscreen_key), ThumbLookup::Unavailable));

        let version_before = store.version();
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        assert!(store.pending.is_empty(), "failed entry must not be re-queued");
        assert!(!store.tick());
        assert_eq!(store.version(), version_before);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn failed_video_thumbnail_settles_via_error_without_stalling() {
        let dir = TempDir::new("video-error");
        let bad_video = dir.path().join("broken.mp4");
        std::fs::write(&bad_video, b"not an mp4").unwrap();

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = vec![file_entry("broken.mp4", Some(10))];
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        store.start(ImageCache::new(Arc::new(|| {})), Arc::new(|| {}));
        store.demand.set_visible_rows(0, 1, 96, 4, 1, 0..1);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        assert!(!store.settled());

        let start = Instant::now();
        while !store.settled() && start.elapsed() < Duration::from_secs(5) {
            store.tick();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(store.settled(), "failed video must settle via error().is_some()");

        let key = key_for(&pane.entries[0], bad_video, 96);
        assert!(matches!(store.lookup(&key), ThumbLookup::Unavailable));
        assert!(store.pending.is_empty());
    }

    #[test]
    fn viewport_with_over_max_cached_visible_items_retains_all_and_settles() {
        let dir = TempDir::new("over-max-cached");
        let count = MAX_CACHED + 88; // 600 visible items (> MAX_CACHED = 512)
        let mut entries = Vec::with_capacity(count);
        let mut paths = Vec::with_capacity(count);
        for i in 0..count {
            let name = format!("img_{i:04}.tif");
            let path = dir.path().join(&name);
            write_tiny_tiff(&path);
            let len = std::fs::metadata(&path).unwrap().len();
            entries.push(file_entry(&name, Some(len)));
            paths.push(path);
        }

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = entries;
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        store.start(ImageCache::new(Arc::new(|| {})), Arc::new(|| {}));
        // 30 rows * 20 cols = 600 simultaneously visible items.
        store.demand.set_visible_rows(0, 1, 48, 20, count, 0..30);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());

        let start = Instant::now();
        while !store.settled() && start.elapsed() < Duration::from_secs(10) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            store.settled(),
            "ThumbStore must settle when > MAX_CACHED ({MAX_CACHED}) visible thumbnails are demanded"
        );

        for (i, path) in paths.iter().enumerate() {
            let key = key_for(&pane.entries[i], path.clone(), 48);
            assert!(
                matches!(store.lookup(&key), ThumbLookup::Ready(_)),
                "visible thumbnail {i} must remain cached without eviction"
            );
        }
    }

    #[test]
    fn set_visible_items_matches_item_indices_without_double_multiplying_by_cols() {
        let demand = ThumbDemand::default();
        // virtual_grid emits item indices 20..28 for rows 5..7 at 4 cols.
        demand.set_visible_items(0, 1, 96, 4, 100, 20..28);
        let snap_items = demand.snapshot(0).unwrap();

        demand.set_visible_rows(1, 1, 96, 4, 100, 5..7);
        let snap_rows = demand.snapshot(1).unwrap();

        assert_eq!(snap_items.visible_count, 8);
        assert_eq!(snap_items.visible_count, snap_rows.visible_count);
        assert_eq!(snap_items.needed_indices, snap_rows.needed_indices);

        // Changing cols via set_pane_view re-expands item lookahead without multiplying visible_items.
        demand.set_pane_view(0, 1, 96, 2, 100);
        let snap_2cols = demand.snapshot(0).unwrap();
        assert_eq!(snap_2cols.visible_count, 8);
        assert_eq!(&snap_2cols.needed_indices[..8], &[20, 21, 22, 23, 24, 25, 26, 27]);
        // 2 cols * 4 lookahead rows after = 8 items (28..36), 2 cols * 2 lookahead before = 4 (16..20).
        assert_eq!(&snap_2cols.needed_indices[8..16], &(28..36).collect::<Vec<_>>());
        assert_eq!(&snap_2cols.needed_indices[16..], &(16..20).collect::<Vec<_>>());
    }

    /// Minimal valid 2-frame 2x2 animated GIF89a with distinct colors on frame 0 (red) and frame 1 (blue).
    fn two_frame_animated_gif() -> Vec<u8> {
        let mut gif = Vec::new();
        gif.extend_from_slice(b"GIF89a");
        // Logical screen descriptor: 2x2, GCT flag=1, color res=1, size=0 (2 entries -> 6 bytes)
        gif.extend_from_slice(&[2, 0, 2, 0, 0x80, 0, 0]);
        // Global color table: index 0 = red, index 1 = blue
        gif.extend_from_slice(&[255, 0, 0, 0, 0, 255]);
        // Netscape 2.0 loop extension
        gif.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        gif.extend_from_slice(b"NETSCAPE2.0");
        gif.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        // Frame 0 GCE + Image descriptor + LZW data (all index 0 = red)
        gif.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 10, 0, 0, 0]);
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0x00]);
        gif.extend_from_slice(&[0x02, 0x02, 0x84, 0x51, 0x00]); // LZW min code size 2, 4 pixels of 0
        // Frame 1 GCE + Image descriptor + LZW data (all index 1 = blue)
        gif.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 10, 0, 0, 0]);
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0x00]);
        gif.extend_from_slice(&[0x02, 0x02, 0x8C, 0x51, 0x00]); // LZW min code size 2, 4 pixels of 1
        // Trailer
        gif.push(0x3B);
        gif
    }

    #[test]
    fn first_frame_only_decodes_animated_gif_to_static_frame_zero() {
        let limits = image_limits();
        assert!(limits.first_frame_only());

        let dir = TempDir::new("gif-frame0");
        let gif_path = dir.path().join("anim.gif");
        let bytes = two_frame_animated_gif();
        std::fs::write(&gif_path, &bytes).unwrap();

        let images = ImageCache::new(Arc::new(|| {}));
        let img = images.file_scaled_with_limits(&gif_path, 96.0, 1.0, limits);
        let size = img.wait().expect("animated GIF frame 0 decodes");
        assert_ne!(size, [0, 0]);
        assert!(
            !img.is_animated(),
            "with_first_frame_only(true) must produce a static frame-0 image"
        );

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = vec![file_entry("anim.gif", Some(bytes.len() as u64))];
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        store.start(images, Arc::new(|| {}));
        store.demand.set_visible_items(0, 1, 96, 4, 1, 0..1);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        let start = Instant::now();
        while !store.settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(store.settled());
        let key = key_for(&pane.entries[0], gif_path, 96);
        assert!(matches!(store.lookup(&key), ThumbLookup::Ready(_)));
    }

    /// Builds a valid 2-frame 4x4 animated WebP (`VP8X` anim + `ANIM` + two `ANMF` `VP8L` frames).
    fn two_frame_animated_webp() -> Vec<u8> {
        use image::ImageEncoder;
        let push_riff = |out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]| {
            out.extend_from_slice(kind);
            out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            out.extend_from_slice(payload);
            if !payload.len().is_multiple_of(2) {
                out.push(0);
            }
        };
        let vp8l_chunk = |rgba: &[u8]| -> Vec<u8> {
            let mut still = Vec::new();
            let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut still);
            enc.write_image(rgba, 4, 4, image::ExtendedColorType::Rgba8).unwrap();
            still[12..].to_vec()
        };

        let mut body = b"WEBP".to_vec();
        let mut vp8x = [0u8; 10];
        vp8x[0] = (1 << 4) | (1 << 1); // alpha + animation
        vp8x[4..7].copy_from_slice(&3u32.to_le_bytes()[..3]); // width - 1 = 3 (4 px)
        vp8x[7..10].copy_from_slice(&3u32.to_le_bytes()[..3]); // height - 1 = 3 (4 px)
        push_riff(&mut body, b"VP8X", &vp8x);
        push_riff(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);

        let f0 = [220u8, 40, 40, 255].repeat(4 * 4);
        let mut anmf0 = Vec::new();
        anmf0.extend_from_slice(&[0; 6]);
        anmf0.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf0.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf0.extend_from_slice(&100u32.to_le_bytes()[..3]);
        anmf0.push(0x02);
        anmf0.extend_from_slice(&vp8l_chunk(&f0));
        push_riff(&mut body, b"ANMF", &anmf0);

        let f1 = [40u8, 80, 220, 255].repeat(4 * 4);
        let mut anmf1 = Vec::new();
        anmf1.extend_from_slice(&[0; 6]);
        anmf1.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf1.extend_from_slice(&3u32.to_le_bytes()[..3]);
        anmf1.extend_from_slice(&100u32.to_le_bytes()[..3]);
        anmf1.push(0x02);
        anmf1.extend_from_slice(&vp8l_chunk(&f1));
        push_riff(&mut body, b"ANMF", &anmf1);

        let mut riff = b"RIFF".to_vec();
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    #[test]
    fn first_frame_only_decodes_animated_webp_to_static_frame_zero() {
        let limits = image_limits();
        assert!(limits.first_frame_only());

        let dir = TempDir::new("webp-frame0");
        let webp_path = dir.path().join("anim.webp");
        let bytes = two_frame_animated_webp();
        std::fs::write(&webp_path, &bytes).unwrap();

        let images = ImageCache::new(Arc::new(|| {}));
        let img = images.file_scaled_with_limits(&webp_path, 96.0, 1.0, limits);
        let size = img.wait().expect("animated WebP frame 0 decodes");
        assert_ne!(size, [0, 0]);
        assert!(
            !img.is_animated(),
            "with_first_frame_only(true) must decode animated WebP to static frame 0"
        );

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = vec![file_entry("anim.webp", Some(bytes.len() as u64))];
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        store.start(images, Arc::new(|| {}));
        store.demand.set_visible_items(0, 1, 96, 4, 1, 0..1);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        let start = Instant::now();
        while !store.settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(store.settled());
        let key = key_for(&pane.entries[0], webp_path, 96);
        assert!(matches!(store.lookup(&key), ThumbLookup::Ready(_)));
    }

    #[test]
    fn virtual_grid_with_lazy_fill_mounts_only_visible_and_guard_items_in_50k_folder() {
        use std::borrow::Cow;
        use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, VirtualFill, col, el};

        struct Grid50k {
            count: usize,
        }

        fn grid_view(st: &Grid50k, _: &mut Cx<Grid50k>) -> El {
            col()
                .key("scroll")
                .size(440.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows-grid")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_grid(
                            st.count,
                            (100.0, 100.0),
                            |_: &Grid50k, i| Cow::Owned(format!("r:{i}")),
                            |_: &Grid50k, _| el().size(96.0, 96.0),
                        )
                        .virtual_grid_cols(4)
                        .virtual_fill(VirtualFill::Lazy),
                )
        }

        let mut rt = Runtime::new(Grid50k { count: 50_000 }, grid_view, (440.0, 300.0), Env::new(true, 1.0));
        for step in 0..10 {
            rt.frame(step as f64 * 0.016);
        }

        let mounted = rt
            .elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("r:")))
            .count();
        assert!(mounted > 0 && mounted < 80, "expected only visible + guard items mounted, got {mounted}");
    }

    #[test]
    fn remote_thumb_queue_retries_after_evict_and_never_blocks_local_decodes() {
        let dir = TempDir::new("remote-retry-nonblock");
        // Use a PNG written via rune::encode_png_rgba8 (works on every platform even without
        // `image/bmp`) so `start_image` routes through `file_scaled_with_limits` (DECODING pool),
        // strictly separate from `fetch_keyed_scaled_with_limits` (FETCHING pool).
        let local_png = dir.path().join("local.png");
        let rgba = [20u8, 180, 90, 255].repeat(4 * 4);
        std::fs::write(&local_png, rune::encode_png_rgba8(4, 4, &rgba).unwrap()).unwrap();

        let mut pane = Pane::new(Location::Local(dir.path().to_path_buf()));
        pane.entries = vec![file_entry(
            "local.png",
            Some(std::fs::metadata(&local_png).unwrap().len()),
        )];
        pane.moves = 1;
        pane.version = 1;

        let mut store = ThumbStore::default();
        store.start(ImageCache::new(Arc::new(|| {})), Arc::new(|| {}));

        // 1. Start a remote thumbnail that fails on first attempt, then succeeds after retry_failed.
        let rkey = RemoteThumbKey {
            scope: "gdrive:user@example.com".into(),
            item_id: "file-123".into(),
            revision: "rev-1".into(),
            scaled_px: 96,
        };
        assert!(store.start_remote_thumb(rkey.clone(), |_| Err(ImageError("network 503".into()))));
        assert!(matches!(store.lookup_remote(&rkey), ThumbLookup::Pending));

        let start = Instant::now();
        while !store.remote_settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(store.remote_settled());
        assert!(store.has_remote_failed(&rkey));
        assert_eq!(store.remote_error(&rkey), Some("network 503"));
        assert!(matches!(store.lookup_remote(&rkey), ThumbLookup::Unavailable));

        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="96" height="96"><rect width="96" height="96" fill="#369"/></svg>"##;
        assert!(store.retry_failed(&rkey, move |_| Ok(Arc::from(&svg[..]))));
        let start = Instant::now();
        while !store.remote_settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(store.remote_settled());
        assert!(!store.has_remote_failed(&rkey));
        assert!(matches!(store.lookup_remote(&rkey), ThumbLookup::Ready(_)));

        // evict_and_retry replaces a ready entry cleanly, and clear_remote drops it.
        let svg2 = br##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48" fill="#963"/></svg>"##;
        assert!(store.evict_and_retry(&rkey, move |_| Ok(Arc::from(&svg2[..]))));
        let start = Instant::now();
        while !store.remote_settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(store.lookup_remote(&rkey), ThumbLookup::Ready(_)));

        // 2. Fill remote FETCHING workers with blocked jobs and verify local DECODING settles promptly.
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let gate_rx = Arc::new(std::sync::Mutex::new(gate_rx));
        for i in 0..4 {
            let k = RemoteThumbKey {
                scope: "gdrive:user@example.com".into(),
                item_id: format!("slow-{i}"),
                revision: "1".into(),
                scaled_px: 96,
            };
            let rx = Arc::clone(&gate_rx);
            store.start_remote_thumb(k, move |_| {
                let _ = rx.lock().unwrap().recv_timeout(Duration::from_secs(3));
                Err(ImageError("cancelled".into()))
            });
        }

        store.demand.set_visible_items(0, 1, 96, 4, 1, 0..1);
        store.sync_panes(std::slice::from_ref(&pane), MissingCodecs::default());
        let start = Instant::now();
        while !store.settled() && start.elapsed() < Duration::from_secs(2) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            store.settled(),
            "local thumbnail decoding must settle while remote FETCHING workers are blocked"
        );
        let local_key = key_for(&pane.entries[0], local_png, 96);
        assert!(matches!(store.lookup(&local_key), ThumbLookup::Ready(_)));

        for _ in 0..4 {
            let _ = gate_tx.send(());
        }
        let start = Instant::now();
        while !store.remote_settled() && start.elapsed() < Duration::from_secs(3) {
            store.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        store.clear_remote();
        assert!(matches!(store.lookup_remote(&rkey), ThumbLookup::Unavailable));
    }

    #[test]
    #[ignore = "benchmark"]
    fn thumbnails_batch_cost() {
        let dir = TempDir::new("bench-batch-32");
        let (w, h) = (1600u32, 1200u32);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let mut paths = Vec::with_capacity(32);
        for i in 0..32u32 {
            for y in 0..h {
                for x in 0..w {
                    let idx = ((y * w + x) * 4) as usize;
                    buf[idx] = ((x + i * 19) & 255) as u8;
                    buf[idx + 1] = ((y + i * 29) & 255) as u8;
                    buf[idx + 2] = (((x ^ y) + i * 13) & 255) as u8;
                    buf[idx + 3] = 255;
                }
            }
            let p = dir.path().join(format!("photo_{i:02}.png"));
            std::fs::write(&p, rune::encode_png_rgba8(w, h, &buf).unwrap()).unwrap();
            paths.push(p);
        }
        let run_once = || {
            let cache = ImageCache::new(Arc::new(|| {}));
            let t = Instant::now();
            let imgs: Vec<Image> = paths.iter().map(|p| cache.file_scaled_with_limits(p, 160.0, 1.0, image_limits())).collect();
            loop {
                if imgs.iter().all(Image::is_ready) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            assert!(imgs.iter().all(|im| im.error().is_none()));
            ms
        };
        let _ = run_once();
        let mut samples: Vec<f64> = (0..5).map(|_| run_once()).collect();
        samples.sort_by(f64::total_cmp);
        println!("thumbnails_batch_cost: 32 x 1600x1200 PNG -> 160px, {:.1} ms best, {:.1} ms median of 5", samples[0], samples[2]);
    }
}
