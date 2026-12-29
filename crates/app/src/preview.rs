//! The quick look at an image, a text file, a PDF, a video or an audio file: Space on an image
//! in a pane shows it over the whole window, as large as it fits, with Rune's zoom bar under it;
//! on a text, code or Markdown file, it shows the file on a sheet (see [`crate::preview_text`]);
//! on a PDF, its pages (see [`crate::preview_pdf`]); on a video, the video playing; on an audio
//! file, its name, playing. Left and Right, and the arrows at the sides, step through the
//! pane's files that have a preview (only the selected ones when the cursor is in a selection of
//! several); Space and Esc close it, Enter and Abrir open the file in its program.
//!
//! An image on this computer decodes on Rune's worker straight from its path. One in a cloud or
//! on a server is read into memory on a thread first, then decodes from there. A text file is
//! read and made ready on a thread wherever it is; a PDF is read on a thread wherever it is, then
//! drawn on a thread of its own. The newest file asked for wins: a read for one left behind
//! stops, and what it brings is dropped.
//!
//! On Windows, an image on this computer Rune can't show (HEIC/AVIF without a runtime codec,
//! camera RAW, over 8192 pixels a side) shows the large thumbnail Windows makes of it instead,
//! when Windows can make one.
//!
//! A video or an audio file plays with Rune's player (Media Foundation on Windows, AVFoundation
//! on macOS, GStreamer on Linux), with sound, as it opens: one on this computer from its path,
//! one in a cloud or on a server read into memory first, up to [`CAP`]. Closing the preview or
//! stepping away stops it.

use std::cell::Cell;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use openexplorer_i18n::{t, tr};
use rune::{Align, ByteStream, Cursor, El, Image, ImageCache, ImageLimits, Key, KeyEvent, MediaStream, Mods, Player, PlayerState, SurfaceFit, Tx, Waker, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview, Slider, Spinner, image_zoom};

use crate::layout::PICKER_PANE;
use crate::model::{Entry, Kind, Location, format_date, format_size, shown};
use crate::preview_pdf::{self, Zoom};
use crate::preview_text::{self, Doc, Form};
use crate::{Msg, State, icons, ui};

pub(crate) mod find;
#[cfg(test)]
mod find_tests;
mod lightbox;
mod media;
mod print;
mod scrubber;
#[cfg(test)]
mod tests;
mod tiff;
mod waveform;

pub(crate) use find::{ACTIVE_KEY as FIND_ACTIVE_KEY, FindResult, arrived as arrived_find, pdf_highlights, scene_open as scene_open_find};
pub use lightbox::layer;
use media::start_media;
pub use media::{arrived_media, arrived_media_info, arrived_stream};
pub(crate) use print::{can_print, print_current};
#[cfg(not(target_os = "macos"))]
pub use print::printed;
pub(crate) use scrubber::set_scene_scrub;
use tiff::decode_tiff_for_cache;
#[cfg(test)]
use tiff::decode_tiff_to_png;
pub(crate) use tiff::{encode_rgba_for_cache, is_tiff_bytes, is_tiff_path, load_tiff_bytes, load_tiff_file};
pub use waveform::arrived as arrived_waveform;

/// The most bytes read of an image in a cloud or on a server (or a file here this big), or of a
/// PDF anywhere: past it, the preview says it's too large instead. A text file's is
/// [`preview_text::CAP`].
pub const CAP: u64 = 64 << 20;

/// Save-dialog checkbox identifier for opening the saved WebP file afterward.
pub const CB_OPEN_AFTER_SAVE: &str = "open_after_save";

/// From the window's top to the header, and from the bottom to the counter (Rune's zoom bar sits
/// as far up from the bottom).
pub(crate) const EDGE: f32 = 12.0;

thread_local! {
    /// The window's longer side in points and its scale, as the preview last showed in it: what
    /// an SVG is drawn for. A first preview takes this guess.
    static VIEWPORT: Cell<(f32, f32)> = const { Cell::new((1600.0, 1.0)) };
}

/// What every preview shares: the decoder, made in `setup`, and the number of the latest image
/// asked for, which a read on a thread checks to stop once it's no longer wanted.
#[derive(Default)]
pub struct Previews {
    images: Option<ImageCache>,
    latest: Arc<AtomicU64>,
    /// System `libheif` was already seen missing in this process, so subsequent HEIF/HEIC files
    /// skip decoding/downloading and go straight to Windows' thumbnail or the fallback card.
    pub(crate) heif_unavailable: bool,
    /// Runtime AV1/AVIF codec was already seen missing in this process, so subsequent AVIF files
    /// skip decoding/downloading and go straight to Windows' thumbnail or the fallback card.
    pub(crate) avif_unavailable: bool,
    /// Shared client for `rune_kit::math` off-thread WebAssembly LaTeX rendering.
    math: rune_kit::math::Client,
    /// Whether a Markdown document has awakened the math engine during the active preview.
    math_used: bool,
    /// Monotonic counter bumped whenever background math renders finish (`markdown_table` invalidation).
    math_gen: u64,
    /// Bounded `ThumbnailStripPool` shared across video scrub previews.
    scrub_pool: Option<scrubber::ScrubPool>,
    scrub_seq: u64,
}

impl Previews {
    pub fn start(&mut self, images: ImageCache) {
        self.images = Some(images);
    }

    /// Connects the window waker so finished background math renders trigger a frame.
    pub fn set_math_waker(&self, waker: Waker) {
        self.math.set_waker(waker);
    }

    /// Monotonic counter bumped whenever background math renders finish.
    pub(crate) fn math_gen(&self) -> u64 {
        self.math_gen
    }

    fn ensure_scrub_pool(&mut self) -> &scrubber::ScrubPool {
        self.scrub_pool.get_or_insert_with(scrubber::ScrubPool::new)
    }

    pub(crate) fn next_scrub_ids(&mut self) -> (rune::ThumbnailAssetId, rune::StripScopeId) {
        self.scrub_seq = self.scrub_seq.wrapping_add(1).max(1);
        // Reuse one scope for the single active lightbox so Rune's internal `scopes` map never grows.
        (rune::ThumbnailAssetId::new(self.scrub_seq), rune::StripScopeId::new(1))
    }

    pub(crate) fn trim_scrub_memory(&self) {
        if let Some(pool) = &self.scrub_pool {
            pool.trim_memory();
        }
    }

    pub(crate) fn missing_codecs(&self) -> crate::thumbnails::MissingCodecs {
        crate::thumbnails::MissingCodecs {
            heif: self.heif_unavailable,
            avif: self.avif_unavailable,
        }
    }

    pub(crate) fn merge_missing_codecs(&mut self, missing: crate::thumbnails::MissingCodecs) {
        self.heif_unavailable |= missing.heif;
        self.avif_unavailable |= missing.avif;
    }

    pub(crate) fn images(&self) -> Option<&ImageCache> {
        self.images.as_ref()
    }

    /// A new number for a document shown on the text sheet without a file (see
    /// [`crate::licenses`]): a read on its way for a file stops.
    pub fn number(&self) -> u64 {
        self.latest.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// The preview open: the pane it was opened from and the files it steps through.
pub struct Lightbox {
    pane: usize,
    /// Where the pane was as it opened, which every image here is in.
    loc: Location,
    items: Vec<Entry>,
    at: usize,
    /// The number the image shown was asked under (see [`Previews::latest`]).
    seq: u64,
    /// The pane's moves as it opened (`Pane::moves`): once it moves on, the preview closes, so
    /// Abrir never acts in another folder.
    moves: u64,
    /// Steps go through the selection, moving only the cursor: a click would collapse it.
    selection: bool,
    shown: Shown,
    /// The image had decoded at the last `poll`.
    landed: bool,
    /// Windows was asked for this image's thumbnail: it isn't asked twice.
    asked_shell: bool,
    /// Rune was asked for this image scaled down to [`MAX_SIDE`] (see [`BIG`]): it isn't asked
    /// twice.
    scaled: bool,
    /// A text file's read is on its way (not on the simulated drive, which reads none).
    reading: bool,
    /// Whether text files show full width, once the header's button chose; until then, as
    /// their type opens ([`Form::wide`]). For as long as the preview stays open.
    wide: Option<bool>,
    /// The text's size, an index of [`preview_text::LEVELS`], for as long as it stays open.
    level: usize,
    /// How large a PDF's pages show, for as long as it stays open.
    pdf_zoom: Zoom,
    /// Every file it steps through is an image: the arrows say image, as before text files had
    /// a preview.
    images: bool,
    /// Sound level chosen in the media bar (`0.0..=1.0`), kept while stepping through files.
    volume: f32,
    /// Whether sound was muted in the media bar, kept while stepping through files.
    muted: bool,
    /// Last playing state, quantized position (1/30 s), duration (1/10 s) and sound presence drawn.
    media_stamp: (bool, i64, Option<i64>, Option<bool>),
    /// 90-degree orientation and Fill/Fit toggle state (`R2.6b`).
    pub transform: crate::preview_svg::PreviewTransform,
    /// Cached rotated RGBA images for `(seq, 1..=3)` quarter turns so frames never re-rotate.
    rotated_cache: (u64, [Option<Image>; 3]),
    /// Whether the Save WebP dialog checked "Open after saving".
    open_after_save: bool,
    /// Bounded (`<= 2`) adjacent local images prefetched after the active image lands.
    prefetch: Vec<Prefetched>,
    /// In-preview `FindBar` state (text, code, Markdown and PDF previews).
    pub(crate) find: find::FindState,
    /// Container metadata probed off the UI thread for the active media file.
    media_info: Option<crate::media_probe::MediaMetadata>,
    media_info_loading: bool,
    /// Interactive audio waveform state (`WaveformBuilder` / `WaveformMipmap`).
    waveform: waveform::AudioWaveform,
    /// Video timeline hover/scrub thumbnail state (`ThumbnailStripPool`).
    scrubber: scrubber::VideoScrubber,
}

struct Prefetched {
    idx: usize,
    path: PathBuf,
    pane_version: u64,
    entry_stamp: (Option<u64>, Option<SystemTime>),
    font: crate::settings::TextFont,
    image: Image,
}

enum Shown {
    /// Its bytes are on their way (or nothing reads them here: the simulated drive).
    Loading,
    /// Windows' thumbnail of a file here is on its way; if it has none, why there's no picture.
    Shell(String),
    /// Decoding, or decoded.
    Image(Image),
    /// A text file, ready.
    Doc(Doc),
    /// A PDF, opening on its thread or open.
    Pdf(Box<preview_pdf::Doc>),
    /// A video or an audio file, opening or playing (`is_audio` tells which).
    Media(Player),
    /// A macOS Quick Look preview of `.docx`, `.xlsx`, or `.pages`.
    Office(Box<crate::preview_office::OfficePreview>),
    /// No picture, and why.
    Failed(String),
}

/// Whether Space previews `e`: an image, a text file, a PDF, a video or audio file, or (on macOS
/// / Windows Shell preview handlers) an Office/supported document.
fn previewable(e: &Entry) -> bool {
    e.kind() == Kind::Image
        || preview_text::form(e).is_some()
        || preview_pdf::is_pdf(e)
        || is_media(e)
        || ((crate::preview_office::is_supported() || win_supports_entry(e)) && crate::preview_office::is_office_entry(e))
}

fn win_supports_entry(e: &Entry) -> bool {
    #[cfg(windows)]
    {
        let mut buf = [0u8; 8];
        e.ext_ascii_lower(&mut buf).is_some_and(crate::win_preview::WinPreviewHost::supports_extension)
    }
    #[cfg(not(windows))]
    {
        let _ = e;
        false
    }
}

#[cfg(windows)]
fn win_supports_path(path: &Path) -> bool {
    path.extension()
        .and_then(|x| x.to_str())
        .is_some_and(crate::win_preview::WinPreviewHost::supports_extension)
}

#[cfg(windows)]
fn win_office_preview(
    source: crate::preview_office::OfficeSource,
    waker: Option<Waker>,
) -> crate::preview_office::OfficePreview {
    crate::preview_office::register_windows_backend(crate::win_preview::attach_office_host);
    crate::preview_office::OfficePreview::new(source).with_waker(waker)
}

fn make_office_preview(
    source: crate::preview_office::OfficeSource,
    waker: Option<Waker>,
) -> crate::preview_office::OfficePreview {
    #[cfg(windows)]
    {
        win_office_preview(source, waker)
    }
    #[cfg(not(windows))]
    {
        crate::preview_office::OfficePreview::new(source).with_waker(waker)
    }
}

/// Whether `e` is a video or an audio file.
fn is_media(e: &Entry) -> bool {
    matches!(e.kind(), Kind::Video | Kind::Audio)
}

/// The formats this build decodes: standard web/desktop images, JPEG XL, OpenEXR, and
/// HEIF/HEIC and AVIF (via OS-native / runtime codecs; when unavailable, `tick` falls back to
/// Windows' thumbnail on a local file or says the format has no preview). Other images (RAW)
/// show why there's no preview, and nothing is downloaded for them; on Windows, one here shows
/// Windows' thumbnail. RAW files stay away from the decoder even when shaped like a TIFF (NEF, ARW,
/// DNG): it would show the small picture inside, or the sensor's data, as if it were the photo.
fn decodes(e: &Entry) -> bool {
    let mut buf = [0u8; 8];
    matches!(e.ext_ascii_lower(&mut buf), Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "bmp" | "heic" | "heif" | "ico" | "svg" | "svgz" | "tif" | "tiff" | "avif" | "jxl" | "exr"))
}

fn entry_modified_secs(e: &Entry) -> Option<u64> {
    e.modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs())
}

fn is_heif(e: &Entry) -> bool {
    let mut buf = [0u8; 8];
    matches!(e.ext_ascii_lower(&mut buf), Some("heic" | "heif"))
}

fn is_avif(e: &Entry) -> bool {
    let mut buf = [0u8; 8];
    matches!(e.ext_ascii_lower(&mut buf), Some("avif"))
}

/// Why a file over `cap` bytes has no preview.
pub(crate) fn too_large(cap: u64) -> String {
    tr!("preview.too_large", size = cap >> 20)
}

/// Rune decodes no image wider or taller than this whole (rune-image's `MAX_SIDE`): a larger one
/// it scales down to it as it decodes (see [`BIG`]).
const MAX_SIDE: usize = 8192;

/// Why an image that didn't decode has no preview, from the size its header gives: too many
/// pixels, or unreadable.
fn undecoded(size: imagesize::ImageResult<imagesize::ImageSize>) -> String {
    if too_wide(&size) { t!("preview.too_many_pixels").into() } else { t!("preview.couldnt_read_this_image").into() }
}

fn too_wide(size: &imagesize::ImageResult<imagesize::ImageSize>) -> bool {
    size.as_ref().is_ok_and(|s| s.width > MAX_SIDE || s.height > MAX_SIDE)
}

/// What Rune may read of an image too wide for it, to show it scaled down to [`MAX_SIDE`]: a JPEG
/// or a PNG of up to 1 GP, which it scales as it decodes; the formats it decodes whole first
/// (WebP, AVIF, BMP, interlaced PNG) stay within its 256 MiB, 64 MP. Only files up to [`CAP`]
/// get here. Larger still: Windows' thumbnail, or why not. Scaled, an animation shows its first
/// frame, so only an image too wide comes here.
const BIG: ImageLimits = ImageLimits::new().with_max_source_side(1 << 20).with_max_source_pixels(1 << 30);

/// Whether a read for file `seq` goes on with `bytes` read: not once a newer file was asked
/// for (or the preview closed), nor past `cap`.
fn keep_going(latest: &AtomicU64, seq: u64, bytes: u64, cap: u64) -> bool {
    latest.load(Ordering::Relaxed) == seq && bytes <= cap
}

/// Why a read stopped: over `cap`, or nothing to say when it is no longer wanted.
fn stopped(latest: &AtomicU64, seq: u64, cap: u64) -> String {
    if latest.load(Ordering::Relaxed) == seq { too_large(cap) } else { String::new() }
}

/// Space on pane `p`: the preview of the image, text file, PDF, video or audio file its cursor is
/// on. False when the cursor isn't on one, and in Procurar pasta's pane, which has no room for it.
pub fn open(s: &mut State, p: usize) -> bool {
    if p == PICKER_PANE {
        return false;
    }
    let pane = &s.panes[p];
    let Some(cursor) = pane.cursor.as_deref() else { return false };
    // The cursor in a selection of several: the selection's files. Else all the pane's, in the
    // order it shows them. The cursor on what has no preview (a folder, a zip) isn't among them.
    let selection = pane.selected.len() >= 2 && pane.selected.contains(cursor);
    let expanded_details = pane.shown_mode() == crate::model::ViewMode::Details
        && s.settings.expandable_folders
        && pane.expand.has_expanded()
        && !pane.expand.rows.is_empty();
    let (loc, items, at) = if expanded_details {
        let Some(target_loc) = pane.expand.rows.iter().find_map(|r| match r {
            crate::expand::VisibleRow::Item { key, parent_loc, entry, .. }
                if key == cursor && previewable(entry) =>
            {
                Some(parent_loc.clone())
            }
            _ => None,
        }) else {
            return false;
        };
        let mut items = Vec::new();
        let mut at = None;
        for r in &pane.expand.rows {
            let crate::expand::VisibleRow::Item { key, parent_loc, entry, .. } = r else { continue };
            if *parent_loc == target_loc && previewable(entry) && (!selection || pane.selected.contains(key)) {
                if key == cursor {
                    at = Some(items.len());
                }
                items.push(entry.clone());
            }
        }
        let Some(at) = at else { return false };
        (target_loc, items, at)
    } else {
        let items: Vec<Entry> = pane
            .entries
            .iter()
            .filter(|e| previewable(e) && (!selection || pane.selected.contains(&e.id)))
            .cloned()
            .collect();
        let Some(at) = items.iter().position(|e| e.id == cursor) else { return false };
        (pane.loc.clone(), items, at)
    };
    let images = items.iter().all(|e| e.kind() == Kind::Image);
    let lightbox = Lightbox {
        pane: p,
        loc,
        items,
        at,
        seq: 0,
        moves: pane.moves,
        selection,
        shown: Shown::Loading,
        landed: false,
        asked_shell: false,
        scaled: false,
        reading: false,
        wide: None,
        level: preview_text::NORMAL,
        pdf_zoom: Zoom::Open,
        images,
        volume: 1.0,
        muted: false,
        media_stamp: (false, 0, None, None),
        transform: crate::preview_svg::PreviewTransform::new(),
        rotated_cache: (0, [None, None, None]),
        open_after_save: false,
        prefetch: Vec::new(),
        find: find::FindState::default(),
        media_info: None,
        media_info_loading: false,
        waveform: Default::default(),
        scrubber: Default::default(),
    };
    let current_loc = lightbox.loc.clone();
    let current_entry = lightbox.items[lightbox.at].clone();
    s.preview = Some(lightbox);
    s.preview_zoom.reset();
    crate::actions::record_recent_entry(s, &current_loc, &current_entry);
    start(s);
    true
}

fn cloud_emit(s: &State) -> impl Fn(Msg) + Send + Sync + 'static {
    let outbox = s.outbox.clone();
    let waker = s.waker.clone();
    move |msg: Msg| {
        let _ = outbox.send(msg);
        if let Some(w) = &waker {
            w();
        }
    }
}

fn cloud_image_key(
    domain: &[u8],
    scope: &str,
    item_key: &str,
    e: &Entry,
    is_svg: bool,
    max_side: u32,
    text_font: crate::settings::TextFont,
) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(scope.as_bytes());
    hasher.update([0]);
    hasher.update(item_key.as_bytes());
    hasher.update([0]);
    hasher.update(e.size.unwrap_or(0).to_le_bytes());
    hasher.update(entry_modified_secs(e).unwrap_or(0).to_le_bytes());
    if let Some(md5) = &e.md5 {
        hasher.update(md5.as_bytes());
    }
    hasher.update([u8::from(is_svg)]);
    if is_svg {
        hasher.update(max_side.to_le_bytes());
        hasher.update([match text_font {
            crate::settings::TextFont::System => 0u8,
            crate::settings::TextFont::Inter => 1u8,
        }]);
    }
    hasher.finalize().into()
}

fn prepare_remote_image_bytes(
    bytes: Vec<u8>,
    max_side: u32,
    text_font: crate::settings::TextFont,
    is_svg_item: bool,
    limits: ImageLimits,
) -> Result<Arc<[u8]>, rune::ImageError> {
    let max_encoded = usize::try_from(limits.max_encoded_bytes()).unwrap_or(usize::MAX);
    if is_tiff_bytes(&bytes) {
        let wide = too_wide(&imagesize::blob_size(&bytes));
        return if wide {
            decode_tiff_for_cache(&bytes, 1 << 20, 1 << 30, Some(MAX_SIDE as u32), max_encoded)
        } else {
            decode_tiff_for_cache(&bytes, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None, max_encoded)
        };
    }
    if (is_svg_item && crate::preview_svg::is_svg_bytes(&bytes)) || crate::preview_svg::is_svg_xml_bytes(&bytes) {
        return crate::preview_svg::rasterize_svg_for_cache(&bytes, max_side, text_font, limits, max_encoded);
    }
    Ok(Arc::from(bytes))
}

fn start_cloud_image(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(images) = &s.previews.images else { return };
    let text_font = s.settings.font;
    let is_svg_item = crate::preview_svg::is_svg_entry(&e);
    let (side, scale) = VIEWPORT.with(Cell::get);
    let max_side = (side * scale).round().clamp(1.0, 4096.0) as u32;
    let limits = ImageLimits::new().with_max_encoded_bytes(CAP);
    let latest = s.previews.latest.clone();
    match &loc {
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(&loc, &e).map(str::to_string) else { return };
            let file = crate::actions::drive_file(&e);
            let key = cloud_image_key(b"oe-cloud-drive-v1\0", &email, &file.id, &e, is_svg_item, max_side, text_font);
            let account = crate::AccountRef::of(s, &email);
            let emit = cloud_emit(s);
            let img = images.fetch_keyed_with_limits(key, limits, move |_| {
                let drive = account.open(&emit).map_err(rune::ImageError)?;
                let bytes = read_drive(&drive, &file, &latest, seq, CAP).map_err(rune::ImageError)?;
                prepare_remote_image_bytes(bytes, max_side, text_font, is_svg_item, limits)
            });
            if let Some(lb) = &mut s.preview {
                lb.shown = Shown::Image(img);
            }
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(&loc, &e) else { return };
            let key = cloud_image_key(b"oe-cloud-server-v1\0", &server.id, &path, &e, is_svg_item, max_side, text_font);
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            let img = images.fetch_keyed_with_limits(key, limits, move |_| {
                let bytes = read_server(&pool, &server, &path, &latest, seq, CAP).map_err(rune::ImageError)?;
                prepare_remote_image_bytes(bytes, max_side, text_font, is_svg_item, limits)
            });
            if let Some(lb) = &mut s.preview {
                lb.shown = Shown::Image(img);
            }
        }
        _ => {}
    }
}

fn load_local_image(
    images: &ImageCache,
    e: &Entry,
    path: PathBuf,
    text_font: crate::settings::TextFont,
) -> Image {
    let size = e.size.unwrap_or(0);
    let modified_secs = entry_modified_secs(e);
    if is_tiff_path(&path) {
        load_tiff_file(
            images,
            path,
            size,
            modified_secs,
            MAX_SIDE as u32,
            (MAX_SIDE * MAX_SIDE) as u64,
            None,
            ImageLimits::new(),
        )
    } else if crate::preview_svg::is_svg_path(&path) || crate::preview_svg::is_svg_entry(e) {
        let (side, scale) = VIEWPORT.with(Cell::get);
        let max_side = (side * scale).round().clamp(1.0, 4096.0) as u32;
        crate::preview_svg::load_svg_file(
            images,
            path,
            size,
            modified_secs,
            max_side,
            text_font,
            ImageLimits::new(),
        )
    } else {
        let (side, scale) = VIEWPORT.with(Cell::get);
        images.file(path, side, scale)
    }
}

fn prefetch_neighbors(s: &mut State) {
    let Some(images) = s.previews.images.as_ref() else { return };
    let Some(lb) = &mut s.preview else { return };
    let n = lb.items.len();
    if n < 2 || !matches!(lb.loc, Location::Local(_) | Location::Found(_)) {
        lb.prefetch.clear();
        return;
    }
    let next_idx = (lb.at + 1) % n;
    let prev_idx = (lb.at + n - 1) % n;
    let targets = [next_idx, prev_idx];
    let count = if next_idx == prev_idx { 1 } else { 2 };
    let pane = &s.panes[lb.pane];
    let pane_version = pane.version;
    let same_loc = pane.loc == lb.loc;
    let text_font = s.settings.font;
    let heif_unavailable = s.previews.heif_unavailable;
    let avif_unavailable = s.previews.avif_unavailable;
    let old = std::mem::take(&mut lb.prefetch);
    let mut kept = Vec::with_capacity(count);
    for &idx in &targets[..count] {
        if same_loc
            && let Some(live) = pane.entry(&lb.items[idx].id)
        {
            lb.items[idx].size = live.size;
            lb.items[idx].modified = live.modified;
        }
        let e = &lb.items[idx];
        if e.kind() != Kind::Image
            || !decodes(e)
            || (heif_unavailable && is_heif(e))
            || (avif_unavailable && is_avif(e))
            || e.size.is_some_and(|sz| sz > CAP)
        {
            continue;
        }
        let Some(path) = lb.loc.local_path(e) else { continue };
        let entry_stamp = (e.size, e.modified);
        if let Some(pos) = old.iter().position(|p| p.idx == idx) {
            let prev = &old[pos];
            if prev.path == path
                && prev.font == text_font
                && prev.pane_version == pane_version
                && prev.entry_stamp == entry_stamp
                && prev.image.error().is_none()
            {
                kept.push(Prefetched {
                    idx,
                    path,
                    pane_version,
                    entry_stamp,
                    font: text_font,
                    image: prev.image.clone(),
                });
                continue;
            }
            images.evict(prev.image.id());
        }
        let image = load_local_image(images, e, path.clone(), text_font);
        kept.push(Prefetched { idx, path, pane_version, entry_stamp, font: text_font, image });
    }
    lb.prefetch = kept;
}

/// Asks for the file the preview is on: an image from its path on this computer, read from its
/// cloud or server via `ImageCache::fetch_keyed_with_limits`; a text file or a PDF read wherever
/// it is; a video or an audio file played. Before `setup` there's no decoder yet, nor a waker for
/// a read's answer (a scene): it waits, and `setup` asks again.
pub fn start(s: &mut State) {
    let seq = s.previews.latest.fetch_add(1, Ordering::Relaxed) + 1;
    let scene_scrub = s.preview.as_ref().and_then(|lb| {
        matches!(lb.shown, Shown::Loading).then_some(lb.scrubber.scene_scrub_frac).flatten()
    });
    scrubber::release(s);
    let Some(lb) = &mut s.preview else { return };
    if let Some(frac) = scene_scrub {
        lb.scrubber.scene_scrub_frac = Some(frac);
    }
    // The sound of the file left behind stops at once, whatever still holds its player.
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    if let Shown::Office(office) = &mut lb.shown {
        office.cleanup();
    }
    lb.seq = seq;
    lb.landed = false;
    lb.reading = false;
    lb.scaled = false;
    lb.media_stamp = (false, 0, None, None);
    lb.media_info = None;
    lb.media_info_loading = false;
    lb.waveform.cancel();
    lb.transform.reset();
    lb.rotated_cache = (seq, [None, None, None]);
    lb.open_after_save = false;
    let mut e = lb.items[lb.at].clone();
    let loc = lb.loc.clone();
    lb.find.reset_results();
    if preview_text::form(&e).is_none() && !preview_pdf::is_pdf(&e) {
        lb.find.open = false;
    }
    if matches!(loc, Location::Local(_) | Location::Found(_))
        && s.panes[lb.pane].loc == loc
        && let Some(live) = s.panes[lb.pane].entry(&e.id)
    {
        e.size = live.size;
        e.modified = live.modified;
        lb.items[lb.at].size = live.size;
        lb.items[lb.at].modified = live.modified;
    }
    if let Some(form) = preview_text::form(&e) {
        return start_text(s, e, form, loc, seq);
    }
    if preview_pdf::is_pdf(&e) {
        return start_pdf(s, e, loc, seq);
    }
    if is_media(&e) {
        return start_media(s, e, loc, seq);
    }
    if (crate::preview_office::is_supported() || win_supports_entry(&e)) && crate::preview_office::is_office_entry(&e) {
        return start_office(s, e, loc, seq);
    }
    let can_decode = decodes(&e)
        && !(s.previews.heif_unavailable && is_heif(&e))
        && !(s.previews.avif_unavailable && is_avif(&e));
    let Some(lb) = &mut s.preview else { return };
    let here = matches!(loc, Location::Local(_) | Location::Found(_));
    lb.shown = if !can_decode {
        let why = t!("preview.no_preview_for_this_format").into();
        if cfg!(windows) && here { Shown::Shell(why) } else { Shown::Failed(why) }
    } else if e.size.is_some_and(|n| n > CAP) {
        if cfg!(windows) && here { Shown::Shell(too_large(CAP)) } else { Shown::Failed(too_large(CAP)) }
    } else {
        Shown::Loading
    };
    lb.asked_shell = matches!(lb.shown, Shown::Shell(_));
    if !matches!(lb.shown, Shown::Loading | Shown::Shell(_)) {
        return;
    }
    let Some(images) = &s.previews.images else { return };
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            if let Some(path) = loc.local_path(&e) {
                if lb.asked_shell {
                    #[cfg(windows)]
                    if e.kind() != Kind::Image && win_supports_path(&path) {
                        lb.shown = Shown::Office(Box::new(win_office_preview(
                            crate::preview_office::OfficeSource::Local(path),
                            s.waker.clone(),
                        )));
                        return;
                    }
                    from_shell(s, path, seq);
                } else {
                    let pane_version = s.panes[lb.pane].version;
                    let entry_stamp = (e.size, e.modified);
                    let cached = lb.prefetch.iter().position(|p| p.idx == lb.at).and_then(|pos| {
                        let p = lb.prefetch.swap_remove(pos);
                        if p.path == path
                            && p.font == s.settings.font
                            && p.pane_version == pane_version
                            && p.entry_stamp == entry_stamp
                            && p.image.error().is_none()
                        {
                            Some(p.image)
                        } else {
                            images.evict(p.image.id());
                            None
                        }
                    });
                    lb.shown = Shown::Image(cached.unwrap_or_else(|| load_local_image(images, &e, path, s.settings.font)));
                }
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => {
            start_cloud_image(s, e, loc, seq);
        }
        Location::Mock(_) | Location::Computer => {}
    }
}

/// Reads remote file `e` in `loc` (Drive or server) on a background thread up to `cap`, runs
/// `transform` on its bytes (inside [`crate::catch_panic`]), and emits `to_msg(result)`. Marks
/// `lb.reading = true` and returns `true` when a read was started.
fn spawn_read_bytes<T: Send + 'static>(
    s: &mut State,
    e: &Entry,
    loc: &Location,
    seq: u64,
    cap: u64,
    transform: impl FnOnce(Vec<u8>) -> Result<T, String> + Send + 'static,
    to_msg: impl FnOnce(Result<T, String>) -> Msg + Send + 'static,
) -> bool {
    let (latest, doing) = (s.previews.latest.clone(), t!("preview.read_the_file"));
    match loc {
        Location::Drive { .. } | Location::DriveSearch(_) => {
            let Some(email) = crate::actions::item_account(loc, e).map(str::to_string) else { return false };
            let file = crate::actions::drive_file(e);
            let work = move |d: &openexplorer_gdrive::Drive| read_drive(d, &file, &latest, seq, cap).and_then(transform);
            crate::drive_task(s, &email, doing, work, to_msg);
        }
        Location::Server { server, .. } => {
            let Some(path) = crate::servers::path_of(loc, e) else { return false };
            let (pool, server) = (s.servers.pool.clone(), (**server).clone());
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || read_server(&pool, &server, &path, &latest, seq, cap).and_then(transform));
                emit(to_msg(result));
            });
        }
        Location::Local(_) | Location::Found(_) | Location::Mock(_) | Location::Computer => return false,
    }
    if let Some(lb) = &mut s.preview {
        lb.reading = true;
    }
    true
}

fn fail_preview(lb: &mut Lightbox, why: String) {
    lb.shown = Shown::Failed(why);
    lb.find.open = false;
    lb.find.reset_results();
}

/// Reads text file `e` in `loc` on a thread and makes it ready to show as `form` there: the
/// answer comes as [`Msg::PreviewDoc`]. One over [`preview_text::CAP`] isn't read.
fn start_text(s: &mut State, e: Entry, form: Form, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > preview_text::CAP) {
        fail_preview(lb, too_large(preview_text::CAP));
        return;
    }
    lb.shown = Shown::Loading;
    if s.previews.images.is_none() {
        return;
    }
    let lang = preview_text::language(&e);
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            let (latest, doing) = (s.previews.latest.clone(), t!("preview.read_the_file"));
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || {
                    preview_text::read_file(&path, &latest, seq).and_then(|b| preview_text::prepare(b, form, lang))
                });
                emit(Msg::PreviewDoc { seq, result });
            });
            if let Some(lb) = &mut s.preview {
                lb.reading = true;
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => {
            spawn_read_bytes(
                s,
                &e,
                &loc,
                seq,
                preview_text::CAP,
                move |b| preview_text::prepare(b, form, lang),
                move |result| Msg::PreviewDoc { seq, result },
            );
        }
        Location::Mock(_) | Location::Computer => {}
    }
}

/// Starts a macOS Quick Look preview for `.docx`, `.xlsx`, or `.pages` (local path directly, or
/// remote Drive/server bytes written to a temporary [`crate::preview_office::TempOfficeFile`]).
fn start_office(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > crate::preview_office::CAP) {
        lb.shown = Shown::Failed(too_large(crate::preview_office::CAP));
        return;
    }
    if !crate::preview_office::is_supported() && !win_supports_entry(&e) {
        lb.shown = Shown::Failed(t!("preview.office_unavailable").into());
        return;
    }
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            let office = make_office_preview(crate::preview_office::OfficeSource::Local(path), s.waker.clone());
            lb.shown = Shown::Office(Box::new(office));
            return;
        }
        Location::Mock(_) | Location::Computer => {
            lb.shown = Shown::Failed(t!("preview.office_unavailable").into());
            return;
        }
        Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => {
            lb.shown = Shown::Loading;
            if s.previews.images.is_none() {
                return;
            }
        }
    }
    let ext = e.ext().unwrap_or_default();
    spawn_read_bytes(
        s,
        &e,
        &loc,
        seq,
        crate::preview_office::CAP,
        move |bytes| crate::preview_office::TempOfficeFile::write(seq, &ext, &bytes),
        move |result| Msg::PreviewOffice { seq, result },
    );
}

/// Installs a downloaded temporary Office document into the active Quick Look preview, or drops
/// the temporary file immediately if the preview moved on or closed.
pub fn arrived_office(s: &mut State, seq: u64, result: Result<crate::preview_office::TempOfficeFile, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        drop(result);
        return;
    }
    lb.reading = false;
    lb.shown = match result {
        Ok(temp) => Shown::Office(Box::new(make_office_preview(
            crate::preview_office::OfficeSource::Temp(temp),
            s.waker.clone(),
        ))),
        Err(why) if why.is_empty() => Shown::Loading,
        Err(why) => Shown::Failed(why),
    };
}

/// Reads PDF `e` in `loc` on a thread, at most [`CAP`]: its bytes come as [`Msg::Preview`], and
/// [`arrived`] opens them. Never Windows' thumbnail.
fn start_pdf(s: &mut State, e: Entry, loc: Location, seq: u64) {
    let Some(lb) = &mut s.preview else { return };
    if e.size.is_some_and(|n| n > CAP) {
        fail_preview(lb, too_large(CAP));
        return;
    }
    lb.shown = Shown::Loading;
    if s.previews.images.is_none() {
        return;
    }
    match &loc {
        Location::Local(_) | Location::Found(_) => {
            let Some(path) = loc.local_path(&e) else { return };
            let (latest, doing) = (s.previews.latest.clone(), t!("preview.read_the_file"));
            crate::background(s, move |emit| {
                let result = crate::catch_panic(doing, || preview_text::read_capped(&path, &latest, seq, CAP));
                emit(Msg::Preview { seq, result });
            });
            if let Some(lb) = &mut s.preview {
                lb.reading = true;
            }
        }
        Location::Drive { .. } | Location::DriveSearch(_) | Location::Server { .. } => {
            spawn_read_bytes(s, &e, &loc, seq, CAP, Ok, move |result| Msg::Preview { seq, result });
        }
        Location::Mock(_) | Location::Computer => {}
    }
}

/// A Drive file's bytes, in 64 KB reads, until a newer file is wanted or it passes `cap`.
fn read_drive(d: &openexplorer_gdrive::Drive, file: &openexplorer_gdrive::DriveFile, latest: &AtomicU64, seq: u64, cap: u64) -> Result<Vec<u8>, String> {
    if !keep_going(latest, seq, 0, cap) {
        return Err(String::new());
    }
    let mut r = d.open_media(file, 0)?;
    let mut out = Vec::new();
    let mut buf = vec![0; 64 << 10];
    loop {
        let n = r.read(&mut buf).map_err(|e| format!("{}: {e}", file.name))?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        if !keep_going(latest, seq, out.len() as u64, cap) {
            return Err(stopped(latest, seq, cap));
        }
    }
}

/// A server's or cloud account's file, as [`read_drive`] reads one of Drive.
fn read_server(pool: &openexplorer_remote::Pool, server: &openexplorer_remote::Server, path: &str, latest: &AtomicU64, seq: u64, cap: u64) -> Result<Vec<u8>, String> {
    crate::servers::with(pool, server, |c| {
        // Taking a connection waits while the server's are all busy: a newer file may be
        // wanted by now.
        if !keep_going(latest, seq, 0, cap) {
            return Err(String::new());
        }
        let mut out = Vec::new();
        let got = c.download(path, &mut out, &mut |n| keep_going(latest, seq, n, cap));
        match got {
            _ if !keep_going(latest, seq, out.len() as u64, cap) => Err(stopped(latest, seq, cap)),
            Ok(()) => Ok(out),
            Err(e) => Err(e),
        }
    })
}

/// What a read on a thread brought for text file `seq`: ready to show, or why not. One for a
/// file left behind is dropped.
pub fn arrived_doc(s: &mut State, seq: u64, result: Result<Doc, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    lb.reading = false;
    match result {
        Ok(doc) => {
            if doc.is_markdown() || doc.is_markdown_table() {
                s.previews.math_used = true;
                s.previews.math.hold();
            }
            lb.shown = Shown::Doc(doc);
        }
        Err(e) => fail_preview(lb, e),
    }
    if matches!(lb.shown, Shown::Doc(_)) && lb.find.open && !lb.find.query.text.is_empty() {
        find::run_search(s, None);
    }
}

/// The text file the preview shows, ready.
pub(crate) fn doc(s: &State) -> Option<&Doc> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Doc(doc), .. }) => Some(doc),
        _ => None,
    }
}

/// The PDF the preview shows, opening or open.
pub(crate) fn pdf(s: &State) -> Option<&preview_pdf::Doc> {
    match &s.preview {
        Some(Lightbox { shown: Shown::Pdf(doc), .. }) => Some(doc),
        _ => None,
    }
}

/// PDF `seq`, while the preview shows it.
pub(crate) fn pdf_mut(s: &mut State, seq: u64) -> Option<&mut preview_pdf::Doc> {
    match &mut s.preview {
        Some(Lightbox { shown: Shown::Pdf(doc), seq: at, .. }) if *at == seq => Some(doc),
        _ => None,
    }
}

/// What PDF `seq`'s thread brought: its pages, or one drawn; or why it can't show. What comes
/// for a file left behind is dropped.
pub fn arrived_pdf(s: &mut State, seq: u64, got: preview_pdf::Got) {
    let Some(lb) = &mut s.preview else { return };
    let Some(images) = &s.previews.images else { return };
    if lb.seq != seq {
        return;
    }
    let Shown::Pdf(doc) = &mut lb.shown else { return };
    let opened_now = matches!(&got, preview_pdf::Got::Opened(Ok(_)));
    let text_ready = matches!(&got, preview_pdf::Got::TextIndex(_));
    if let Err(why) = doc.arrived(got, images) {
        fail_preview(lb, why);
        return;
    }
    if opened_now && lb.find.open {
        doc.request_text();
        lb.find.searching = !lb.find.query.text.is_empty();
    } else if text_ready && lb.find.open && !lb.find.query.text.is_empty() {
        find::run_search(s, None);
    }
}

/// PDF `seq`'s pages in view are now `pages`: what they lack is asked for.
pub(crate) fn pdf_visible(s: &mut State, seq: u64, pages: std::ops::Range<usize>) {
    if let Some(lb) = &mut s.preview
        && lb.seq == seq
        && let Shown::Pdf(doc) = &mut lb.shown
    {
        doc.visible(pages, lb.pdf_zoom);
    }
}

/// The PDF's pages a step larger (`by` 1), smaller (-1), or at 100% (0).
pub(crate) fn zoom_pdf(s: &mut State, by: i32) {
    let Some(lb) = &mut s.preview else { return };
    let Shown::Pdf(doc) = &mut lb.shown else { return };
    let to = if by == 0 { Some(100) } else { preview_pdf::step(doc.percent(lb.pdf_zoom), by) };
    let Some(to) = to else { return };
    doc.zooming(lb.pdf_zoom);
    lb.pdf_zoom = Zoom::Percent(to);
}

/// For a scene: the PDF in the preview shows at `percent`, scrolled sideways to its right end.
pub(crate) fn pdf_scene_zoom(s: &mut State, percent: u32) {
    if let Some(lb) = &mut s.preview {
        lb.pdf_zoom = Zoom::Percent(percent);
    }
    preview_pdf::scroll_sideways_once(100_000.0);
}

/// The text's size a step up (`by` 1), down (-1), or back to 100% (0).
pub(crate) fn zoom_text(s: &mut State, by: i32) {
    let Some(lb) = &mut s.preview else { return };
    lb.level = preview_text::step(lb.level, by);
}

/// Whether the file the preview is on shows full width: as chosen, else as its type opens.
fn wide(lb: &Lightbox) -> bool {
    lb.wide.unwrap_or_else(|| preview_text::form(&lb.items[lb.at]).is_some_and(Form::wide))
}

/// The header's button: text files the other width, from now until the preview closes; a
/// PDF's pages as wide as there's room for, or back as they opened.
pub(crate) fn toggle_width(s: &mut State) {
    let Some(lb) = &mut s.preview else { return };
    if preview_pdf::is_pdf(&lb.items[lb.at]) {
        if let Shown::Pdf(doc) = &mut lb.shown {
            doc.zooming(lb.pdf_zoom);
        }
        lb.pdf_zoom = if lb.pdf_zoom == Zoom::Width { Zoom::Open } else { Zoom::Width };
        return;
    }
    lb.wide = Some(!wide(lb));
}

/// What a read on a thread brought for image `seq`: decoded, or why not. One for an image left
/// behind is dropped.
pub fn arrived(s: &mut State, seq: u64, result: Result<Vec<u8>, String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    // A PDF's bytes: its own thread opens them and draws its pages.
    if preview_pdf::is_pdf(&lb.items[lb.at]) {
        let shown = match result {
            Ok(bytes) => Shown::Pdf(Box::new(preview_pdf::open(s, seq, bytes))),
            Err(e) => Shown::Failed(e),
        };
        if let Some(lb) = &mut s.preview {
            lb.reading = false;
            if let Shown::Failed(why) = shown {
                fail_preview(lb, why);
            } else {
                lb.shown = shown;
            }
        }
        return;
    }
    if let Shown::Shell(why) = &lb.shown {
        let Some(images) = &s.previews.images else { return };
        if let Some((w, h, px)) = result.ok().and_then(unpack) {
            lb.shown = Shown::Image(images.rgba(w, h, px));
        } else {
            #[cfg(windows)]
            if let Some(path) = lb.loc.local_path(&lb.items[lb.at])
                && win_supports_path(&path)
            {
                lb.shown = Shown::Office(Box::new(win_office_preview(
                    crate::preview_office::OfficeSource::Local(path),
                    s.waker.clone(),
                )));
                return;
            }
            lb.shown = Shown::Failed(why.clone());
        }
        // `tick` sees it decoded, as it saw the image Rune refused.
        lb.landed = false;
        return;
    }
    let text_font = s.settings.font;
    let is_svg_item = crate::preview_svg::is_svg_entry(&lb.items[lb.at]);
    lb.shown = match result {
        Ok(bytes) => match (&s.previews.images, imagesize::blob_size(&bytes)) {
            // Too many pixels to decode whole, from the header: scaled down instead.
            (Some(images), size) if is_tiff_bytes(&bytes) => {
                let bytes: Arc<[u8]> = Arc::from(bytes);
                if too_wide(&size) {
                    lb.scaled = true;
                    Shown::Image(load_tiff_bytes(images, bytes, 1 << 20, 1 << 30, Some(MAX_SIDE as u32), BIG))
                } else {
                    Shown::Image(load_tiff_bytes(images, bytes, MAX_SIDE as u32, (MAX_SIDE * MAX_SIDE) as u64, None, ImageLimits::new()))
                }
            }
            (Some(images), _) if (is_svg_item && crate::preview_svg::is_svg_bytes(&bytes)) || crate::preview_svg::is_svg_xml_bytes(&bytes) => {
                let (side, scale) = VIEWPORT.with(Cell::get);
                let max_side = (side * scale).round().clamp(1.0, 4096.0) as u32;
                Shown::Image(crate::preview_svg::load_svg_bytes(
                    images,
                    Arc::from(bytes),
                    max_side,
                    text_font,
                    ImageLimits::new(),
                ))
            }
            (Some(images), size) if too_wide(&size) => {
                lb.scaled = true;
                Shown::Image(images.load_scaled_with_limits(bytes, MAX_SIDE as f32, 1.0, BIG))
            }
            (Some(images), _) => Shown::Image(images.load(bytes)),
            (None, _) => return,
        },
        Err(e) => Shown::Failed(e),
    };
}

/// The longest side Windows' thumbnail is asked for: a 4K screen's.
#[cfg(windows)]
const SHELL_SIDE: i32 = 3840;

/// Asks Windows, on a thread, for its thumbnail of file `path` as image `seq`. What comes back
/// is its RGBA pixels with their width and height after them (see [`unpack`]).
fn from_shell(s: &State, path: PathBuf, seq: u64) {
    let latest = s.previews.latest.clone();
    crate::background(s, move |emit| {
        let result = crate::catch_panic(t!("preview.read_the_image"), || {
            let (w, h, mut px) = shell_thumbnail(&path, || keep_going(&latest, seq, 0, CAP))?;
            px.extend(w.to_le_bytes());
            px.extend(h.to_le_bytes());
            Ok(px)
        });
        emit(Msg::Preview { seq, result });
    });
}

/// The pixels [`from_shell`] packed: RGBA, then the width and the height. `None` when the sizes
/// don't add up.
fn unpack(mut px: Vec<u8>) -> Option<(u32, u32, Vec<u8>)> {
    let at = px.len().checked_sub(8)?;
    let w = u32::from_le_bytes(px[at..at + 4].try_into().ok()?);
    let h = u32::from_le_bytes(px[at + 4..].try_into().ok()?);
    px.truncate(at);
    (w > 0 && h > 0 && (w as usize).checked_mul(h as usize)?.checked_mul(4)? == at).then_some((w, h, px))
}

/// Windows' large thumbnail of file `path`, at most [`SHELL_SIDE`] a side, as straight-alpha RGBA:
/// the one Explorer shows, from the codecs installed (Microsoft's HEIF and Raw Image Extensions).
/// Stops before making it once `wanted` says no.
#[cfg(windows)]
fn shell_thumbnail(path: &Path, wanted: impl Fn() -> bool) -> Result<(u32, u32, Vec<u8>), String> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY};
    use windows::core::HSTRING;
    // One thumbnail at a time: arrows held through a folder of RAW photos would otherwise
    // decode them all at once. One left behind while it waited is skipped below.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: COM for this thread, undone below when this call set it up.
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let result = (|| {
        // SAFETY: a NUL-terminated path; the factory is released before COM is undone.
        let factory: IShellItemImageFactory = unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None) }.map_err(|e| e.to_string())?;
        if !wanted() {
            return Err(String::new());
        }
        let size = SIZE { cx: SHELL_SIDE, cy: SHELL_SIDE };
        // SAFETY: the bitmap handed over is ours, deleted below.
        let bitmap = unsafe { factory.GetImage(size, SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY) }.map_err(|e| e.to_string())?;
        let rgba = crate::sysicons::bitmap_rgba(bitmap.0, MAX_SIDE as i32);
        // SAFETY: as above.
        let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
        let (w, h, mut px) = rgba.ok_or_else(String::new)?;
        // A picture without transparency comes with its alpha all zero.
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            for p in px.as_chunks_mut::<4>().0 {
                p[3] = 255;
            }
        }
        Ok((w, h, px))
    })();
    if init.is_ok() {
        // SAFETY: this call's own COM set-up.
        unsafe { CoUninitialize() };
    }
    result
}

#[cfg(not(windows))]
fn shell_thumbnail(_: &Path, _: impl Fn() -> bool) -> Result<(u32, u32, Vec<u8>), String> {
    Err(String::new())
}

/// Steps `by` files, coming round at either end, and moves the pane's cursor along.
fn step(s: &mut State, by: isize) {
    let Some(lb) = &mut s.preview else { return };
    let n = lb.items.len();
    if n < 2 {
        return;
    }
    lb.at = (lb.at as isize + by).rem_euclid(n as isize) as usize;
    let (p, id, selection) = (lb.pane, lb.items[lb.at].id.clone(), lb.selection);
    if selection {
        s.panes[p].cursor = Some(id);
    } else {
        crate::click(s, p, &id, Mods::default());
    }
    s.preview_zoom.reset();
    start(s);
}

/// Closes the preview, stopping a read still on its way and the sound of what plays, and gives
/// the keys back to its pane with the cursor's item in view.
pub fn close(s: &mut State, tx: &mut Tx) {
    scrubber::release(s);
    let Some(mut lb) = s.preview.take() else { return };
    lb.waveform.cancel();
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    if let Shown::Office(office) = &mut lb.shown {
        office.cleanup();
    }
    lb.find.reset_results();
    if s.previews.math_used {
        s.previews.math.rest();
        s.previews.math_used = false;
    }
    s.previews.latest.fetch_add(1, Ordering::Relaxed);
    let p = lb.pane;
    if s.panes[p].moves == lb.moves
        && let Some(id) = s.panes[p].cursor.clone()
        && let Some(i) = s.panes[p].index_of(&id)
    {
        crate::reveal(s, p, i, &id, tx);
    }
    tx.focus(crate::pane_key(p), false);
}

/// Ends the preview where no keys go back to a pane: the window hiding in the tray, or the app
/// ending. What plays stops at once, since the last frame drawn may still hold the video, and a
/// read on its way stops.
pub fn end(s: &mut State) {
    scrubber::release(s);
    let Some(mut lb) = s.preview.take() else { return };
    lb.waveform.cancel();
    if let Shown::Media(player) = &lb.shown {
        player.pause();
    }
    if let Shown::Office(office) = &mut lb.shown {
        office.cleanup();
    }
    lb.find.reset_results();
    if s.previews.math_used {
        s.previews.math.rest();
        s.previews.math_used = false;
    }
    s.previews.latest.fetch_add(1, Ordering::Relaxed);
}

/// Whether the active preview item can be exported or copied as WebP (`Shown::Image` ready or
/// `Shown::Pdf` opened).
pub(crate) fn can_export_webp(lb: &Lightbox) -> bool {
    match &lb.shown {
        Shown::Image(image) => image.is_ready() && image.error().is_none(),
        Shown::Pdf(doc) => doc.opened(),
        _ => false,
    }
}

/// Encodes the currently previewed image or PDF page as WebP (+ PNG fallback) off the UI thread
/// and emits [`Msg::WebpReadyForCopy`].
pub(crate) fn copy_as_webp(s: &mut State) {
    let Some(lb) = &s.preview else { return };
    let seq = lb.seq;
    match &lb.shown {
        Shown::Image(image) if image.is_ready() && image.error().is_none() => {
            let active = active_image(lb, image);
            let Some((w, h, rgba)) = active.pixels().to_rgba() else {
                crate::fail(s, tr!("preview.webp_error", error = t!("preview.couldnt_read_this_image")));
                return;
            };
            crate::background(s, move |emit| {
                let result = crate::catch_panic(t!("preview.copy_as_webp"), || {
                    crate::preview_webp::encode_rgba_to_webp_and_png(w, h, &rgba)
                });
                emit(Msg::WebpReadyForCopy { seq, result });
            });
        }
        Shown::Pdf(doc) if doc.opened() => {
            let page = doc.current_page();
            let rx = doc.export_page(page);
            crate::background(s, move |emit| {
                let result = crate::catch_panic(t!("preview.copy_as_webp"), || {
                    let (w, h, rgba) = rx.recv().map_err(|_| t!("preview.couldnt_read_this_pdf").to_string())??;
                    crate::preview_webp::encode_rgba_to_webp_and_png(w, h, &rgba)
                });
                emit(Msg::WebpReadyForCopy { seq, result });
            });
        }
        _ => {}
    }
}

fn save_webp_dialog_options(lb: &Lightbox) -> Option<rune::FileDialogOptions> {
    let entry = lb.items.get(lb.at)?;
    let pdf_page = match &lb.shown {
        Shown::Image(image) if image.is_ready() && image.error().is_none() => None,
        Shown::Pdf(doc) if doc.opened() => Some(doc.current_page() + 1),
        _ => return None,
    };
    let suggested = crate::preview_webp::suggested_webp_name(&entry.name, pdf_page);
    let dir = match &lb.loc {
        Location::Local(d) => Some(d.clone()),
        Location::Found(_) => lb.loc.local_path(entry).and_then(|p| p.parent().map(Path::to_path_buf)),
        _ => None,
    };
    Some(
        rune::FileDialogOptions {
            title: t!("preview.save_as_webp_title").into(),
            directory: dir,
            file_name: Some(suggested),
            ..Default::default()
        }
        .filter(t!("preview.webp_filter"), &["webp"])
        .checkbox(CB_OPEN_AFTER_SAVE, t!("dialog.open_after_save"), false),
    )
}

/// Prompts for a `.webp` destination path and saves the currently previewed image or PDF page off
/// the UI thread, emitting [`Msg::WebpSaved`].
pub(crate) fn save_as_webp(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &s.preview else { return };
    let seq = lb.seq;
    let Some(options) = save_webp_dialog_options(lb) else { return };
    tx.show_file_dialog(rune::FileDialogRequest::save(options), move |s: &mut State, res, _| {
        let choice = match res {
            Ok(Some(choice)) => choice,
            Ok(None) => return,
            Err(err) => {
                crate::fail(s, tr!("preview.webp_error", error = err));
                return;
            }
        };
        let open_after = choice.is_checked(CB_OPEN_AFTER_SAVE);
        let Some(path) = choice.paths.into_iter().next() else { return };
        let Some(lb) = &mut s.preview else { return };
        if lb.seq != seq {
            return;
        }
        lb.open_after_save = open_after;
        match &lb.shown {
            Shown::Image(image) if image.is_ready() && image.error().is_none() => {
                let active = active_image(lb, image);
                let Some((w, h, rgba)) = active.pixels().to_rgba() else {
                    crate::fail(s, tr!("preview.webp_error", error = t!("preview.couldnt_read_this_image")));
                    return;
                };
                crate::background(s, move |emit| {
                    let result = crate::catch_panic(t!("preview.save_as_webp"), || {
                        let webp = crate::preview_webp::encode_rgba_to_webp(w, h, &rgba)?;
                        crate::preview_webp::write_webp_file(&path, &webp)
                    });
                    emit(Msg::WebpSaved { seq, path, result });
                });
            }
            Shown::Pdf(doc) if doc.opened() => {
                let page = doc.current_page();
                let rx = doc.export_page(page);
                crate::background(s, move |emit| {
                    let result = crate::catch_panic(t!("preview.save_as_webp"), || {
                        let (w, h, rgba) = rx.recv().map_err(|_| t!("preview.couldnt_read_this_pdf").to_string())??;
                        let webp = crate::preview_webp::encode_rgba_to_webp(w, h, &rgba)?;
                        crate::preview_webp::write_webp_file(&path, &webp)
                    });
                    emit(Msg::WebpSaved { seq, path, result });
                });
            }
            _ => {}
        }
    });
}

/// Applies the background WebP file save outcome ([`Msg::WebpSaved`]).
pub fn webp_saved(s: &mut State, seq: u64, path: PathBuf, result: Result<(), String>) {
    let Some(lb) = &mut s.preview else { return };
    if lb.seq != seq {
        return;
    }
    let open_after = std::mem::take(&mut lb.open_after_save);
    match result {
        Ok(()) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            s.status = tr!("preview.saved_webp", name);
            if open_after {
                let _ = rune::open_path(&path);
            }
        }
        Err(err) => crate::fail(s, err),
    }
}

/// Writes the background-encoded WebP (+ optional PNG fallback) clipboard offer ([`Msg::WebpReadyForCopy`]).
pub fn webp_ready_for_copy(
    s: &mut State,
    seq: u64,
    result: Result<(Vec<u8>, Option<Vec<u8>>), String>,
    tx: &mut Tx,
) {
    if s.preview.as_ref().is_none_or(|lb| lb.seq != seq) {
        return;
    }
    match result {
        Ok((webp, png)) => {
            match crate::preview_webp::build_clipboard_offer(Arc::from(webp), png.map(Arc::from)) {
                Ok(offer) => tx.copy_formats_then(offer, move |s: &mut State, res, _| {
                    if s.preview.as_ref().is_none_or(|lb| lb.seq != seq) {
                        return;
                    }
                    match res {
                        Ok(()) => s.status = t!("preview.copied_as_webp").into(),
                        Err(err) => crate::fail(s, tr!("preview.webp_error", error = err)),
                    }
                }),
                Err(err) => crate::fail(s, err),
            }
        }
        Err(err) => crate::fail(s, err),
    }
}

/// Abrir and Enter: the file in its program, as the pane's Abrir does, and the preview closes.
fn open_in_app(s: &mut State, tx: &mut Tx) {
    let Some(lb) = &s.preview else { return };
    let (p, e) = (lb.pane, lb.items[lb.at].clone());
    // `open_file` acts where the pane is now: only while that's still where the preview opened.
    if s.panes[p].moves == lb.moves {
        let loc = s.panes[p].loc.clone();
        crate::actions::record_recent_entry(s, &loc, &e);
        crate::actions::open_file(s, p, &e);
    }
    close(s, tx);
}

/// The preview's keys, before its own (zoom and Esc): Ctrl+P / Cmd+P prints, Space closes,
/// Enter opens, Left and Right step.
pub(super) fn key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if ev.is_command('p') && !m.shift && !m.alt {
        if !tx.key_repeat() && s.preview.as_ref().is_some_and(can_print) {
            print_current(s);
        }
        return true;
    }
    if m.cmd || m.ctrl || m.alt || m.logo {
        return false;
    }
    match &ev.key {
        Key::Text(t) if !m.shift && t == " " => close(s, tx),
        Key::Enter if !m.shift => open_in_app(s, tx),
        Key::Left if !m.shift => step(s, -1),
        Key::Right if !m.shift => step(s, 1),
        Key::Text(t)
            if !tx.text_focused()
                && t.eq_ignore_ascii_case("r")
                && matches!(s.preview.as_ref().map(|lb| &lb.shown), Some(Shown::Image(_))) =>
        {
            let delta = if m.shift || t == "R" { -1 } else { 1 };
            rotate(s, delta);
        }
        _ => return false,
    }
    true
}

/// Two-step Esc: closes `FindBar` first when open, and Quick Preview on the second Esc.
pub(crate) fn escape_or_close(s: &mut State, tx: &mut Tx) {
    if s.preview.as_ref().is_some_and(|lb| lb.find.open) {
        find::close(s, tx);
    } else {
        close(s, tx);
    }
}

/// The header's search button: toggles the `FindBar` open or closed.
pub(crate) fn toggle_find(s: &mut State, tx: &mut Tx) {
    if s.preview.as_ref().is_some_and(|lb| lb.find.open) {
        find::close(s, tx);
    } else {
        find::open(s, tx);
    }
}

/// The keys while there's no picture to zoom: `FindBar` shortcuts (`Ctrl+F`, `F3`/`Shift+F3`),
/// Esc (closing `FindBar` first), then the preview's and text/PDF scrolling keys when focus isn't
/// inside `FindBar`.
fn waiting_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let can_find = s.preview.as_ref().is_some_and(find::can_find);
    if can_find && ev.is_command('f') && !ev.mods.alt {
        find::open(s, tx);
        return true;
    }
    if can_find && ev.key == Key::Function(3) && !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt && !ev.mods.logo {
        let step_now = s.preview.as_ref().is_some_and(|lb| lb.find.open && !lb.find.query.text.is_empty());
        if step_now {
            find::step(s, !ev.mods.shift, tx);
        } else {
            find::open(s, tx);
        }
        return true;
    }
    if ev.key == Key::Escape && ev.mods == Mods::default() && !tx.focus_within(find::BAR_KEY) {
        escape_or_close(s, tx);
        return true;
    }
    if tx.text_focused() || tx.focus_within(find::BAR_KEY) {
        return false;
    }
    if key(s, ev, tx) {
        return true;
    }
    if let Some(lb) = &s.preview
        && preview_text::form(&lb.items[lb.at]).is_some()
    {
        let seq = lb.seq;
        if preview_text::key(s, ev, seq, zoom_text, tx) {
            return true;
        }
    }
    if let Some(Lightbox { shown: Shown::Pdf(doc), seq, .. }) = &s.preview
        && doc.opened()
    {
        let seq = *seq;
        if preview_text::keys(s, ev, preview_pdf::scroll_key(seq), preview_pdf::scrolled(seq), zoom_pdf, tx) {
            return true;
        }
    }
    if ev.key == Key::Escape {
        escape_or_close(s, tx);
        return true;
    }
    false
}

/// What `poll` does for the preview: closes it once its pane moved to another folder, and sees a
/// decode land, math finish, find scrolls pending, or a zoom glide step. Whether the view must be
/// built again.
pub fn tick(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = if s.previews.math_used { s.previews.math.changed() } else { false };
    if changed {
        s.previews.math_gen = s.previews.math_gen.wrapping_add(1);
    }
    let Some(lb) = &mut s.preview else { return changed };
    if s.panes[lb.pane].moves != lb.moves {
        close(s, tx);
        return true;
    }
    let mut landed_ok = false;
    let image_error = if let Shown::Image(image) = &lb.shown
        && !lb.landed
        && image.is_ready()
    {
        lb.landed = true;
        changed = true;
        match image.error() {
            Some(e) => Some((is_heif_unavailable(&e.0), is_avif_unavailable(&e.0), is_over_budget(&e.0))),
            None => {
                landed_ok = true;
                None
            }
        }
    } else {
        None
    };
    if let Some((no_heif, no_avif, over_budget)) = image_error {
        handle_image_error(s, no_heif, no_avif, over_budget);
    } else if landed_ok {
        prefetch_neighbors(s);
    }
    // A PDF asks for what its pages lack at the zoom shown (it changed, or the window did),
    // and keeps its place through a zoom.
    if let Some(lb) = &mut s.preview
        && let Shown::Pdf(doc) = &mut lb.shown
    {
        doc.want(lb.pdf_zoom);
        doc.follow_zoom(lb.pdf_zoom, tx);
        doc.scroll_sideways(tx);
    }
    // A video or audio file the player can't open shows why, in our words (the player's are
    // English and technical). While it plays or seeks, `poll` comes back about 30 times a
    // second, as the time it has played moves on; the view is built again when the clock,
    // duration, sound availability or playing state moves.
    let mut media_failed = false;
    if let Some(lb) = &mut s.preview
        && let Shown::Media(player) = &lb.shown
    {
        if matches!(player.state(), PlayerState::Failed(_)) {
            lb.waveform.cancel();
            lb.shown = Shown::Failed(t!("preview.couldnt_play").into());
            media_failed = true;
            changed = true;
        } else {
            let playing = player.is_playing();
            if playing || player.is_seeking() {
                tx.wake_after(Duration::from_millis(33));
            }
            let tick_pos = (player.time().max(0.0) * 30.0).floor() as i64;
            let dur_tenths = player.duration().filter(|d| d.is_finite() && *d >= 0.0).map(|d| (d * 10.0).round() as i64);
            let stamp = (playing, tick_pos, dur_tenths, player.has_sound());
            changed |= stamp != lb.media_stamp;
            lb.media_stamp = stamp;
        }
    }
    if media_failed {
        scrubber::release(s);
    }
    if let Some(lb) = &mut s.preview
        && matches!(lb.shown, Shown::Media(_))
    {
        changed |= lb.waveform.poll();
        changed |= lb.scrubber.poll();
    }
    if s.preview.as_ref().is_some_and(|lb| lb.scrubber.scene_scrub_frac.is_some()) {
        scrubber::apply_scene_scrub(s);
        if let Some(lb) = &mut s.preview
            && lb.scrubber.scene_scrub_frac.is_some()
            && (matches!(lb.shown, Shown::Failed(_))
                || (matches!(lb.shown, Shown::Media(_))
                    && !lb.media_info_loading
                    && lb.media_info.as_ref().and_then(|m| m.duration).is_none()))
        {
            lb.scrubber.scene_scrub_frac = None;
        }
        changed = true;
    }
    if let Some(lb) = &mut s.preview
        && let Shown::Office(office) = &lb.shown
    {
        office.sync_rect();
        if let Some(err) = office.status_error() {
            lb.shown = Shown::Failed(err);
            changed = true;
        } else if office.is_pending() {
            tx.wake_after(Duration::from_millis(33));
        }
    }
    if s.preview_zoom.gliding() {
        changed |= s.preview_zoom.poll(now, tx);
    }
    if !s.preview_zoom.zoomed()
        && !s.preview_zoom.gliding()
        && let Some(lb) = &mut s.preview
        && lb.transform.fill_mode
    {
        lb.transform.fill_mode = false;
        changed = true;
    }
    if s.preview.as_ref().is_some_and(|lb| lb.find.pending_scroll) {
        find::scroll_to_active(s, tx);
        changed = true;
    }
    changed
}

/// Whether Rune failed to decode a HEIF/HEIC image because system `libheif` isn't installed.
fn is_heif_unavailable(err: &str) -> bool {
    err.starts_with("HEIF/HEIC codec unavailable")
}

/// Whether Rune failed to decode an AVIF image because no runtime AV1 codec is available.
fn is_avif_unavailable(err: &str) -> bool {
    err.starts_with("AVIF codec unavailable")
}

/// Whether Rune refused an image because its decoded or float-source buffer exceeds the pixel
/// budget (e.g. a 12/16 bpp OpenEXR under 8192 px a side but over 256 MiB).
fn is_over_budget(err: &str) -> bool {
    err.contains("exceeds pixel budget")
}

/// Replaces an image Rune couldn't decode: when a runtime HEIF/AVIF codec isn't installed (`no_heif`
/// or `no_avif`), remembers that for the session, asks Windows' shell thumbnail for a local file,
/// and elsewhere or in a cloud says the format has no preview; otherwise a local file too wide or
/// heavy for Rune is scaled down or sent to Windows, or marked unreadable / too many pixels.
fn handle_image_error(s: &mut State, no_heif: bool, no_avif: bool, over_budget: bool) {
    if no_heif {
        s.previews.heif_unavailable = true;
    }
    if no_avif {
        s.previews.avif_unavailable = true;
    }
    let Some(lb) = &mut s.preview else { return };
    if no_heif || no_avif {
        if cfg!(windows)
            && !lb.asked_shell
            && let Some(path) = lb.loc.local_path(&lb.items[lb.at])
        {
            lb.shown = Shown::Shell(t!("preview.no_preview_for_this_format").into());
            lb.asked_shell = true;
            let seq = lb.seq;
            from_shell(s, path, seq);
        } else {
            lb.shown = Shown::Failed(t!("preview.no_preview_for_this_format").into());
        }
    } else if let Some(path) = lb.loc.local_path(&lb.items[lb.at]) {
        // A file here that didn't decode: its header says whether it's too large or unreadable
        // (just read by the decoder, so this read comes from the system's cache). Too large, Rune
        // scales it down; failing that, on Windows, it shows Windows' thumbnail when there's one.
        let size = imagesize::size(&path);
        if !lb.scaled
            && !lb.asked_shell
            && too_wide(&size)
            && let Some(images) = &s.previews.images
        {
            lb.scaled = true;
            lb.landed = false;
            lb.shown = if is_tiff_path(&path) {
                let entry = &lb.items[lb.at];
                Shown::Image(load_tiff_file(images, path, entry.size.unwrap_or(0), entry_modified_secs(entry), 1 << 20, 1 << 30, Some(MAX_SIDE as u32), BIG))
            } else {
                Shown::Image(images.file_scaled_with_limits(path, MAX_SIDE as f32, 1.0, BIG))
            };
        } else if cfg!(windows) && !lb.asked_shell && (too_wide(&size) || over_budget) {
            let why = if over_budget { t!("preview.too_many_pixels").into() } else { undecoded(size) };
            lb.shown = Shown::Shell(why);
            lb.asked_shell = true;
            let seq = lb.seq;
            from_shell(s, path, seq);
        } else {
            #[cfg(windows)]
            if win_supports_path(&path) {
                lb.shown = Shown::Office(Box::new(win_office_preview(
                    crate::preview_office::OfficeSource::Local(path),
                    s.waker.clone(),
                )));
                return;
            }
            let why = if over_budget { t!("preview.too_many_pixels").into() } else { undecoded(size) };
            lb.shown = Shown::Failed(why);
        }
    } else if lb.scaled || over_budget {
        // Read from elsewhere: scaled down or exceeded pixel budget.
        lb.shown = Shown::Failed(t!("preview.too_many_pixels").into());
    }
}

/// Whether a headless `--settle` capture can be taken: no image is still decoding, nor Windows'
/// thumbnail or a text file on its way, a PDF's pages in view are drawn, and a video or audio
/// file has opened (a video once a frame drew it), or `tick` has shown why it can't.
pub fn settled(s: &State) -> bool {
    if let Some(lb) = &s.preview
        && lb.find.open
        && (lb.find.searching
            || lb.find.pending_scroll
            || matches!(&lb.shown, Shown::Pdf(doc) if doc.opened() && doc.text_index().is_none()))
    {
        return false;
    }
    match &s.preview {
        Some(Lightbox { shown: Shown::Image(image), .. }) => image.is_ready(),
        Some(Lightbox { shown: Shown::Pdf(doc), pdf_zoom, .. }) => doc.settled(*pdf_zoom),
        Some(Lightbox { shown: Shown::Media(player), media_info_loading, waveform, scrubber, .. }) => {
            let player_ready = !matches!(player.state(), PlayerState::Loading | PlayerState::Failed(_));
            let wf_ready = !player.is_audio() || !waveform.is_pending();
            let scrub_ready = scrubber.scene_scrub_frac.is_none() && !scrubber.is_pending();
            player_ready && !*media_info_loading && wf_ready && scrub_ready
        }
        Some(Lightbox { shown: Shown::Office(_), .. }) => true,
        Some(Lightbox { shown: Shown::Shell(_), .. }) => false,
        Some(Lightbox { shown: Shown::Loading, reading, .. }) => !reading,
        _ => true,
    }
}

fn active_image<'a>(lb: &'a Lightbox, base: &'a Image) -> &'a Image {
    if !lb.transform.is_rotated() || lb.rotated_cache.0 != lb.seq {
        return base;
    }
    let turns = lb.transform.quarter_turns % 4;
    lb.rotated_cache.1[(turns - 1) as usize]
        .as_ref()
        .filter(|img| img.is_ready() && img.error().is_none())
        .unwrap_or(base)
}

/// Rotates the current ready preview image by 90 degrees CW (`delta > 0`) or CCW (`delta < 0`),
/// caching the rotated RGBA image keyed by `(seq, quarter_turns)`.
pub(crate) fn rotate(s: &mut State, delta: i8) {
    let Some(images) = s.previews.images.as_ref() else { return };
    let Some(lb) = &mut s.preview else { return };
    let Shown::Image(base) = &lb.shown else { return };
    if !base.is_ready() || base.error().is_some() {
        return;
    }
    if delta >= 0 {
        lb.transform.rotate_cw();
    } else {
        lb.transform.rotate_ccw();
    }
    lb.transform.fill_mode = false;
    s.preview_zoom.reset();

    let turns = lb.transform.quarter_turns % 4;
    if turns == 0 {
        return;
    }
    if lb.rotated_cache.0 != lb.seq {
        lb.rotated_cache = (lb.seq, [None, None, None]);
    }
    let slot = (turns - 1) as usize;
    if lb.rotated_cache.1[slot].is_none()
        && let Some((w, h, rgba)) = base.pixels().to_rgba()
    {
        let (rot_rgba, rw, rh) = crate::preview_svg::rotate_rgba90(&rgba, w, h, turns);
        if rw > 0 && rh > 0 && !rot_rgba.is_empty() {
            lb.rotated_cache.1[slot] = Some(images.rgba(rw, rh, rot_rgba));
        }
    }
}

/// Evicts any failed cached image handle and re-fetches the current preview item.
pub(crate) fn retry_image(s: &mut State) {
    let Some(images) = s.previews.images.as_ref() else { return };
    let Some(lb) = &mut s.preview else { return };
    if let Shown::Image(image) = &lb.shown {
        images.evict(image.id());
    }
    lb.prefetch.retain(|p| p.idx != lb.at);
    s.preview_zoom.reset();
    start(s);
}

/// Toggles between Fit and Fill zoom modes for the currently previewed image.
pub(crate) fn toggle_fill(s: &mut State, body: [f32; 4], fitted: [f32; 2], tx: &mut Tx) {
    let Some(lb) = &mut s.preview else { return };
    let next_fill = !(lb.transform.fill_mode && s.preview_zoom.zoomed());
    lb.transform.fill_mode = next_fill;
    if next_fill {
        let scale = lb.transform.cover_scale(body, fitted);
        s.preview_zoom.zoom_at(scale, [body[2] / 2.0, body[3] / 2.0], tx);
    } else {
        s.preview_zoom.fit(tx);
    }
}
